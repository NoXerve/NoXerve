# Placement and membership

NoXerve answers "who does this?" by computation, not by asking a scheduler. This document covers four pieces: the **view** (who exists), **placement** (who is responsible for a key, and which worker runs a call given load), **agreement without a coordinator** (how views spread and what needs more than computation), and **profiles** (which nodes can do the work, and which are preferred).

Code: [`crates/noxerve-placement`](../crates/noxerve-placement/src/lib.rs) (views, placement, choosing by load and broadcast trees) and [`crates/noxerve-membership`](../crates/noxerve-membership/src/lib.rs) (membership).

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
- **No duplicates.** The `k` members are always distinct, for `place_on` too, even when its input names a node twice.
- **Minimal movement.** When a member joins or leaves, only the keys it wins or loses move. Everything else stays put. This is tested in `removing_a_worker_only_moves_its_keys`, and over random views by the law tests in `tests/laws.rs`.
- **Domains.** `domain` separates unrelated uses (which nodes run a service, which workers handle a task, replica sets) so they do not all land on the same members.
- **Salt.** The group's placement seed is turned into a 32-byte salt. Groups with different seeds place differently; the salt is not a secret worth protecting.

Placement is used at two levels:

1. **Which nodes run a service's workers**: `place_on` over the nodes' profiles, filtered by the service's `[needs]` (section 4). A service manager's daemon on each chosen node starts a worker process for the service (planned).
2. **Which workers of a service handle a key**: `place` over the service's workers. Workers reach this through `place` in the runtime library, and hosted components through `group.place` in [the WIT](../wit/noxerve.wit).

This is the default placement mode, `distributed`. A per-node service (`[workers] placement = "per-node"`) skips step 1's ranking: it runs one worker on every node that meets its `[needs]`, and a client picks the node (this one, a named one, or by key over the nodes). A service can also spawn extra workers from its own code (planned), and placement then chooses nodes that meet its `[needs]`. See [architecture.md](architecture.md#distributed-protocol-local-edges).

### Why rendezvous hashing

Placement must stay put when membership changes, never pick the same member twice, and work with any member ids. Rendezvous hashing does all three: a join or leave moves only the keys that member wins or loses, the `k` winners are distinct by construction, and ids are only hashed, never used as indices.

**Measured.** `noxerve-sim` places 100,000 keys with 3 replicas each (seed 1) over 1,000 nodes on every change, and over 10,000 nodes nightly. Replacing a tenth of the nodes means that a tenth of them leave and as many new ones join at once; every replica on a node that left must move, and the new nodes win their share of the rest.

| Metric | 1,000 nodes | 10,000 nodes | Limit |
|---|---|---|---|
| keys per node: coefficient of variation | 0.057 | 0.18 | 1.25 × that of a Poisson spread, 1/√(keys per node) |
| busiest node / mean | 1.21 | 1.70 | 1 + 5 × the Poisson coefficient |
| one node leaves: keys whose replicas changed | 0.32% | 0.03% | 1.5 × the ideal (0.3% and 0.03%), + 0.1 point |
| 1% of the nodes join: keys whose first owner changed | 0.97% | 0.99% | 1.5 × the ideal (0.99%), + 0.1 point |
| a tenth of the nodes replaced: replicas moved, over 20,000 of the keys | 16.7% | 16.8% | 1.1 × (l + (1 − l) × j) = 21%, for l and j the shares that left and joined; at least 10% must move |
| changes not caused by a node that came or went | 0 | 0 | 0 |
| weighted placement: error against the weighted share | 1.6% | 0.3% | 5% |

With 100,000 keys over 10,000 nodes, each node holds only 30 replicas on average, hence the wider spread.

### Failure handling

If the worker chosen for a key does not answer, a caller tries the next one in the list. For example, if the list is `[4, 3, 8, 6]` and worker 6 fails, callers use 4, 3 and 8 and report 6 as unreachable. These reports feed membership as suspicions (section 3); they do not change placement directly, because a slow worker is not necessarily a dead one.

### Choosing by load

Placement says who is responsible for a key; load says whether that worker should take one more call now. Every caller decides that for itself, from what it observes, with no balancer and no message ([`balance.rs`](../crates/noxerve-placement/src/balance.rs), specified in [protocol.md, section 6.9](protocol.md#69-choosing-by-load)). For each worker, a caller's `Loads` holds its own calls in flight there and a peak EWMA of their latency: a slow answer raises the estimate at once, fast answers bring it down slowly, a failure counts as a 1 s sample, and an estimate with no new samples decays toward zero, so a worker that was slow is tried again later.

- **With a key: rendezvous hashing with bounded loads** (Mirrokni, Thorup and Zadimoghaddam, 2018). The caller walks the key's full ranking and takes the first worker whose calls in flight stay within ⌈c × mean⌉ once the new call is counted; c is 1.25 by default. When no worker is overloaded, that is the first in rank, so the key keeps its worker and that worker's caches. A hot key spills over to the next workers in its own ranking, in order, and comes back when the load falls.
- **Without a key: the power of two choices** (Mitzenmacher, 2001). The caller draws two workers of the view at random and takes the one with the lower (calls in flight + 1) × latency. When the call may run on the caller's own worker, that worker is a third candidate whose latency has no link in it, so an idle worker runs its own calls and a busy or slow one passes them on.

Both choices are pure functions of the observations, the ranking and a seeded random source, so they are tested as laws: with equal load bounded loads returns exactly the first rank, no worker that takes calls goes above ⌈c × mean⌉, and two choices never picks a worker outside the view ([`tests/laws.rs`](../crates/noxerve-placement/tests/laws.rs)). Where the runtime library applies them, and why a client's own connection is not a per-call choice, is in [architecture.md](architecture.md#how-a-call-travels).

**Measured.** `noxerve-sim` simulates one group of 16 workers, each serving one call at a time with exponential service times, a link hop costing a tenth of the mean service time, and Poisson arrivals at half the group's capacity, each at a random worker: 200,000 calls per run, seed 1, each scenario run without load (first rank for a key, the arrival worker otherwise) and with load. In the hot-key scenario, one key carries 10% of the calls, more than its first worker can serve. In the slow-worker scenario, one worker serves at a tenth of the others' speed and calls carry no key. Latencies are counted in mean service times.

| Scenario | Longest queue, without → with load | p50 latency | p99 latency | Keyed calls off their first rank |
|---|---|---|---|---|
| hot key | 6,200 → 14 calls | 1.82 → 1.60 | 5,782 → 10.4 | 9.2% |
| slow worker | 9,678 → 12 calls | 1.45 → 1.49 | 80,823 → 8.4 | – |
| even keys | 15 → 11 calls | 1.57 → 1.47 | 9.31 → 8.05 | 6.2% |

Without load, the hot key's worker and the slow worker receive more than they can serve, so their queues, and the tail latency, grow for as long as the run lasts; the numbers above are for this run's length. With load, both stay bounded. With keys spread evenly, 6.2% of keyed calls leave their first rank, briefly, while a caller has a call in flight to it; the tail still shortens. CI runs these scenarios on every run and fails if the p99 latency with load is not at most half of that without it where one worker is overloaded, or more than 1.25 times it where none is.

**Over a whole group.** `noxerve-sim` also places calls one after another over every member of the group, and keeps them there, as in the analyses the two rules come from. With a key: four calls per member, the keys drawn from a Zipf distribution over ten keys per member, so that the hottest key carries about a tenth of all calls. Without a key: eight calls per member.

| Metric | 1,000 members | 5,000 members | Limit |
|---|---|---|---|
| keyed calls, busiest member / mean: first rank only | 116 | 454 | – |
| keyed calls, busiest member / mean: bounded loads | 1.25 | 1.25 | c = 1.25 |
| keyed calls placed off their first rank | 65% | 68% | – |
| calls without a key, busiest member above the mean: one random choice | 12 | 12 | – |
| calls without a key, busiest member above the mean: two choices | 2 | 2 | ln ln n / ln 2 + 2: 4.8 and 5.1 |

### Broadcast trees

The same scores also lay out broadcasts. For a message from a sender, every member ranks the other members by a rendezvous score keyed by the sender and the message, puts the sender first, and reads the ranking as an implicit `f`-ary heap: the member at position `i` forwards to positions `f·i + 1` to `f·i + f`. Every member that holds the view computes the same tree, every member is in it exactly once, no member has more than `f` children, and the depth is about `log_f(n)`. Because the ranking changes with every message, each member forwards for about one message in `f`, and the load spreads evenly.

`FanoutPlan` hashes every member once per view; a tree then costs one keyed hash and a sort per message. With sites (`FanoutPlan::with_sites`), the best-ranked member of each site is its head: the heads form their own small tree under the sender, and each head roots a heap over its site, so a message crosses between sites once per site. The code is in [`fanout.rs`](../crates/noxerve-placement/src/fanout.rs); its laws, the repair of lost copies and the measurements are in [foundations.md](foundations.md#r6-fan-out-tree).

### Relays

Rendezvous scores also choose relays. When a worker cannot open a link to a member `d` of its group, it reaches `d` through another member that links to both ([protocol.md, section 9.8](protocol.md#98-relayed-streams)). The candidates are the members of its view; those that `d` lists in its metadata as holding a direct link to it come first, and each part is ranked by the score of `d`'s worker id under the domain `service_id || "/relay"`. Every member ranks the candidates for `d` alike, without messages, so the relayed traffic for `d` gathers on the same few members, and when one fails, every member moves to the same next one. Each member lists at most three such members, chosen from its direct links by a score keyed by its own id, so the state that travels is a few worker ids per member, never a routing table.

**Measured.** `noxerve-sim` applies this rule to 1,000 members on every change, and 5,000 nightly, of which a tenth accept no links and hold direct links only to the eight members each dialled. Every member that needs a relay to such a member ranks the same first relay, and that relay holds a direct link to it, so every relayed pair is one hop apart. No member relays for more than 2 of them (3 at 5,000 members), against a mean of 1.06. When the busiest relay fails, every member moves its targets to the same next relay. A target that listed the failed member without relaying through it lists another in its place, and that one can outrank its first relay: at 5,000 members, one target of 502 changed relays this way.

## 3. Agreement without a coordinator

There is no master, no master group and no designated coordinator. Two mechanisms replace them: gossip membership, and the coordination ladder. The full rule is in [zero-center.md](zero-center.md).

### Gossip membership

Membership is gossip with probes and suspicions. The protocol is built and tested as a state machine in [`noxerve-membership`](../crates/noxerve-membership/src/lib.rs); the runtime library runs it over the links between workers ([protocol.md, section 9.2](protocol.md#92-membership)).

Every worker runs one state machine. Members are identified by their `WorkerId` and carry a link address and a small metadata map, which holds the site of the member's node (section 4). No member has a special role.

**Time decides nothing.** A member runs in **rounds** of its own loop. The runtime library paces one round per second, but no rule depends on that pace: every wait is a count of the member's own rounds or of messages from other members, and no message carries a time or a duration.

- **Heartbeats.** Every round, a member raises its heartbeat by one, and every message it sends carries its heartbeat. A message whose heartbeat is above the last one heard from its sender, at the same incarnation, is a **fresh heartbeat**: evidence that the sender made progress. Members measure how long anything took in their own rounds in which others made such progress, or in fresh heartbeats of the others, never in seconds.
- **Rank probes.** Each round, a member pings one other member, taken from a shuffled round-robin list (two lists with sites, below). If no ack arrives before its next round (or within the rounds learned for the target's site), it asks `k = 3` helpers to ping the target for it. A helper forwards the ack, or answers with a **nack** once two rounds of its own passed without one. The target **misses** the probe only when two helpers answered with nacks and it did not: its answer ranks behind theirs. A probe whose helpers stay silent too ends **inconclusive** after `3` more rounds: it accuses nobody. So a member that is paused, overloaded or cut off, and hears nobody, accuses nobody.
- **Observers and confirmations.** The **observers** of a member are the `K = 5` members that a fixed hash of both ids ranks first for it. Every member computes them alike, without messages. A member whose target missed a probe suspects it and sends the accusation to the target's observers, which probe it out of turn. A suspicion is **confirmed** once `H = 3` members have accused the same incarnation.
- **Verdicts by the others' progress.** A suspicion becomes a **dead** verdict once the member holding it has run `4 × max(1, log10 n)` rounds of its own in which it heard a fresh heartbeat from a member other than the suspect, while the suspicion stood, and those heartbeats came from at least three distinct members. At most one fresh heartbeat counts per round, so a member that hears many messages decides no sooner than one that hears few. Without confirmations, the wait is up to six times longer, falling logarithmically with each confirmation, and the member also checks the suspect twice with probes of its own, out of turn. Hearing from the suspect starts the count again. The count is of others' progress, so a member whose own loop stalls holds no verdict over anyone while it stalls.
- **Refutation.** Every member has an incarnation number that only it raises. A suspected member that is alive refutes the suspicion with a higher incarnation; pings sent to a suspect carry the suspicion, so it learns of it quickly.
- **Dissemination.** Every change is a rumor piggybacked on pings and acks, at most 16 per message. Each member sends a rumor at most `4 × ceil(log10(n + 1))` times. Refutations go first, then other failure news (suspicions, deaths, departures), then the rest, so a burst of joins cannot delay failure news and a burst of failures cannot delay a refutation.
- **Repair.** Pings and acks carry the sender's view digest. A member whose probe exchanges show a different digest for 5 rounds in a row exchanges full member lists with that peer. Each member also exchanges lists with one random member every 30 rounds, multiplied by `ceil(log2(n / 32))` above 32 members.
- **Join and leave.** A newcomer joins through any member it can reach, trying the addresses it was given in turn: the next one after a round without an answer, or at once when the link to one fails. That member adds it, starts the rumor and sends back its full list. A member that leaves tells three members directly and the news spreads as a rumor; it is recorded as **left**, not dead.
- **Tombstones.** Records of dead and left members are kept until the member has observed 240 fresh heartbeats since, so that stale gossip cannot bring them back.
- **Degraded.** A member that has heard no fresh heartbeat for 5 rounds, while others are in its view, is **degraded**: it is the one cut off, and says so (`is_degraded()`). It accuses nobody meanwhile, since its probes end inconclusive.
- **Merge after a partition.** A worker keeps each worker that was in its view and was declared dead as **lost**, for 3,600 of its own rounds. About five workers of each view, chosen per lost worker by a fixed hash, try it again every 10 rounds, at most one attempt per round: a ping that carries the dead verdict and the sender's own record. A lost worker that is alive refutes the verdict in its ack and is back; a ping from a worker held dead is answered with that verdict, so the sender refutes it too; and an ack that brings a worker back starts a full-list exchange. In a full list, a dead record about a worker held alive counts as a suspicion by the list's sender, so that the live workers of the other side refute it, while a worker that is truly gone is declared dead by the usual verdict. Every step counts the worker's own rounds; when the partition heals, the next attempts get through, and the views merge.
- **Small groups.** With nobody but the target to compare with (a group of two), a member falls back to its own rounds: a target that missed three direct probes in a row is suspected, and the suspicion counts the member's own rounds as progress.
- **Unreachable pairs.** Indirect probes already let a member that cannot reach another directly keep it alive: helpers ping it and forward the ack. The runtime library goes one step further for everything else: messages, calls and state for a member it cannot link to travel over a relayed link, through members that the unreachable member lists in its metadata as holding a direct link to it (section 2, relays). The list only orders candidate relays; it grants nothing.
- **Views.** `view()` returns a `View` of every member that is alive or suspected (a suspicion is not a verdict, and dropping suspects would move placement on every lost packet). Its epoch is local: it increases by one whenever this worker's member set changes. `digest()` compares views across workers.

A probe that the target misses, and the refutation that follows:

```mermaid
sequenceDiagram
    participant A as Member A
    participant B as Member B
    participant H as Helpers (k = 3)
    participant O as Observers of B
    A->>B: ping (heartbeat 41)
    Note over A: round 42: no ack
    A->>H: ping-req B (heartbeat 42)
    H->>B: ping
    Note over H: two rounds of their own, no ack from B
    H-->>A: nacks (fresh heartbeats)
    Note over A: two nacks, no ack: B missed the probe
    A->>O: gossip: B suspect (incarnation 4), accused by A
    O->>B: pings out of turn, carrying the suspicion
    B->>O: ack, carrying: B alive (incarnation 5)
    Note over O: the higher incarnation ends the suspicion
```

Two sides merge after a partition heals:

```mermaid
sequenceDiagram
    participant A as Worker A (side 1)
    participant B as Worker B (side 2)
    participant O as Other workers of side 2
    Note over A,B: apart long enough: each side declared the other dead
    Note over A: B is lost; A is one of the workers that try it
    A->>B: ping, carrying: B dead (incarnation 3), A alive
    B-->>A: ack, carrying: B alive (incarnation 4), A dead
    Note over A: B is back in A's view; A refutes with a higher incarnation
    A->>B: full list, asking for B's
    B-->>A: full list
    Note over A,B: dead records about workers held alive count as suspicions, and are refuted
    B->>O: gossip: A and side 1 alive at higher incarnations
    Note over A,O: one view again; every worker recomputes placement locally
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

#### Slow members and distant sites

Nodes differ: a Raspberry Pi runs next to servers, homes and data centres are tens of milliseconds apart, and some links lose packets. Rank probes already keep a slow member from accusing healthy ones: its probes end inconclusive while it hears nobody. Two more mechanisms keep membership accurate there. Both are on by default; `Config::uniform()` turns them off, for comparison.

**Local health awareness.** A member that is slow itself, because its machine is overloaded or its process was paused, misses answers that did arrive. Each member therefore keeps a score of its own health, from 0 to 7 (`awareness_max = 8`). Each point makes it probe one round less often, wait one more round for a direct ack, and wait one more round for nacks before a probe ends inconclusive.

- **Raising the score.** An inconclusive probe raises it by the number of helpers in the member's own site that did not answer, or by 1 if there was none. A suspicion about itself that it refutes raises it by 1.
- **Lowering the score.** Each answered probe lowers it by 1.
- **The driver rule.** The runtime library hands the state machine every message that arrived before it calls the next round. A member that was paused therefore hears the answers that waited in its queue before it looks for missing ones.

A member's score changes only how it probes others, never how others probe it.

**Sites.** A member's metadata carries the site of its node under `SITE_KEY`; `node_meta` copies it from the node profile that the host states.

- **Probing.** Each member keeps two shuffled round-robin lists, one for its own site and one for the other sites, and sends every fourth probe (`cross_site_share = 0.25`) to another site. Every member is still probed about once per round on average.
- **Helpers.** An indirect probe asks helpers from the target's site, which reach the target over short links, and one from the prober's own site. Only helpers in the prober's own site count for its health, because a helper in another site may be cut off together with the target.
- **Rounds per site.** How many rounds a direct ack takes is learned per site from the answered probes, late ones included, as TCP estimates round trips: `ceil(srtt + 4 × rttvar)` rounds, from 1 to 4. Members without a site share one estimate. `site_rounds` sets a fixed count for chosen sites instead.
- **Confirmations across sites.** The observers of a member come from every site, and probe it out of turn when they hear that it is suspected, so a suspicion collects its confirmations at once even though members outside a site probe it only a quarter of the time.

The bounds, in rounds of the members that observe, where `s` is the cross-site share:

- **One member crashes.** Every member drops it within `4 + 4 × max(1, log10 n) + 4 × ceil(log10 n)` rounds: a probe and its helpers, the wait for the others' progress, then the spread of the verdict. The members of other sites drop it within `ceil(1 / s)` rounds more. That is 19 and 23 rounds with 50 members, and 28 and 32 with 1000.
- **A whole site of `l` members fails, or is cut off.** Each of its members is probed from outside about `s` times per round. The probability that one of them goes unprobed from outside for `t` rounds is about `e^(−s·t)`, so all of them are probed within `(ln l + 5) / s` rounds with a probability of about 99%. From then on, the single-crash bound applies. For 17 of 51 members, the bound is 50 rounds.

A slow member whose message handling stalls, probing a healthy member of its own site:

```mermaid
sequenceDiagram
    participant S as Slow member S
    participant T as Member T
    participant H as Helpers in S's site
    S->>T: ping
    T-->>S: ack, waiting in S's queue
    Note over S: S's loop stalls; its next round comes late
    Note over S: driver rule: S handles its queue first
    Note over S: T answered: no ping-req, no suspicion
    Note over S: had the ack been lost, S would ask helpers
    S->>H: ping-req T
    H->>T: ping
    T-->>H: ack
    H-->>S: forwarded ack
    Note over S: T answered; health falls by 1
```

A probe across sites, of a member that has failed:

```mermaid
sequenceDiagram
    participant A as Member A, site a
    participant HA as Helper, site a
    participant HB as Helpers, site b
    participant B as Member B, site b
    A->>B: ping
    Note over A: no ack within the rounds learned for site b
    A->>HB: ping-req B
    A->>HA: ping-req B
    HB->>B: ping, over a short link
    HA->>B: ping
    HB-->>A: nacks after two of their rounds
    HA-->>A: nack
    Note over A: the helpers answer and B does not: B missed the probe
    Note over A: A suspects B and tells B's observers
```

**Sans-IO.** The state machine opens no sockets, starts no tasks and reads no clock. The runtime library drives it with `tick()`, once per round, and `receive(from, message)`; both queue the messages to send and the events (`Joined`, `Suspected`, `Recovered`, `Updated`, `Died`, `Left`, `Refuted`). `unreachable(address)` tells a joining member that the link to a seed failed. Random choices come from a seed, so a run is fully determined by its inputs. Messages are serde types encoded as CBOR. **The wire format is provisional**: a protocol specification, with versioning and size limits, will replace it. [`spec/vectors/membership.json`](../spec/vectors/membership.json) lists sequences of observations, with the verdict each one leads to.

**Simulator results.** The crate includes a deterministic simulated network (seeded latency of 1 to 10 ms, optional loss, optional sites with their own latency between them, and optional slow, paused and isolated members) that runs whole clusters in one thread, in virtual time, with rounds of 1 s at a random phase for each member. Its tests, each over four seeds, with 50 members:

| Test | Result |
|---|---|
| 50 members join, one every 100 ms, each through a random member already in | views identical 5.4 to 8.9 rounds after the last join |
| a member crashes | dropped by every member in 11.7 to 14.1 rounds; the stated bound is 19 rounds |
| 10% of messages lost, 300 rounds | no member declared dead; 47 to 55 wrong suspicions in all, about 0.0035 per member per round, all refuted |
| a member is cut off until suspected, then reconnected | it refutes, every member sees it recover, nobody declares it dead |
| a member leaves | every member records it as left within 2.9 to 3.3 rounds; no death verdict |
| a member is paused for 20 rounds | it accuses nobody; the others suspect it, and it refutes |
| a member is cut off for 40 rounds | it declares nobody dead and marks itself degraded; back in every view within 13 to 20 rounds of reconnecting |
| two halves of 50 workers are kept apart until each has declared the other dead, then the partition heals | each side drops the other after 26.5 to 33.5 rounds; one view again 7.3 to 9.5 rounds after the heal (bound: 10 + 20 × max(1, log10 n) = 44) |
| one worker is cut off until the others declare it dead, then reconnected | dropped after 11 to 12 rounds; back in one view 3.6 to 9.7 rounds after |
| 20 workers in two halves stay apart for 400 rounds, longer than records of dead workers are kept | one view again 4.3 to 5.2 rounds after the heal |
| three sides, one of them a single worker, kept apart until each drops the others | one view again 6.1 to 9.8 rounds after the heal |
| 30 members, one in ten running its rounds 2, 4 or 8 times slower than the others and taking 25 ms per message, at 5% loss, for 300 rounds | none of the slow members declared dead; 0 to 2 wrong suspicions of them |
| message load with 10, 50 and 150 members | 2.0 to 2.1 messages sent per member per round at every size |

`noxerve-sim` runs the same scenarios with 1,000 members on every change and 5,000 nightly (`--members`; every member holds the full list, so a simulation needs memory and time in proportion to the square of its members). Times are counted in rounds of 1 s. With seed 1:

| Metric | 1,000 members | 5,000 members | Limit |
|---|---|---|---|
| views converge after the last join, joins one every 20 ms | 21.5 rounds | 27.5 rounds | 20 per decimal digit of n: 60 and 74 |
| a crash: dropped by every member after | 17.7 rounds | 22.2 rounds | the stated bound: 28 and 35 |
| a member leaves: dropped by every member after | 5.5 rounds | 6.4 rounds | `2 + 4 × ceil(log10 n)`: 14 and 18 |
| members wrongly declared dead at 10% loss, 60 rounds | 0 | 0 | 0 |
| wrong suspicions at 10% loss, all refuted, per member per round | 0.0057 | 0.0056 | – |
| messages per member per round, steady / at 10% loss | 2.05 / 3.93 | 2.01 / 3.94 | 3 / 5 |
| bytes per member per round, right after the joins | 4,724 | 4,788 | – |

The `partition` scenario of `noxerve-sim` splits the workers into halves by worker id, keeps them apart until each half has dropped the other and 30 rounds more, and heals; then it cuts off one worker alone the same way. With seed 1:

| Metric | 50 workers | 1,000 workers | Limit |
|---|---|---|---|
| halves drop each other after | 24.0 rounds | 86.5 rounds | – |
| messages per worker per round while apart | 2.38 | 2.46 | 3 |
| workers declared dead by their own half | 0 | 0 | 0 |
| one view again after the heal | 10.4 rounds | 26.2 rounds | `10 + 20 × max(1, log10 n)`: 44 and 70 |
| one worker alone: dropped by the others after | 12.0 rounds | 20.5 rounds | – |
| one worker alone: back in one view after the heal | 6.0 rounds | 26.0 rounds | 44 and 70 |

**Results on heterogeneous nodes and networks.** These tests run each scenario over four seeds, for 300 rounds, once with the defaults ("on") and once with `Config::uniform()` ("off"). A slow member takes 5 to 10 times as long as the others to handle each message, and stalls for 0.5 to 2.5 s about every 10 s. Half of its stalls pause the whole process; the others stop only its message handling, so its rounds keep coming while answers wait. The three sites have 1 ms of latency inside a site and 80 to 150 ms between sites. Counts are for the whole run, over all members.

| Scenario | Metric | On | Off |
|---|---|---|---|
| 48 members in one site, one in eight slow | wrong suspicions of healthy members | 0 | 0 |
| | wrong suspicions of slow members | 0 to 6 | 0 to 3 |
| | members wrongly declared dead | 0 | 0 |
| | messages per member per round | 2.11 to 2.13 | 2.12 to 2.13 |
| | a crash: dropped by every member after | 11.9 to 13.0 rounds | 11.5 to 13.5 rounds |
| 51 members in three sites, 2% loss | messages between sites | 24% | 68% |
| | wrong suspicions | 0 to 2 | 0 |
| | members wrongly declared dead | 0 | 0 |
| | messages per member per round | 2.48 to 2.51 | 2.49 to 2.52 |
| | a crash: dropped inside its site, and in the other sites, after | 10.8 to 12.4, 11.3 to 11.9 rounds | 11.6 to 14.1, 11.9 to 13.6 rounds |
| | a whole site of 17 fails: dropped by everyone after | 21.7 to 27.5 rounds (bound 50) | 15.3 to 18.8 rounds |
| 51 members in three sites, one in eight slow, 5% loss | wrong suspicions of healthy members | 2 to 8 | 4 to 11 |
| | wrong suspicions of slow members | 2 to 10 | 5 to 16 |
| | members wrongly declared dead | 0 | 0 |
| | messages per member per round | 3.04 to 3.17 | 3.09 to 3.17 |
| | messages between sites | 22% | 68% |
| | a crash: dropped inside its site, and in the other sites, after | 11.2 to 13.4, 12.5 to 13.6 rounds | 10.2 to 12.4, 10.5 to 12.1 rounds |

Slow members are still suspected while they stall, and refute afterwards. That is correct, since they do not answer. Site awareness keeps three quarters of the probe traffic inside sites. It costs a slower verdict when a whole site fails, because members outside the site probe it only a quarter of the time.

`noxerve-sim` runs the same mix (three sites, one member in eight slow, 5% loss) with 1,000 members on every change and 2,000 nightly, then crashes one member and then all of site b, a third of the members. A slow member here stalls for 0.5 to 2.5 rounds about every 10 rounds. Times are counted in rounds. With seed 1:

| Metric | 1,000 on | 1,000 off | 2,000 on | 2,000 off | Limit (on) |
|---|---|---|---|---|---|
| views converge after the last join, joins one every 20 ms | 22.5 | 26 | 25 | 27.5 | 1.5 × that of membership: 90 and 100.5 |
| wrong suspicions of healthy members per member per round | 0.0005 | 0.0003 | 0.0005 | 0.0004 | 0.003 |
| wrong suspicions of slow members per member per round | 0.0009 | 0.0009 | 0.0006 | 0.0007 | – |
| wrong death verdicts, on running members, slow ones included | 0 | 0 | 0 | 0 | 0 |
| messages per member per round | 3.13 | 3.13 | 3.10 | 3.12 | 4 |
| messages between sites | 21% | 67% | 21% | 67% | 30%: the share of probes sent to other sites, 25%, + 5% |
| a crash: dropped inside its site, and in the other sites, after | 18.9, 18.6 | 18.2, 19.2 | 22.0, 22.7 | 21.1, 20.5 | the stated bounds: 28 and 32 at 1,000; 34 and 38 at 2,000 |
| a whole site fails: each of its members declared dead after | 42.1 | 26.3 | 51.9 | 29.4 | 71 at 1,000; 80 at 2,000 |
| a whole site fails: all of it dropped by everyone after | 55 | 49.5 | 73.5 | 57 | 83 at 1,000; 96 at 2,000 |

When hundreds of members fail at once, spreading their verdicts to everyone takes longer than detecting them. It is limited by the gossip budget of 16 updates per message and by the full-list repairs, with or without site awareness. `noxerve-sim` therefore holds the last row to the bound for one site plus the spread of a verdict, `4 × ceil(log10 n)` rounds. The heterogeneous scenario simulates the cluster twice; `--skip-heterogeneous` leaves it out.

#### Failure detection under stress

Three scenarios push the failure detector further than the results above. They run with the defaults (`Config::default()`) and have one limit only: every healthy member must drop a crashed member within 300 rounds.

- **Starved observers.** One member in ten is starved of CPU: it takes 50 times as long as the others to handle each message, and stalls for 2 to 6 rounds about every 5 rounds; half of its stalls pause the whole process.
- **Lossy and flapping links.** One member in a hundred loses 80% of the messages sent to it. Another one in a hundred has a link that is down for 2 rounds and up for 3, over and over. All of them keep running, so every verdict against them is wrong.
- **A uniformly slowed cluster.** Every latency and every handling time is 10 times longer, and then 100 times (100 ms to 1 s one way), while every member keeps its pace of one round per second.

Each scenario starts from a converged cluster (1 to 10 ms one way, 0.2 ms to handle a message), applies the stress for 100 rounds, and then crashes one healthy member while the stress goes on. Times are counted in rounds after the crash; "every healthy member" leaves out the starved, lossy and flapping members, which hear less and drop it later. With seed 1:

| Scenario | Members | Wrong suspicions of healthy members, per member per round | Healthy members declared dead | Impaired members declared dead | Messages per member per round | Crash: first suspected | Crash: first declared dead | Crash: dropped by every healthy member | Dissemination: first verdict to every healthy member |
|---|---|---|---|---|---|---|---|---|---|
| starved observers | 1,000 | 0 | 0 | 11 of 93 | 2.57 | 2.5 | 13.9 | 28.8 | 14.9 |
| | 5,000 | 0 | 0 | 151 of 510 | 2.51 | 5.1 | 19.9 | 74.2 | 54.3 |
| lossy and flapping links | 1,000 | 0 | 0 | 1 of 20 | 2.23 | 3.3 | 14.9 | 20.0 | 5.1 |
| | 5,000 | 0 | 0 | 56 of 100 | 2.31 | 2.4 | 16.8 | 44.6 | 27.8 |
| slowed ×10 | 1,000 | 0 | 0 | – | 2.02 | 3.3 | 14.6 | 18.9 | 4.3 |
| | 5,000 | 0 | 0 | – | 2.00 | 2.9 | 17.0 | 23.1 | 6.1 |
| slowed ×100 | 1,000 | 0 | 0 | – | 2.24 | 6.5 | 18.4 | 25.5 | 7.1 |
| | 5,000 | 0 | 0 | – | 2.23 | 8.8 | 25.2 | 33.5 | 8.3 |

No healthy member is wrongly suspected in any scenario. A uniform slowdown, even by 100 times, causes no wrong suspicion and hardly more messages: members wait for answers in rounds and for verdicts in the others' progress, so a slower network only makes everything take more rounds. The cost falls on the impaired members and on how fast a verdict spreads. Members that keep running but are starved, lossy or flapping are sometimes declared dead: one in eight of the starved members at 1,000 and three in ten at 5,000, and about half of the lossy and flapping ones at 5,000. With starved members among the observers, the first verdict on a real crash comes after 14 to 20 rounds, as in the other scenarios, but it reaches every healthy member only after 29 rounds at 1,000 and 74 at 5,000: a tenth of the members pass gossip on late.

**Planned.**

- A written wire protocol replacing the provisional CBOR encoding.
- Reports from callers that a worker did not answer (see "Failure handling" above) feeding membership as suspicions.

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

**A node declares facts**, its profile (planned: the host that runs on it states it; NoXerve does not read it from any file). In the form of a table:

```toml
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

This is built and tested: `equal_weights_match_plain_rendezvous`, `weights_shift_load_proportionally`, `needs_filter_nodes`, `same_site_first_keeps_order`. The manifest's `[needs]` is parsed by [`noxerve-pkg`](../crates/noxerve-pkg/src/lib.rs). Passing node profiles to the runtime library, so that a host can choose nodes with `place_on`, is planned.

### Node roles (planned)

What a node does follows from its profile:

| Role | Runs workers | Holds replicated state | Uses services |
|---|---|---|---|
| **Full** | yes | yes | yes |
| **Stateless** | yes | no | yes |
| **Client only** | no | no | yes |

Placement already honours `weight = 0`: such a node is given no placed workers. Selecting a role is planned with node profiles. Profiles describe capacity, not authority: no profile gives a node a coordinating role.

### Planned: spreading replicas across sites

Independent random replica sets are very likely to lose data when several nodes fail together (Copysets, 2013). Replica placement will use sites (and finer failure domains, such as rack or power feed) to spread copies, as CRUSH does. Today `prefer_site` only orders a ranking; it does not spread.
