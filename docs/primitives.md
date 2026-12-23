# Service primitives and patterns

Status: partly built; see the Status column.

This document is for service developers. The workers of a service cooperate through two kinds of building block:

- **Service primitives** are what the SDK and the platform interfaces (`noxerve:platform`) give a service. Each is built only from the runtime primitives in [foundations.md](foundations.md), asks the service for the laws it relies on, and refuses code that would break a [service rule](contract.md#the-contract).
- **Patterns** are compositions of service primitives. They add no mechanism. The SDK offers common ones, and a service that needs something else composes its own from the same service primitives.

None of them has a center. Where a service primitive needs agreement, it uses the weakest rung of the [coordination ladder](zero-center.md#the-coordination-ladder) that is correct. Which platform interfaces a hosted service may import, in user mode or kernel mode, is a separate matter, described in [architecture.md](architecture.md#kernel-mode-and-user-mode).

Every service primitive and pattern is described the same way:

- **Use it when**: the situation it fits.
- **Limits**: what it does not do, and what it costs.
- **Laws it asks of you**: what the service must declare, and keep true, to use it.
- **What the runtime library may do**: the freedoms those laws give, by [principle 2](README.md#design-principles).
- **Rules it enforces**: the service rules (S1 to S10 in [contract.md](contract.md#the-contract)) that it makes hard or impossible to break.
- **Built from**: the runtime primitives under it.
- **Today**: what exists.

| Group | Service primitives | Status |
|---|---|---|
| [Declaring laws](#declaring-laws) | function laws, combiner laws, ordered and unordered results | built: `[laws]` in the manifest, combiner laws with generated tests, compile-time refusals, effect keys; stream laws planned |
| [Talking](#talking) | [call](#call), [stream](#stream), [event](#event) | calls to a named worker, by key, by load and to all built between processes, as four operations; one call with a target, streams and service events planned |
| [Doing several things at once](#doing-several-things-at-once) | [task group](#task-group), [gather](#gather), [reduce and scan](#reduce-and-scan) | `broadcast` to every other worker built; task groups (`scope`), gathers (`Gather`) and `reduce` with law-typed combiners built in the Rust SDK, whose parts run one after another; running parts at once, cancellation, scan and gathers along a fan-out tree planned |
| [Keeping state](#keeping-state) | [state](#state) | keyed state as the kinds `map` (`merge`) and `register` (`linearizable`), and `blob`, run by the runtime library; `log` built as a state machine; other kinds and custom kinds planned |
| [Choosing and acting alone](#choosing-and-acting-alone) | [select](#select), [hold](#hold), [queue](#queue-planned), [fenced effects](#fenced-effects) | select built: placement by key in the runtime library, and counts, shares and scopes as a runtime primitive; holds built, with certificates, for program workers and hosted components; the certified and the plain sink fence built; queue planned |
| [Growing](#growing) | [workers](#workers-planned) | planned |
| [Patterns](#patterns) | [pool](#pool), [room](#room), [scatter-gather](#scatter-gather), [pipeline](#pipeline) | planned |

## Declaring laws

Every operation a service writes states the laws it obeys. Each law lets the runtime library change how the operation runs without changing its result (see [foundations.md](foundations.md#laws-and-the-freedoms-they-license)). A law that is declared and false is a bug in the service (rule S8).

**Function laws.** Every exported function states exactly one law:

| Law | Means | The runtime library may |
|---|---|---|
| `read-only` | the function changes nothing; it is also idempotent | retry it, and send a second copy when the first is slow |
| `idempotent` | running it twice has the same effect as running it once | retry it, and send a second copy when the first is slow |
| `once` | it must not run twice | run it at most once; with an effect key, retry it |

A `once` function may name one of its parameters as its **effect key**. The runtime library on the callee's side then takes each key once ([R8](foundations.md#r8-effect-keys)), so callers may retry it: the first copy to claim the key runs the function, and every other copy, on any worker, answers with that run's outcome, while the key's record is kept (guarantee G12). Records are collected by counted calls, never by time: a record stays until every call tree that used it is 1,024 calls behind on the worker where it began.

- **No default.** `cargo noxerve pack` refuses an exported function without a law and a law for a function the WIT does not have; with `--previous`, it refuses a version whose laws are weaker than its predecessor's (`idempotent` to `once`) without a new major version, which rule S7 requires ([packages.md](packages.md#evolution)).
- **The callee's law decides.** The runtime library repeats a call only if the law of the function being called allows it, whatever the caller asks; the `idempotent` flag of the call frame is only a hint ([protocol.md, section 9.3](protocol.md#93-calls-and-their-routing)).
- A function's law is part of its **call hints** ([roadmap.md](roadmap.md)), next to `destructive`, which shells use to ask before a call. `destructive` is not a law: a delete is destructive and yet idempotent.

**Combiner laws.** A combiner states its laws as Rust traits: `Associative`, `Commutative` and `Identity`, which make up `Monoid`, `CommutativeMonoid` and `Lattice`. The SDK provides combiners whose laws hold by construction (`Max`, `Min`, `Sum`, `SetUnion`, `MapUnion`, products and pointwise maps). A struct whose fields are all lattices is a lattice, so `#[derive(Lattice)]` (planned) needs no proof. A hand-written combiner states its laws in an attribute that also generates their law tests; without `tested_by` samples, it does not compile, so a declaration cannot exist without its test.

**Order and repetition in types.** Results that arrive in any order are typed as unordered (`Gather<T, Unordered>`); streams that may deliver an item more than once will be typed as such (planned). A reduction is offered only for the laws the type needs (see [reduce and scan](#reduce-and-scan)).

**What will not compile, or not pack:**

1. a call without a deadline;
2. a retry or a second copy of a `once` function without an effect key;
3. a reduction over unordered results with a combiner that is not declared commutative;
4. a fold over a stream that may repeat items, with a combiner that is not idempotent and items without keys;
5. a read-modify-write on state that merges;
6. a task that outlives its task group;
7. a write to a fenced sink without a hold's epoch;
8. a law declaration without `tested_by` samples for its tests;
9. any way to name a node: the SDK has no type for one (G1).

Cases 1, 2, 3, 5, 6, 8 and 9 do not compile today, each checked by a test; case 4 waits for streams, and case 7 for a token type per declared hold in the SDK. A function's law is declared in the manifest:

```toml
[laws]
"example:notes/notes@0.1.0#get" = "read-only"
"example:notes/notes@0.1.0#put" = "idempotent"
"example:pay/billing@1.0.0#charge" = { law = "once", effect-key = "order-id" }
"example:pay/billing@1.0.0#refund" = "once"
```

and the Rust SDK turns each law into the type of the function's handle:

```rust
GET.call_key(&key, args).within(ms(50)).hedge_after(ms(20)).send()?;  // read-only
PUT.call_any(args).within(ms(200)).retry(3).send()?;                    // idempotent
CHARGE.call_key(&order_id, order).within(s(2)).retry(3).send()?;      // once, with an effect key
REFUND.call_key(&order_id, order).within(s(2)).send()?;               // once: no .retry()
let total: Sum<u64> = COUNT.broadcast(args).within(ms(300)).send().at_least(2)?.map(..).reduce();

#[noxerve::laws(associative, commutative, identity = Mean::default(), tested_by = means)]
struct Mean { sum: i64, count: u64 }   // a monoid; the mean itself is not
```

See [sdk.md](sdk.md#declaring-laws) for the full API and the errors each refused case gives.

## Talking

### Call

- **Use it when:** one party asks a service for a result, or for an effect.
- **Limits:** a call that fails by its deadline may or may not have taken effect; the reply is one value, none, or a [stream](#stream).
- **Laws it asks of you:** the law of the function called: `read-only`, `idempotent` or `once`.
- **What the runtime library may do:** pick the worker that answers, by key and by load; retry a `read-only` or `idempotent` call on another worker, or send it a second copy when the first is slow; retry a `once` call that has an effect key. Balancing picks which worker runs a call, never how many.
- **Rules it enforces:** S3, because the deadline is a required argument, and a callee inherits the smaller of its caller's remaining time and its own (not yet for a hosted component, see Today); S2, because retries and second copies exist only where the law allows; S4, because a target names a worker only as [select](#select) returned it, tagged with its view epoch (planned), and a missing worker is an ordinary error.
- **Built from:** [placement](foundations.md#r5-placement) for routing, [task groups](foundations.md#r7-task-groups-partly-planned) for deadlines, [effect keys](foundations.md#r8-effect-keys), [tag order](foundations.md#r3-tag-order) for the view epoch.
- **Target.** Every call names its target, which the runtime library evaluates on the caller's view within the call's [scope](concepts.md#scopes):

  | Target | Goes to |
  |---|---|
  | `worker(w)` | the worker `w`, which [select](#select) returned |
  | `key(k)` | the first worker that placement ranks for `k`, or the next in rank while that one is overloaded as the caller sees it (bounded loads) |
  | `any` | the cheaper of two workers drawn for the call and its attempt, by calls in flight and latency (two choices) |
  | `all` | every worker of the group, as a [gather](#gather) |

- **Today:** one call with a target is planned; the runtime library offers the four targets as four operations: `Worker::call(worker, ...)`, `Worker::call_key(key, ...)`, `Worker::call_any(...)` and `Worker::broadcast(...)`, and `peer.call`, `peer.call-key`, `peer.call-any` and `peer.broadcast` in `noxerve:platform/peer` for a hosted component, which the SDK offers as `F.call(worker, args)`, `F.call_key(key, args)`, `F.call_any(args)` and `F.broadcast(args)`. A client's call goes to the worker it is linked to, and a call with a key is forwarded once to the worker placement ranks first. Calls are typed by WIT and carry [NoxDataType](datatype.md) values, so callables and sessions travel as arguments and results. Every call has a deadline, and the time left travels with each hop. A hosted component's call to another worker is the exception. The host ends it by its own deadline of 10 seconds, and the SDK checks a shorter deadline only before each attempt and when the reply arrives, so such a call may wait the full 10 seconds however short its own deadline, and guarantee G4 does not yet hold for it ([sdk.md](sdk.md#calls)). A call to a `read-only` or `idempotent` function is retried on another worker; a `once` call goes to one worker. Many calls share one connection. See [architecture.md](architecture.md#how-a-call-travels).
- **Terms:** *function*, *target*, *reply*, *session* (a call target with state of its own, a WIT `resource`), *callable* (a function passed as a value).

### Stream

- **Use it when:** a result arrives in parts, or never ends: logs, query rows, sensor readings.
- **Limits:** one direction per stream; flow control applies, so a slow reader slows the writer.
- **Laws it asks of you:** a handler of a stream that may deliver an item more than once must be idempotent, or take items with keys.
- **What the runtime library may do:** deliver at least once where the handler allows it.
- **Rules it enforces:** S3 and S6: a stream lives in a [task group](#task-group), and ending or cancelling the task group stops the producer.
- **Built from:** [task groups](foundations.md#r7-task-groups-partly-planned) (sequence and cancellation), [tag order](foundations.md#r3-tag-order) (a sequence number per sender).
- **Today:** planned: WASI 0.3 streams in WIT, carried on their own stream of the link. Items are ordered, the stream ends with a final status, and a handler may emit zero or more items for each item it reads.
- **Terms:** *stream*, *yield* (sending one part).

### Event

- **Use it when:** a worker announces something and does not wait for anyone: a change, a membership update.
- **Limits:** no reply; delivery is best effort. A subscriber that must not miss a change watches [state](#state) instead.
- **Laws it asks of you:** none.
- **What the runtime library may do:** deliver along a [fan-out tree](foundations.md#r6-fan-out-tree), in any order across senders.
- **Rules it enforces:** S6: nothing that must survive a lost worker travels only in an event. A subscription to changes of state is not an event but a watch: a stream over state, with a cursor and resume.
- **Built from:** [fan-out tree](foundations.md#r6-fan-out-tree).
- **Today:** the runtime library reports membership events (joined, updated, left, view changed) to the program that embeds it. Events of a service are planned: an export that a host calls, or a callback that a program worker registers; events from one sender arrive in order.
- **Terms:** *event*, *subscription*.

## Doing several things at once

### Task group

- **Use it when:** a call does several things at once: calls several workers, runs several tasks, or reads a stream while it writes another.
- **Limits:** a task group ends by its deadline; work that must outlive the call goes to [state](#state).
- **Laws it asks of you:** none of its own; each part keeps the laws of what it calls.
- **What the runtime library may do:** run the parts one at a time, all at once, or anything between, chosen from capacity, since running parts one after another is always a correct way to run them at once.
- **Rules it enforces:** S3 and S6: every part ends by the task group's deadline, which is the smaller of the caller's remaining time and its own; no part outlives the task group, which a lifetime enforces in Rust; an error in one part cancels the others and is raised in the task group.
- **Built from:** [task groups](foundations.md#r7-task-groups-partly-planned).
- **Today:** the Rust SDK's `scope`, a task group in which no part outlives it and every part ends by its deadline. Its parts run one after another for now; running them at once, and cancelling the others on an error, are planned.
- **Terms:** *task group*, *part*.

### Gather

- **Use it when:** a call needs the answers of several calls: one per shard, one per replica, or one from every worker of the group.
- **Limits:** a wait for every answer runs at the pace of the slowest; with many parts, a few slow ones set its time (see [cost laws](foundations.md#cost-laws)).
- **Laws it asks of you:** none to collect; a law of the combiner to [reduce](#reduce-and-scan) the answers.
- **What the runtime library may do:** cancel the calls whose answers are no longer needed; send the parts along a [fan-out tree](foundations.md#r6-fan-out-tree) to a large group.
- **Rules it enforces:** S3: every wait names how many answers it needs (`all`, `first`, `at_least(k)`) and ends by the deadline. Answers are typed as unordered (`Gather<T, Unordered>`), since they arrive in any order.
- **Built from:** [task groups](foundations.md#r7-task-groups-partly-planned) (first-of and cancellation), [fan-out tree](foundations.md#r6-fan-out-tree).
- **Today:** `broadcast` (`peer.broadcast` for a component), a call to the target `all`, sends a call to every other worker directly and collects their replies. In the Rust SDK, a broadcast and a task group (`scope`) both return a `Gather`. Sending along a fan-out tree is planned.
- **Terms:** *gather*.

### Reduce and scan

- **Use it when:** many parts combine into one result (reduce), or into every running total (scan): counts, sums, top results, sketches, offsets.
- **Limits:** the combiner must have the laws below; shape the value as one that does. A mean is not associative, but the pair (sum, count) is, and the mean is computed from it at the end.
- **Laws it asks of you:**

  | The parts | The combiner must be |
  |---|---|
  | in a fixed order | a monoid: associative, with an identity |
  | in any order (unordered results) | a commutative monoid |
  | possibly repeated | a lattice (also idempotent), or the parts carry keys |
  | scan | a monoid |

- **What the runtime library may do:** split the input anywhere, combine in a tree, batch, and combine near the data; with a commutative combiner, combine parts as they arrive.
- **Rules it enforces:** S8: a reduction exists only for a combiner whose type declares the laws it needs, and the declaration comes with its law tests.
- **Built from:** [reduction](foundations.md#r2-reduction-planned), [merge](foundations.md#r1-merge).
- **Today:** `Gather::reduce` in the Rust SDK, on the caller, one part after another, for a combiner whose type declares the laws the parts' order needs ([sdk.md](sdk.md#task-groups-and-gathers)). Scan, and reduction as a runtime primitive that combines in a tree or near the data, are planned.
- **Terms:** *combiner*, *identity*.

## Keeping state

### State

- **Use it when:** workers must see the same data.
- **Limits:** each kind has the cost of its rung of the ladder: keyed state with `merge` keeps one of two concurrent writes to a key; a `log` is compacted only while every replica of its set answers; keyed state with `linearizable` needs a majority of its replicas up. In the runtime library today, every worker keeps a full copy of every `map`, so a map is bounded by one worker's memory; anti-entropy compares each worker's copies with one random worker every 2 seconds; a worker outside a key's replica set reads from each replica in turn, waiting up to 1 second for each, then answers from its own copy; a `register` operation fails with `timeout` after a fixed 5 seconds.
- **Laws it asks of you:** the kind declares them. A custom kind (planned) is a type that implements `Lattice`.
- **What the runtime library may do:** on coordination-free kinds, apply each update on any replica, in any order, any number of times, with no agreement; place replicas where placement says.
- **Rules it enforces:** S1, because only declared state exists; and the coordination-free kinds accept only merges (`put` of a whole value, `add`, `insert`, `append`), with no read-modify-write. A read-modify-write exists only as a compare-and-set of `linearizable` keyed state (built for program workers; planned for hosted components) or under a [hold](#hold).
- **Built from:** [merge](foundations.md#r1-merge), [tag order](foundations.md#r3-tag-order), [quorum system](foundations.md#r4-quorum-system), [placement](foundations.md#r5-placement), [epoch counter](foundations.md#r10-epoch-counter); [agreed sequence](foundations.md#r9-agreed-sequence-planned) for `queue` (planned).
- **Today:** declared in the manifest and opened by name; values may hold callables; no owner, no leader.

  | Kind | Rung | Accepts | Status |
  |---|---|---|---|
  | keyed state, `merge` | 2: coordination-free | `put` of a whole value, `remove`; per key, the write made from the newer register value wins, then the write with the larger tag | run by the runtime library as the kind `map`; writes that name the register value they were made from built in the replication crate |
  | `log` | 2: coordination-free | `append` to the writer's own log; compaction below a cut chosen by a hold's holder | built as a state machine |
  | `blob` | 2: coordination-free | `put` of an immutable object addressed by its hash, streamed in chunks; pins | run by the runtime library (not yet in the WIT) |
  | `counter`, `set` | 2: coordination-free | increments; additions and removals | planned |
  | keyed state, `linearizable` | 3: leaderless quorum | linearizable `get` and `put` | run by the runtime library as the kind `register`; a key's replica set is pinned at its first use and does not move yet, so the key stays unavailable once a majority of those workers is gone for good ([foundations.md, section 15](foundations.md#15-faults)) |
  | `queue` | 4: leaderless consensus | see [queue](#queue-planned) | planned |

  Keyed state is planned as one kind that declares `merge` or `linearizable`; today these are the kinds `map` and `register`. See [replication.md](replication.md) for how each kind works.
- **Watch:** `watch(prefix, cursor)` on keyed state with `merge` is a stream of the changes to the keys under a prefix: a read-only replica of that part of the state, kept by the watcher and served by a replica the runtime library picks. Delivery is at least once and applied idempotently, so a change is reported once, a removal always arrives as `Removed`, and intermediate values may be coalesced away. Batches marked `synced` mean the watch holds everything its serving replica held. The cursor names writes, not a replica, so the watch resumes from any replica, or from a stored cursor, without loss. The cursor never goes back; the values it reports may be overwritten or removed. A `log` watch, built as a state machine, reports each writer's entries in sequence and a `Reset` with the snapshot when its cursor falls below a compaction cut. A watch is part of this service primitive, built from the runtime primitives [merge](foundations.md#r1-merge) (optimal deltas and the inflation filter) and [placement](foundations.md#r5-placement). Today in the runtime library (`Store::watch`) for a `map`; watches for hosted components, of `linearizable` keyed state, and with handlers that receive net changes are planned. See [replication.md](replication.md#watching-state).
- **Derived state (planned):** a service declares a result to keep over its state, as a query: its inputs, a pipeline of operators (filters, images, folds and groups; counts and sums; joins), and the key its result is placed by. It never names a worker: the runtime library splits the result into blocks by that key, places each block, and keeps it from the state's changes. Each query is labelled by its result. A **monotone** result (a set of rows, a maximum, a group of entries) only grows, so it is kept from deltas delivered at least once, on any replica, with no coordination, and a threshold read of it, once true, stays true. A **linear** result (a count, a sum) is kept from signed changes derived where the state is held, and can go down when entries are removed or overwritten. The SDK refuses a monotone stage after a linear one, and a split of a query that does not split. Built from the runtime primitives [change group](foundations.md#r12-change-group) and [query](foundations.md#r13-query), which exist as pure code, and from [placement](foundations.md#r5-placement) and [holds](#hold). See [replication.md](replication.md#queries-and-derived-state).
- **Typed, labelled (planned):** a state declaration can name a WIT record type as its schema and a validator function that runs before each write commits; and each record can carry an access label, checked against the caller's credential on every read. The runtime library checks types and labels, never what records mean.
- **Terms:** *state kind*, *keyed state*, *replica*, *tag* (the ordered name of one write), *watch*, *cursor*, *query*, *derived state*, *block*.

## Choosing and acting alone

### Select

- **Use it when:** workers must agree on a choice that tolerates brief disagreement (which replicas hold a value, which share of the workers takes part) and the inputs are already shared; or a caller must pick the worker for one call, where load matters and agreement does not. Never use it to decide who acts alone, such as who runs a job; that takes a [hold](#hold).
- **What it chooses:** for a key, at a scope, a count of the ranked workers: `N(n)`, the first `n`; an **exact share**, the first `ceil(p · n)` of the `n` workers in scope, within a minimum and a maximum; or a **sampled share**, in which each worker decides alone, with no view, whether it is in, with chance `p` per unit of weight. The scope is a radius around the caller (its node, the smallest cluster that holds `k` workers, a cluster of a declared radius, or the whole group), or a key's home cluster at a radius; the same ranking serves every scope.
- **Limits:** workers agree only while they share the same view and the same hierarchy; during a change, two workers may briefly choose differently, so the result names both epochs and is fenced by them. An exact share needs that agreement; a sampled share does not, but its size varies around `p · n`. A choice by load is each caller's own and may differ between callers: it serves speed, never correctness.
- **Laws it asks of you:** none.
- **What the runtime library may do:** compute it locally, with no message.
- **Rules it enforces:** S4: `place(key, k)` returns workers, together with the view epoch (planned), and there is no "am I the leader?" query. Acting alone needs a [hold](#hold).
- **Built from:** [placement](foundations.md#r5-placement) (the ranking and its cuts), [hierarchy](foundations.md#r11-hierarchy) (scopes and homes), [tag order](foundations.md#r3-tag-order).
- **Today:** select with every count, scope and order is built and law-tested as a runtime primitive in the placement crate (`Ranking::select`), and specified in [protocol.md, section 6.12](protocol.md#612-select) (see [placement.md](placement.md#select-counts-shares-and-scopes)); the runtime library and the SDK do not use it yet (planned), and choose by rendezvous hashing over the view: `place(key, k)` in the runtime library and the SDK, `group.place(key, k)` for a hosted component. Deterministic; stable, because when one worker joins or leaves only the keys it wins or loses move. The runtime library ranks its view unweighted and blind to needs and clusters. Weights and needs (`place_on`) and clusters (`prefer_cluster`) are built in the placement crate only. For one call, the runtime library adds load, from what the caller observes: bounded loads for a key, which keeps the first in rank unless it is overloaded, and two choices without one. See [placement.md](placement.md#choosing-by-load).
- **Terms:** *key*, *salt* (derived from the group's seed, so groups with different seeds choose differently), *domain* (the service, so different services choose independently), *count*, *exact share*, *sampled share*, *scope*, *home*.

### Hold

- **Use it when:** exactly one worker may act at a time: run a job that must run once, compact a log, talk to a device that allows one client, take exclusive access to a resource.
- **Limits:** a round of the hold's epoch counter per change of holder; needs a majority of its replicas up. A hold scoped to a cluster is lost with that cluster. It orders its holders by epoch; it does not exclude them in real time: a holder that pauses may act once more after a newer holder began, so effects that must not overlap go through a [fenced sink](#fenced-effects). Who holds is learned by the other workers, not agreed: right after a grant, `holder()` and the watch's `Holder` events on another worker may still name the former holder, or none, until the new holder's announcement arrives. A reader relies on the fence, never on what it heard of the holder.
- **Laws it asks of you:** none; every effect of the holder carries the hold's epoch and an effect id ([fenced effects](#fenced-effects)).
- **What the runtime library may do:** hand the hold over on purpose with no gap between epochs; after a failure, grant a newer epoch once membership declares the holder dead or it starts again. Overlap in real time is stopped by the fence, not by the hold; the candidates ask in the order placement ranks them; for an assigned hold (`assign = "runtime"`), keep it on the first live candidate and tell the worker through its `holds` export.
- **Rules it enforces:** S4 and S6: at most one holder per epoch, under any minority of failures; a hold has no deadline: the holder acts until a newer epoch exists, and epochs only grow; the holder stops once it learns of a newer epoch, from its confirm rounds, from the new holder or from a sink's refusal, and a fenced sink refuses a slow former holder's effects. Every epoch carries the certificate of its grant, the signed votes of a majority of the voters; a voter that signs votes for two holders of one epoch is proved to have lied, and its votes no longer count.
- **Built from:** [epoch counter](foundations.md#r10-epoch-counter), [quorum system](foundations.md#r4-quorum-system), [tag order](foundations.md#r3-tag-order), [effect keys](foundations.md#r8-effect-keys), [placement](foundations.md#r5-placement) (the order of candidates). Defined in the [ontology](foundations.md#10-holds-and-fences).
- **Today:** run by the runtime library between program workers (`HoldOptions`, with `Scope::Group` or `Scope::Machine` and `Assign::Contend` or `Assign::Runtime`) and for hosted components (`[holds.<name>]` in the manifest, the platform's `hold` import and `holds` export), with each voter's state and the proofs it found stored in the worker's data directory; a machine hold is lent to local clients, with its certificate. Holds per key, at cluster scope and under `faults = "byzantine"` are planned. Its succession, grants, signed votes, certificates, confirm rounds, planned handover and the voters' stored state are in [replication.md](replication.md#hold-leaderless-quorum).
- **Terms:** *hold*, *holder*, *epoch*, *certificate*, *confirm*, *succession order*.

### Queue (planned)

- **Use it when:** work must be taken exactly once, in one order that every replica agrees on. "The next id" is a queue operation; "some unique id" needs no coordination (see [foundations.md](foundations.md#when-coordination-is-needed)).
- **Limits:** the most expensive rung: a consensus round per operation; needs a majority.
- **Laws it asks of you:** none.
- **What the runtime library may do:** let any replica propose; no replica is required.
- **Rules it enforces:** S4: every item taken carries an epoch.
- **Built from:** [agreed sequence](foundations.md#r9-agreed-sequence-planned), [quorum system](foundations.md#r4-quorum-system), [tag order](foundations.md#r3-tag-order).
- **Today:** planned.
- **Terms:** *queue*.

### Fenced effects

- **Use it when:** a holder's effects leave the group: a write to a database, a message to a device, a charge to a card. Under zero time, the fence is what keeps a former holder from acting: the hold orders holders, the sink refuses the older one.
- **Limits:** the receiver keeps every effect id it has taken, so its memory grows with every effect it takes (bounded memory is planned). A fence takes each id once, for good: it keeps no outcome, and a newer epoch does not let an id be taken again. Effects whose newest version must win, or whose outcome a new holder needs, go to a ledger the sink keeps itself, per id with its epoch and outcome ([protocol.md, section 7.5](protocol.md#75-holds-version-0-provisional)).
- **Laws it asks of you:** every effect carries an id derived from the request it answers.
- **What the runtime library may do:** let a new holder redo what the old one left unanswered: the fence refuses what was taken as a duplicate, which the new holder takes as done, so nothing happens twice.
- **Rules it enforces:** S4: a write to a certified fence needs an epoch that only a hold's voters can certify; a typed token per declared hold in the SDK is planned.
- **Built from:** [effect keys](foundations.md#r8-effect-keys), [tag order](foundations.md#r3-tag-order), the hold's certificates.
- **Today:** `Fence` and `SinkFence`, exported by the runtime library and the Python client for programs that receive a holder's effects: each takes each id at most once and refuses epochs older than the newest it has seen. `Fence` pins the voters' keys and the hold's instance, and takes an epoch only with a valid certificate from a majority of them, so no process can fence the holder out with an epoch nobody granted; `SinkFence` is for sinks that cannot check signatures, and trusts whoever can reach it. A new holder raises the fence to its epoch before it reads, so what it reads comes after every effect of an older epoch the sink will take. A refusal names the newest epoch; the former holder passes it to its hold, which stops.
- **Terms:** *sink*, *fence*, *certificate*, *effect id*.

## Growing

### Workers (planned)

- **Use it when:** a service knows it needs more workers than it has, before load shows it. Usually it needs nothing: the runtime library scales the service between `[workers] min` and `max` by itself.
- **Limits:** within `[workers] min` and `max`, and only on nodes whose profile meets `[needs]`.
- **Laws it asks of you:** none.
- **What the runtime library may do:** choose the nodes, and when to start and stop.
- **Rules it enforces:** S5 and S6: spawned workers run the same component, receive their arguments in `lifecycle.start`, and join the group like any other worker; a service says how many, never where (G1).
- **Built from:** [placement](foundations.md#r5-placement) over eligible nodes.
- **Today:** planned: `spawn(count, args)`, `stop` and `list` in the `workers` interface (see [architecture.md](architecture.md#scaling-and-spawning-planned)).
- **Terms:** *spawn*, *scaling*.

## Patterns

Patterns are compositions of the service primitives above. They add no mechanism, so a service can write its own the same way. All are planned as SDK helpers.

### Pool

- **Use it when:** work arrives faster than one worker can handle, and any worker can do any piece of it.
- **Limits:** pieces of work must be independent, or share it through [state](#state).
- **Composed of:** [workers](#workers-planned), [select](#select) and [calls](#call): each piece of work goes to the worker responsible for its key, or, when any worker will do, to the less loaded of two drawn for the call (`F.call_any`), so there is no dispatcher; each caller balances its own calls, and the pool grows and shrinks with its workers.
- **Terms:** *pool size*, *two choices*, *bounded loads*.

### Room

- **Use it when:** several clients take part in one shared thing: a chat, a document, a game.
- **Limits:** each client is connected to one worker at a time; clients of the room connected to other workers are reached through the group. Every update reaching every worker is all-to-all traffic, whose cost grows with the square of the workers, so a large room is split into shards (see [cost laws](foundations.md#cost-laws)).
- **Composed of:** a session per client, keyed state with `merge` for the room's state, and a [watch](#state) of the room's keys on each worker that has participants (`Store::watch`; for components, planned), so no update is sent to a worker without participants. The room survives any worker, because its state is replicated; when its worker goes, a client reconnects to another.
- **Terms:** *room*, *participant*.

### Scatter-gather

- **Use it when:** a query runs over many shards and its answers combine: search, aggregation, a sketch over every partition.
- **Limits:** the laws of the combiner decide how much the runtime library may reorder and regroup.
- **Composed of:** a [task group](#task-group), a [gather](#gather) that names how many answers it needs, and a [reduction](#reduce-and-scan).

### Pipeline

- **Use it when:** data passes through several steps in turn.
- **Limits:** a step that keeps no state is better run as one stage of a pool than as a service of its own (see [composition laws](foundations.md#composition-laws)).
- **Composed of:** [streams](#stream) between services; each step may emit zero or more items for each item it reads.
