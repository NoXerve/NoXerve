# Service primitives and patterns

Status: partly built. The table below says which parts exist; parts marked (planned) are not built.

This document is for service developers. The workers of a service cooperate through two kinds of building block:

- **Service primitives** are what the SDK and the platform interfaces (`noxerve:platform`) give a service. Each is built only from the runtime primitives in [foundations.md](foundations.md), asks the service for the laws it relies on, and refuses code that would break a [service rule](contract.md#the-contract).
- **Patterns** are compositions of service primitives. They add no mechanism. The SDK offers common ones, and a service that needs something else composes its own from the same service primitives.

None of them has a center. Where a service primitive needs agreement, it uses the weakest rung of the [coordination ladder](zero-center.md#the-coordination-ladder) that is correct. Which platform interfaces a hosted service may import, in user mode or kernel mode, is a separate matter, described in [architecture.md](architecture.md#kernel-mode-and-user-mode).

Every service primitive and pattern is described the same way:

- **Use it when**: the situation it fits.
- **Limits**: what it does not do, and what it costs.
- **Laws it asks of you**: what the service must declare, and keep true, to use it.
- **What the runtime library may do**: the freedoms those laws give, by [principle 2](README.md#design-principles).
- **Rules it enforces**: the service rules (S1 to S8 in [contract.md](contract.md#the-contract)) that it makes hard or impossible to break.
- **Built from**: the runtime primitives under it.
- **Today**: what exists.

| Group | Members | Status |
|---|---|---|
| [Declaring laws](#declaring-laws) | function laws, combiner laws, ordered and unordered results | built: `[laws]` in the manifest, combiner laws with generated tests, compile-time refusals; effect keys and stream laws planned |
| [Talking](#talking) | [call](#call), [stream](#stream), [event](#event), [peer call](#peer-call) | calls and peer calls built between processes; streams and service events planned |
| [Doing several things at once](#doing-several-things-at-once) | [scope](#scope-planned), [gather](#gather), [reduce and scan](#reduce-and-scan-planned) | `broadcast` to every other member built; scopes, gather and reduce planned |
| [Keeping state](#keeping-state) | [shared state](#shared-state) | `map`, `register`, `lease` and `blob` run by the runtime library; `log` built as a state machine; other kinds and custom kinds planned |
| [Choosing and acting alone](#choosing-and-acting-alone) | [choice](#choice), [lease](#lease), [lock and queue](#lock-and-queue-planned), [fenced effects](#fenced-effects) | choice and leases built; the sink fence built; lock and queue planned |
| [Growing](#growing) | [workers](#workers-planned) | planned |
| [Patterns](#patterns) | [pool](#pool), [room](#room), [scatter-gather](#scatter-gather), [pipeline](#pipeline) | planned |

## Declaring laws

Every operation a service writes states the laws it obeys. Each law lets the runtime library change how the operation runs without changing its result (see [foundations.md](foundations.md#laws-and-the-freedoms-they-license)). A law that is declared and false is a bug in the service (rule S8). All of this section is planned.

**Function laws (planned).** Every exported function states exactly one law:

| Law | Means | The runtime library may |
|---|---|---|
| `read-only` | the function changes nothing; it is also idempotent | retry it, send a second copy when the first is slow, run equal calls once, cache the result |
| `idempotent` | running it twice has the same effect as running it once | retry it, and send a second copy when the first is slow |
| `once` | it must not run twice | run it at most once; with an effect key, retry it |

A `once` function may name one of its parameters as its **effect key**. The runtime library on the callee's side then takes each key once ([R8](foundations.md#r8-effect-keys)), so callers may retry it.

- **No default.** `cargo noxerve pack` will refuse an exported function without a law, a law for a function the WIT does not have, and a version whose laws are weaker than its predecessor's (`idempotent` to `once`), which rule S7 forbids.
- **The callee's law decides.** The runtime library repeats a call only if the law of the function being called allows it, whatever the caller asks. Today the caller marks a call `idempotent` in its frame ([protocol.md, section 9.3](protocol.md#93-calls-and-their-routing)).
- A function's law is part of its **call hints** ([roadmap.md](roadmap.md)), next to `destructive`, which shells use to ask before a call. `destructive` is not a law: a delete is destructive and yet idempotent.

**Combiner laws (planned).** A combiner states its laws as Rust traits: `Associative`, `Commutative` and `Identity`, which make up `Monoid`, `CommutativeMonoid` and `Lattice`. The SDK provides combiners whose laws hold by construction (`Max`, `Min`, `Sum`, `SetUnion`, `MapUnion`, products and pointwise maps). A struct whose fields are all lattices is a lattice, so `#[derive(Lattice)]` needs no proof. A hand-written combiner states its laws in an attribute that also generates their law tests; without a generator for test inputs, it does not compile, so a declaration cannot exist without its test.

**Order and repetition in types (planned).** Results that arrive in any order are typed as unordered, and streams that may deliver an item more than once are typed as such. A reduction is offered only for the laws the type needs (see [reduce and scan](#reduce-and-scan-planned)).

**What will not compile, or not pack (planned):**

1. a call without a deadline;
2. a retry or a second copy of a `once` function without an effect key;
3. a reduction over unordered results with a combiner that is not declared commutative;
4. a fold over a stream that may repeat items, with a combiner that is not idempotent and items without keys;
5. a read-modify-write on state that merges;
6. a task that outlives its scope;
7. a write to a fenced sink without a lease's token;
8. a law declaration without a generator for its tests;
9. any way to name a node: the SDK has no type for one (G1).

Cases 1, 2, 3, 5, 6, 8 and 9 do not compile today, each checked by a test; cases 4 and 7 wait for streams and for leases in the platform interface. A function's law is declared in the manifest:

```toml
[laws]
"example:notes/notes@0.1.0#get" = "read-only"
"example:notes/notes@0.1.0#put" = "idempotent"
"example:pay/billing@1.0.0#charge" = { law = "once", effect-key = "order-id" }   # effect keys taken once: planned
```

and the Rust SDK turns each law into the type of the function's handle:

```rust
GET.call_key(&key, args).within(ms(50)).hedge_after(ms(20)).send()?;  // read-only
PUT.call_any(args).within(ms(200)).retry(3).send()?;                    // idempotent
CHARGE.call_key(&order_id, order).within(s(2)).send()?;               // once: no .retry()
let total: Sum<u64> = COUNT.broadcast(args).within(ms(300)).send().at_least(2)?.map(..).reduce();

#[noxerve::laws(associative, commutative, identity = Mean::default(), tested_by = means)]
struct Mean { sum: i64, count: u64 }   // a monoid; the mean itself is not
```

See [sdk.md](sdk.md#declaring-laws) for the full API and the errors each refused case gives.

## Talking

### Call

- **Use it when:** one party asks another for a result.
- **Limits:** request and response only; a long result is a [stream](#stream). A call that fails by its deadline may or may not have taken effect.
- **Laws it asks of you:** the law of the function called: `read-only`, `idempotent` or `once` (planned).
- **What the runtime library may do:** pick the worker that answers, by key and by load; retry a `read-only` or `idempotent` call on another worker, or send it a second copy when the first is slow; retry a `once` call that has an effect key. Balancing picks which worker runs a call, never how many.
- **Rules it enforces:** S3, because the deadline is a required argument (planned in the SDK), and a callee inherits the smaller of its caller's remaining time and its own; S2, because retries and second copies exist only where the law allows (planned).
- **Built from:** [placement](foundations.md#r5-placement) for routing, [scoped composition](foundations.md#r7-scoped-composition-partly-planned) for deadlines, [effect keys](foundations.md#r8-effect-keys), [stamp order](foundations.md#r3-stamp-order) for the view epoch.
- **Today:** typed by WIT; carries [NoxDataType](datatype.md) values, so callables and sessions travel as arguments and results. The runtime library sends the call to a worker of the service over a link. A call with a key goes to the first worker placement ranks for it, or the next in rank when that one is overloaded as the caller sees it (bounded loads); a call that any worker may answer goes to the cheaper of two workers drawn at random, by calls in flight and latency (two choices); either is forwarded once. Every call has a deadline, and the time left travels with each hop. A call to a `read-only` or `idempotent` function is retried on another worker; a `once` call goes to one worker. Many calls share one connection. See [architecture.md](architecture.md#how-a-call-travels).
- **Terms:** *function*, *session* (a call target with state of its own, a WIT `resource`), *callable* (a function passed as a value).

### Stream

- **Use it when:** a result arrives in parts, or never ends: logs, query rows, sensor readings.
- **Limits:** one direction per stream; flow control applies, so a slow reader slows the writer.
- **Laws it asks of you:** a handler of a stream that may deliver an item more than once must be idempotent, or take items with keys.
- **What the runtime library may do:** deliver at least once where the handler allows it.
- **Rules it enforces:** S3 and S6: a stream lives in a [scope](#scope-planned), and ending or cancelling the scope stops the producer.
- **Built from:** [scoped composition](foundations.md#r7-scoped-composition-partly-planned) (sequence and cancellation), [stamp order](foundations.md#r3-stamp-order) (a sequence number per sender).
- **Today:** planned: WASI 0.3 streams in WIT, carried on their own stream of the link. Items are ordered, the stream ends with a final status, and a handler may emit zero or more items for each item it reads.
- **Terms:** *stream*, *yield* (sending one part).

### Event

- **Use it when:** a worker announces something and does not wait for anyone: a change, a tick, a membership update.
- **Limits:** no result; delivery is best effort. A subscriber that must not miss a change watches [shared state](#shared-state) instead.
- **Laws it asks of you:** none.
- **What the runtime library may do:** deliver along a [fan-out tree](foundations.md#r6-fan-out-tree), in any order across senders.
- **Rules it enforces:** S6: nothing that must survive a lost worker travels only in an event. A subscription to changes of shared state is not an event but a watch: a stream over shared state, with a cursor and resume.
- **Built from:** [fan-out tree](foundations.md#r6-fan-out-tree).
- **Today:** the runtime library reports membership events (joined, updated, left, view changed) to the program that embeds it. Events of a service are planned: an export that a host calls, or a callback that a native worker registers; events from one sender arrive in order.
- **Terms:** *event*, *subscription*.

### Peer call

- **Use it when:** a worker needs another worker of its own service: one specific worker, the one responsible for a key, or any. It is also where most new patterns start.
- **Limits:** the target may be gone; the caller handles the error, or picks another target with [choice](#choice).
- **Laws it asks of you:** those of a [call](#call).
- **What the runtime library may do:** what it may do for a call; with a named target, everything but choosing the worker.
- **Rules it enforces:** S4: the target comes from choice, tagged with its view epoch (planned), and a missing target is an ordinary error.
- **Built from:** [call](#call), [placement](foundations.md#r5-placement).
- **Today:** `Worker::call(target, ...)`, `Worker::call_key(key, ...)` and `Worker::call_any(...)` in the runtime library; `peer.call`, `peer.call-key` and `peer.call-any` in `noxerve:platform/peer` for a hosted component, which the SDK offers as `F.call(worker, args)`, `F.call_key(key, args)` and `F.call_any(args)`. The last two leave the worker to the runtime library, which chooses by load among the other workers.
- **Terms:** *peer* (another worker of the same service), *target*.

## Doing several things at once

### Scope (planned)

- **Use it when:** a call does several things at once: calls several workers, runs several tasks, or reads a stream while it writes another.
- **Limits:** a scope ends by its deadline; work that must outlive the call goes to [shared state](#shared-state).
- **Laws it asks of you:** none of its own; each part keeps the laws of what it calls.
- **What the runtime library may do:** run the parts one at a time, all at once, or anything between, chosen from capacity, since running parts one after another is always a correct way to run them at once.
- **Rules it enforces:** S3 and S6: every part ends by the scope's deadline, which is the smaller of the caller's remaining time and its own; no part outlives the scope, which a lifetime enforces in Rust; an error in one part cancels the others and is raised in the scope.
- **Built from:** [scoped composition](foundations.md#r7-scoped-composition-partly-planned).
- **Today:** the Rust SDK's scope: no part outlives it, and every part ends by its deadline. Its parts run one after another for now; running them at once, and cancelling the others on an error, are planned.
- **Terms:** *scope*, *part*.

### Gather

- **Use it when:** a call needs the answers of several calls: one per shard, one per replica, or one from every member of the group.
- **Limits:** a wait for every answer runs at the pace of the slowest; with many parts, a few slow ones set its time (see [cost laws](foundations.md#cost-laws)).
- **Laws it asks of you:** none to collect; a law of the combiner to [reduce](#reduce-and-scan-planned) the answers.
- **What the runtime library may do:** cancel the calls whose answers are no longer needed; send the parts along a [fan-out tree](foundations.md#r6-fan-out-tree) to a large group.
- **Rules it enforces:** S3: every wait names how many answers it needs (`all`, `first`, `at_least(k)`) and ends by the deadline. Answers are typed as unordered (`Gather<T, Unordered>`), since they arrive in any order.
- **Built from:** [scoped composition](foundations.md#r7-scoped-composition-partly-planned) (first-of and cancellation), [fan-out tree](foundations.md#r6-fan-out-tree).
- **Today:** `broadcast` (`peer.broadcast` for a component) sends a call to every other member directly and collects their replies. Sending along a fan-out tree, and gathers over a scope, are planned.
- **Terms:** *gather*, *broadcast* (a gather over every member of the group).

### Reduce and scan (planned)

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
- **Today:** planned.
- **Terms:** *combiner*, *identity*.

## Keeping state

### Shared state

- **Use it when:** members must see the same data.
- **Limits:** each kind has the cost of its rung of the ladder: a `map` keeps one of two concurrent writes to a key; a `log` is compacted only while every replica of its set answers; a `register` and a `lease` need a majority of their replicas up.
- **Laws it asks of you:** the kind declares them. A custom kind (planned) is a type that implements `Lattice`.
- **What the runtime library may do:** on coordination-free kinds, apply each update on any replica, in any order, any number of times, with no agreement; place replicas where placement says.
- **Rules it enforces:** S1, because only declared state exists; and, planned, the coordination-free kinds accept only merges (`put` of a whole value, `add`, `insert`, `append`), with no read-modify-write. A read-modify-write exists only as a `register` compare-and-set (planned) or under a [lease](#lease).
- **Built from:** [merge](foundations.md#r1-merge), [stamp order](foundations.md#r3-stamp-order), [quorum system](foundations.md#r4-quorum-system), [placement](foundations.md#r5-placement); [agreed sequence](foundations.md#r9-agreed-sequence-planned) for `lock` and `queue` (planned).
- **Today:** declared in the manifest and opened by name; values may hold callables; no owner, no leader.

  | Kind | Rung | Accepts | Status |
  |---|---|---|---|
  | `map` | 2: coordination-free | `put` of a whole value, `remove`; last writer wins per key | run by the runtime library |
  | `log` | 2: coordination-free | `append` to the writer's own log; compaction below a cut chosen by a lease holder | built as a state machine |
  | `blob` | 2: coordination-free | `put` of an immutable object addressed by its hash, streamed in chunks; pins | run by the runtime library (not yet in the WIT) |
  | `counter`, `set` | 2: coordination-free | increments; additions and removals | planned |
  | `register` | 3: leaderless quorum | linearizable `get` and `put` | run by the runtime library |
  | `lease` | 3: leaderless quorum | see [lease](#lease) | run by the runtime library |
  | `lock`, `queue` | 4: leaderless consensus | see [lock and queue](#lock-and-queue-planned) | planned |

  See [replication.md](replication.md) for how each kind works.
- **Watch:** `watch(prefix, cursor)` on a `map` is a stream of the changes to the keys under a prefix: a read-only replica of that part of the map, kept by the watcher and served by a replica the runtime library picks. Delivery is at least once and applied idempotently, so a change is reported once, a removal always arrives as `Removed`, and intermediate values may be coalesced away. Batches marked `synced` mean the watch holds everything its serving replica held. The cursor names writes, not a replica, so the watch resumes from any replica, or from a stored cursor, without loss. The cursor never goes back; the values it reports may be overwritten or removed. A `log` watch, built as a state machine, reports each writer's entries in sequence and a `Reset` with the snapshot when its cursor falls below a compaction cut. A watch is part of this service primitive, built from the runtime primitives [merge](foundations.md#r1-merge) (optimal deltas and the inflation filter) and [placement](foundations.md#r5-placement). Today in the runtime library (`Store::watch`); watches for hosted components, of a `register`, and with handlers that receive net changes are planned. See [replication.md](replication.md#watching-state).
- **Typed, labelled (planned):** a state declaration can name a WIT record type as its schema and a validator function that runs before each write commits; and each record can carry an access label, checked against the caller's credential on every read. The runtime library checks types and labels, never what records mean.
- **Terms:** *state kind*, *replica*, *stamp* (an epoch and a sequence number that fence old writers), *watch*, *cursor*.

## Choosing and acting alone

### Choice

- **Use it when:** members must agree on a choice (who owns a key, who runs a job, which replicas hold a value) and the inputs are already shared; or a caller must pick the worker for one call, where load matters and agreement does not.
- **Limits:** members agree only while they share the same view; during a view change, two members may briefly choose differently, so the result is fenced by the view's epoch. A choice by load is each caller's own and may differ between callers: it serves speed, never correctness.
- **Laws it asks of you:** none.
- **What the runtime library may do:** compute it locally, with no message.
- **Rules it enforces:** S4: `place(key, k)` returns workers, together with the view epoch (planned), and there is no "am I the leader?" query. Acting alone needs a [lease](#lease) token.
- **Built from:** [placement](foundations.md#r5-placement), [stamp order](foundations.md#r3-stamp-order).
- **Today:** rendezvous hashing over the view: `place(key, k)` in the runtime library and the SDK, `group.place(key, k)` for a hosted component. Deterministic; stable, because when one member joins or leaves only the keys it wins or loses move; respects node weights, needs and sites. For one call, the runtime library adds load, from what the caller observes: bounded loads for a key, which keeps the first in rank unless it is overloaded, and two choices without one. See [placement.md](placement.md#choosing-by-load).
- **Terms:** *key*, *salt* (derived from the group's placement seed, so groups with different seeds choose differently), *domain* (the service, so different services choose independently).

### Lease

- **Use it when:** one member should act for the group: run a scheduler, compact a log, talk to a device that allows one client.
- **Limits:** several message rounds per grant; needs a majority of its voters up. It orders tenures by epoch; it does not exclude them in real time. A holder that pauses may act once more after a newer holder began, so effects that must not overlap go through a [fenced sink](#fenced-effects).
- **Laws it asks of you:** none; every effect of the holder carries the holder's token and an effect id ([fenced effects](#fenced-effects)).
- **What the runtime library may do:** move the lease to another worker when membership declares its holder dead, or hand it over on purpose.
- **Rules it enforces:** S4 and S6: safe under any minority of failures, any pace, pause or clock step; each epoch has one holder, and epochs only grow; the holder keeps the lease until a newer epoch supersedes it, and learns it is behind and stops: from its confirm rounds, from the new holder, or from a sink's refusal.
- **Built from:** [quorum system](foundations.md#r4-quorum-system), [stamp order](foundations.md#r3-stamp-order), [effect keys](foundations.md#r8-effect-keys), [placement](foundations.md#r5-placement) (succession).
- **Today:** state kind `lease`, run by the runtime library between workers that run their own functions, with each voter's state stored in the worker's data directory; leases for hosted components are planned. Succession, grants, holding, planned handover and the voters' stored state are in [replication.md](replication.md#lease-leaderless-quorum).
- **Terms:** *lease*, *holder*, *epoch*, *fencing token*, *confirm*, *succession order*.

### Lock and queue (planned)

- **Use it when:** work must be taken exactly once, in one order that every replica agrees on (queue), or members take turns at exclusive access in that agreed order (lock). "The next id" is a queue operation; "some unique id" needs no coordination (see [foundations.md](foundations.md#when-coordination-is-needed)).
- **Limits:** the most expensive rung: a consensus round per operation; needs a majority.
- **Laws it asks of you:** none.
- **What the runtime library may do:** let any replica propose; no replica is required.
- **Rules it enforces:** S4: every grant carries a fencing token.
- **Built from:** [agreed sequence](foundations.md#r9-agreed-sequence-planned), [quorum system](foundations.md#r4-quorum-system), [stamp order](foundations.md#r3-stamp-order).
- **Today:** planned.
- **Terms:** *lock*, *queue*.

### Fenced effects

- **Use it when:** a lease holder's effects leave the group: a write to a database, a message to a device, a charge to a card. Under zero time, the fence is what keeps a former holder from acting: the lease orders holders, the sink refuses the older one.
- **Limits:** the receiver keeps every effect id it has taken (bounded memory is planned).
- **Laws it asks of you:** every effect carries an id derived from the request it answers.
- **What the runtime library may do:** let a new holder redo what the old one left unanswered: nothing happens twice.
- **Rules it enforces:** S4: a write to a fenced sink needs a token that only a held lease or lock can produce (planned in the SDK).
- **Built from:** [effect keys](foundations.md#r8-effect-keys), [stamp order](foundations.md#r3-stamp-order).
- **Today:** `SinkFence`, exported by the runtime library and the Python client for programs that receive a holder's effects: it takes each id at most once and refuses tokens older than the newest it has seen. A new holder raises the fence to its token before it reads, so what it reads comes after every effect of an older epoch the sink will take. A refusal names the newest token; the former holder passes it to its lease, which stops.
- **Terms:** *sink*, *effect id*.

## Growing

### Workers (planned)

- **Use it when:** a service knows it needs more workers than it has, before load shows it. Usually it needs nothing: the runtime library scales the service between `[workers] min` and `max` by itself.
- **Limits:** within `[workers] min` and `max`, and only on nodes whose profile meets `[needs]`.
- **Laws it asks of you:** none.
- **What the runtime library may do:** choose the nodes, and when to start and stop.
- **Rules it enforces:** S5 and S6: spawned workers run the same component, receive their arguments in `lifecycle.start`, and join the group like any other member; a service says how many, never where (G1).
- **Built from:** [placement](foundations.md#r5-placement) over eligible nodes.
- **Today:** planned: `spawn(count, args)`, `stop` and `list` in the `workers` interface (see [architecture.md](architecture.md#scaling-and-spawning-planned)).
- **Terms:** *spawn*, *scaling*.

## Patterns

Patterns are compositions of the service primitives above. They add no mechanism, so a service can write its own the same way. All are planned as SDK helpers.

### Pool

- **Use it when:** work arrives faster than one worker can handle, and any worker can do any piece of it.
- **Limits:** pieces of work must be independent, or share state through [shared state](#shared-state).
- **Composed of:** [workers](#workers-planned), [choice](#choice) and [calls](#call): each piece of work goes to the worker responsible for its key, or, when any worker will do, to the less loaded of two drawn at random (`F.call_any`), so there is no dispatcher; each caller balances its own calls, and the pool grows and shrinks with its workers.
- **Terms:** *pool size*, *two choices*, *bounded loads*.

### Room

- **Use it when:** several clients take part in one shared thing: a chat, a document, a game.
- **Limits:** each client is connected to one worker at a time; members of the room on other workers are reached through the group. Every update reaching every member is all-to-all traffic, whose cost grows with the square of the members, so a large room is split into shards (see [cost laws](foundations.md#cost-laws)).
- **Composed of:** a session per client, a `map` for the room's state, and a [gather](#gather) over the group to tell participants on other workers. The room survives any worker, because its state is shared state; when its worker goes, a client reconnects to another.
- **Terms:** *room*, *participant*.

### Scatter-gather

- **Use it when:** a query runs over many shards and its answers combine: search, aggregation, a sketch over every partition.
- **Limits:** the laws of the combiner decide how much the runtime library may reorder and regroup.
- **Composed of:** a [scope](#scope-planned), a [gather](#gather) that names how many answers it needs, and a [reduction](#reduce-and-scan-planned).

### Pipeline

- **Use it when:** data passes through several steps in turn.
- **Limits:** a step that keeps no state is better run as one stage of a pool than as a service of its own (see [composition laws](foundations.md#composition-laws)).
- **Composed of:** [streams](#stream) between services; each step may emit zero or more items for each item it reads.
