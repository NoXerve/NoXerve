# Placement and membership

Terms, boundaries, versions and owners are defined in [model.md](model.md).

NoXerve answers "who does this?" by computation, not by asking a scheduler. This document covers four pieces: the **view** (who exists), **placement** (who is responsible for a key, which workers a count or a share selects at a scope, and which worker runs a call given load), **agreement without a coordinator** (how views spread and what needs more than computation), and **profiles** (which nodes can do the work, and which are preferred).

Placement is the first level of NoXerve's parallelism ([design principle 2](README.md#design-principles)). It spreads a service's keys and calls over the workers of every node, with no coordinator in the way; on each node the workers then run in parallel across the host's processes and cores ([architecture.md](architecture.md#parallelism-on-a-node)), and inside a call the parts spread, gather and combine under declared laws ([primitives.md](primitives.md)).

Code: [`crates/noxerve-placement`](../crates/noxerve-placement/src/lib.rs) (views, placement, the hierarchy, select, choosing by load and broadcast trees) and [`crates/noxerve-membership`](../crates/noxerve-membership/src/lib.rs) (membership).

## 1. Views: who exists

Deterministic placement only works if everyone feeds it the same membership. A **view** is that set of workers plus an **epoch**, a counter of the worker's own view changes, which increases with every change:

```rust
let view = View::new(7, [3, 4, 8, 6, 9]);   // epoch 7, five workers
```

Planned: every message that depends on placement will carry the sender's view, so that two workers never silently disagree. The epoch alone cannot do this: membership keeps it per worker (section 3), so two workers with the same membership may have different epochs. Membership therefore also gives each view a **digest**, a hash of its set of workers that is the same on every worker with the same workers. Which of the two a message will carry, and how a worker that is behind catches up, is decided when placement is wired to membership (planned).

Views are produced by gossip membership (section 3), not by the placement crate. Each worker takes part in membership under its own peer ID, so a worker of a view is named by its worker id, of type `WorkerId`.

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

1. **Which nodes run a service's workers**: `place_on` over the nodes' profiles, filtered by the service's `[needs]` (section 4). On each chosen node, the program that embeds the host, such as a service manager's node program, starts a worker of the service (planned).
2. **Which workers of a service handle a key**: `place` over the service's workers. NoXerve computes it for every call by key; services are not shown it, and reach a key's worker with `peer.call-key` in [the WIT](../wit/noxerve.wit).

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

If the worker chosen for a key does not answer, a caller tries the next one in the list. For example, if the list is `[4, 3, 8, 6]` and worker 6 fails, callers use 4, 3 and 8. Reporting 6 as unreachable, so that such reports feed membership as suspicions (section 3), is planned; they are not to change placement directly, because a slow worker is not necessarily a dead one.

### Choosing by load

Placement says who is responsible for a key; load says whether that worker should take one more call now. Every caller decides that for itself, from what it observes, with no balancer and no message ([`balance.rs`](../crates/noxerve-placement/src/balance.rs), specified in [protocol.md, section 6.9](protocol.md#69-choosing-by-load)). For each worker, a caller's `Loads` holds its own calls in flight there and a peak estimate, in the caller's own membership rounds, of how many rounds its calls there took, to which it adds the rounds since that worker's last heartbeat, so no clock is read (planned). A slow answer raises the estimate at once, each round with no slower answer lowers it by one, and a failure counts as one round more than the estimate, so a worker that was slow is tried again later. Today's `Loads` still keeps a peak EWMA of the latency it measured, which this replaces.

- **With a key: rendezvous hashing with bounded loads** (Mirrokni, Thorup and Zadimoghaddam, 2018). The caller walks the key's full ranking and takes the first worker whose calls in flight stay within ⌈c × mean⌉ once the new call is counted; c is 1.25 by default. When no worker is overloaded, that is the first in rank, so the key keeps its worker and that worker's caches. A hot key spills over to the next workers in its own ranking, in order, and comes back when the load falls.
- **Without a key: the power of two choices** (Mitzenmacher, 2001). The caller draws two workers of the view, by draws at the call's request id and attempt index ([protocol.md, section 6.10](protocol.md#610-draws)), and takes the one with the lower (calls in flight + 1) × latency. When the call may run on the caller's own worker, that worker is a third candidate whose latency has no link in it, so an idle worker runs its own calls and a busy or slow one passes them on.

Both choices are pure functions of the observations, the ranking and the call's draws, so they are tested as laws: a call's draws do not change when other calls are drawn first; with equal load bounded loads returns exactly the first rank, no worker that takes calls goes above ⌈c × mean⌉, and two choices never picks a worker outside the view ([`tests/laws.rs`](../crates/noxerve-placement/tests/laws.rs)). Where NoXerve applies them, and why a client's own connection is not a per-call choice, is in [architecture.md](architecture.md#how-a-call-travels).

**Measured.** `noxerve-sim` simulates one group of 16 workers, each serving one call at a time with exponential service times, a link hop costing a tenth of the mean service time, and Poisson arrivals at half the group's capacity, each at a random worker: 200,000 calls per run, seed 1, each scenario run without load (first rank for a key, the arrival worker otherwise) and with load. In the hot-key scenario, one key carries 10% of the calls, more than its first worker can serve. In the slow-worker scenario, one worker serves at a tenth of the others' speed and calls carry no key. Latencies are counted in mean service times.

| Scenario | Longest queue, without → with load | p50 latency | p99 latency | Keyed calls off their first rank |
|---|---|---|---|---|
| hot key | 6,200 → 14 calls | 1.82 → 1.60 | 5,782 → 10.4 | 9.2% |
| slow worker | 9,678 → 12 calls | 1.45 → 1.49 | 80,823 → 8.4 | – |
| even keys | 15 → 11 calls | 1.57 → 1.47 | 9.31 → 8.05 | 6.2% |

Without load, the hot key's worker and the slow worker receive more than they can serve, so their queues, and the tail latency, grow for as long as the run lasts; the numbers above are for this run's length. With load, both stay bounded. With keys spread evenly, 6.2% of keyed calls leave their first rank, briefly, while a caller has a call in flight to it; the tail still shortens. CI runs these scenarios on every run and fails if the p99 latency with load is not at most half of that without it where one worker is overloaded, or more than 1.25 times it where none is.

**Over a whole group.** `noxerve-sim` also places calls one after another over every worker of the group, and keeps them there, as in the analyses the two rules come from. With a key: four calls per worker, the keys drawn from a Zipf distribution over ten keys per worker, so that the hottest key carries about a tenth of all calls. Without a key: eight calls per worker.

| Metric | 1,000 workers | 5,000 workers | Limit |
|---|---|---|---|
| keyed calls, busiest worker / mean: first rank only | 116 | 454 | – |
| keyed calls, busiest worker / mean: bounded loads | 1.25 | 1.25 | c = 1.25 |
| keyed calls placed off their first rank | 65% | 68% | – |
| calls without a key, busiest worker above the mean: one random choice | 12 | 12 | – |
| calls without a key, busiest worker above the mean: two choices | 2 | 3 | ln ln n / ln 2 + 2: 4.8 and 5.1 |

### Broadcast trees

The same scores also lay out broadcasts in the placement crate; NoXerve does not use them yet (planned), and its `peer.broadcast` sends one copy to every other worker directly. For a message from a sender, every worker ranks the other workers by a rendezvous score keyed by the sender and the message, puts the sender first, and reads the ranking as an implicit `f`-ary heap: the worker at position `i` forwards to positions `f·i + 1` to `f·i + f`. Every worker that holds the view computes the same tree, every worker is in it exactly once, no worker has more than `f` children, and the depth is about `log_f(n)`. Because the ranking changes with every message, each worker forwards for about one message in `f`, and the load spreads evenly.

`FanoutPlan` hashes every worker once per view; a tree then costs one keyed hash and a sort per message. With clusters (`FanoutPlan::with_clusters`), the best-ranked worker of each cluster is its head: the heads form their own small tree under the sender, and each head roots a heap over its cluster, so a message crosses between clusters once per cluster. The code is in [`fanout.rs`](../crates/noxerve-placement/src/fanout.rs); its laws, the repair of lost copies and the measurements are in [foundations.md](foundations.md#r6-fan-out-tree).

For many small writes, [`RotatedTrees`](../crates/noxerve-placement/src/fanout/rotated.rs) (planned in NoXerve) orders the members of each cluster once per view, and each frame of a writer turns that order by an offset of its own, so a member finds its children by arithmetic. The writer sends one copy, to the head of its cluster, which roots the tree of its cluster and the tree of the other clusters' heads; every other member sends to at most 8. A writer that writes all the time thus sends about the mean, and the busiest worker stays under twice the mean at every size: 1.48, 1.21, 1.25, 1.13 and 1.34 times at 3, 5, 10, 30 and 100 workers. If the writer's child crashes before it passes a write on, every other worker misses it, and the comparisons of [reconciliation](foundations.md#r14-reconciliation) bring it to them: within 4 rounds at 5 workers and 8 at 100. What waits for a worker's links is bounded for all of them together, at two frames for each child a member has in one tree (16 frames, 1 MiB); beyond that, the link with the most loses what waits, and its child is told which trees it missed. The child compares with its parent, and once it caught up tells its own children in those trees, so every worker below compares once, with its parent, and none is asked by more than its children. A write that comes along a tree to a worker that holds it already came to it by an exchange, as a tree brings each write once: the worker tells its children in that tree, which compare with it as well. A comparison counts as caught up only once it ran to its end: a link that closes meanwhile ends nothing, and the comparison waits for the link. One that ends unfinished, with a parent that was passed by a later start of itself, is asked again at the next notice from it or the next view. If the parent leaves the view first, the worker compares with the writers of those trees instead, and for a writer that left as well, with the nearest worker above the parent in that tree, of the view before, that is still in the view: it passed those writes on. A notice names the epoch of its sender's view, and a worker whose view has another epoch compares all the same but tells nobody: trees of two views differ, and notices passed on between them could go round for as long as the views differ. While one link takes no frames for 3,000 writes, the busiest worker sends at most 1.42 times the mean, from 5 to 3,000 workers.

### Relays

Rendezvous scores also choose relays. When a worker `s` cannot open a link to a worker `d` of its group, it reaches `d` through workers that link to both ([protocol.md, section 9.8](protocol.md#98-relayed-streams)), one or two of them. Each worker lists in its metadata, under `via`, at most three workers that hold a direct link to it, chosen from its direct links by a score keyed by its own id, so the state that travels is a few worker ids per worker, never a routing table. A worker that dialled every direct link it holds lists all of them, up to eight ([`relays::via_count`](../crates/noxerve-placement/src/relays.rs)): it may accept no links, and every path to it then runs through a link it holds, so listing them all makes every such path a listed one. A worker cannot tell that it accepts no links, only that it accepted none so far; one that has not been dialled yet lists more for a while.

**Listed links and paths.** A link between two workers is **listed** when either one lists the other in `via`. A **listed path** from `s` to `d` is either `s, v, d` or `s, x, v, d`, where `s` holds an open direct link to the first relay, `d` lists `v`, and, on the longer path, the link between `x` and `v` is listed. Whether a listed path exists is judged on the `via` lists as `s`'s membership records have them. This is the notion of "reaches through relays" that other rules of the platform cite.

**The order.** `s` orders the candidates in five classes ([`relays::order`](../crates/noxerve-placement/src/relays.rs)), each ranked by the score of `s`'s and `d`'s worker ids together under the domain `service_id || "/relay"`:

1. the workers `d` lists that `s` holds a link to;
2. the workers `s` holds a link to that a listed link joins to a worker `d` lists;
3. the other workers `s` holds a link to;
4. the other workers `d` lists;
5. the rest of the view.

Classes 1 to 3 need no dial, and come before every class that does: a dial may take as long as `s` lets it, and a longer path through a link `s` holds costs less than a dial that hangs. Among them the listed paths come first. Classes 2 and 3 need a second relay; for the last relay, the workers `s` holds a link to come as one class after the first. The last relay ranks only the workers it holds a link to and those `d` lists, never its whole view: after class 1, the workers it holds a link to that list `d` themselves (each worker keeps, as membership announces them, which workers list which), then its other links, then the workers `d` lists that it would dial. A worker that accepted none of its links says so with the flag `via-dialled`: only the workers it dialled can reach it, and its list names as many of them as fit, at most eight. Then the last relay tries the workers on the list right after the workers it holds a link to that list `d`, and its other links after them: they lead to `d` only if `d` dialled more than eight, or the flag went stale. That is the one case where a relay dials while a link it holds could still lead to `d`: it takes `d`'s word over a guess. A `via` list and its flag are hints and never filters: a list is cut at eight workers and may be stale, as when a relay on it crashed and `d` has not listed another yet, or when `d` accepted a link a moment ago, so no worker the relay holds a link to is left out for not being on it. Only `d` sets the flag, from what it knows of its own links; no worker infers it from the length of a list. A worker that a direct link from `s` failed to lately is **unlinked** until the next membership round, news of it, or a direct link with it that opens: `s` does not dial it as a relay meanwhile. A relay that passes a stream on orders its own candidates the same way, for a path of one relay fewer, and holds to the same rule: a link it holds to `d` first, then its candidates, those it holds links to before any it would dial, and a dial to `d` last, unless `d` is unlinked for it. The stream came to it because its opener could not link to `d`, which may accept no links: a dial to `d` would then hang. No deadline bounds the attempt; each dial stays bounded by its own count of ticks ([protocol.md](protocol.md), section 9.2), and one that opens no connection within it counts as failed. Only a dial that opened no connection, or none in time, marks a worker unlinked; a worker that answered and turned the link down, or a dial not tried just now, does not. The score is keyed by `s` as well as `d`: the classes, and with them which candidates need a dial, are the same for every worker that knows the same, and each draws its own order within them. The workers that need a relay to a busy `d` thus spread over the relays it lists, and no relay carries all of `d`'s relayed traffic: for one busy `d`, the relay that carries the most first streams carries at most twice the mean of the relays `d` lists. The order is a function of the records, of the links `s` holds and of the scores: it is deterministic.

**Relays with no path.** A relay that refuses a stream for `d` as unreachable has no path to `d` over the relays the stream allowed after it, as it stands. The worker that sent the stream, `s` or a relay before it, marks it for `d` and that many relays: the relay keeps its class, but comes after every candidate that is not marked, so the next attempt moves on to the next ones first instead of trying the same ones again. A mark demotes and never leaves a relay out: the link it lacked may come back without any event `s` sees, and the relay may then be the only path. Only the relay's own refusal marks it. A refusal for any other reason (busy, hop limit, denied) marks nothing, and neither does a link to the relay that closed or an open given up before the relay answered, which say nothing of the relay's paths. One attempt marks at most as many relays as it opens streams, three at each worker on the path. A mark ends on events, never on a count of rounds: when `d` lists other workers than when the mark was made, when a link to the relay or to `d` opens, and with the membership verdict on either worker it names.

**What it promises.** With current records, whenever a listed path from `s` to `d` exists, the first stream `s` opens goes along one, however long a dial would take. No attempt dials a worker while a link it holds that can still lead to `d` is untried, unless `d` sets `via-dialled` and dialled more workers than it lists. One attempt opens at most three streams and dials at most six workers, whatever the size of the group. When `d` accepted none of its links, every path of two relays to it through links the workers on it hold is found within three attempts, as long as `s` holds at most nine links ([`RELAY_TRIES`](../crates/noxerve-placement/src/relays.rs) streams per attempt, each failed relay marked). A path through a link neither end lists, to a worker that accepts links, is found only through classes 3 to 5, and not surely: finding every such path would take asking every worker `s` links to, which is a flood.

**Measured.** `noxerve-sim` applies this rule to 1,000 workers on every change, and 5,000 nightly, of which a tenth accept no links and hold direct links only to the eight workers each dialled; each of those lists all eight and sets `via-dialled`. Every worker that needs a relay to such a worker ranks first a relay that holds a direct link to it, so every relayed pair is one hop apart. For one busy worker that accepts no links, the relay that carries the most of the first streams to it carries 1.16, 1.13 and 1.09 times the mean of the relays it lists, at 1,000, 3,000 and 5,000 workers: the worst of eight such workers, held to at most 2. When the worker that the most others list fails, every worker it relayed for still has a relay one hop from it, before and after they list another.

A twentieth of the workers are also fenced: they hold direct links only to the eight workers they dialled and can open no other. The other workers each dial eight workers too, and list three of the links they hold. From each fenced worker to each worker that accepts no links, the simulation makes up to three attempts as NoXerve does: by the links each worker holds, with the marks of the dials that failed and of the relays that answered they have no path, and with every dial that cannot open hanging until the attempt gives up. It asserts that no first stream misses a listed path, that no attempt dials while a link it holds can still lead to the end, and that three attempts reach every pair a path of two relays over held links joins, with current lists and with stale ones. It measured, in one run each (seed 1):

| | 1,000 workers | 3,000 workers | 5,000 workers |
|---|---|---|---|
| fenced pairs joined by a path of two relays | 4,230 | 42,534 | 103,914 |
| of them over links the workers on it hold | 3,033 | 14,619 | 23,230 |
| of them with a listed path | 1,462 | 5,526 | 8,564 |
| pairs the first attempt misses | 0 | 0 | 0 |
| pairs three attempts miss | 0 | 0 | 0 |
| the same, with lists stale because a fiftieth of the workers failed | 0 | 0 | 0 |
| streams opened per attempt: mean, most | 1.01, 3 | 1.01, 3 | 1.01, 3 |
| workers the opening worker dialled per attempt: mean, most | 0, 0 | 0, 0 | 0, 0 |
| workers listed in `via`: mean over all workers, most | 3.70, 8 | 3.74, 8 | 3.71, 8 |

Where the workers that accept no links dial ten and list eight, the simulation asserts that no first stream misses a listed path with current lists, and that three attempts reach every pair over held links, 3,214, 20,608 and 37,697 of them at 1,000, 3,000 and 5,000 workers, with current lists and stale ones. With current lists no first attempt misses; with stale ones, 0, 1 and 0 first streams miss a listed path at 1,000, 3,000 and 5,000 workers, the one of 6,616 at 3,000. A relay that takes such a worker's word dials a worker it lists before an unlisted link that leads to it: 95, 785 and 1,262 times at 1,000, 3,000 and 5,000 workers ([benchmarks.md](benchmarks.md#trade-offs)).

The bounds of an attempt are three streams and six dials; the most observed is three streams and one dial. With stale lists, some pairs are missed until the lists of the failed workers' neighbours change; the simulation counts them and does not bound them.

### Select: counts, shares and scopes

Placement ranks every candidate for a key; **select** cuts that ranking. One mechanism serves every scope, a node, a cluster or the root cluster: the same weighted rendezvous ranking, restricted to the candidates inside the scope's ball, `G ∩ B(p, r)`, and cut by a count ([`select.rs`](../crates/noxerve-placement/src/select.rs), specified in [protocol.md, section 6.12](protocol.md#612-select)).

| Count | Takes | When one candidate joins or leaves |
|---|---|---|
| `N(n)` | the first `n` | only the newcomer can enter; a leave of a candidate outside the first `n` changes nothing |
| exact share `p` | the first `ceil(p · n)` of the `n` in scope, raised to a minimum and lowered to a maximum | at most two candidates change, one in and one out |
| sampled share `p` | every candidate whose own score clears the threshold of `p` | only the newcomer's own membership |

A sampled share needs no view at all. Whether a candidate is in depends only on the salt, the key, the candidate's id and weight, and `p`, so each node decides alone whether it is in, and every other process agrees with it about that node. A candidate of weight `w` is in with chance `1 − (1 − p)^w`, independently of every other candidate, so a node of weight 2 counts as two of weight 1. Only the count is not fixed: it varies around `p · n`. An exact share fixes the count, at the price of a view that every process must hold alike.

**Scopes are balls of the hierarchy.** The cost of communicating between nodes, declared as a location path per node or measured, gives a cost table. Its subdominant ultrametric, the minimax path cost, is the **hierarchy** ([`hierarchy.rs`](../crates/noxerve-placement/src/hierarchy.rs), [protocol.md, section 6.11](protocol.md#611-hierarchy)), and its balls `B(p, r)` are the clusters: two are nested or disjoint, and every node of one sees the same cluster at the same radius. A scope is a radius around the caller, never a place name. For the six nodes of the example below, whose longest path has three places, two nodes cost 4 minus the number of places their paths share:

```mermaid
flowchart TD
    root["every node: height 4"]
    asia["asia: height 3"]
    taipei["asia/taipei: height 2"]
    r3["asia/taipei/rack-3: height 1"]
    paris["europe/paris: height 2"]
    n1["node 1"]
    n2["node 2"]
    n3["node 3"]
    n4["node 4"]
    n5["node 5"]
    n6["node 6"]
    root --> asia
    root --> paris
    asia --> taipei
    asia --> n4
    taipei --> r3
    taipei --> n3
    r3 --> n1
    r3 --> n2
    paris --> n5
    paris --> n6
```

For a caller on node 1, radius 0 is node 1, radius 1 adds node 2, radius 2 is the Taipei cluster, radius 3 the Asian one, and radius 4 every node; radius `∞` also holds nodes the table does not list. Europe and Paris are one cluster, since nothing in Europe lies outside Paris. `cover(k)` is the smallest of these balls that holds `k` candidates, so a declaration can ask for "the nearest cluster with five workers" without knowing any radius. With the key anchor, the scope is the key's **home** at a radius: the cluster of that radius that the key ranks first, by the same weighted rendezvous over the clusters, each weighted by its candidates, so every caller finds the same home wherever it stands. The local order puts nearer candidates first and ranks by the key among candidates at the same distance.

```rust
use noxerve_placement::GroupSalt;
use noxerve_placement::hierarchy::{Cost, Hierarchy};
use noxerve_placement::select::{Candidate, Candidates, Count, Order, Radius, Ranking, Scope};

let hierarchy = Hierarchy::from_paths(1, [
    (1, vec!["asia", "taipei", "rack-3"]),
    (2, vec!["asia", "taipei", "rack-3"]),
    (3, vec!["asia", "taipei", "rack-4"]),
    (4, vec!["asia", "tokyo", "rack-1"]),
    (5, vec!["europe", "paris", "rack-1"]),
    (6, vec!["europe", "paris", "rack-2"]),
]);
// One worker per node, at view epoch 7; node 4 has twice the capacity.
let workers = Candidates::new(7, (1..=6).map(|n| Candidate {
    id: 100 + n,
    node: n,
    weight: if n == 4 { 2 } else { 1 },
}));
let salt = GroupSalt::derive(b"lab");
let ranking = Ranking::new(&salt, b"replicas", b"user:42");

// Three replicas in the smallest cluster around node 1 that holds three.
let cover = Scope::Around { node: 1, radius: Radius::Cover(3) };
let near = ranking.select(&workers, &hierarchy, cover, Order::Global, Count::N(3));
assert_eq!(near.chosen.len(), 3);
assert_eq!(near.radius, Cost::Finite(2)); // Taipei: nodes 1, 2 and 3
assert_eq!((near.at.view, near.at.hierarchy), (7, 1));

// A tenth of the whole group, each worker deciding alone.
let tenth = Count::Sampled { per_million: 100_000 };
let sampled = ranking.select(&workers, &hierarchy, Scope::Root, Order::Global, tenth);
for id in &sampled.chosen {
    let me = workers.members().iter().find(|c| c.id == *id).unwrap();
    assert!(ranking.sampled(me, 100_000));
}

// Exactly a third, at least one, of the workers in Asia.
let asia = Scope::Around { node: 1, radius: Radius::Cost(Cost::Finite(3)) };
let third = Count::Exact { per_million: 333_334, min: 1, max: u32::MAX };
let chosen = ranking.select(&workers, &hierarchy, asia, Order::Global, third).chosen;
assert_eq!(chosen.len(), 2); // ceil(4 / 3) of the four in Asia
```

**Agreed where it matters.** A selection is a pure function, so it is as agreed as its inputs. A selection that only steers performance may use the gossip view and the local cost table. One on which correctness depends, such as the voters of a hold, the replicas of a linearizable key, or an exact share, will use an agreed view and an agreed hierarchy, and carries both epochs so that a receiver that knows newer ones refuses it (planned, with the agreed view; select is a runtime primitive of the placement crate today, not yet used by NoXerve or the SDK).

**Tested.** Every law is a property test in [`tests/select_laws.rs`](../crates/noxerve-placement/tests/select_laws.rs) and [`tests/hierarchy_laws.rs`](../crates/noxerve-placement/tests/hierarchy_laws.rs), listed in [foundations.md](foundations.md#r5-placement) under R5 and R11. Over many keys with a fixed salt:

| Law | Measured | Expected |
|---|---|---|
| first places of candidates of weights 1, 2, 3, 4, 0 and 6, of 40,000 keys | 2,543; 4,982; 7,546; 10,071; 0; 14,858 | 2,500; 5,000; 7,500; 10,000; 0; 15,000 |
| a candidate of weight 3 joins 20 of total weight 50: keys whose `N(1)` changed, of 20,000 | 1,136, every one to the newcomer | 1,132 |
| one joins 30 of equal weight: keys whose `N(3)` changed, of 20,000 | 1,889, every one by the newcomer entering | 1,935 |
| sampled share 10%, weights 1, 2 and 3: share of candidates in | 9.9%, 19.0%, 26.8% | 10%, 19%, 27.1% |
| sampled share 50%, weights 1, 2 and 3 | 50.0%, 75.2%, 87.4% | 50%, 75%, 87.5% |

Each count stays within five standard deviations of its binomial expectation, and two candidates are in a sampled share together as often as the product of their chances says. The vectors in [`spec/vectors/select.json`](../spec/vectors/select.json) come from a second implementation written from the protocol.

## 3. Agreement without a coordinator

There is no master, no master group and no designated coordinator. Two mechanisms replace them: gossip membership, and the coordination ladder. The full rule is in [zero-center.md](zero-center.md).

### Gossip membership

Membership is gossip with probes and suspicions. The protocol is built and tested as a state machine in [`noxerve-membership`](../crates/noxerve-membership/src/lib.rs); NoXerve runs it over the links between workers ([protocol.md, section 9.2](protocol.md#92-membership)).

Every worker runs one state machine. Workers are identified by their `WorkerId` and carry a link address and a small metadata map, which may hold the cluster of the worker's node (section 4). No worker has a special role.

**Time decides nothing.** A worker runs in **rounds** of its own loop. NoXerve paces one round per second, but no rule depends on that pace: every wait is a count of the worker's own rounds or of messages from other workers, and no message carries a time or a duration.

- **Heartbeats.** Every round, a worker raises its heartbeat by one, and every message it sends carries its heartbeat. A message whose heartbeat is above the last one heard from its sender, at the same incarnation, is a **fresh heartbeat**: evidence that the sender made progress. Workers measure how long anything took in their own rounds in which others made such progress, or in fresh heartbeats of the others, never in seconds.
- **Rank probes.** Each round, a worker pings one other worker, taken from a shuffled round-robin list (two lists with clusters, below). If no ack arrives before its next round (or within the rounds learned for the target's cluster), it asks `k = 3` helpers to ping the target for it. A helper forwards the ack, or answers with a **nack** once two rounds of its own passed without one. The target **misses** the probe only when two helpers answered with nacks and it did not: its answer ranks behind theirs. A probe whose helpers stay silent too ends **inconclusive** after `3` more rounds: it accuses nobody. So a worker that is paused, overloaded or cut off, and hears nobody, accuses nobody.
- **Observers and confirmations.** The **observers** of a worker are the `K = 5` workers that a fixed hash of both ids ranks first for it. Every worker computes them alike, without messages. A worker whose target missed a probe suspects it and sends the accusation to the target's observers, which probe it out of turn. A suspicion is **confirmed** once `H = 3` workers have accused the same incarnation.
- **Verdicts by the others' progress.** A suspicion becomes a **dead** verdict once the worker holding it has run `4 × max(1, log10 n)` rounds of its own in which it heard a fresh heartbeat from a worker other than the suspect, while the suspicion stood, and those heartbeats came from at least three distinct workers (fewer in a small view, below). At most one fresh heartbeat counts per round, so a worker that hears many messages decides no sooner than one that hears few. Without confirmations, the wait is up to six times longer, falling logarithmically with each confirmation, and the worker also checks the suspect twice with probes of its own, out of turn. Hearing from the suspect starts the count again. The count is of others' progress, so a worker whose own loop stalls holds no verdict over anyone while it stalls.
- **Joins during a suspicion.** The **first members** of a suspicion are the workers that were in the view when it began and still are. Workers that join meanwhile, such as the replacement of the one that is suspected, do not hold the verdict up: it is also due once the rounds are enough for a view of the first members alone. The worker then probes the suspect itself, out of turn: once if the first members confirmed the suspicion, twice in a row if not. Such a probe counts only with the nacks of as many workers as a verdict needs witnesses, and here they have to be first members, so a worker that is cut off decides nothing with the help of a newcomer. When workers leave, the first members become fewer, and so does what the verdict needs; once a rolling update has replaced all of them but the worker and the suspect, the nack of any other worker will do. So joins cost a verdict one probe at most, and a suspicion whose first members are gone still ends.
- **Refutation.** Every worker has an incarnation number that only it raises. A suspected worker that is alive refutes the suspicion with a higher incarnation; pings sent to a suspect carry the suspicion, so it learns of it quickly. A refutation spreads as a rumor, and a rumor can miss a worker. So an ack also corrects the ping: if the ping says that a worker is suspected or dead and the receiver knows that the worker refuted it, the ack carries the refutation, in up to half of its updates. A helper does the same with the ack it forwards. That costs no message. And before a worker declares another one dead, it asks: one round before the verdict is due, it pings up to three of the verdict's witnesses with the suspicion, and one that knows of the refutation corrects it. A verdict never waits for these answers, and verdicts that are due together share the pings, so a crash is noticed as fast as without them, whoever else crashed.
- **Dissemination.** Every change is a rumor piggybacked on pings and acks, at most 16 per message. Each worker sends a rumor at most `4 × ceil(log10(n + 1))` times. Refutations go first, then other failure news (suspicions, deaths, departures), then the rest, so a burst of joins cannot delay failure news and a burst of failures cannot delay a refutation. A raise of a worker's incarnation goes as a refutation where that worker is suspected, whatever its metadata, and, if it is of the same start (address and `start` entry), where the worker is dead or was heard suspected or declared dead within one suspicion period; elsewhere it is plain news, so a worker that raises its incarnation at will gains no room. And a worker that hears a suspicion or a death older than the record it holds, of the same start, sends that record first again, once for each incarnation. And once a worker no longer spreads a suspicion it holds, its probes put it to their targets, two suspicions a probe, those put longest ago first, and a target that holds a newer record answers with it: an accuser keeps asking until it is refuted, each of `k` such suspicions at least once every `ceil(k / 2)` probes. A refutation still travels as plain news where nobody heard an accusation, so at 3,000 workers with one in eight starved, 30% of those that keep up and suspected an incarnation do not hold its refutation 16 rounds later.
- **Repair.** Pings and acks carry the sender's view digest. A worker whose probe exchanges show a different digest for 5 rounds in a row exchanges full memberships with that peer. Each worker also exchanges lists with one random worker every 30 rounds, multiplied by `ceil(log2(n / 32))` above 32 workers. Each such exchange sends the whole list, `n` records, both ways; reconciliation of the member list, which sends only the records that differ, is planned ([protocol.md, section 9.2](protocol.md#92-membership)).
- **Join and leave.** A newcomer joins through any worker it can reach, trying the addresses it was given in turn: the next one after a round without an answer, or at once when the link to one fails. That worker adds it, starts the rumor and sends back its full list. The newcomer holds a suspect that the list names in its view, as all others do. But the suspect may not know the newcomer yet, so the newcomer's accusation confirms nobody's suspicion, and it decides on this one itself only after two probes of its own. It passes on the news of a death or a departure even if it never knew the worker, so that a burst of joins does not swallow it. A worker that leaves tells three workers directly and the news spreads as a rumor; it is recorded as **left**, not dead.
- **Tombstones.** Records of dead and left workers are kept until the worker has observed 240 fresh heartbeats since, so that stale gossip cannot bring them back.
- **Degraded.** A worker is **degraded** once it holds against itself the evidence that the others need to suspect it, with no fresh heartbeat from anybody since, while others are in its view: one of its own probes went unanswered, by the target and by every helper (with no helper to ask, as in a group of two, three direct probes in a row). It is the one cut off, and says so (`is_degraded()`) before anybody can declare it dead, since a verdict waits for the others' progress after the suspicion. It accuses nobody meanwhile, since its probes end inconclusive. It counts probes and not rounds, so a worker that is left with a few others after many were lost, and hears little because all of them probe less often, is not degraded. A probe during which nobody was heard also asks the worker heard last, besides the helpers, which finds the ones that are left among many that are lost; its nack does not count against the target. In simulation, a worker that is cut off is degraded within 5 rounds, in groups of 2 to 100, and the first verdict on it comes 1 round later or more.
- **Small side.** A worker that for longer than a suspicion waits heard fewer others than a verdict needs witnesses, with nobody joining, is on the **small side**: no verdict of its own can come, so the workers it did not hear are **out of reach** for it (`is_out_of_reach()`), and `Event::Reach` tells each change. It is local, changes no view, and ends with the first round in which enough others are heard. It only says that waiting is in vain: a hold's holder stops by it, and nobody takes over by it ([protocol.md, section 9.2](protocol.md)).
- **Merge after a partition.** A worker keeps each worker that was in its view and was declared dead as **lost**, for 3,600 of its own rounds. About five workers of each view, chosen per lost worker by a fixed hash, try it again every 10 rounds, at most one attempt per round: a ping that carries the dead verdict and the sender's own record. A lost worker that is alive refutes the verdict in its ack and is back; a ping from a worker held dead is answered with that verdict, so the sender refutes it too; and an ack that brings a worker back starts a full-list exchange. In a full list, a dead record about a worker held alive counts as a suspicion by the list's sender, so that the live workers of the other side refute it, while a worker that is truly gone is declared dead by the usual verdict. Every step counts the worker's own rounds; when the partition heals, the next attempts get through, and the views merge. A partition that outlasts the 3,600 rounds of every worker that remembers the other side does not heal by itself. The two sides stay two groups until a worker of one restarts and joins through the other ([protocol.md, section 9.2](protocol.md#92-membership)).
- **Small groups.** With nobody but the target to compare with (a group of two), a worker falls back to its own rounds: a target that missed three direct probes in a row is suspected, and the suspicion counts the worker's own rounds as progress.
- **Who decides.** A verdict needs fresh heartbeats of `min(3, n - 2, n / 2)` distinct workers, `n / 2` rounded down, that are in the view now and were heard within the last three rounds: evidence of a worker that crashed, left or is cut off counts no more. In a view of 3 to 7 workers these are a majority, together with the worker itself; in a view of 8 or more, any four workers that still hear each other are enough. So however many workers are lost at the same moment, the ones that are left declare them dead if they are a majority of the view:

  | Workers in the view | 2 | 3 | 4 | 5 | 6 | 7 | 8 and more |
  |---|---|---|---|---|---|---|---|
  | Workers that have to be left for a verdict | 1 | 2 | 3 | 3 | 4 | 4 | 4 |

  With fewer left, the others stay suspected and in the view until enough of them are back. No rule can do better ([L2](facts.md#beneath-the-stack-the-environment)): for two workers of five, "the three others crashed" and "we two are cut off from three that live" look the same, and a rule that decides in the first case lets the two drop the three in the second. When a group of five splits into two and three, the three declare the two dead and go on as three; the two decide nothing and keep all five in their view; and once the split heals, the two refute the verdict and all hold one view again. A group of two has nobody to ask, so each of the two declares the other dead when it is cut off.

  The majority is one of the view of now. The view shrinks only by verdicts that such a majority gave and by departures that were announced. So a side that was cut off goes on declaring workers dead only once it was a majority of an earlier view: the three of five that declared the two dead hold a view of three, and two of them that still hear each other are a majority of it. In a view of eight or more, any four decide, so two sides of four or more each declare the other dead, and they merge once the links work again.

  Workers that join count in the view they join. If enough of them join through a worker that is cut off, they and that worker become a majority of its view, or four in a view of eight or more, and they declare the others dead: two newcomers in a group of three, three in a larger group. To the worker this looks the same as a group whose other workers crashed and are being replaced, which has to go on. Once the links work again, the two sides merge.
- **Unreachable pairs.** Indirect probes already let a worker that cannot reach another directly keep it alive: helpers ping it and forward the ack. NoXerve goes one step further for everything else: messages, calls and state for a worker it cannot link to travel over a relayed link, through workers that the unreachable worker lists in its metadata (`via`) as holding a direct link to it (section 2, relays). The list only orders candidate relays; it grants nothing.
- **Views.** `view()` returns a `View` of every worker that is alive or suspected (a suspicion is not a verdict, and dropping suspects would move placement on every lost packet). Its epoch is local: it increases by one whenever this worker's set of workers changes. `digest()` compares views across workers.

A probe that the target misses, and the refutation that follows:

```mermaid
sequenceDiagram
    participant A as Worker A
    participant B as Worker B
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

A newcomer joins through any worker:

```mermaid
sequenceDiagram
    participant N as New worker
    participant P as Any worker
    participant O as Other workers
    N->>P: join, with its own record
    P-->>N: full membership
    P->>O: gossip: N alive (piggybacked)
    N->>O: pings, which carry N's own record
    Note over N,O: digests differ until gossip or a list exchange catches up
    Note over N,O: every worker recomputes placement locally
```

#### Slow workers and distant clusters

Nodes differ: a Raspberry Pi runs next to servers, homes and data centres are tens of milliseconds apart, and some links lose packets. Rank probes already keep a slow worker from accusing healthy ones: its probes end inconclusive while it hears nobody. Two more mechanisms keep membership accurate there. Both are on by default in the state machine; `Config::uniform()` turns them off, for comparison.

**Local health awareness.** A worker that is slow itself, because its machine is overloaded or its process was paused, misses answers that did arrive. Each worker therefore keeps a score of its own health, from 0 to 7 (`awareness_max = 8`). Each point makes it probe one round less often, wait one more round for a direct ack, and wait one more round for nacks before a probe ends inconclusive. Whether it is cut off does not wait for the score, since the others' verdict on it does not either: after a whole round in which it heard nobody it probes at the pace of a score of 0, a probe during which nobody was heard asks its helpers when a direct phase at a score of 0 ends, and it counts as unanswered, for being degraded (below), when the nacks of a score of 0 are due.

- **Raising the score.** An inconclusive probe raises it by the number of helpers in the worker's own cluster that did not answer, or by 1 if there was none. A suspicion about itself that it refutes raises it by 1.
- **Lowering the score.** Each answered probe lowers it by 1.
- **The driver rule.** NoXerve hands the state machine every message that arrived before it calls the next round. A worker that was paused therefore hears the answers that waited in its queue before it looks for missing ones.

A worker's score changes only how it probes others, never how others probe it.

**Clusters.** The state machine reads a worker's cluster from its metadata, under `CLUSTER_KEY` (the key `site` on the wire); `node_meta` copies it from a node profile. NoXerve does not set it yet, since node profiles are planned (section 4), so its workers probe as one cluster, and the cluster results below apply to the state machine alone.

- **Probing.** Each worker keeps two shuffled round-robin lists, one for its own cluster and one for the other clusters, and sends every fourth probe (`cross_cluster_share = 0.25`) to another cluster. Every worker is still probed about once per round on average.
- **Helpers.** An indirect probe asks helpers from the target's cluster, which reach the target over short links, and one from the prober's own cluster. Only helpers in the prober's own cluster count for its health, because a helper in another cluster may be cut off together with the target.
- **Rounds per cluster.** How many rounds a direct ack takes is learned per cluster from the answered probes, late ones included, as TCP estimates round trips: `ceil(srtt + 4 × rttvar)` rounds, from 1 to 4. Workers without a cluster share one estimate. `cluster_rounds` sets a fixed count for chosen clusters instead.
- **Confirmations across clusters.** The observers of a worker come from every cluster, and probe it out of turn when they hear that it is suspected, so a suspicion collects its confirmations at once even though workers outside a cluster probe it only a quarter of the time.

The bounds, in rounds of the workers that observe, where `s` is the cross-cluster share:

- **One worker crashes.** Every worker usually drops it within `4 + 4 × max(1, log10 n) + 4 × ceil(log10 n)` rounds (the exceptions are in [protocol.md, section 9.2](protocol.md#92-membership)): a probe and its helpers, the wait for the others' progress, then the spread of the verdict. The workers of other clusters drop it within `ceil(1 / s)` rounds more. That is 19 and 23 rounds with 50 workers, and 28 and 32 with 1000.
- **A whole cluster of `l` workers fails, or is cut off.** Each of its workers is probed from outside about `s` times per round. The probability that one of them goes unprobed from outside for `t` rounds is about `e^(−s·t)`, so all of them are probed within `(ln l + 5) / s` rounds with a probability of about 99%. From then on, the single-crash bound applies. For 17 of 51 workers, the bound is 50 rounds.

A slow worker whose message handling stalls, probing a healthy worker of its own cluster:

```mermaid
sequenceDiagram
    participant S as Slow worker S
    participant T as Worker T
    participant H as Helpers in S's cluster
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

A probe across clusters, of a worker that has failed:

```mermaid
sequenceDiagram
    participant A as Worker A, cluster a
    participant HA as Helper, cluster a
    participant HB as Helpers, cluster b
    participant B as Worker B, cluster b
    A->>B: ping
    Note over A: no ack within the rounds learned for cluster b
    A->>HB: ping-req B
    A->>HA: ping-req B
    HB->>B: ping, over a short link
    HA->>B: ping
    HB-->>A: nacks after two of their rounds
    HA-->>A: nack
    Note over A: the helpers answer and B does not: B missed the probe
    Note over A: A suspects B and tells B's observers
```

**Sans-IO.** The state machine opens no sockets, starts no tasks and reads no clock. NoXerve drives it with `tick()`, once per round, and `receive(from, message)`; both queue the messages to send and the events (`Joined`, `Suspected`, `Recovered`, `Updated`, `Died`, `Left`, `Refuted`). `unreachable(address)` tells a joining worker that the link to a seed failed. Random choices come from a seed, so a run is fully determined by its inputs. Messages are serde types encoded as CBOR. **The wire format is provisional**: [protocol.md, section 9.2](protocol.md#92-membership) gives it as the crate's serde form, to be specified field by field. [`spec/vectors/membership.json`](../spec/vectors/membership.json) lists sequences of observations, with the verdict each one leads to.

**Simulator results.** The crate includes a deterministic simulated network (seeded latency of 1 to 10 ms, optional loss, optional clusters with their own latency between them, and optional slow, paused and isolated workers) that runs whole clusters in one thread, in virtual time, with rounds of 1 s at a random phase for each worker. Its tests, each over four seeds, with 50 workers:

| Test | Result |
|---|---|
| 50 workers join, one every 100 ms, each through a random worker already in | views identical 5.4 to 8.9 rounds after the last join |
| a worker crashes | dropped by every worker in 11.7 to 14.1 rounds; the stated bound is 19 rounds |
| 10% of messages lost, 300 rounds | no worker declared dead; 47 to 55 wrong suspicions in all, about 0.0035 per worker per round, all refuted |
| a worker is cut off until suspected, then reconnected | it refutes, every worker sees it recover, nobody declares it dead |
| a worker leaves | every worker records it as left within 2.9 to 3.3 rounds; no death verdict |
| a worker is paused for 20 rounds | it accuses nobody; the others suspect it, and it refutes |
| a worker is cut off for 40 rounds | it declares nobody dead and marks itself degraded; back in every view within 13 to 20 rounds of reconnecting |
| two halves of 50 workers are kept apart until each has declared the other dead, then the partition heals | each side drops the other after 26.5 to 33.5 rounds; one view again 7.3 to 9.5 rounds after the heal (bound: 10 + 20 × max(1, log10 n) = 44) |
| one worker is cut off until the others declare it dead, then reconnected | dropped after 11 to 12 rounds; back in one view 3.6 to 9.7 rounds after |
| 20 workers in two halves stay apart for 400 rounds, longer than records of dead workers are kept | one view again 4.3 to 5.2 rounds after the heal |
| three sides, one of them a single worker, kept apart until each drops the others | one view again 6.1 to 9.8 rounds after the heal |
| 30 workers, one in ten running its rounds 2, 4 or 8 times slower than the others and taking 25 ms per message, at 5% loss, for 300 rounds | none of the slow workers declared dead; 0 to 2 wrong suspicions of them |
| message load with 10, 50 and 150 workers | 2.0 to 2.1 messages sent per worker per round at every size |

`noxerve-sim` runs the same scenarios with 1,000 workers on every change and 5,000 nightly (`--members`; every worker holds the full list, so a simulation needs memory and time in proportion to the square of its workers). These runs use the state machine alone, with no frame limit. In NoXerve a full list travels in one frame of at most 1 MiB, so a group stops admitting workers once its list no longer fits ([protocol.md, section 9.2](protocol.md#92-membership)). Times are counted in rounds of 1 s. With seed 1:

| Metric | 1,000 workers | 5,000 workers | Limit |
|---|---|---|---|
| views converge after the last join, joins one every 20 ms | 21.5 rounds | 27.5 rounds | 20 per decimal digit of n: 60 and 74 |
| a crash: dropped by every worker after | 17.7 rounds | 22.2 rounds | the stated bound: 28 and 35 |
| a worker leaves: dropped by every worker after | 5.5 rounds | 6.4 rounds | `2 + 4 × ceil(log10 n)`: 14 and 18 |
| workers wrongly declared dead at 10% loss, 60 rounds | 0 | 0 | 0 |
| wrong suspicions at 10% loss, all refuted, per worker per round | 0.0057 | 0.0056 | – |
| messages per worker per round, steady / at 10% loss | 2.05 / 3.93 | 2.01 / 3.94 | 3 / 5 |
| bytes per worker per round, right after the joins | 4,724 | 4,788 | – |

The `partition` scenario of `noxerve-sim` splits the workers into halves by worker id, keeps them apart until each half has dropped the other and 30 rounds more, and heals; then it cuts off one worker alone the same way. With seed 1:

| Metric | 50 workers | 1,000 workers | Limit |
|---|---|---|---|
| halves drop each other after | 24.0 rounds | 86.5 rounds | – |
| messages per worker per round while apart | 2.38 | 2.46 | 3 |
| workers declared dead by their own half | 0 | 0 | 0 |
| one view again after the heal | 10.4 rounds | 26.2 rounds | `10 + 20 × max(1, log10 n)`: 44 and 70 |
| one worker alone: dropped by the others after | 12.0 rounds | 20.5 rounds | – |
| one worker alone: back in one view after the heal | 6.0 rounds | 26.0 rounds | 44 and 70 |

**Results on heterogeneous nodes and networks.** These tests run each scenario over four seeds, for 300 rounds, once with the defaults ("on") and once with `Config::uniform()` ("off"). A slow worker takes 5 to 10 times as long as the others to handle each message, and stalls for 0.5 to 2.5 s about every 10 s. Half of its stalls pause the whole process; the others stop only its message handling, so its rounds keep coming while answers wait. The three clusters have 1 ms of latency inside a cluster and 80 to 150 ms between clusters. Counts are for the whole run, over all workers.

| Scenario | Metric | On | Off |
|---|---|---|---|
| 48 workers in one cluster, one in eight slow | wrong suspicions of healthy workers | 0 | 0 |
| | wrong suspicions of slow workers | 0 to 6 | 0 to 3 |
| | workers wrongly declared dead | 0 | 0 |
| | messages per worker per round | 2.11 to 2.13 | 2.12 to 2.13 |
| | a crash: dropped by every worker after | 11.9 to 13.0 rounds | 11.5 to 13.5 rounds |
| 51 workers in three clusters, 2% loss | messages between clusters | 24% | 68% |
| | wrong suspicions | 0 to 2 | 0 |
| | workers wrongly declared dead | 0 | 0 |
| | messages per worker per round | 2.48 to 2.51 | 2.49 to 2.52 |
| | a crash: dropped inside its cluster, and in the other clusters, after | 10.8 to 12.4, 11.3 to 11.9 rounds | 11.6 to 14.1, 11.9 to 13.6 rounds |
| | a whole cluster of 17 fails: dropped by everyone after | 21.7 to 27.5 rounds (bound 50) | 15.3 to 18.8 rounds |
| 51 workers in three clusters, one in eight slow, 5% loss | wrong suspicions of healthy workers | 2 to 8 | 4 to 11 |
| | wrong suspicions of slow workers | 2 to 10 | 5 to 16 |
| | workers wrongly declared dead | 0 | 0 |
| | messages per worker per round | 3.04 to 3.17 | 3.09 to 3.17 |
| | messages between clusters | 22% | 68% |
| | a crash: dropped inside its cluster, and in the other clusters, after | 11.2 to 13.4, 12.5 to 13.6 rounds | 10.2 to 12.4, 10.5 to 12.1 rounds |

Slow workers are still suspected while they stall, and refute afterwards. That is correct, since they do not answer. Cluster awareness keeps three quarters of the probe traffic inside clusters. It costs a slower verdict when a whole cluster fails, because workers outside the cluster probe it only a quarter of the time.

`noxerve-sim` runs the same mix (three clusters, one worker in eight slow, 5% loss) with 1,000 workers on every change and 2,000 nightly, then crashes one worker and then all of cluster b, a third of the workers. A slow worker here stalls for 0.5 to 2.5 rounds about every 10 rounds. Times are counted in rounds. With seed 1:

| Metric | 1,000 on | 1,000 off | 2,000 on | 2,000 off | Limit (on) |
|---|---|---|---|---|---|
| views converge after the last join, joins one every 20 ms | 22.5 | 26 | 25 | 27.5 | 1.5 × that of membership: 90 and 100.5 |
| wrong suspicions of healthy workers per worker per round | 0.0005 | 0.0003 | 0.0005 | 0.0004 | 0.003 |
| wrong suspicions of slow workers per worker per round | 0.0009 | 0.0009 | 0.0006 | 0.0007 | – |
| wrong death verdicts, on running workers, slow ones included | 0 | 0 | 0 | 0 | 0 |
| messages per worker per round | 3.13 | 3.13 | 3.10 | 3.12 | 4 |
| messages between clusters | 21% | 67% | 21% | 67% | 30%: the share of probes sent to other clusters, 25%, + 5% |
| a crash: dropped inside its cluster, and in the other clusters, after | 18.9, 18.6 | 18.2, 19.2 | 22.0, 22.7 | 21.1, 20.5 | the stated bounds: 28 and 32 at 1,000; 34 and 38 at 2,000 |
| a whole cluster fails: each of its workers declared dead after | 42.1 | 26.3 | 51.9 | 29.4 | 71 at 1,000; 80 at 2,000 |
| a whole cluster fails: all of it dropped by everyone after | 55 | 49.5 | 73.5 | 57 | 83 at 1,000; 96 at 2,000 |

When hundreds of workers fail at once, spreading their verdicts to everyone takes longer than detecting them. It is limited by the gossip budget of 16 updates per message and by the full-list repairs, with or without cluster awareness. `noxerve-sim` therefore holds the last row to the bound for one cluster plus the spread of a verdict, `4 × ceil(log10 n)` rounds. The heterogeneous scenario simulates the cluster twice; `--skip-heterogeneous` leaves it out.

#### Failure detection under stress

Three scenarios push the failure detector further than the results above. They run with the defaults (`Config::default()`) and have one limit only: every healthy worker must drop a crashed worker within 300 rounds.

- **Starved observers.** One worker in ten is starved of CPU: it takes 50 times as long as the others to handle each message, and stalls for 2 to 6 rounds about every 5 rounds; half of its stalls pause the whole process.
- **Lossy and flapping links.** One worker in a hundred loses 80% of the messages sent to it. Another one in a hundred has a link that is down for 2 rounds and up for 3, over and over. All of them keep running, so every verdict against them is wrong.
- **A uniformly slowed cluster.** Every latency and every handling time is 10 times longer, and then 100 times (100 ms to 1 s one way), while every worker keeps its pace of one round per second.

Each scenario starts from a converged cluster (1 to 10 ms one way, 0.2 ms to handle a message), applies the stress for 100 rounds, and then crashes one healthy worker while the stress goes on. Times are counted in rounds after the crash; "every healthy worker" leaves out the starved, lossy and flapping workers, which hear less and drop it later. With seed 1:

| Scenario | Workers | Wrong suspicions of healthy workers, per worker per round | Healthy workers declared dead | Impaired workers declared dead | Messages per worker per round | Crash: first suspected | Crash: first declared dead | Crash: dropped by every healthy worker | Dissemination: first verdict to every healthy worker |
|---|---|---|---|---|---|---|---|---|---|
| starved observers | 1,000 | 0 | 0 | 11 of 93 | 2.57 | 2.5 | 13.9 | 28.8 | 14.9 |
| | 5,000 | 0 | 0 | 151 of 510 | 2.51 | 5.1 | 19.9 | 74.2 | 54.3 |
| lossy and flapping links | 1,000 | 0 | 0 | 1 of 20 | 2.23 | 3.3 | 14.9 | 20.0 | 5.1 |
| | 5,000 | 0 | 0 | 56 of 100 | 2.31 | 2.4 | 16.8 | 44.6 | 27.8 |
| slowed ×10 | 1,000 | 0 | 0 | – | 2.02 | 3.3 | 14.6 | 18.9 | 4.3 |
| | 5,000 | 0 | 0 | – | 2.00 | 2.9 | 17.0 | 23.1 | 6.1 |
| slowed ×100 | 1,000 | 0 | 0 | – | 2.24 | 6.5 | 18.4 | 25.5 | 7.1 |
| | 5,000 | 0 | 0 | – | 2.23 | 8.8 | 25.2 | 33.5 | 8.3 |

No healthy worker is wrongly suspected in any scenario. A uniform slowdown, even by 100 times, causes no wrong suspicion and hardly more messages: workers wait for answers in rounds and for verdicts in the others' progress, so a slower network only makes everything take more rounds. The cost falls on the impaired workers and on how fast a verdict spreads. Workers that keep running but are starved, lossy or flapping are sometimes declared dead: one in eight of the starved workers at 1,000 and three in ten at 5,000, and about half of the lossy and flapping ones at 5,000. With starved workers among the observers, the first verdict on a real crash comes after 14 to 20 rounds, as in the other scenarios, but it reaches every healthy worker only after 29 rounds at 1,000 and 74 at 5,000: a tenth of the workers pass gossip on late.

**Planned.**

- A membership wire form specified field by field, in place of the crate's serde form.
- Reports from callers that a worker did not answer (see "Failure handling" above) feeding membership as suspicions.

### The coordination ladder

Each kind of agreement uses the weakest form that is correct for it:

1. **computed**: placement, as in this document; no messages;
2. **coordination-free**: CRDTs, such as keyed state with `merge` (`map` today);
3. **leaderless quorum**: keyed state with `linearizable` (`register` today), and holds;
4. **leaderless consensus**: state kind `queue` (planned).

Rungs 1 and 2 keep working on any side of a partition. Rungs 3 and 4 need a reachable majority of their replicas; tolerating one failure takes at least three. See [zero-center.md](zero-center.md) and [replication.md](replication.md).

### Threat model

Placement is predictable by anyone who knows the salt. That is fine under NoXerve's fault model, in which workers crash and recover, and a Byzantine worker is detected, and is to be evicted (planned), rather than masked. Placement that an adversary cannot predict needs verifiable randomness, which NoXerve does not use. See [security.md](security.md).

## 4. Profiles, needs, weights and clusters

Nodes differ. Some have a GPU, more memory or a disk; some are at home and some in a data centre. Placement takes this into account without giving any node or worker a special role.

**A node declares facts**, its profile (planned: the host that runs on it states it; NoXerve does not read it from any file). In the form of a table:

```toml
weight = 2                    # relative capacity, default 1; 0 = take no placed work
cluster = "home"              # the cluster it belongs to: a home, a rack, a building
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

`prefer_cluster` then moves the nodes in a given cluster to the front, keeping the order within each part. Clusters are a preference (latency, traffic cost), never a condition for correctness.

```rust
use noxerve_placement::{place_on, prefer_cluster, GroupSalt, Needs, Profile};

let salt = GroupSalt::derive(b"lab");
let gpu_box = Profile {
    weight: 2,
    cluster: Some("home".into()),
    features: ["gpu".into()].into(),
    amounts: [("ram-mb".into(), 32_000)].into(),
};
let laptop = Profile {
    weight: 1,
    cluster: Some("home".into()),
    features: Default::default(),
    amounts: [("ram-mb".into(), 8_000)].into(),
};
let rented = Profile {
    weight: 1,
    cluster: Some("cloud".into()),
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
let cluster_of = |id| nodes.iter().find(|(n, _)| *n == id).and_then(|(_, p)| p.cluster.clone());
let ranked = prefer_cluster(ranked, "home", cluster_of);
```

This is built and tested: `equal_weights_match_plain_rendezvous`, `weights_shift_load_proportionally`, `needs_filter_nodes`, `same_cluster_first_keeps_order`. The manifest's `[needs]` is parsed by [`noxerve-pkg`](../crates/noxerve-pkg/src/lib.rs). Passing node profiles to NoXerve, so that it can choose nodes with `place_on`, is planned.

**The node's levels are a node fact too (planned, step 1 of the [roadmap](roadmap.md#the-move-to-the-webassembly-library)).** An API level is a version of NoXerve's WIT package, `noxerve:platform@1.L.0` for level L ([packages.md](packages.md#api-levels)). A member's record is to carry the range of levels its node's NoXerve can serve, next to its NoXerve version and the envelope versions it speaks. The level a service runs at is not the node's but the group's: each group runs at one level between its manifest's `min-level` and `target-level`, held in its serving record, and a fenced write raises it once every node that hosts the group can serve the new level. Placement keeps the filter above in step with that: it places a group's workers only on nodes that can serve the group's level, and a node that cannot is never chosen for it, so a rolling update of NoXerve never strands a worker. The levels are facts each node states, like its profile; no node decides them for another.

### Node roles (planned)

What a node does follows from its profile:

| Role | Runs workers | Holds replicated state | Uses services |
|---|---|---|---|
| **Full** | yes | yes | yes |
| **Stateless** | yes | no | yes |
| **Client only** | no | no | yes |

Placement already honours `weight = 0`: such a node is given no placed workers. A node's role is not configured: it follows from the facts its profile states, which are planned with node profiles. Profiles describe capacity, not authority: no profile gives a node a coordinating role.

### Planned: spreading replicas across clusters

Independent random replica sets are very likely to lose data when several nodes fail together (Copysets, 2013). The failure of a cluster fails every replica inside it at once, so replica placement will spread each key's replicas over the branches of the hierarchy, at every height a profile states (a rack, a power feed, a building), so that no cluster holds more replicas of a key than its fault bound allows ([foundations.md, section 15](foundations.md#15-faults)), as CRUSH does. Today `prefer_cluster` only orders a ranking; it does not spread.
