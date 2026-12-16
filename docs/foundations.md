# Foundations

Status: design, partly built. Each runtime primitive below says what exists in the code and which law tests exist. Parts marked (planned) are not built, and law tests listed as planned do not exist yet.

This document is for implementers of the protocol and the runtime library. It states the **runtime primitives**: the algebraic objects the protocol and the runtime library are built from, each with the laws it obeys and the test that checks each law. Services never use runtime primitives directly. They use the **service primitives** in [primitives.md](primitives.md), which are built from these.

The laws here are what make NoXerve's second [design principle](README.md#design-principles) hold: **parallel by default, coordinated only where correctness requires it.** Each law lets the runtime library change how an operation runs without changing its result; where no law allows a change, the runtime library does not make it.

## Terms

- **Law.** An equation that an operation satisfies for all inputs, such as associativity or idempotence. A service declares the laws of its functions, combiners and state; a runtime primitive states its own.
- **Licensed execution.** An execution that differs from one sequential execution of the program only by changes that its laws allow: regrouping, reordering, repeating, running parts at once or one after another, and moving parts to other workers.
- **Coordination.** An operation waits for, or agrees with, other workers before it takes effect.
- **Confluent.** Every licensed execution that completes gives the same result.
- **Monotone.** More input never retracts output: if S ⊆ T, then P(S) ⊆ P(T).
- **Invariant-confluent.** A set of operations is invariant-confluent for an invariant I when any two states that satisfy I, reached by running operations concurrently from a common state that satisfies I, merge into a state that satisfies I.
- **Threshold read.** A read that reveals only whether the state has passed a given point, such as "at least 3 replicas have acknowledged". A threshold read of a growing state never changes its answer once it is yes.
- **Exact read.** A read of the exact current value, such as "every replica has acknowledged" or "there are exactly 5 entries". Its answer can change as the state grows.

Notation: ⊕ is a combining operation and e its identity; ⊔ is the join of a lattice and ⊥ its least element; a ≤ b is the lattice order (a ⊔ b = b); f ∘ g is function composition; a · b runs a, then b; a ‖ b runs a and b at once.

## Laws and the freedoms they license

Each law licenses one thing the runtime library may do without changing a result. Without the law, the runtime library must do the slower thing in the last column.

| Law | Equation | The runtime library may | Without the law, it must |
|---|---|---|---|
| Associative | (a ⊕ b) ⊕ c = a ⊕ (b ⊕ c) | split the input anywhere, combine parts in any grouping, combine early near the data, batch | combine the parts one at a time, left to right |
| Identity | e ⊕ a = a = a ⊕ e | use empty or speculative parts, and drop them | use every part, and only real parts |
| Commutative | a ⊕ b = b ⊕ a | combine parts in the order they arrive | wait, and combine in a fixed order |
| Idempotent | a ⊕ a = a, or f ∘ f = f | retry, send a second copy when the first is slow, deliver at least once | run at most once, and let a failure reach the caller |
| Pure | the same input gives the same output, with no effect | recompute after a loss, run equal calls once, compute ahead | run once and keep the result |
| No hidden state (S1), with the laws above | the result does not depend on the worker | place, replicate and move freely | keep the work on one worker |
| Monotone, or invariant-confluent | S ⊆ T ⇒ P(S) ⊆ P(T) | skip coordination; release output early | coordinate, at the weakest correct rung of the [coordination ladder](zero-center.md#the-coordination-ladder) |
| Invertible | a ⊕ (−a) = e | retract a part; update a result incrementally | recompute from scratch |
| Sequence refines concurrency | a · b ≤ a ‖ b | run the parts of a scope one after another or at once | (always holds for scoped parts; nothing to declare) |

Two consequences matter throughout:

- **Associativity alone fixes the order of the parts.** It allows any grouping of a₁ ⊕ a₂ ⊕ … ⊕ aₙ, but not any order. A runtime library that combines replies from many workers as they arrive needs commutativity as well.
- **Idempotence is what makes at-least-once delivery equal exactly-once in effect.** A commutative monoid that is not idempotent, such as addition of integers, does not survive retries unless every update carries a unique id that the receiver takes once. A grow-only counter therefore keeps one count per replica and merges by taking the maximum of each, which is idempotent.

### The principle, stated formally

Let p be a service's program, L the laws declared for its operations, and I its declared invariants, including the semantics of its state kinds. Let Exec_L(p) be the set of executions obtained from one sequential execution of p by the rewrites that L licenses:

- regrouping associative combinations;
- inserting or dropping identity elements;
- permuting commutative combinations;
- repeating idempotent operations;
- running the parts of a scope one after another or at once (a · b ≤ a ‖ b);
- moving any part to another worker (placement transparency).

Principle 2 has four clauses:

1. **Confluence.** If every declared law holds, any two completed executions in Exec_L(p) give the same observable result, except for calls that fail by their deadline.
2. **Freedom.** The runtime library may choose any execution in Exec_L(p).
3. **Restraint.** The runtime library never chooses an execution outside Exec_L(p). This is guarantee G11 in [contract.md](contract.md); G3 is its case of repetition.
4. **Minimal coordination.** An operation coordinates only if the operations that may run concurrently with it are not invariant-confluent for I, and then at the lowest rung of the coordination ladder that keeps I.

Principle 1 says a service's results do not depend on its placement: who runs its work, where, how many and when. Principle 2 says they do not depend on its schedule: the order, grouping, repetition and degree of concurrency that its laws allow. Together, a service's results depend only on what it declares. Principle 1 also relies on principle 2: moving a worker, retrying a call on another worker and replicating state are each licensed by idempotence or by a merge law.

## When coordination is needed

Two theorems draw the line between work that needs no coordination and work that does.

- **Monotone programs need none.** A program has a consistent, coordination-free distributed implementation if and only if it is monotone (Hellerstein and Alvaro; proved by Ameloot, Neven and Van den Bussche). Consistent here means confluent: the same output for every order and batching of the input.
- **Invariant confluence is the exact condition.** A set of operations can run without coordination, stay available and converge while keeping an invariant I, if and only if it is invariant-confluent for I (Bailis et al.).

Invariant confluence depends on the operation and the invariant together:

| Invariant-confluent: no coordination | Not invariant-confluent: needs coordination |
|---|---|
| generating a unique id from the worker id and a local counter | choosing the next value of a sequence |
| incrementing a value that must stay above a lower bound | decrementing a value that must stay above a lower bound |
| inserting entries that refer to existing entries, when nothing is removed | keeping an exact count ("exactly n entries") |
| adding to a set | choosing one specific value that no other worker may choose |

The rungs of the [coordination ladder](zero-center.md#the-coordination-ladder) follow from these conditions:

| Rung | Algebraic condition | Runtime primitives | In NoXerve |
|---|---|---|---|
| 1. Computed | a pure function of shared inputs | [placement](#r5-placement), [fan-out tree](#r6-fan-out-tree) | placement, replica sets, broadcast trees, hold succession order |
| 2. Coordination-free | a join-semilattice merge; monotone; invariant-confluent | [merge](#r1-merge), [stamp order](#r3-stamp-order) | `map`, `log`, `blob`; `counter` and `set` (planned) |
| 3. Leaderless quorum | an overwrite whose reads must see the latest write; one holder per epoch | [quorum system](#r4-quorum-system), [stamp order](#r3-stamp-order), [effect keys](#r8-effect-keys) | `register`, `hold` |
| 4. Leaderless consensus | not invariant-confluent: a unique chosen value, a sequence, a bounded decrement | [agreed sequence](#r9-agreed-sequence-planned) | `lock`, `queue` (planned) |

A `register` sits on rung 3, not rung 2, because confluence says nothing about recency: replicas that merge agree eventually, but a linearizable register promises that a read returns the latest completed write.

**Threshold reads need no coordination; exact reads do.** On a state that only grows, "at least k have acknowledged" is a threshold read: once true, it stays true, so its answer does not depend on the schedule. "Every replica has acknowledged" or "exactly n entries" is an exact read: it needs a barrier, or an operation on rung 3 or 4. `log` compaction is such a step. Appends are joins and never wait, but choosing a cut reads every replica's marks, so compaction needs every replica of the set to answer (see [replication.md](replication.md#compaction)).

**A weaker interface moves an operation down the ladder.** When operations commute in the interface, an implementation exists in which they do not conflict (Clements et al.). So the interface should promise only what callers need: "some unique id" is coordination-free, while "the next id" exists only as a `queue` operation on rung 4. A function whose result is a set should say so in its type: an ordered list makes every caller's combination depend on the order.

## Runtime primitives

| | Runtime primitive | Object | Licenses | Status |
|---|---|---|---|---|
| R1 | [Merge](#r1-merge) | join-semilattice | gossip in any order, batching and repetition; skipping coordination | built |
| R2 | [Reduction](#r2-reduction-planned) | monoid homomorphism; scan | split anywhere, combine in a tree, in arrival order with commutativity | planned |
| R3 | [Stamp order](#r3-stamp-order) | total order on stamps and tags | a winner without messages; fencing | built |
| R4 | [Quorum system](#r4-quorum-system) | intersecting, attainable quorums | a leaderless linearizable register; one holder of the hold per epoch | built |
| R5 | [Placement](#r5-placement) | a pure function of the view; with load, a pure function of the caller's observations | agreement without messages; routing; balancing without a balancer; replica sets | built |
| R6 | [Fan-out tree](#r6-fan-out-tree) | a spanning tree computed per message | broadcast with no root and no negotiation | built as a state machine |
| R7 | [Scoped composition](#r7-scoped-composition-partly-planned) | parallel, sequence, first-of, otherwise over a tree of scopes | choosing the degree of concurrency; cancelling; deadlines | deadlines built; scopes planned |
| R8 | [Effect keys](#r8-effect-keys) | a set of keys taken once, with fencing | turning an effect into an idempotent one | built |
| R9 | [Agreed sequence](#r9-agreed-sequence-planned) | an order agreed by a majority | operations that are not invariant-confluent | planned |
| R10 | [Epoch counter](#r10-epoch-counter) | a monotone counter held by a quorum, whose increments are unique and ordered in real time | fencing with no clock; a new owner that every sink can tell from an old one | built |

Each runtime primitive gets one property test per law. The service primitives each is used by are in [primitives.md](primitives.md).

### R1. Merge

**Object.** A join-semilattice (S, ⊔, ⊥):

- a ⊔ (b ⊔ c) = (a ⊔ b) ⊔ c
- a ⊔ b = b ⊔ a
- a ⊔ a = a
- ⊥ ⊔ a = a

**Updates only grow the state.** A local update u never moves the state down: s ≤ u(s).

**Deltas.** For a replica's state s, a peer's state t and the peer's digest d(t), the delta Δ(s, d(t)) that the replica sends brings the peer up to the merge: t ⊔ Δ(s, d(t)) = t ⊔ s.

**Optimal deltas.** A state that is the join of parts none of which is a join of smaller ones (single map entries, single log entries, single chunks) has an optimal delta: Δ(a, b) is the set of a's parts that are not already at or below b. It obeys:

- Δ(a, b) ⊔ b = a ⊔ b
- Δ(a, a) = ⊥, and Δ(a, b) ≤ a
- minimality: every c with c ⊔ b = a ⊔ b satisfies Δ(a, b) ≤ c, and dropping any part of Δ(a, b) breaks the first law
- the inflation filter: merging δ into s returns exactly Δ(δ, s), the parts that strictly raised s; so a duplicate delivery returns ⊥, and only real changes are passed on
- the base: a delta whose parts depend on earlier ones (a `log` entry on its writer's earlier entries) takes effect only on a state that holds its base; a `map` delta has none and takes effect on any state

**Watches.** A watch is a read-only replica of a projection of the state: it applies deltas idempotently, so it tolerates at-least-once delivery, and its cursor, which names writes and never a replica's offsets, never goes back. The values the watch reports are not monotone: they may be overwritten or removed.

**Maps between lattices.** A read that is a monotone function of the state (a ≤ b ⇒ f(a) ≤ f(b)), such as a threshold read, gives answers that never go back.

**Licenses.** Delivering updates in any order, in any batches, any number of times and over any topology; repairing a replica by copying any other; serving a watch from any replica; and skipping coordination.

**In NoXerve.**

- `map`: per key, the entry with the larger tag (Lamport counter, then writer id, then incarnation) wins, and equal tags are broken by the larger value. Taking the maximum over a total order is a join, so the map is a semilattice. This holds only because the tag order does not depend on arrival; [R3](#r3-stamp-order) underpins R1.
- `log`: the state is a set of entries, merged by union. Readers fold it in (time, writer, sequence) order, which depends only on which entries are held.
- `blob`: the state is a set of chunks addressed by their hash, merged by union.

Code: [`map.rs`](../crates/noxerve-replication/src/map.rs), [`log.rs`](../crates/noxerve-replication/src/log.rs), [`blob.rs`](../crates/noxerve-replication/src/blob.rs).

**Tests today.** Watches: `a_map_watcher_ends_with_the_projection` and `a_log_watcher_ends_with_the_state` (proptest, a watcher that moves between replicas under loss, duplication, reordering and compaction) in [`replication/tests/watch.rs`](../crates/noxerve-replication/tests/watch.rs). `map`: `merge_is_commutative`, `merge_is_associative`, `merge_is_idempotent`, the delta law, and `replicas_converge_under_loss_and_reordering` (proptest). `log`: `replicas_converge_to_one_fold` (proptest). `blob`: a property test against a model and a deterministic simulation (see [replication.md](replication.md#blob-coordination-free)).

**Law tests.** [`replication/tests/laws.rs`](../crates/noxerve-replication/tests/laws.rs): for `map`, `log` and `blob`, merge is associative, commutative and idempotent, the empty state is its identity, it is the least upper bound, and updates are inflationary; a `map` or `log` delta for a peer's digest is that peer's full state; for `map` and `log`, the optimal delta laws above (`map_optimal_delta_joined_with_its_base_is_the_join`, `map_optimal_delta_is_minimal`, `map_merge_reports_exactly_the_inflated_entries`, `map_delta_needs_no_base`, and the same for `log`, with `log_delta_is_folded_only_on_its_base`); the `log` fold does not depend on insertion order; a `blob` store does not depend on the order chunks arrived in, and a blob's id is determined by its bytes alone. [`membership/tests/laws.rs`](../crates/noxerve-membership/tests/laws.rs): the member list does not depend on the order of updates.

### R2. Reduction (planned)

**Object.** A monoid (M, ⊕, e), and a homomorphism h from lists to M:

- h(x ++ y) = h(x) ⊕ h(y)
- h([]) = e

Every such h is a map followed by a reduction: h = reduce⊕ ∘ map f. If ⊕ is associative, a reduction over any tree shape equals the left fold. If ⊕ is also commutative, the parts may be combined in any order.

**Scan.** scan(x)ᵢ = x₁ ⊕ x₂ ⊕ … ⊕ xᵢ, for every prefix. Any associative ⊕ allows a scan with O(n) work and O(log n) depth, so a runtime library that offers reduction offers scan for the same laws. Scan computes offsets, running totals and packing.

**Shape the intermediate value as a monoid.** A mean is not associative, but the pair (sum, count) is a commutative monoid, and the mean is computed from it at the end. Some functions are not homomorphisms at all: the longest sorted prefix of a list is not determined by the longest sorted prefixes of its two halves.

**Licenses.** Splitting the input anywhere, combining in a tree, batching and combining near the data; with commutativity, combining in arrival order.

**In NoXerve.** Not built. Gather and reduce (planned, [primitives.md](primitives.md#reduce-and-scan-planned)) need it.

**Tests planned.** Generic checks shared by the runtime library and the SDK: the monoid laws; h(x ++ y) = h(x) ⊕ h(y) at random split points; every random tree shape equals the left fold; scan equals the sequential prefixes.

### R3. Stamp order

**Object.** Total orders on stamps and tags:

- a `Stamp` (epoch, sequence), ordered by epoch, then sequence;
- a register tag (stamp, writer, incarnation, operation): the writer's incarnation names one start of its process ([protocol.md, section 2.5](protocol.md#25-incarnation)), and its operations are numbered within it;
- a `map` tag (counter, writer, incarnation), and a `log` entry's key (counter, writer, sequence), where the counter is the writer's Lamport clock: it rises by one at each write and takes in the largest counter the writer merged. No wall clock enters any of them.

**Laws.**

- Each order is total, and does not depend on when or where a stamp or tag was seen.
- **Growth per issuer.** Each tag a worker issues is larger than every tag it issued or merged before.
- **Causally later writes win.** A `map` write made after its writer merged another write of the same key has a larger tag, so every replica keeps it, whatever the order of delivery.
- **One write per tag.** Two register writes never share a tag, even with equal stamps: from two writers, the writer differs; from one writer, the incarnation or the operation does, also after a restart without stable storage. Two `map` writes never share a tag either: within one incarnation the counter grows, and incarnations differ. So the largest tag picks one value, whatever order the replies come in.
- **Fencing.** A sink accepts a token t only if t ≥ m, where m is the largest token it has accepted.
- **Maximum is a merge.** max over a total order is associative, commutative and idempotent: a semilattice, which [R1](#r1-merge) uses.
- **The freshest of several replies does not depend on their order**: freshest(π(replies)) = freshest(replies) for every reordering π.

**Licenses.** A deterministic winner without messages; a `log` order that does not depend on arrival; fencing at sinks.

Code: [`lib.rs`](../crates/noxerve-replication/src/lib.rs) (`Stamp`, `freshest`), [`lamport.rs`](../crates/noxerve-replication/src/lamport.rs), [`map.rs`](../crates/noxerve-replication/src/map.rs), [`log.rs`](../crates/noxerve-replication/src/log.rs).

**Tests today.** `ticks_after_observing_are_larger`, `old_owner_is_fenced_by_epoch`, `read_picks_latest_stamp`, `a_write_after_a_merge_wins_whatever_the_counts`, `a_restarted_writer_never_reuses_a_tag` (unit tests).

**Law tests.** [`replication/tests/laws.rs`](../crates/noxerve-replication/tests/laws.rs): stamp order is a strict total order, consistent with epochs; `register_tags_order_by_stamp_then_writer_incarnation_and_op`; a Lamport clock is monotone (`lamport_counters_grow_strictly`); under runs of writes, deliveries and restarts that forget everything, `map` tags are unique per writer and incarnation (`map_tags_are_unique_per_writer_and_incarnation`) and causally later writes win (`map_causally_later_writes_win`); `freshest` picks the largest stamp and does not depend on the order of its replies (ties are broken by stamp, then writer, then value).

### R4. Quorum system

**Object.** n replicas, write quorums of size w and read quorums of size r.

- **Intersection.** Two write quorums share a replica: 2w > n. A read quorum and a write quorum share a replica: r + w > n.
- **Attainability.** Every quorum can be formed: n ≥ 1, 1 ≤ w ≤ n and 1 ≤ r ≤ n.

**Licenses.** A leaderless linearizable register; at most one holder of the hold per epoch; progress with any quorum. With majorities, an operation completes while at most ⌊(n − 1) / 2⌋ replicas are down.

Code: `Quorum` in [`lib.rs`](../crates/noxerve-replication/src/lib.rs), [`register.rs`](../crates/noxerve-replication/src/register.rs), [`hold.rs`](../crates/noxerve-replication/src/hold.rs).

**Tests today.** `quorums_must_overlap` (unit); a linearizability check of `register` histories in a deterministic simulation; a property test of a hold voter; a model and a simulation bus in which each hold epoch has one holder (see [replication.md](replication.md#how-it-is-tested)).

**Law tests.** [`replication/tests/laws.rs`](../crates/noxerve-replication/tests/laws.rs): any two quorums intersect, checked over every pair of subsets for n ≤ 9; every quorum can be formed (a configuration with `w > n` or `r > n` is refused, and `majority(0)` is refused); `majority(n)` is the smallest valid quorum.

### R5. Placement

**Object.** A pure function place(salt, domain, V, key, k) that returns a ranked list of min(k, |E|) distinct members, where E is the set of members of the view V whose profile meets the service's needs.

**Laws.**

- **Deterministic.** The same inputs give the same list, on every worker.
- **Independent of the view's order.** place(salt, domain, π(V), key, k) = place(salt, domain, V, key, k) for every reordering π.
- **Distinct.** No member appears twice.
- **Minimal disruption.** Writing place(V) with the other arguments fixed, for a member m ∉ V: place(V ∪ {m}) ⊆ place(V) ∪ {m}. For a member m of V that is not in place(V): place(V ∖ {m}) = place(V). A join or a leave moves only the keys that member wins or loses.
- **Needs.** Only members that meet the needs are chosen.
- **Weights.** Over many keys, each member's share of first places is proportional to its weight.

**With load.** Choosing the worker for one call adds the caller's own observations: its calls in flight to each worker, f, and a peak-EWMA latency. Two functions do it.

- bounded(ranked, f, c) returns the first m of a key's full ranking with f(m) < ⌈c × (Σf + 1) / n⌉, for a load bound c ≥ 1 (rendezvous hashing with bounded loads).
- two_choices(V, local, cost, rng) draws two members of V, adds the caller's own worker when the call may run there, and returns the one with the lowest (f + 1) × latency (the power of two choices).

Their laws:

- **Affinity under equal load.** If f is the same for every member, bounded(ranked, f, c) = ranked[0], and the retry order is the ranking itself.
- **Bounded.** After any sequence of assignments by bounded, every member that took one holds at most ⌈c × mean⌉, the mean over the final loads.
- **Within the view.** two_choices returns a member of V, and nothing when V is empty.
- **Deterministic.** The same ranking and loads give the same bounded choice; the same members, observations and seed give the same sequence of two_choices.

**Licenses.** Agreement without messages among workers that share a view; routing; replica sets; hold succession; deciding locally whether a key is this worker's. Workers with different views may disagree for a moment, so results that depend on placement are fenced by the view's epoch (guarantee G5). With load: each caller balances its own calls, with no balancer and no coordination, and moves a call to another worker only as placement transparency allows (principle 1); it chooses which worker runs a call, never how many (G3).

Code: `place`, `place_on`, `prefer_site` in [`noxerve-placement`](../crates/noxerve-placement/src/lib.rs); `bounded`, `bounded_order`, `two_choices` and `Loads` in [`balance.rs`](../crates/noxerve-placement/src/balance.rs); `succession` in [`hold.rs`](../crates/noxerve-replication/src/hold.rs). See [placement.md](placement.md#choosing-by-load).

**Tests today.** `deterministic_and_distinct`, `removing_a_worker_only_moves_its_keys`, `needs_filter_nodes`, `weights_shift_load_proportionally` (unit tests, the last statistical).

**Law tests.** [`placement/tests/laws.rs`](../crates/noxerve-placement/tests/laws.rs): `place` is a pure function of the view, returns k distinct members and a prefix of the full ranking; removing a member moves only its keys, and adding one moves only the keys it wins; `place_on` does not depend on the order of nodes, respects needs, returns distinct nodes (k of them when k nodes are eligible), and adding a node only inserts it. With load: `bounded_loads_with_equal_load_is_the_first_rank`, `bounded_loads_never_exceeds_the_bound`, `bounded_loads_is_deterministic`, `two_choices_picks_only_members_of_the_view` and `two_choices_is_deterministic_for_a_seed`. The runtime library's own test, [`runtime/tests/laws.rs`](../crates/noxerve-runtime/tests/laws.rs), checks that balancing never runs a `once` call twice.

### R6. Fan-out tree

**Object.** A function tree(salt, V, sender, seq, f) that every member computes for a broadcast message, without a message.

**Laws.**

- **Exactly once.** The tree covers V ∪ {sender}, and every member appears in it exactly once.
- **Rooted at the sender.** The sender is the root, even when it is outside V.
- **Bounded fan-out.** No member has more than f children.
- **Shallow.** The depth d is the smallest with 1 + f + … + f^d ≥ n.
- **Agreement.** Members with the same view compute the same tree.
- **At most once.** Each member's set of delivered (sender, sequence) pairs only grows, so each member delivers each message at most once.

**Licenses.** Broadcast with no master, no fixed root and no negotiation; forwarding load spread evenly over the members; duplicates absorbed by the receiver.

Code: [`fanout.rs`](../crates/noxerve-placement/src/fanout.rs), built as a sans-IO state machine; the runtime library does not use it yet, and its `broadcast` sends directly to every member.

**Tests today.** `trees_cover_everyone_once_within_bounds` and `every_member_computes_the_same_tree` (proptest), load tests, and the simulation in [`fanout_sim.rs`](../crates/noxerve-placement/tests/fanout_sim.rs).

**Law tests.** [`placement/tests/laws.rs`](../crates/noxerve-placement/tests/laws.rs): each live member appears exactly once and has at most f children; the depth is at most ⌈log_f n⌉ (with sites, the bound `depth_bound` gives); the tree is deterministic for a view and a message; the relay delivers each message at most once.

#### The tree

Each message gets its own tree:

1. **Rank.** Every member other than the sender gets a rendezvous score for the message, keyed by the group's salt, the sender and the message key (the sender's sequence number). Members are sorted by score, highest first; the sender goes first.
2. **Lay out.** The sorted list is read as an implicit `f`-ary heap: the member at position `i` forwards to the members at positions `f·i + 1` to `f·i + f`.

Why this layout:

- **Exactly once.** Every position except 0 has exactly one parent, so every member of the view is reached exactly once, and the root is the sender.
- **Depth.** A heap is as shallow as a tree with fan-out `f` can be: 1,000 members at fan-out 8 are 4 hops deep.
- **Even load.** The scores change with every message, so each member is an inner node of about one tree in `f`, at a random place, with no tree to build or repair by negotiation. Over 10,000 messages from one sender to 200 members at fan-out 8, every member but the sender forwarded between 0.92 and 1.08 times the mean; with the sender changing from message to message, between 0.91 and 1.07 times the mean. The tests require 15%.
- **Cost.** A plan made once per view hashes every member; each message then costs one keyed hash and a sort, `O(n log n)`. One tree over 1,000 members takes about 750,000 instructions ([counted in CI](#how-performance-is-checked)). Trees are cached per view epoch, sender and sequence number.
- **Small groups.** A group of at most `f + 1` members gets a star: the sender sends to every member directly.

**Sites.** When members carry sites, the highest-ranked member of each site becomes its *head* for the message. The heads form a small tree of their own, rooted at the sender, with fan-out `ceil(f / 2)`; each head then roots a heap over the rest of its site, using the slots it has left. A message crosses between sites once per site other than the sender's, the least possible, and every law above still holds. The depth is at most the depth of the heads' tree, plus one, plus the depth of a heap over the largest site. The head of a site changes with the message, so the cross-site work rotates through the site.

#### Repair

Each member runs a `Relay`, a state machine that sends the messages it returns and reads no clock. The caller calls its `tick` at a pace of its choosing, a tick carrying no value, and every wait is a count of those ticks; the defaults suit a tick every 25 ms. The tree is the fast path; gossip is the safety net.

- **Push.** A member that receives a message for the first time delivers it and forwards it to its children, however the message reached it, so a member that was repaired repairs its subtree too.
- **Gaps.** Sequence numbers are per sender. A member that receives message 9 before message 8 waits 3 ticks for the tree, then pulls 8 from its parent in 8's tree.
- **Checks.** 3 ticks after delivering a message, a member sends its digest (the highest sequence number it has delivered, per sender) to its children in that message's tree, and 6 ticks after, to its grandchildren. A child that a lost copy missed learns of the message from its parent; a member whose parent crashed learns of it from its grandparent. Either pulls it from whoever told it.
- **Gossip.** For 10 digests after it last delivered something new, a member also sends its digest to one random member every 4 ticks. This finds what both a parent and a grandparent missed, and the last message of a burst, which no gap reveals.
- **Pulls.** A pull goes first to the member that revealed the message, then to the parent in the tree, then to random members. It moves on when the member asked is reported unreachable or leaves the view, or after 5 ticks without an answer, at most 10 times, after which the message is reported lost.
- **View changes.** When membership removes a member, every member recomputes trees on the new view, and a pull waiting on the removed member is sent again at once, to the parent in the new tree.

A parent crashes before forwarding; the grandparent's check repairs the subtree:

```mermaid
sequenceDiagram
    participant G as Grandparent
    participant P as Parent
    participant X as Member
    participant C as Children of X
    G->>P: data (sender S, seq 7)
    Note over P: crashes before forwarding
    Note over G: 6 ticks later
    G->>X: digest: S up to 7
    X->>G: pull S 7
    G->>X: data (S, 7)
    X->>C: data (S, 7): first delivery, so X forwards
```

Members forward with their own view. While two members hold different views, they may compute different trees for the same message; the result is duplicates or gaps, which the repair absorbs.

Delivery is eventual and unordered: members deliver a message at different times, and one sender's messages may arrive out of order. A member that both its parent and its grandparent fail to reach depends on gossip, so it receives the message with high probability, not certainty, unless a later message from the same sender reveals the gap. A message that no reachable member holds any more is reported lost.

#### Measured

A deterministic simulation ([`fanout_sim.rs`](../crates/noxerve-placement/tests/fanout_sim.rs)) sends one broadcast to 1,000 members. Each message takes 1 to 20 ms, and 5% of messages are lost. Each member's uplink sends one message at a time: a copy of the 64 KiB payload takes 524 µs (1 Gbit/s), a control message 1 µs. 5% of the members crash at random times in the first 40 ms of the broadcast. Each member ticks its relay every 25 ms, at a phase of its own. The same broadcast also goes out as direct sends (one copy from the sender to every member), with the same repair. Medians over 20 seeds, with the range:

| | Tree, fan-out 8 | Direct sends |
|---|---|---|
| half of the live members have it | 45 ms (37 to 54) | 235 ms (232 to 241) |
| 90% have it | 130 ms (104 to 171) | 421 ms (404 to 430) |
| 99% have it | 229 ms (198 to 367) | 532 ms (515 to 551) |
| every live member has it | 516 ms (379 to 686) | 656 ms (559 to 983) |
| copies of the payload sent | 1,071 (1,050 to 1,112) | 1,395 (1,384 to 1,419) |
| copies sent by the sender | 9 (8 to 14) | 1,025 (1,021 to 1,039) |
| duplicate copies received | 19 (8 to 53) | 334 (315 to 350) |
| pulls | 121 (80 to 173) | 419 (404 to 438) |
| digests (checks and gossip) | 11,386 | 10,499 |

Every live member received the message in every run. Without loss or crashes, the tree reaches all 1,000 members in 64 ms with exactly 999 copies and no repair traffic; direct sends take 531 ms, because the last copy leaves the sender's uplink 999 × 524 µs after the first; meanwhile gossip tells the members still waiting, and 419 of them pull their copy from members that already have it. Along the tree, the sender sends 8 copies instead of 999, and no member sends more than 8 per message plus the pulls it answers.

The cost of the safety net is control messages: about 11 digests per member per broadcast, each holding a sender id and a sequence number per sender it lists, which is under 1% of the bytes of the payload copies here. Gossip runs for a fixed number of digests after the last new delivery, at one digest every 4 ticks whatever the message rate; checks cost about two digests per member per message, merged per recipient while they wait. The tail ("every live member") is set by gossip, which repairs the members that both their parent and grandparent failed to reach.

`noxerve-sim` runs the same broadcast with 1,000 members on every change and 5,000 nightly (seed 1); membership drops the crashed members 25 membership rounds after they crash, and each member ticks its relay every 25 ms. It counts hops, copies, and relay rounds, the relay's digest interval of 4 ticks (100 ms), and it checks the tree's laws over 10,000 messages from random senders:

| | 1,000 members | 5,000 members | Limit |
|---|---|---|---|
| deepest tree, fan-out 8 | 4 hops | 5 hops | the heap's depth: 4 and 5 |
| deepest tree with three sites | 4 hops | 5 hops | `depth_bound`: 5 and 6 |
| copies forwarded per member, busiest / idlest over the mean | 1.08 / 0.92 | 1.10 / 0.89 | 1.2 / 0.8 |
| crossings between sites beyond one per other site | 0 | 0 | 0 |
| 5% loss, 5% crashed: live members reached | 950 of 950 | 4,750 of 4,750 | all |
| 99% have it, tree / direct sends | 2.23 / 5.28 rounds | 3.02 / 11.08 rounds | tree below direct |
| every live member has it, tree / direct sends | 5.55 / 6.66 rounds | 7.52 / 15.73 rounds | – |
| copies of the payload per member | 1.05 | 1.09 | 1.5 |
| copies sent by the sender | 8 | 9 | 50 |
| without faults: copies of the payload | 999 | 4,999 | one per member |
| without faults: every member has it | 0.72 rounds | 0.90 rounds | – |

### R7. Scoped composition (partly planned)

**Object.** Four combinators over a tree of scopes, with the laws in [composition laws](#composition-laws):

| Combinator | Meaning |
|---|---|
| f \| g | parallel: f and g run at once, and both publish their results |
| f >x> g | sequence: for each result x that f publishes, a new g runs with it |
| f <x< g | first-of: f runs with x bound to the first result of g; the rest of g is cancelled |
| f ; g | otherwise: g runs only if f ends without publishing a result |

**Scope laws.**

- **Deadlines only shrink down the tree.** A child's deadline is min(its parent's deadline, its own). Deadlines with min form a meet-semilattice, so the order in which limits are applied does not matter.
- **No part outlives its scope.** A scope ends only when all its children have ended.
- **An error cancels the rest.** An unhandled error in one child cancels its siblings and is raised in the scope.
- **Sequence refines concurrency.** a · b ≤ a ‖ b: running the children one after another is always a correct way to run them at once.

**Licenses.** Choosing the degree of concurrency, from one child at a time to all at once, from capacity; cancelling the losers of a first-of; carrying errors and deadlines; bounding run time by work and span (see [composition laws](#composition-laws)).

**In NoXerve.** Built: every call has a deadline, and the time left travels with each forwarded hop ([architecture.md](architecture.md#how-a-call-travels)). Planned: the scope object, first-of and otherwise.

**Tests today.** Deadline behaviour, through integration tests only.

**Law tests.** [`replication/tests/laws.rs`](../crates/noxerve-replication/tests/laws.rs) checks a pure model of the deadline law (the meet is `min`, a semilattice) and that no child outlives its scope. Planned, once a scope exists: an error cancelling its siblings; the laws of the four combinators as observational tests; every sequential run of a scope being among its concurrent results.

### R8. Effect keys

**Object.** A set of keys that a sink has taken. Applying an operation under a key twice is the same as applying it once:

apply(apply(s, (k, op)), (k, op)) = apply(s, (k, op))

Combined with fencing ([R3](#r3-stamp-order)): a sink refuses a token smaller than the largest it has accepted.

**Licenses.** Turning an effect that is not idempotent into one that is, so that retries, second copies and a hold's handover to a new holder are safe.

**In NoXerve.** `SinkFence::accept(epoch, id)` in [`hold.rs`](../crates/noxerve-replication/src/hold.rs): a receiver takes each effect id at most once and refuses epochs older than the newest it has seen. `SinkFence::raise(epoch)` refuses older epochs from then on without taking an effect; a new holder of the hold raises the fence of a sink before it reads from it.

**Tests today.** `the_sink_takes_each_effect_once_and_fences_old_tokens` (unit test).

**Law tests.** [`replication/tests/laws.rs`](../crates/noxerve-replication/tests/laws.rs): a `SinkFence` takes each key at most once, refuses stale tokens and is idempotent under duplicate delivery; a `register` write repeated with the same stamp and value is accepted again and answers as it did the first time. A retry after a newer write is still refused as stale ([protocol.md, section 13](protocol.md#13-open-questions)).

### R9. Agreed sequence (planned)

**Object.** One total order of operations, agreed by a majority of replicas (consensus).

**Licenses.** The operations that are not invariant-confluent: choosing a unique value, issuing sequential ids, decrementing under a bound. It is the top rung of the ladder and the most expensive.

**In NoXerve.** Planned, for `lock` and `queue` (see [replication.md](replication.md#planned)).

**Tests planned.** Linearizability of `queue` histories; uniqueness of `lock` grants; tokens that only grow.

### R10. Epoch counter

**Object.** A monotone counter kept by a replica set with intersecting read and write quorums ([R4](#r4-quorum-system)). Its values are epochs `(number, maker, incarnation)`, ordered lexicographically ([R3](#r3-stamp-order)), where the maker is the worker that made the epoch and the incarnation names that worker's start. Three operations: `read`, `increment`, and `advance_if(expected)`, a compare-and-set that moves the counter to a new epoch of its caller only if it holds `expected`. Every change of value is a round of single-value Paxos whose ballot is an epoch, and a new value is the round's own ballot; a read returns the epoch accepted under the largest ballot, as an ABD read does ([protocol.md, section 7.8](protocol.md#78-epochs-version-0-provisional)).

**Laws.** With fewer than a quorum of replicas without their state at once:

1. **Monotone.** A replica's accepted ballot and promise never decrease, restarts included, and neither does the counter's value.
2. **Unique.** No two completed increments return the same epoch.
3. **Ordered in real time.** An increment that completes before another starts returns a smaller epoch, with a smaller number.
4. **Reads see completed increments.** A read that starts after an increment completed returns that epoch or a larger one.
5. **Quorum only.** Only a side of a partition that holds a quorum of the replicas completes an increment or a read. Epochs made on different sides at different times are still ordered, so a sink that took the larger refuses the smaller.
6. **Recovery before answers.** A replica that restarts with its stored state goes on at once. One that lost its state answers nothing but `recovering` until it has read enough other replicas that every quorum includes one of them, and then holds every epoch completed before its recovery started. It holds that epoch as adopted, not accepted, until it accepts one itself, and an operation does not count an adopted epoch toward a write quorum. The replicas it read record the recovery and name it in their replies, so an operation drops an answer whose state was lost.

A compare-and-set swaps only when the counter holds the expected epoch, and at most one swaps from a given epoch; one that ends in a conflict may or may not take effect, as an increment would.

**Licenses.** Fencing with no clock: a sink that has taken an epoch refuses every smaller one, so a new owner is told apart from an old one by an order every worker shares, not by a timeout. In NoXerve, each `register` key has an epoch counter on its replica set: a worker that finds the key's replica set changed increments it before its operation, and the epoch number fences the key's operations.

**In NoXerve.** [`epoch.rs`](../crates/noxerve-replication/src/epoch.rs): `EpochReplica`, `EpochClient`, `EpochOp`, `Recovery`; the runtime library's use for registers is in [`replicas.rs`](../crates/noxerve-runtime/src/replicas.rs).

**Tests today.** Unit tests in `epoch.rs`, among them `an_answer_lost_in_a_recovery_does_not_count`, `a_passed_round_does_not_swap` and `an_adopted_epoch_does_not_count_as_held`.

**Law tests.** [`replication/tests/laws.rs`](../crates/noxerve-replication/tests/laws.rs), over seeded runs of three replicas and three clients on a network that loses, duplicates and reorders messages, with restarts that keep or lose state, and partitions: `epoch_replicas_are_monotone` (1), `epoch_increments_are_unique` (2), `epoch_increments_are_ordered_in_real_time` (3), `epoch_reads_see_completed_increments` (4, with the compare-and-set's rules), `epoch_needs_a_quorum` (5), `epoch_recovery_reads_a_quorum_first` (6). `epoch_runs_cover_recovery_and_compare_and_set` checks that the runs reach recoveries, swaps and mismatches.

## Composition laws

The combinators of [R7](#r7-scoped-composition-partly-planned) obey these laws, where 0 is the expression that publishes nothing and ends:

- f | g = g | f
- (f | g) | h = f | (g | h)
- f | 0 = f
- (f >x> g) >y> h = f >x> (g >y> h), if x does not occur in h
- 0 >x> f = 0
- (f | g) >x> h = (f >x> h) | (g >x> h)
- (f <x< g) | h = (f | h) <x< g, if x does not occur in h
- (f <x< g) >y> h = (f >y> h) <x< g, if x does not occur in h
- (f ; g) ; h = f ; (g ; h)

Two equations do **not** hold, and they matter most:

- f | f ≠ f: running a call twice publishes twice.
- f >x> (g | h) ≠ (f >x> g) | (f >x> h): the right side runs f twice.

Both say the same thing: a rewrite that duplicates or merges calls is sound only for calls declared idempotent or read-only. This is why S2 asks services to declare which calls are not idempotent, and why G3 and G11 forbid the runtime library from repeating anything else.

**Sequence and concurrency.** Sequential composition · and concurrent composition ‖ satisfy the exchange law (a ‖ b) · (c ‖ d) ≤ (a · c) ‖ (b · d), where ≤ means "every behaviour of the left is a behaviour of the right". With the empty program as the unit of both, it gives a · b ≤ a ‖ b. The runtime library may therefore run a scope's children with any degree of concurrency it chooses. The inequality runs one way only: turning "do a, wait, then do b" into two independent lanes adds behaviours, and is correct only when nothing in b depends on a.

**Pipelines need no service primitive of their own.** With stateless stages, any composition of pipelines and farms (pools of identical stages) can be rewritten into one normal form: a farm around a sequential composition of the stages. So a pool and sequential composition generate the stateless part, and a pipeline is a pattern. Separate stages pay off only when they hold state, are pinned to data or hardware, or are dominated by communication. A stage may emit zero or more outputs for each input, as f >x> g allows.

**Series-parallel work.** Computations whose concurrency lives in scopes form series-parallel graphs. For them, a randomized work-stealing scheduler on P workers runs in expected time T₁/P + O(T∞), where T₁ is the total work and T∞ the longest chain of dependent steps.

**Reads that cannot see absence.** Monotone flow of information, with reads that never observe that something is missing, gives results independent of the schedule. A stream handler that polls whether a channel is empty, or a scope that reads how many children are still running, breaks this: its result depends on timing.

## Cost laws

The laws above say what the runtime library may do. The cost laws say what it is worth, and why principle 2 promises no speed-up:

- **Fixed work.** With a serial fraction σ, the speed-up on p workers is 1 / (σ + (1 − σ) / p), never more than 1/σ.
- **Scaled work.** If the work grows with the number of workers, the scaled speed-up is σ + (1 − σ)p.
- **Contention and coherency.** Throughput on p workers is C(p) = p / (1 + σ(p − 1) + κp(p − 1)), where κ is the cost of keeping workers coherent with each other. It peaks at p* = √((1 − σ) / κ) and falls beyond it.
- **In-flight work.** L = λW: the work in flight is the arrival rate times the time each item spends. It sizes a pool's concurrency and a stream's buffers.
- **The tail of a wait for all.** If each of n parts is slow with probability q, independently, a wait for all of them is slow with probability 1 − (1 − q)ⁿ. With q = 1% and n = 100, that is 63%: each part's 99th percentile becomes the request's 37th.
- **Two choices.** When n calls go to n workers, each to one worker drawn at random, the busiest holds about ln n / ln ln n of them; when each goes to the less loaded of two drawn at random, the busiest holds about ln ln n / ln 2. Most of the gain comes from the second choice; more choices add little.

What they mean for NoXerve:

- **Every wait says how many answers it needs and by when.** A wait for all runs at the pace of the slowest part. Waiting for the first answer, or for at least k, and cancelling the rest, cuts the tail. A second copy sent after the 95th percentile of the expected time costs about 5% more load, and is licensed only for idempotent functions.
- **Fan-out goes through a tree.** Direct sends serialize on the sender's uplink: in the [measurement above](#measured), 1,000 members are reached in 65 ms through the tree and 522 ms by direct sends.
- **Each caller balances with two choices, and keys with a bound.** A second random choice is what removes the long queues, so a caller needs no global view of load: the calls it has in flight and the latency it measures are enough (see [placement.md](placement.md#choosing-by-load) for the measurements). Bounded loads keeps every worker within c times the mean at the price of moving a key's calls only while its worker is overloaded.
- **All-to-all updates carry the κ term.** State in which every member's update must reach every other member, such as a large room, grows its coordination cost with p², so it is split into shards as it grows. Replies that are independent of each other add no κ term.

## How the laws are tested

The tests follow the tiers.

- **Runtime primitives get law tests:** one property test per law, small and fast enough to run on every change. Each runtime primitive above lists its law tests; they are in `tests/laws.rs` in the replication, placement and membership crates. A shared module of generic checks (planned) provides the semigroup, monoid, commutative monoid, semilattice, homomorphism, tree-reduction and scan checks, and the SDK's law declarations call the same checks, so runtime and service laws are checked by one implementation.
- **Runtime primitives also get deterministic simulations** under reordering, duplication, loss, crashes and pauses. They exist today for membership, `register`, `hold`, the epoch counter, `blob` and the fan-out tree (see [replication.md](replication.md#how-it-is-tested)).
- **The epoch counter is model checked.** The `noxerve-check` crate runs three real epoch counter replicas and two or three clients with Stateright, with lost requests and replies, duplicates, restarts that keep the stored state, and a replica that loses its state and recovers. It checks the counter's laws on the history of every run, that no replica's ballot goes down, that a replica without its state answers nothing, and that a recovered replica holds every completed epoch. Every order of every request is explored for an increment against a read and a compare-and-set against a read (about 50,000 states each), and longer runs are explored by random walks (5 million states each): five operations of two clients with three faults, and two compare-and-sets racing three reads of a third client while replicas lose their state twice. A nightly run explores every order for an increment against a read with one fault, and a compare-and-set against an increment (about 5 million states each), and 300 million states of random walks. Two planted bugs are found: an operation that counts an answer whose state a recovery lost, and a replica that answers from nothing after losing its state. A third, an operation that counts an epoch a replica adopted in a recovery as held, breaks the laws on a fixed history of the model, and the random walks over three clients find it.
- **The `hold` runtime primitive is model checked.** The `noxerve-check` crate explores every schedule of the real hold voters and candidates with Stateright, within bounds: 3 voters, 2 candidates and a few rounds. A round is a step of the model in which every candidate may tick once, in any order; no member reads it. A shared budget of faults is spent on lost, duplicated and postponed messages, a candidate that stalls through a round, a voter that wrongly declares a live candidate dead, a candidate wrongly told that it is suspected, and a crash: a voter that restarts from what it stored, or a candidate that starts again in a new incarnation. The model checks the three epoch properties: each epoch has one holder, epochs grow from holder to holder, and the sink never takes an older epoch after a newer one. Once calm (faults end, and every voter learns the truth about every candidate), it also checks that some candidate comes to have the hold, and that no holder is superseded unless a voter declared it dead. It does not ask that two holders never overlap: a holder that has not yet learned of a newer epoch still holds in its own eyes, and the sink's fence stops its effects. Every change checks a budget of 3 faults (about 460,000 states); a nightly run checks 4 (about 4.3 million).
- **The `hold`, `register` and epoch counter runtime primitives run together on a seeded simulation bus.** One seed drives real hold voters and candidates and real `register` replicas and clients through loss, duplication, reordering, delays, partitions in one or both directions, paused members, crashes with restarts from stored state, and a pace of hold rounds that each client changes at random, from 5 to 200 ms. Membership's verdicts come from an oracle that is also wrong during the faults: it declares live clients dead and takes it back, and tells clients they are suspected. After the fault phase, a majority of the servers heal, and the run must then make progress: a holder within 5 s; no holder granted the hold after healing loses it unless it gives it up; and every register operation complete. Every run checks the hold's epoch properties and that every effect is sent while its sender has the hold, measures the share of time in which some candidate has the hold, and reports how long two holders overlapped in real time and how many effects the sink's fence refused: a metric, not a failure. It checks the register's history for linearizability. A seed gives the same event log, byte for byte, every time. The bus also checks that no register tag is ever stored with two values. Its clients also read, increment and compare-and-set an epoch counter on the servers, some of which lose their counter state in a crash and recover; every run checks the counter's laws on its history and that every recovery holds every epoch completed before it, and once healed, every counter operation must complete. Every change runs 64 fixed seeds and every seed that once failed; a nightly run sweeps 200,000 new seeds.
- **Service primitives get refusal tests and simulations** (planned): tests that the SDK and `cargo noxerve pack` refuse code that relies on a law it was not given, and simulations of services under every arrival order of small gathers, duplicated delivery of idempotent calls, a crash at every await point, forced second copies, and deadlines. See [primitives.md](primitives.md#declaring-laws).
- **The checks are themselves checked** (planned): a combiner declared commutative that is not, and an increment declared idempotent, must each be caught, the first by a law test and the second by a simulation within a fixed number of seeds.

The law tests found four behaviours that broke a law stated here: duplicate nodes from `place_on` (R5), a repeated `register` write answered as stale (R8), `freshest` depending on the order of replies (R3), and quorums that could not be formed (R4). Each was fixed, and its law test now passes. Changing the code on purpose to break merge commutativity, quorum intersection, minimal disruption in placement or the sink fence's memory makes the matching law tests fail. The hold checks are checked the same way: a planted bug, where a voter that never granted the holder's epoch refuses its confirm and the holder stops at once, is found by the model with a single fault and by the simulation bus on about one seed in seventeen; and a voter that answers a grant before it stores it makes the model find two holders of one epoch.

## How performance is checked

Performance is checked by counting, never by timing. A count is the same on every run, so CI can hold it to a tight limit; timings on shared machines vary too much from run to run for that.

- **Scale simulations.** [`noxerve-sim`](../crates/noxerve-sim/src/main.rs) simulates a deployment of nodes and a group of members in one process, in virtual time. One seed drives every scenario, and the same seed gives the same report, byte for byte. Results are counted in protocol periods, relay rounds, hops, messages, keys and service times, never in seconds of the machine that runs the simulation. Most results have a limit taken from a law or a bound stated in these documents, such as ⌈c × mean⌉ for bounded loads, the depth of a heap for a broadcast tree, or the crash-detection bound of membership, and a result beyond its limit fails CI. The others are baselines, reported without a limit: failure detection under stress is one. Every change runs 1,000 members and 1,000 nodes; a nightly run, 5,000 members (2,000 for the heterogeneous scenario) and 10,000 nodes. The results are in [placement.md](placement.md) and, for broadcast trees, [above](#measured).

  | Group | What it measures |
  |---|---|
  | `placement` | how evenly keys spread, and how many move when one node leaves, when 1% join, and when a tenth are replaced; weights and needs |
  | `routing` | load-aware routing in one group of 16 workers: a hot key, a slow worker, keys spread evenly |
  | `balance` | bounded loads and two choices over the whole group |
  | `fanout` | the depth of broadcast trees and how evenly they spread forwarding, with and without sites; delivery by the relays under loss and crashes |
  | `relays` | the choice of relays for members that others cannot reach directly |
  | `membership` | joins, a crash, loss |
  | `heterogeneous` | slow members, three distant sites, a whole site failing |
  | `stress-starved`, `stress-lossy`, `stress-slowed` | the failure detector with starved observers, with lossy and flapping links, and in a uniformly slowed cluster |

- **Benchmarks.** [`noxerve-bench`](../crates/noxerve-bench/src/lib.rs) counts the instructions each hot path executes, under Valgrind's Callgrind (with Gungraun). Only the operation is counted, not its setup. A nightly run compares every count with [`baseline.json`](../crates/noxerve-bench/baseline.json) and fails if one is more than 5% above it. Counts depend on the compiler, so the benchmarks are built with the Rust release named in `crates/noxerve-bench/rust-version`. A new release, or an intended change to a hot path, comes with a new baseline: every run uploads its counts as one (`bench-baseline.json`). The baseline is a file in the repository, so a change that moves it shows in review, and the check needs no outside service and no write access to the repository. A count can also move when a change elsewhere alters how the compiler inlines the code it counts, so a failed comparison is a reason to look, not yet a verdict.

  | Benchmark | Instructions |
  |---|---|
  | `place` 3 replicas of 100 / 1,000 / 10,000 members | 158,477 / 1,746,183 / 19,196,347 |
  | the full ranking of 1,000 members | 1,756,153 |
  | `place_on` 3 of 1,000 nodes, weighted, with needs | 3,322,689 |
  | bounded loads over a ranking of 1,000 | 18,427 |
  | one broadcast tree over 1,000 members, fan-out 8 | 746,214 |
  | NoxDataType encode / decode of a record with 1 KiB of bytes | 88,044 / 273,715 |
  | `map` merge of a delta of 2,000 entries into 10,000 | 25,975,467 |
  | `map` delta between two replicas of 10,000 entries that differ in 100, exactly / from a digest | 19,274,829 / 34,338,944 |
  | `register` write / read / compare-and-set, to completion with three replicas | 7,633 / 4,153 / 8,311 |
  | call frame encode / decode | 86,960 / 274,022 |
  | reply frame encode / decode | 3,746 / 10,479 |

  Counts are for Rust 1.100.1 on x86-64 Linux.

## References

- G. M. Amdahl. Validity of the single processor approach to achieving large scale computing capabilities. AFIPS Spring Joint Computer Conference, 1967.
- J. L. Gustafson. Reevaluating Amdahl's law. CACM 31(5), 1988.
- J. D. C. Little. A proof for the queuing formula L = λW. Operations Research 9(3), 1961.
- J. Gibbons. The third homomorphism theorem. Journal of Functional Programming 6(4), 1996.
- G. E. Blelloch. Prefix sums and their applications. In Synthesis of Parallel Algorithms, 1993.
- J. M. Hellerstein, P. Alvaro. Keeping CALM: when distributed consistency is easy. CACM 63(9), 2020.
- T. J. Ameloot, F. Neven, J. Van den Bussche. Relational transducers for declarative networking. JACM 60(2), 2013.
- M. Shapiro, N. Preguiça, C. Baquero, M. Zawirski. Conflict-free replicated data types. SSS 2011.
- P. Bailis, A. Fekete, M. J. Franklin, A. Ghodsi, J. M. Hellerstein, I. Stoica. Coordination avoidance in database systems. PVLDB 8(3), 2014.
- L. Kuper, A. Turon, N. R. Krishnaswami, R. R. Newton. Freeze after writing: quasi-deterministic parallel programming with LVars. POPL 2014.
- A. T. Clements, M. F. Kaashoek, N. Zeldovich, R. T. Morris, E. Kohler. The scalable commutativity rule: designing scalable software for multicore processors. SOSP 2013.
- D. Kitchin, W. R. Cook, J. Misra. A language for task orchestration and its semantic properties. CONCUR 2006.
- C. A. R. Hoare, B. Möller, G. Struth, I. Wehrman. Concurrent Kleene algebra and its foundations. JLAP 80(6), 2011.
- M. Aldinucci, M. Danelutto. Stream parallel skeleton optimization. PDCS 1999.
- R. D. Blumofe, C. E. Leiserson. Scheduling multithreaded computations by work stealing. JACM 46(5), 1999.
- N. J. Gunther. A general theory of computational scalability based on rational functions. arXiv:0808.1431, 2008.
- J. Dean, L. A. Barroso. The tail at scale. CACM 56(2), 2013.
- Y. Azar, A. Z. Broder, A. R. Karlin, E. Upfal. Balanced allocations. SIAM Journal on Computing 29(1), 1999.
- M. Mitzenmacher. The power of two choices in randomized load balancing. IEEE TPDS 12(10), 2001.
- V. Mirrokni, M. Thorup, M. Zadimoghaddam. Consistent hashing with bounded loads. SODA 2018.
- K. P. Birman, M. Hayden, O. Ozkasap, Z. Xiao, M. Budiu, Y. Minsky. Bimodal multicast. ACM TOCS 17(2), 1999.
- J. Leitão, J. Pereira, L. Rodrigues. Epidemic broadcast trees. SRDS 2007.
