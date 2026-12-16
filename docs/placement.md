# Placement and membership

NoXerve answers "who does this?" by computation, not by asking a scheduler. This document covers four pieces: the **view** (who exists), **placement** (who is responsible for a key), **agreement without a coordinator** (how views spread and what needs more than computation), and **profiles** (which nodes can do the work, and which are preferred).

Code: [`crates/noxerve-placement`](../crates/noxerve-placement/src/lib.rs) (views, placement and broadcast trees) and [`crates/noxerve-membership`](../crates/noxerve-membership/src/lib.rs) (membership).

## 1. Views: who exists

Deterministic placement only works if everyone feeds it the same member list. A **view** is that list plus an **epoch** (a version number) that increases with every change:

```rust
let view = View::new(7, [3, 4, 8, 6, 9]);   // epoch 7, five members
```

Every message that depends on placement will carry the sender's view, so two workers never silently disagree. The epoch alone cannot do this: membership keeps it per worker (section 3), so two workers with the same member list may have different epochs. Membership therefore also gives each view a **digest**, a hash of its member set that is the same on every worker with the same members. Which of the two a message will carry, and how a worker that is behind catches up, is decided when placement is wired to membership (planned).

Views are produced by gossip membership (section 3), not by the placement crate. Members are workers: each worker process takes part in membership under its own peer ID, so member ids have the type `WorkerId`.

The view is explicit on purpose: "every worker computes the same answer" holds only when every worker computes from the same member list, so the list is a value with an epoch and a digest, never an implicit local list of peers.

## 2. Placement: who is responsible for a key

```rust
let owners = place(&salt, &view, b"task", b"13100", 4);   // e.g. [4, 3, 8, 6]
```

`place` uses **rendezvous hashing** (highest random weight, Thaler and Ravishankar, 1998). Each member gets a score `blake3_keyed(salt, domain ‖ key ‖ member_id)`; the `k` highest scores win.

- **Same inputs, same answer.** Every worker with the same salt and view gets the same list, without messages.
- **No duplicates.** The `k` members are always distinct.
- **Minimal movement.** When a member joins or leaves, only the keys it wins or loses move. Everything else stays put. This is tested in `removing_a_worker_only_moves_its_keys`.
- **Domains.** `domain` separates unrelated uses (which nodes run a service, which workers handle a task, replica sets) so they do not all land on the same members.
- **Salt.** The deployment seed is turned into a 32-byte salt. Different deployments place differently; the salt is not a secret worth protecting.

Placement is used at two levels:

1. **Which nodes run a service's workers**: `place_on` over the nodes' profiles, filtered by the service's `[needs]` (section 4). Each chosen node starts a worker process for the service (through the node's init service, planned).
2. **Which workers of a service handle a key**: `place` over the service's workers. Services reach this through `node.place` in [the WIT](../wit/noxerve.wit).

This is the default placement mode, `distributed`. A per-host service (planned, `[workers] placement = "per-host"`) skips step 1's ranking: it runs one worker on every node that meets its `[needs]`, and a client picks the node (this one, a named one, or by key over the nodes). A service can also spawn extra workers from its own code (planned), and placement then chooses nodes that meet its `[needs]`. See [architecture.md](architecture.md#distributed-core-local-edges).

### Why rendezvous hashing

Placement must stay put when membership changes, never pick the same member twice, and work with any member ids. Rendezvous hashing does all three: a join or leave moves only the keys that member wins or loses, the `k` winners are distinct by construction, and ids are only hashed, never used as indices.

### Failure handling

If the first member for a key does not answer, a caller tries the next one in the list. For example, if the list is `[4, 3, 8, 6]` and worker 6 fails, callers use 4, 3 and 8 and report 6 as unreachable. These reports feed membership as suspicions (section 3); they do not change placement directly, because a slow worker is not necessarily a dead one.

### Broadcast trees

The same scores also lay out broadcasts. For a message from a sender, every member ranks the other members by a rendezvous score keyed by the sender and the message, puts the sender first, and reads the ranking as an implicit `f`-ary heap: the member at position `i` forwards to positions `f·i + 1` to `f·i + f`. Every member that holds the view computes the same tree, every member is in it exactly once, no member has more than `f` children, and the depth is about `log_f(n)`. Because the ranking changes with every message, each member forwards for about one message in `f`, and the load spreads evenly.

`FanoutPlan` hashes every member once per view; a tree then costs one keyed hash and a sort per message. With sites (`FanoutPlan::with_sites`), the best-ranked member of each site is its head: the heads form their own small tree under the sender, and each head roots a heap over its site, so a message crosses between sites once per site. The code is in [`fanout.rs`](../crates/noxerve-placement/src/fanout.rs); the guarantees, the repair of lost copies and the measurements are in [primitives.md](primitives.md#group-and-broadcast).

## 3. Agreement without a coordinator

There is no master, no master group and no designated coordinator. Two mechanisms replace them: gossip membership, and the coordination ladder. The full rule is in [zero-center.md](zero-center.md).

### Gossip membership

Membership is SWIM-style gossip (Das, Gupta and Motivala, 2002), with refinements from Lifeguard (Dadgar, Phillips and Currey, 2018) and HashiCorp's memberlist. The protocol is built and tested as a state machine in [`noxerve-membership`](../crates/noxerve-membership/src/lib.rs); it is not yet connected to links (planned, below).

Every worker runs one state machine. Members are identified by their `WorkerId` and carry a link address and a small metadata map. No member has a special role.

- **Probing.** Once per protocol period (1 s by default) each member pings one other member, taken from a shuffled round-robin list. If no ack arrives within 500 ms, it asks `k = 3` other members to ping the target for it. If no ack, direct or forwarded, arrives by the end of the period, the prober suspects the target.
- **Suspicion and refutation.** Every member has an incarnation number that only it raises. A suspected member that is alive refutes the suspicion with a higher incarnation; pings sent to a suspect carry the suspicion, so it learns of it quickly. A suspicion times out after `4 × max(1, log10 n)` periods once three other members have confirmed it by their own failed probes, and up to six times later while nobody does. When the timeout passes, a fully confirmed suspect is declared **dead**; any other suspect only after two probes of the member's own, sent out of turn, fail as well.
- **Dissemination.** Every change is a rumor piggybacked on pings and acks, at most 16 per message. Each member sends a rumor at most `4 × ceil(log10(n + 1))` times. Failure news (suspicions, deaths, departures, refutations) goes first, so a burst of joins cannot delay it.
- **Repair.** Pings and acks carry the sender's view digest. A member whose probe exchanges show a different digest for 5 s in a row exchanges full member lists with that peer. Each member also exchanges lists with one random member every 30 s, multiplied by `ceil(log2(n / 32))` above 32 members.
- **Join and leave.** A newcomer joins through any member it can reach, trying the addresses it was given in turn. That member adds it, starts the rumor and sends back its full list. A member that leaves tells three members directly and the news spreads as a rumor; it is recorded as **left**, not dead.
- **Views.** `view()` returns a `View` of every member that is alive or suspected (a suspicion is not a verdict, and dropping suspects would move placement on every lost packet). Its epoch is local: it increases by one whenever this worker's member set changes. `digest()` compares views across workers.

A probe that fails directly and indirectly, and the refutation that follows:

```mermaid
sequenceDiagram
    participant A as Member A
    participant B as Member B
    participant H as Helpers (k = 3)
    participant O as Other members
    A->>B: ping
    Note over A: no ack within the probe timeout
    A->>H: ping-req B
    H->>B: ping
    Note over A: no ack by the end of the period
    A->>O: gossip: B suspect (incarnation 4), accused by A
    O->>B: ping, carrying the suspicion
    B->>O: ack, carrying: B alive (incarnation 5)
    B->>O: gossip: B alive (incarnation 5)
    Note over O: the higher incarnation ends the suspicion
```

A newcomer joins through any member:

```mermaid
sequenceDiagram
    participant N as New worker
    participant P as Any member
    participant O as Other members
    N->>P: join, with its own record
    P-->>N: full member list
    P->>O: gossip: N alive (piggybacked)
    N->>O: pings, which carry N's own record
    Note over N,O: digests differ until gossip or a list exchange catches up
    Note over N,O: every worker recomputes placement locally
```

**Sans-IO.** The state machine opens no sockets, starts no tasks and reads no clock. The runtime will drive it with `tick(now)` and `receive(now, from, message)`; both return the messages to send and the events (`Joined`, `Suspected`, `Recovered`, `Updated`, `Died`, `Left`, `Refuted`). `next_deadline()` says when to call `tick` next. Random choices come from a seed, so a run is fully determined by its inputs. Messages are serde types encoded as CBOR. **The wire format is provisional**: a protocol specification, with versioning and size limits, will replace it.

**Simulator results.** The crate includes a deterministic simulated network (seeded latency of 1 to 10 ms, optional loss) that runs whole clusters in one thread, in virtual time. Its tests, each over several seeds, with 50 members:

| Test | Result |
|---|---|
| 50 members join, one every 100 ms, each through a random member already in | views identical 5 to 12 s after the last join |
| a member crashes | dropped by every member in 10 to 14 s; the stated bound, `2 + 4 × max(1, log10 n) + 4 × ceil(log10 n)` periods, is 16.8 s |
| 10% of messages lost, 300 periods | no member declared dead; about 0.01 wrong suspicions per member per period, all refuted |
| a member is cut off until suspected, then reconnected | it refutes, every member sees it recover, nobody declares it dead |
| a member leaves | every member records it as left within 4 s; no death verdict |
| message load with 10, 50 and 150 members | 2.0 to 2.1 messages sent per member per period at every size |

`noxerve-sim` runs the same scenarios with 1000 members in CI (`--members`, by default `--nodes` up to 1000; every member holds the full list, so larger simulations need memory in proportion to the square). With seed 1:

| Metric | 1000 members |
|---|---|
| views converge after 1000 joins, one every 20 ms | 27.5 s after the last join |
| a crash is detected by every member | 17.6 s (bound 26 s) |
| members wrongly declared dead at 10% loss, 60 periods | 0 |
| wrong suspicions at 10% loss, all refuted | 0.013 per member per period |
| messages per member per period, steady / at 10% loss | 2.05 / 3.8 |
| bytes per member per period, right after the joins | about 4.5 KB |

The simulation takes about 10 to 20 s of wall-clock time at 1000 members. A run with 2000 members, measured locally, detected a crash in 19.1 s, with no false deaths at 10% loss.

**Planned.**

- Wiring to links: the runtime drives the state machine and sends its messages over the links of [`noxerve-net`](../crates/noxerve-net), and placement takes its views.
- Admission: a worker joins only with an admission credential, checked by the member it joins through (see [security.md](security.md)). Today any worker that can reach a member is let in.
- A written wire protocol replacing the provisional CBOR encoding.
- Reports from callers that a worker did not answer (see "Failure handling" above) feeding membership as suspicions.
- Lifeguard's local health awareness, so that a worker whose own links are slow suspects others less readily.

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
