# Placement and membership

NoXerve answers "who does this?" by computation, not by asking a scheduler. This document covers four pieces: the **view** (who exists), **placement** (who is responsible for a key, and which worker runs a call given load), **agreement without a coordinator** (how views spread and what needs more than computation), and **profiles** (which nodes can do the work, and which are preferred).

Code: [`crates/noxerve-placement`](../crates/noxerve-placement/src/lib.rs) (views, placement, choosing by load and broadcast trees) and [`crates/noxerve-membership`](../crates/noxerve-membership/src/lib.rs) (membership).

## 1. Views: who exists

Deterministic placement only works if everyone feeds it the same membership. A **view** is that set of workers plus an **epoch**, a counter of the worker's own view changes, which increases with every change:

```rust
let view = View::new(7, [3, 4, 8, 6, 9]);   // epoch 7, five workers
```

Every message that depends on placement will carry the sender's view, so two workers never silently disagree. The epoch alone cannot do this: membership keeps it per worker (section 3), so two workers with the same membership may have different epochs. Membership therefore also gives each view a **digest**, a hash of its set of workers that is the same on every worker with the same workers. Which of the two a message will carry, and how a worker that is behind catches up, is decided when placement is wired to membership (planned).

Views are produced by gossip membership (section 3), not by the placement crate. Each worker process takes part in membership under its own peer ID, so a worker of a view is named by its worker id, of type `WorkerId`.

The view is explicit on purpose: "every worker computes the same answer" holds only when every worker computes from the same membership, so the list is a value with an epoch and a digest, never an implicit local list of peers.

## 2. Placement: who is responsible for a key

```rust
let owners = place(&salt, &view, b"task", b"13100", 4);   // e.g. [4, 3, 8, 6]
```

`place` uses **rendezvous hashing** (highest random weight, Thaler and Ravishankar, 1998). Each worker gets a score `blake3_keyed(salt, domain ‖ key ‖ member_id)`; the `k` highest scores win.

- **Same inputs, same answer.** Every worker with the same salt and view gets the same list, without messages.
- **No duplicates.** The `k` workers are always distinct, for `place_on` too, even when its input names a node twice.
- **Minimal movement.** When a worker joins or leaves, only the keys it wins or loses move. Everything else stays put. This is tested in `removing_a_worker_only_moves_its_keys`, and over random views by the law tests in `tests/laws.rs`.
- **Domains.** `domain` separates unrelated uses (which nodes run a service, which workers handle a task, replica sets) so they do not all land on the same workers.
- **Salt.** The group's placement seed is turned into a 32-byte salt. Groups with different seeds place differently; the salt is not a secret worth protecting.

Placement is used in two ways:

1. **Which nodes run a service's workers**: `place_on` over the nodes' profiles, filtered by the service's `[needs]` (section 4). A service manager's daemon on each chosen node starts a worker process for the service (planned).
2. **Which workers of a service handle a key**: `place` over the service's workers. Workers reach this through `place` in the runtime library, and hosted components through `group.place` in [the WIT](../wit/noxerve.wit).

This is the default placement mode, `distributed`. A per-node service (`[workers] placement = "per-node"`) skips step 1's ranking: it runs one worker on every node that meets its `[needs]`, and a client picks the node (this one, a named one, or by key over the nodes). A service can also spawn extra workers from its own code (planned), and placement then chooses nodes that meet its `[needs]`. See [architecture.md](architecture.md#distributed-protocol-local-edges).

### Why rendezvous hashing

Placement must stay put when membership changes, never pick the same worker twice, and work with any worker ids. Rendezvous hashing does all three: a join or leave moves only the keys that worker wins or loses, the `k` winners are distinct by construction, and ids are only hashed, never used as indices.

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

The same scores also lay out broadcasts. For a message from a sender, every worker ranks the other workers by a rendezvous score keyed by the sender and the message, puts the sender first, and reads the ranking as an implicit `f`-ary heap: the worker at position `i` forwards to positions `f·i + 1` to `f·i + f`. Every worker that holds the view computes the same tree, every worker is in it exactly once, no worker has more than `f` children, and the depth is about `log_f(n)`. Because the ranking changes with every message, each worker forwards for about one message in `f`, and the load spreads evenly.

`FanoutPlan` hashes every worker once per view; a tree then costs one keyed hash and a sort per message. With clusters (`FanoutPlan::with_sites`), the best-ranked worker of each cluster is its head: the heads form their own small tree under the sender, and each head roots a heap over its cluster, so a message crosses between clusters once per cluster. The code is in [`fanout.rs`](../crates/noxerve-placement/src/fanout.rs); its laws, the repair of lost copies and the measurements are in [foundations.md](foundations.md#r6-fan-out-tree).

### Relays

Rendezvous scores also choose relays. When a worker cannot open a link to a worker `d` of its group, it reaches `d` through another worker that links to both ([protocol.md, section 9.8](protocol.md#98-relayed-streams)). The candidates are the workers of its view; those that `d` lists in its metadata as holding a direct link to it come first, and each part is ranked by the score of `d`'s worker id under the domain `service_id || "/relay"`. Every worker ranks the candidates for `d` alike, without messages, so the relayed traffic for `d` gathers on the same few workers, and when one fails, every worker moves to the same next one. Each memberships at most three such workers, chosen from its direct links by a score keyed by its own id, so the state that travels is a few worker ids per worker, never a routing table.

**Measured.** `noxerve-sim` applies this rule to 1,000 members on every change, and 5,000 nightly, of which a tenth accept no links and hold direct links only to the eight members each dialled. Every member that needs a relay to such a member ranks the same first relay, and that relay holds a direct link to it, so every relayed pair is one hop apart. No member relays for more than 2 of them (3 at 5,000 members), against a mean of 1.06. When the busiest relay fails, every member moves its targets to the same next relay. A target that listed the failed member without relaying through it lists another in its place, and that one can outrank its first relay: at 5,000 members, one target of 502 changed relays this way.

## 3. Agreement without a coordinator

There is no master, no master group and no designated coordinator. Two mechanisms replace them: gossip membership, and the coordination ladder. The full rule is in [zero-center.md](zero-center.md).

### Gossip membership

Membership is SWIM-style gossip (Das, Gupta and Motivala, 2002), with refinements from Lifeguard (Dadgar, Phillips and Currey, 2018) and HashiCorp's memberlist. The protocol is built and tested as a state machine in [`noxerve-membership`](../crates/noxerve-membership/src/lib.rs); the runtime library runs it over the links between workers ([protocol.md, section 9.2](protocol.md#92-membership)).

Every worker runs one state machine. Members are identified by their `WorkerId` and carry a link address and a small metadata map, which holds the site of the member's node (section 4). No member has a special role.

- **Probing.** Once per protocol period (1 s by default) each member pings one other member, taken from a shuffled round-robin list (two lists with sites, below). If no ack arrives within the probe timeout (500 ms, or the timeout learned for the target's site), it asks `k = 3` other members to ping the target for it. If no ack, direct or forwarded, arrives by the end of the probe (one period, or twice the timeout if that is longer), the prober suspects the target.
- **Suspicion and refutation.** Every member has an incarnation number that only it raises. A suspected member that is alive refutes the suspicion with a higher incarnation; pings sent to a suspect carry the suspicion, so it learns of it quickly. A suspicion times out after `4 × max(1, log10 n)` periods once three other members have confirmed it by their own failed probes, and up to six times later while nobody does. When the timeout passes, a fully confirmed suspect is declared **dead**; any other suspect only after two probes of the member's own, sent out of turn, fail as well.
- **Dissemination.** Every change is a rumor piggybacked on pings and acks, at most 16 per message. Each member sends a rumor at most `4 × ceil(log10(n + 1))` times. Refutations go first, then other failure news (suspicions, deaths, departures), then the rest, so a burst of joins cannot delay failure news and a burst of failures cannot delay a refutation.
- **Repair.** Pings and acks carry the sender's view digest. A member whose probe exchanges show a different digest for 5 s in a row exchanges full member lists with that peer. Each member also exchanges lists with one random member every 30 s, multiplied by `ceil(log2(n / 32))` above 32 members.
- **Join and leave.** A newcomer joins through any member it can reach, trying the addresses it was given in turn. That member adds it, starts the rumor and sends back its full list. A member that leaves tells three members directly and the news spreads as a rumor; it is recorded as **left**, not dead.
- **Unreachable pairs.** Indirect probes already let a member that cannot reach another directly keep it alive: helpers ping it and forward the ack. The runtime library goes one step further for everything else: messages, calls and state for a member it cannot link to travel over a relayed link, through members that the unreachable member lists in its metadata as holding a direct link to it (section 2, relays). The list only orders candidate relays; it grants nothing.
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

#### Slow members and distant sites

Nodes differ: a Raspberry Pi runs next to servers, homes and data centres are tens of milliseconds apart, and some links lose packets. Two mechanisms keep membership accurate there. Both are on by default; `Config::uniform()` turns them off, for comparison.

**Local health awareness**, after Lifeguard (Dadgar, Phillips and Currey, 2018). A member that is slow itself, because its machine is overloaded or its process was paused, misses answers that did arrive and accuses healthy members. To prevent this, each member keeps a score of its own health, from 0 to 7 (`awareness_max = 8`), and multiplies its probe interval and probe timeouts by one more than the score.

- **Nacks.** A helper asked to probe indirectly answers with a nack if the target has not answered by the time the requester named in its request: halfway through the requester's indirect phase. A nack accuses nobody. It shows that the requester hears its helpers, so the failed probe was not the requester's fault.
- **Raising and lowering the score.** A failed probe of a member of its own site raises the score by the number of helpers whose nack is missing, or by 1 if there was no helper to ask. A suspicion about itself that it refutes raises it by 1, and so does a missed deadline (below). Each answered probe lowers it by 1.
- **Waiting once more.** A probe that is missing nacks from the prober's own site waits one more period, at the raised multiplier, before it accuses anyone: the answers may be waiting in the prober's own queue.
- **Missed deadlines.** A `tick` more than 100 ms (`tick_tolerance`) after the deadline the member last announced means that its process was not running. The member then holds its verdicts (indirect probes, suspicions, deaths) for as long as the tick was late, up to one probe interval, so that the messages that arrived in the meantime are handled first. At most one hold starts per probe interval.

The bounds: a member's probe interval and timeouts grow to at most 8 times their usual length. It delays an accusation by at most one extra period at its multiplier, and holds its verdicts for at most one probe interval at a time. Its score changes only how it probes others, never how others probe it.

**Sites.** A member's metadata carries the site of its node under `SITE_KEY`; `node_meta` copies it from the node profile that the host states.

- **Probing.** Each member keeps two shuffled round-robin lists, one for its own site and one for the other sites, and sends every fourth probe (`cross_site_share = 0.25`) to another site. Every member is still probed about once per period on average.
- **Helpers.** An indirect probe asks helpers from the target's site, which reach the target over short links. When the target is in another site, one of the helpers comes from the prober's own site. Only helpers in the prober's own site count for its health, because a helper in another site may be cut off together with the target. For a target in another site, the missing nack of that one helper only makes the probe wait once more.
- **Timeouts per site.** The direct-probe timeout for a site is learned from the round trips of answered probes, as TCP does (RFC 6298): `srtt + 4 × rttvar`, clamped to 200 ms to 1 s, and 500 ms before the first sample. Members without a site share one estimate. `site_timeouts` sets a fixed timeout for chosen sites instead.
- **Confirmations across sites.** Members outside a site probe it only a quarter of the time, so a suspicion there would collect confirmations slowly and run into the longest suspicion timeout. A member that hears of a new suspicion of a member in another site therefore probes it out of turn with probability `(k + 1) / r`, where `r` is the number of members outside the suspect's site. That makes about four extra probes per suspicion in all, whatever the size of the cluster, and never a flood of pings at one member.

The bounds across sites, where `s` is the cross-site share and every period stretches by the prober's health multiplier:

- **One member crashes.** Its own site detects it as it would without sites, within `2 + 4 × max(1, log10 n) + 4 × ceil(log10 n)` periods. The verdict reaches the other sites within `ceil(1 / s)` periods more, carried by the probes that the members of the site send across. That is 16.8 s and 20.8 s with 51 members, and 26 s and 30 s with 1000.
- **A whole site of `l` members fails, or is cut off.** Each of its members is probed from outside about `s` times per period. The probability that one of them goes unprobed from outside for `t` periods is about `e^(−s·t)`, so all of them are probed within `(ln l + 5) / s` periods with a probability of about 99%. From then on, the single-crash bound applies. For 17 of 51 members, the bound is 48 s. In the worst case, each member outside the site probes each member of it at least once every `2 × ceil(r / s)` periods (two rounds of its list of other sites, which has `r` members).

A slow member whose message handling stalls, probing a healthy member of its own site:

```mermaid
sequenceDiagram
    participant S as Slow member S
    participant T as Member T
    participant H as Helpers in S's site
    S->>T: ping
    T-->>S: ack, waiting in S's queue
    Note over S: no ack within the probe timeout
    S->>H: ping-req T, nack after 400 ms
    H->>T: ping
    T-->>H: ack
    H-->>S: forwarded acks, waiting in S's queue
    Note over S: end of the probe: no ack, no nack
    Note over S: health 0 to 3, so S waits once more (4 s)
    Note over S: S handles its queue: T answered
    Note over S: no suspicion; health 3 to 2
```

A probe across sites, of a member that has failed:

```mermaid
sequenceDiagram
    participant A as Member A, site a
    participant HA as Helper, site a
    participant HB as Helpers, site b
    participant B as Member B, site b
    A->>B: ping, with the timeout learned for site b
    Note over A: no ack within the timeout
    A->>HB: ping-req B
    A->>HA: ping-req B
    HB->>B: ping, over a short link
    HA->>B: ping
    HA-->>A: nack
    Note over A: A hears its own site: the failure is not A's
    Note over A: end of the probe: A suspects B
```

**Sans-IO.** The state machine opens no sockets, starts no tasks and reads no clock. The runtime library drives it with `tick(now)` and `receive(now, from, message)`; both return the messages to send and the events (`Joined`, `Suspected`, `Recovered`, `Updated`, `Died`, `Left`, `Refuted`). `next_deadline()` says when to call `tick` next. Random choices come from a seed, so a run is fully determined by its inputs. Messages are serde types encoded as CBOR. **The wire format is provisional**: a protocol specification, with versioning and size limits, will replace it.

**Simulator results.** The crate includes a deterministic simulated network (seeded latency of 1 to 10 ms, optional loss, optional sites with their own latency between them, and optional slow members) that runs whole clusters in one thread, in virtual time. Its tests, each over several seeds, with 50 members:

| Test | Result |
|---|---|
| 50 members join, one every 100 ms, each through a random member already in | views identical 5 to 6 s after the last join |
| a member crashes | dropped by every member in 10 to 11 s; the stated bound, `2 + 4 × max(1, log10 n) + 4 × ceil(log10 n)` periods, is 16.8 s |
| 10% of messages lost, 300 periods | no member declared dead; about 0.01 wrong suspicions per member per period, all refuted |
| a member is cut off until suspected, then reconnected | it refutes, every member sees it recover, nobody declares it dead |
| a member leaves | every member records it as left within 4 s; no death verdict |
| message load with 10, 50 and 150 members | 2.0 to 2.1 messages sent per member per period at every size |

`noxerve-sim` runs the same scenarios with 1,000 members on every change and 5,000 nightly (`--members`; every member holds the full list, so a simulation needs memory and time in proportion to the square of its members). Times are counted in protocol periods. With seed 1:

| Metric | 1,000 members | 5,000 members | Limit |
|---|---|---|---|
| views converge after the last join, joins one every 20 ms | 27.5 periods | 33.5 periods | 20 per decimal digit of n: 60 and 74 |
| a crash: dropped by every member after | 17.6 periods | 21.3 periods | the stated bound: 26 and 32.8 |
| members wrongly declared dead at 10% loss, 60 periods | 0 | 0 | 0 |
| wrong suspicions at 10% loss, all refuted, per member per period | 0.011 | 0.008 | – |
| messages per member per period, steady / at 10% loss | 2.05 / 3.78 | 2.01 / 3.79 | 3 / 5 |
| bytes per member per period, right after the joins | 4,430 | 3,966 | – |

**Results on heterogeneous nodes and networks.** These tests run each scenario over four seeds, for 300 periods, once with the defaults ("on") and once with `Config::uniform()` ("off"). A slow member takes 5 to 10 times as long as the others to handle each message, and stalls for 0.5 to 2.5 s about every 10 s. Half of its stalls pause the whole process; the others stop only its message handling, so its timers keep firing while answers wait. The three sites have 1 ms of latency inside a site and 80 to 150 ms between sites. Counts are for the whole run, over all members.

| Scenario | Metric | On | Off |
|---|---|---|---|
| 48 members in one site, one in eight slow | wrong suspicions of healthy members | 0 | 57 to 73 |
| | wrong suspicions of slow members | 59 to 68 | 62 to 71 |
| | members wrongly declared dead | 0 | 0 |
| | messages per member per period | 2.25 to 2.30 | 2.23 to 2.25 |
| | a crash: dropped by every member after | 9.5 to 12.1 s | 10.5 to 11.0 s |
| 51 members in three sites, 2% loss | messages between sites | 24% | 68% |
| | wrong suspicions | 0 to 2 | 4 to 8 |
| | members wrongly declared dead | 0 | 0 |
| | messages per member per period | 2.51 to 2.53 | 2.48 to 2.51 |
| | a crash: dropped inside its site, and in the other sites, after | 9.6 to 11.6 s, 10.5 to 11.9 s | 11.5 to 12.6 s, 10.9 to 13.0 s |
| | a whole site of 17 fails: dropped by everyone after | 19.6 to 25.8 s (bound 48 s) | 14.4 to 18.0 s |
| 51 members in three sites, one in eight slow, 5% loss | wrong suspicions of healthy members | 11 to 23 | 114 to 147 |
| | wrong suspicions of slow members | 60 to 67 | 87 to 101 |
| | members wrongly declared dead | 0 | 0 |
| | messages per member per period | 3.21 to 3.28 | 3.24 to 3.27 |
| | messages between sites | 21% to 22% | 68% |
| | a crash: dropped inside its site, and in the other sites, after | 9.8 to 13.5 s, 9.8 to 13.3 s | 8.6 to 10.8 s, 8.4 to 10.8 s |

Slow members are still suspected while they stall, and refute afterwards. That is correct, since they do not answer. What local health awareness removes is their accusations of healthy members. Site awareness keeps three quarters of the probe traffic inside sites and avoids false suspicions caused by slow links between sites. It costs a slower verdict when a whole site fails, because members outside the site probe it only a quarter of the time.

`noxerve-sim` runs the same mix (three sites, one member in eight slow, 5% loss) with 1,000 members on every change and 2,000 nightly, then crashes one member and then all of site b, a third of the members. A slow member here stalls for 0.5 to 2.5 periods about every 10 periods. Times are counted in protocol periods. With seed 1:

| Metric | 1,000 on | 1,000 off | 2,000 on | 2,000 off | Limit (on) |
|---|---|---|---|---|---|
| views converge after the last join, joins one every 20 ms | 25 | 27 | 28.5 | 30 | 1.5 × that of membership: 90 and 100.5 |
| wrong suspicions of healthy members per member per period | 0.0012 | 0.0089 | 0.0011 | 0.0081 | a quarter of off |
| wrong suspicions of slow members per member per period | 0.0047 | 0.0047 | 0.0039 | 0.0042 | – |
| wrong death verdicts, on running members, slow ones included | 0 | 0 | 0 | 11 | 0 |
| messages per member per period | 3.24 | 3.24 | 3.25 | 3.21 | 4 |
| messages between sites | 21% | 67% | 21% | 67% | 30%: the share of probes sent to other sites, 25%, + 5% |
| a crash: dropped inside its site, and in the other sites, after | 25.7, 29.8 | 48.5, 49.3 | **47.5, 48.1** | 81.4, 77.8 | the stated bounds: 26 and 30 at 1,000; 31.2 and 35.2 at 2,000 |
| a whole site fails: each of its members declared dead after | 59.3 | 66.2 | **102** | 119 | the stated bound: 69 at 1,000; 77.2 at 2,000 |
| a whole site fails: all of it dropped by everyone after | 73.5 | 91.5 | 137 | 156 | 1.25 × off |

When hundreds of members fail at once, spreading their verdicts to everyone takes longer than detecting them. It is limited by the gossip budget of 16 updates per message and by the full-list repairs, with or without site awareness. `noxerve-sim` therefore holds the last row to the run without site awareness, with a quarter of slack. `--skip-heterogeneous` leaves this scenario out, as it simulates the cluster twice.

Above 1,000 members, membership does not meet this scenario's bounds yet (in bold above). At 2,000 members, a crash takes half as long again as its bound to be dropped everywhere, and the members of a failed site are declared dead after 102 periods against a bound of 77. A single run at 3,000 members went further: with defaults, 4 death verdicts on running members were wrong, a crash was dropped everywhere after 55.7 and 59.5 periods (bounds 31.9 and 35.9), and the failed site's members were declared dead after 128 periods (bound 80); without local health awareness, site awareness and learned timeouts, 1,799 death verdicts were wrong. That run needed 14.6 GB of memory, close to what one CI machine has, so the nightly run stops at 2,000 here. It records this part as a baseline (`--report-only`) and does not fail on it; on every change, the 1,000-member run holds every limit.

#### Failure detection under stress

Three scenarios push the failure detector further than the results above. They run with the defaults (`Config::default()`: SWIM with local health awareness, learned timeouts and confirmed suspicions) and have no limits: they are the baseline that membership must keep or improve as its timers become counts of rounds ([concepts.md](concepts.md), "Zero time").

- **Starved observers.** One member in ten is starved of CPU: it takes 50 times as long as the others to handle each message, and stalls for 2 to 6 periods about every 5 periods; half of its stalls pause the whole process.
- **Lossy and flapping links.** One member in a hundred loses 80% of the messages sent to it. Another one in a hundred has a link that is down for 2 periods and up for 3, over and over. All of them keep running, so every verdict against them is wrong.
- **A uniformly slowed cluster.** Every latency and every handling time is 10 times longer, and then 100 times (100 ms to 1 s one way), while the timers stay as configured.

Each scenario starts from a converged cluster (1 to 10 ms one way, 0.2 ms to handle a message), applies the stress for 100 periods, and then crashes one healthy member while the stress goes on. Times are counted in protocol periods after the crash; "every healthy member" leaves out the starved, lossy and flapping members, which hear less and drop it later. With seed 1:

| Scenario | Members | Wrong suspicions of healthy members, per member per period | Healthy members declared dead | Impaired members declared dead | Messages per member per period | Crash: first suspected | Crash: first declared dead | Crash: dropped by every healthy member | Dissemination: first verdict to every healthy member |
|---|---|---|---|---|---|---|---|---|---|
| starved observers | 1,000 | 0.0006 | 0 | 12 of 93 | 2.44 | 7.5 | 24.1 | 49.4 | 25.3 |
| | 5,000 | 0.0007 | 0 | 258 of 510 | 2.53 | 1.4 | 62.2 | 129 | 66.6 |
| lossy and flapping links | 1,000 | 0.0014 | 0 | 16 of 20 | 2.09 | 1.6 | 13.6 | 23.3 | 9.7 |
| | 5,000 | 0.0012 | 0 | 72 of 100 | 2.09 | 1.8 | 33.4 | 84.8 | 51.4 |
| slowed ×10 | 1,000 | 0 | 0 | – | 2.02 | 1.6 | 13.6 | 18.3 | 4.7 |
| | 5,000 | 0 | 0 | – | 2.01 | 1.1 | 15.9 | 21.8 | 5.9 |
| slowed ×100 | 1,000 | 0 | 0 | – | 10.2 | 7.3 | 19.3 | 24.0 | 4.7 |
| | 5,000 | 0 | 0 | – | 10.2 | 9.2 | 24.0 | 29.4 | 5.4 |

What the baseline shows: local health awareness and learned timeouts keep every healthy member alive in all three scenarios, and a uniform slowdown causes no wrong suspicion at all, though at ×100 each member sends five times the messages. The cost falls on the impaired members and on detection. Members that keep running but are starved, lossy or flapping are declared dead: half of the starved members at 5,000, and most of the lossy and flapping ones. Detection itself slows down. With starved members among the observers, a real crash reaches every healthy member only after 49 periods at 1,000 members and 129 at 5,000, against 18 to 29 in a cluster that is only slowed: the confirmations that turn a suspicion into a verdict come late, and the verdict then spreads through members that relay gossip late. Lossy and flapping members are the last to hear of it, after 45 periods at 1,000 members and 145 at 5,000. CI fails only if a crash takes more than 300 periods to reach every healthy member; the rest of the table is the baseline to compare with.

**Planned.**

- A written wire protocol replacing the provisional CBOR encoding.
- Reports from callers that a worker did not answer (see "Failure handling" above) feeding membership as suspicions.

### The coordination ladder

Each kind of agreement uses the weakest form that is correct for it:

1. **computed**: placement, as in this document; no messages;
2. **coordination-free**: CRDTs, such as keyed state with `merge` (`map` today);
3. **leaderless quorum**: keyed state with `linearizable` (`register` today), and holds;
4. **leaderless consensus**: state kind `queue` (planned).

Rungs 1 and 2 keep working on any side of a partition. Rungs 3 and 4 need a reachable majority of their replicas, and at least three of them. See [zero-center.md](zero-center.md) and [replication.md](replication.md).

### Threat model

Placement is predictable by anyone who knows the salt. That is fine under NoXerve's fault model, in which workers crash and recover, and a Byzantine worker is detected and evicted rather than masked. Placement that an adversary cannot predict needs verifiable randomness, which NoXerve does not use. See [security.md](security.md).

## 4. Profiles, needs, weights and clusters

Nodes differ. Some have a GPU, more memory or a disk; some are at home and some in a data centre. Placement takes this into account without giving any node or worker a special role.

**A node declares facts**, its profile (planned: the host that runs on it states it; NoXerve does not read it from any file). In the form of a table:

```toml
weight = 2                    # relative capacity, default 1; 0 = take no placed work
site = "home"                 # the cluster it belongs to: a home, a rack, a building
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

`prefer_site` then moves the nodes in a given cluster to the front, keeping the order within each part. Clusters are a preference (latency, traffic cost), never a condition for correctness.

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

### Planned: spreading replicas across clusters

Independent random replica sets are very likely to lose data when several nodes fail together (Copysets, 2013). The failure of a cluster fails every replica inside it at once, so replica placement will spread each key's replicas over the branches of the hierarchy, at every height a profile states (a rack, a power feed, a building), so that no cluster holds more replicas of a key than its fault bound allows ([foundations.md, section 15](foundations.md#15-faults)), as CRUSH does. Today `prefer_site` only orders a ranking; it does not spread.
