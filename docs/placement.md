# Placement and membership

NoXerve answers "who does this?" by computation, not by asking a scheduler. This document covers four pieces: the **view** (who exists), **placement** (who is responsible for a key), **agreement without a coordinator** (how views spread and what needs more than computation), and **profiles** (which nodes can do the work, and which are preferred).

Code: [`crates/noxerve-placement`](../crates/noxerve-placement/src/lib.rs).

## 1. Views: who exists

Deterministic placement only works if everyone feeds it the same member list. A **view** is that list plus an **epoch** (a version number) that increases with every change:

```rust
let view = View::new(7, [3, 4, 8, 6, 9]);   // epoch 7, five members
```

Every message that depends on placement will carry the sender's epoch. A worker that receives a newer epoch knows it is behind and catches up; one that receives an older epoch tells the sender. Two workers never silently disagree.

Views are produced by gossip membership (section 3), not by this crate. Members are workers: each worker process takes part in membership under its own peer ID, so member ids have the type `WorkerId`.

The prototype had no explicit view. Each worker kept its own list of peers, so "every worker computes the same answer" held only while those lists happened to match. Making the view explicit is the main correction this rewrite makes to the original idea.

## 2. Placement: who is responsible for a key

```rust
let owners = place(&salt, &view, b"task", b"13100", 4);   // e.g. [4, 3, 8, 6]
```

`place` uses **rendezvous hashing** (highest random weight, Thaler and Ravishankar, 1998). Each member gets a score `blake3_keyed(salt, domain ‖ key ‖ member_id)`; the `k` highest scores win.

- **Same inputs, same answer.** Every worker with the same salt and view gets the same list, without messages.
- **No duplicates.** The `k` members are always distinct.
- **Minimal movement.** When a member joins or leaves, only the keys it wins or loses move. Everything else stays put. This is tested in `removing_a_worker_only_moves_its_keys`.
- **Domains.** `domain` separates unrelated uses (which nodes run a service, which workers handle a task, replica sets) so they do not all land on the same members.
- **Salt.** The deployment seed is turned into a 32-byte salt. It replaces the prototype's 4096-byte "static global random seed". Different deployments place differently; the salt is not a secret worth protecting.

Placement is used at two levels:

1. **Which nodes run a service's workers**: `place_on` over the nodes' profiles, filtered by the service's `[needs]` (section 4). Each chosen node starts a worker process for the service (through NoxSystem, planned).
2. **Which workers of a service handle a key**: `place` over the service's workers. Services reach this through `node.place` in [the WIT](../wit/noxerve.wit).

This is the default placement mode, `distributed`. A per-host service (planned, `[workers] placement = "per-host"`) skips step 1's ranking: it runs one worker on every node that meets its `[needs]`, and a client picks the node (this one, a named one, or by key over the nodes). A service can also spawn extra workers from its own code (planned), and placement then chooses nodes that meet its `[needs]`. See [architecture.md](architecture.md#distributed-core-local-edges).

### Why not the prototype's Global Deterministic Random?

GDR seeded the ACORN generator with the task id and drew `k` numbers from `1..N`:

```text
random(seed=13100, begin=1, end=10, length=4) = [4, 3, 8, 6]
```

The idea, placement computed locally from a shared seed, was sound and is kept. The draw had three problems:

1. Changing `N` remapped almost every task, which is what consistent hashing was invented to avoid (1997).
2. It could return the same worker twice.
3. It addressed workers by index in `1..N`, so ids had to be dense.

Rendezvous hashing has none of these problems. Published relatives of GDR: RUSH (2004), CRUSH (Ceph, 2006), jump consistent hash (2014), which literally seeds a generator with the key.

### Failure handling

If the first member for a key does not answer, a caller tries the next one in the list. In the 2020 example, if worker 6 fails, the others ask 4, 3 and 8 and report 6 as unreachable. These reports feed membership as suspicions (section 3); they do not change placement directly, because a slow worker is not necessarily a dead one.

## 3. Agreement without a coordinator

There is no master, no master group and no designated coordinator. Two mechanisms replace them: gossip membership, and the coordination ladder. The full rule is in [zero-center.md](zero-center.md).

### Gossip membership (planned)

Membership is planned as SWIM-style gossip:

- each worker probes a few random peers, and asks others to probe indirectly when a peer is silent;
- suspicion and confirmation of failures are piggybacked on gossip messages, and a live worker refutes a suspicion with a higher incarnation number;
- a worker joins through any reachable peer that accepts its admission credential;
- views are versioned, and the version travels with placement-dependent messages.

```mermaid
sequenceDiagram
    participant N as New worker
    participant P as Any member
    participant O as Other members
    N->>P: join, with admission credential
    P-->>N: current view
    P->>O: gossip: N joined (piggybacked)
    O->>O: gossip spreads the new view
    Note over N,O: every worker recomputes placement locally
```

Gossip converges in a few rounds, not instantly, so two workers may briefly hold different views. Rendezvous placement tolerates that: a key is affected only if a disputed member is among its top-ranked members. For every other key both workers compute the same answer. Work that must not be done twice, or must not be lost in that window, uses replicated state (below), not placement alone.

### The coordination ladder

Each kind of agreement uses the weakest form that is correct for it:

1. **computed**: placement, as in this document; no messages;
2. **coordination-free**: CRDTs, such as state kind `map`;
3. **leaderless quorum**: state kind `register`;
4. **leaderless consensus**: state kinds `lock` and `queue` (planned).

Levels 1 and 2 keep working on any side of a partition. Levels 3 and 4 need a reachable majority of their replicas, and at least three of them. See [zero-center.md](zero-center.md) and [replication.md](replication.md).

### Threat model

Placement is predictable by anyone who knows the salt. That is fine when nodes and workers may crash but are not malicious, which is NoXerve's model. Systems whose participants may be adversaries use verifiable randomness instead. NoXerve does not claim that setting. See [security.md](security.md).

## 4. Profiles, needs, weights and sites

Nodes differ. Some have a GPU, more memory or a disk; some are at home and some in a data centre. Placement takes this into account without giving any node or worker a special role.

**A node declares facts**, its profile, in the `[node]` table of its `settings.toml`:

```toml
[node]
weight = 2                    # relative capacity, default 1; 0 = take no placed work
site = "home"                 # where it is: a home, a rack, a region
features = ["gpu"]            # what it has
amounts = { ram-mb = 32000 }  # how much of it
```

**A service declares needs** in the `[needs]` table of its `manifest.toml`:

```toml
[needs]
features = ["gpu"]
at-least = { ram-mb = 16000 }
```

`place_on` then:

1. **filters**: keeps only the nodes whose profile meets the needs (every feature present, every amount at least the minimum, weight above 0);
2. **ranks**: orders the rest by **weighted rendezvous hashing**. A node with weight 2 wins about twice as many keys as one with weight 1. The score is `weight / -log2(h)`, computed in integer fixed-point arithmetic, so it is exact and gives the same ranking on every platform. With equal weights the ranking equals plain `place`'s.

`prefer_site` then moves the nodes at a given site to the front, keeping the order within each part. Sites are a preference (latency, traffic cost), never a condition for correctness.

```rust
use noxerve_placement::{place_on, prefer_site, ClusterSalt, Needs, Profile};

let salt = ClusterSalt::derive(b"lab");
let gpu_box = Profile {
    weight: 2,
    site: Some("home".into()),
    features: ["gpu".into()].into(),
    amounts: [("ram-mb".into(), 32_000)].into(),
};
let laptop = Profile {
    weight: 1,
    site: Some("home".into()),
    features: Default::default(),
    amounts: [("ram-mb".into(), 8_000)].into(),
};
let rented = Profile {
    weight: 1,
    site: Some("cloud".into()),
    features: ["gpu".into()].into(),
    amounts: [("ram-mb".into(), 64_000)].into(),
};
let nodes = [(1, &gpu_box), (2, &laptop), (3, &rented)];

let needs = Needs {
    features: ["gpu".into()].into(),
    at_least: [("ram-mb".into(), 16_000)].into(),
};

// Node 2 has no GPU, so only 1 and 3 qualify. Node 1 (weight 2)
// is ranked first for about two keys in three.
let ranked = place_on(&salt, nodes, &needs, b"service", b"org.example.transcribe", 2);

// Prefer nodes at home when the caller is at home.
let site_of = |id| nodes.iter().find(|(n, _)| *n == id).and_then(|(_, p)| p.site.clone());
let ranked = prefer_site(ranked, "home", site_of);
```

This is built and tested: `equal_weights_match_plain_rendezvous`, `weights_shift_load_proportionally`, `needs_filter_nodes`, `same_site_first_keeps_order`. The runtime reads `[node]` into a `Profile` (`NodeSettings::profile` in [`noxerve-runtime`](../crates/noxerve-runtime/src/lib.rs)), and the manifest's `[needs]` is parsed by [`noxerve-pkg`](../crates/noxerve-pkg/src/lib.rs). Wiring them together happens with the runtime's main loop (milestone 2).

### Node profiles

Every node runs the same software. What it does follows from its settings:

| Profile | Runs workers | Holds replicated state | Uses services |
|---|---|---|---|
| **Full** | yes | yes | yes |
| **Host** | yes | no | yes |
| **Client** | no | no | yes |

Placement already honours `weight = 0`: such a node is given no placed workers. Settings that select Full, Host or Client are planned with replicated state. Profiles describe capacity, not authority: no profile gives a node a coordinating role.

### Planned: spreading replicas across sites

Independent random replica sets are very likely to lose data when several nodes fail together (Copysets, 2013). Replica placement will use sites (and finer failure domains, such as rack or power feed) to spread copies, as CRUSH does. Today `prefer_site` only orders a ranking; it does not spread.
