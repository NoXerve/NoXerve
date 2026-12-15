# Cooperation patterns

The workers of a service cooperate through a small set of patterns. They are layered: each pattern is built from the ones below it, and a service that needs something else builds it from the same parts. No pattern has a center. Where a pattern needs agreement, it uses the weakest rung of the [coordination ladder](replication.md) that is correct.

Every pattern is described the same way:

- **Use it when**: the situation it fits.
- **Limits**: what it does not do, and what it costs.
- **Properties**: what it guarantees.
- **Terms**: the names it introduces.
- **How it works**: the mechanism.

| Layer | Pattern | Status |
|---|---|---|
| 0 | [Call](#call), [stream](#stream), [event](#event) | calls built within a worker process; streams and events planned |
| 1 | [Peer call](#peer-call) | in the WIT; routing between workers planned |
| 2 | [Group](#group), [shared state](#shared-state), [lock and queue](#lock-and-queue) | group and state kinds `map` and `register` in progress; lock and queue planned |
| 3 | [Computed choice](#computed-choice) | built |
| 4 | [Fan-out tree](#fan-out-tree) | planned |
| 5 | [Pool](#pool), [room](#room) | planned |

## Layer 0: talking

### Call

- **Use it when:** one party asks another for a result.
- **Limits:** request and response only; a long result is a [stream](#stream).
- **Properties:** typed by WIT; carries [NoxDataType](datatype.md) values, so callables and sessions travel as arguments and results; has a deadline; retried on another worker only if the function is idempotent.
- **Terms:** *function*, *session* (a call target with state of its own, a WIT `resource`), *callable* (a function passed as a value).
- **How it works:** the caller's runtime routes the call to a worker of the service over a link. Many calls share one connection as separate streams.

### Stream

- **Use it when:** a result arrives in parts, or never ends: logs, query rows, sensor readings.
- **Limits:** one direction per stream; flow control applies, so a slow reader slows the writer.
- **Properties:** ordered; ends with a final status; cancelling stops the producer.
- **Terms:** *stream*, *yield* (sending one part).
- **How it works:** WASI 0.3 streams in WIT, carried on their own stream of the link (planned).

### Event

- **Use it when:** a worker announces something and does not wait for anyone: a change, a tick, a membership update.
- **Limits:** no result; delivery is best effort unless the event is written to shared state.
- **Properties:** a service sees everything as a call or an event; events from one sender arrive in order.
- **Terms:** *event*, *subscription*.
- **How it works:** an export the runtime calls (planned).

## Layer 1: one to one

### Peer call

- **Use it when:** a worker needs one specific worker of its own service, for example the one placement picked for a key. It is also the part to build a new pattern from when none of the others fit.
- **Limits:** the target may be gone; the caller handles the error, or picks another target with [computed choice](#computed-choice).
- **Properties:** a [call](#call) between two workers of the same service, addressed by peer ID.
- **Terms:** *peer* (another worker of the same service), *target*.
- **How it works:** `peer.call(target, function, args)` in `noxerve:platform/peer`.

## Layer 2: groups

### Group

- **Use it when:** workers exchange data often, manage the same entities, or share a goal.
- **Limits:** a small group can keep connections open between all its members; a large one cannot, and uses a [fan-out tree](#fan-out-tree) to reach everyone.
- **Properties:** every member sees the same member list, from membership; members join and leave without anyone's permission.
- **Terms:** *member*, *view* (the member list with its epoch).
- **How it works:** the workers of a service are a group. `peer.broadcast` calls every member. Membership gossip keeps the view.

### Shared state

- **Use it when:** members must see the same data.
- **Limits:** a `map` merges concurrent writes, last writer wins per key; a `register` needs a majority of its replicas up.
- **Properties:** declared in the manifest and opened by name; values may hold callables; no owner, no leader.
- **Terms:** *state kind*, *replica*, *stamp* (an epoch and a sequence number that fence old writers).
- **How it works:** see [replication.md](replication.md). `map` is coordination-free; `register` is a leaderless quorum (ABD).

### Lock and queue

- **Use it when:** exactly one member may act at a time (lock), or work must be taken exactly once, in order (queue).
- **Limits:** the most expensive rung: several message rounds per operation; needs a majority.
- **Properties:** safe under any minority of failures; a lock holder that dies loses the lock after its lease; fenced by stamps, so a slow former holder cannot act.
- **Terms:** *lease*, *holder*, *fencing token*.
- **How it works:** state kinds `lock` and `queue` on leaderless consensus (planned).

## Layer 3: computed agreement

### Computed choice

- **Use it when:** members must agree on a choice (who owns a key, who runs a job, which replicas hold a value) and the inputs are already shared.
- **Limits:** members agree only while they share the same view; during a view change, two members may briefly choose differently, so the result is fenced by the view's epoch.
- **Properties:** costs no messages; deterministic; stable: when one member joins or leaves, only the keys it wins or loses move; respects node weights, needs and sites.
- **Terms:** *key*, *salt* (the per-deployment secret that makes the choice unpredictable from outside), *domain* (the service, so different services choose independently).
- **How it works:** rendezvous hashing over the view: `node.place(key, k)`. See [placement.md](placement.md).

## Layer 4: one to many

### Fan-out tree

- **Use it when:** one member sends the same thing to a large group, too many to call one by one.
- **Limits:** a message may take several hops; a member that misses one is repaired by gossip.
- **Properties:** no master: each member computes its own children, so the tree has no fixed root and no member forwards more than a bounded number of copies; the load spreads evenly over time, because the tree changes with every message key.
- **Terms:** *fan-out*, *children*.
- **How it works:** the tree for a message is a [computed choice](#computed-choice) keyed by the sender and the message: every member derives the same tree from the same view, and forwards to its children (planned).

## Layer 5: composed

### Pool

- **Use it when:** work arrives faster than one worker can handle, and any worker can do any piece of it.
- **Limits:** pieces of work must be independent, or share state through [shared state](#shared-state).
- **Properties:** the pool grows and shrinks within `[workers] min` and `max`; work is spread by key with [computed choice](#computed-choice), so there is no dispatcher.
- **Terms:** *pool size*, *spawn*.
- **How it works:** a service spawns workers through the `workers` interface; each piece of work goes to the worker placement picks for its key (planned).

### Room

- **Use it when:** several activities (clients) take part in one shared thing: a chat, a document, a game.
- **Limits:** each activity is connected to one worker at a time; members of the room on other workers are reached through the group.
- **Properties:** activities join by opening a session; the room survives any worker, because its state is shared state; when its worker goes, an activity reconnects to another.
- **Terms:** *room*, *participant*.
- **How it works:** a session per activity, a `map` for the room's state, and a [fan-out tree](#fan-out-tree) or `peer.broadcast` to tell participants on other workers (planned).
