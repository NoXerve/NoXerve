# Primitives and patterns

The workers of a service cooperate through two layers:

- **Primitives** are what NoXerve itself provides, as interfaces in `noxerve:platform`. They cannot be built from one another, and a service cannot replace them. Each is described below.
- **Patterns** are compositions of primitives. The SDK offers common ones, and a service that needs something else composes its own from the same primitives.

Primitives are layered too: each is built on the ones below it. None of them has a center. Where a primitive needs agreement, it uses the weakest rung of the [coordination ladder](replication.md) that is correct.

Every primitive and pattern is described the same way:

- **Use it when**: the situation it fits.
- **Limits**: what it does not do, and what it costs.
- **Properties**: what it guarantees.
- **Terms**: the names it introduces.
- **How it works**: the mechanism.

| Layer | Members | Status |
|---|---|---|
| Primitive, layer 0 | [Call](#call), [stream](#stream), [event](#event) | calls built within a worker process; streams and events planned |
| Primitive, layer 1 | [Peer call](#peer-call) | in the WIT; routing between workers planned |
| Primitive, layer 2 | [Group and broadcast](#group-and-broadcast), [shared state](#shared-state), [lock and queue](#lock-and-queue) | group and state kinds `map` and `register` in progress; broadcast trees, lock and queue planned |
| Primitive, layer 3 | [Computed choice](#computed-choice), [spawn](#spawn) | computed choice built; spawn planned |
| Pattern | [Pool](#pool), [room](#room) | planned |

# Primitives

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

- **Use it when:** a worker needs one specific worker of its own service, for example the one placement picked for a key. It is also the primitive most new patterns start from.
- **Limits:** the target may be gone; the caller handles the error, or picks another target with [computed choice](#computed-choice).
- **Properties:** a [call](#call) between two workers of the same service, addressed by peer ID.
- **Terms:** *peer* (another worker of the same service), *target*.
- **How it works:** `peer.call(target, function, args)` in `noxerve:platform/peer`.

## Layer 2: groups

### Group and broadcast

- **Use it when:** workers exchange data often, manage the same entities, or share a goal; or one worker must tell all the others something.
- **Limits:** a small group can keep connections open between all its members; a large one cannot. A broadcast to a large group takes several hops, and a member that misses one is repaired by gossip.
- **Properties:** every member sees the same member list, from membership; members join and leave without anyone's permission. A broadcast has no master: no member forwards more than a bounded number of copies, and the load spreads evenly over time.
- **Terms:** *member*, *view* (the member list with its epoch), *fan-out*.
- **How it works:** the workers of a service are a group, and membership gossip keeps the view. `peer.broadcast` reaches every member. In a small group, it calls each one directly. In a large one, it sends along a fan-out tree: the tree for a message is a [computed choice](#computed-choice) keyed by the sender and the message, so every member derives the same tree from the same view and forwards to its own children (planned).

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

## Layer 3: choosing and growing

### Computed choice

- **Use it when:** members must agree on a choice (who owns a key, who runs a job, which replicas hold a value) and the inputs are already shared.
- **Limits:** members agree only while they share the same view; during a view change, two members may briefly choose differently, so the result is fenced by the view's epoch.
- **Properties:** costs no messages; deterministic; stable: when one member joins or leaves, only the keys it wins or loses move; respects node weights, needs and sites.
- **Terms:** *key*, *salt* (the per-deployment secret that makes the choice unpredictable from outside), *domain* (the service, so different services choose independently).
- **How it works:** rendezvous hashing over the view: `node.place(key, k)`. See [placement.md](placement.md).

### Spawn

- **Use it when:** a service needs more workers than it has: more capacity, or a worker on a particular node.
- **Limits:** within `[workers] min` and `max`, and only on nodes whose profile meets `[needs]`.
- **Properties:** spawned workers run the same component, receive their arguments in `lifecycle.start`, and join the group like any other member.
- **Terms:** *spawn*, *where* (this node, a named node, or anywhere).
- **How it works:** `spawn(where, count, args)`, `stop` and `list` in the planned `workers` interface. On each node, the init service starts the process.

# Patterns

Patterns are composed from the primitives above. They add no new mechanism, so a service can write its own the same way.


### Pool

- **Use it when:** work arrives faster than one worker can handle, and any worker can do any piece of it.
- **Limits:** pieces of work must be independent, or share state through [shared state](#shared-state).
- **Properties:** the pool grows and shrinks with [spawn](#spawn); work is spread by key with [computed choice](#computed-choice), so there is no dispatcher.
- **Terms:** *pool size*, *spawn*.
- **How it works:** [spawn](#spawn) and [computed choice](#computed-choice): each piece of work goes to the worker placement picks for its key. An SDK helper (planned).

### Room

- **Use it when:** several activities (clients) take part in one shared thing: a chat, a document, a game.
- **Limits:** each activity is connected to one worker at a time; members of the room on other workers are reached through the group.
- **Properties:** activities join by opening a session; the room survives any worker, because its state is shared state; when its worker goes, an activity reconnects to another.
- **Terms:** *room*, *participant*.
- **How it works:** a session per activity, a `map` for the room's state, and [broadcast](#group-and-broadcast) to tell participants on other workers. An SDK helper (planned).

# User mode and kernel mode

NoXerve's interfaces (WIT package `noxerve:platform`) come in two worlds. Every service gets the user world; root grants the kernel world to a few services ([kernel mode](architecture.md#kernel-mode-and-user-mode-planned)). A user primitive reaches only the service's own interfaces, workers, group and state. A kernel primitive reaches across services or into the platform.

## User world: `service-worker`

Imported by every service:

| Interface | Functions | Status |
|---|---|---|
| `types` | `payload`, `callable`, `error` | built |
| `node` | `my-id`, `peers`, `place`, over its own service's view | built |
| `peer` | `call`, `broadcast`, to its own service's workers | in the WIT; routing in progress |
| `state` | `store`: its own declared state (`map`, `register`, later `lock`, `queue`) | built within a worker; replication in progress |
| `log` | structured logging | built |
| `workers` | `spawn`, `stop`, `list`, its own workers | planned |
| streams and events | WASI 0.3 streams; event exports | planned |

Implemented by every service: `lifecycle` (`start`, `stop`, later `health`, `drain`) and `callables` (`invoke`, `drop`).

Capabilities a manifest declares (`network`, `/data`, `/cache`) are permissions within user mode, like file permissions, not kernel mode.

## Kernel world: `kernel-worker`

The user world plus:

| Interface | Allows | Used by | Status |
|---|---|---|---|
| `dynamic` | `describe`, `call` and `session` on any service by name, on behalf of a user | shells, gateways, AI tools | in the WIT; moves from the user world to the kernel world |
| `process` | starting, stopping and watching any worker process on its node | the init service | planned |
| `manage` | changing the desired state, installing packages, generations | a service manager | planned |
| `introspect` | any service's view, the routing table, link statistics; sending frames on a link directly | monitoring, debugging, a service manager | planned |
| `shm` | mapping zero-copy memory regions with other worker processes on its node | file and data services | planned |
| `privilege` | granting and revoking capabilities and kernel mode; issuing admission credentials | an identity service | planned |
| `resources` | setting other workers' limits and priority; skipping per-call metering for itself; ahead-of-time code | a service manager, services on hot paths | planned |

## How the boundary is enforced

A WebAssembly component lists its imports in its binary, so the boundary is checked before anything runs, at no cost per call:

1. `noxerve pack` and `install` read the component's imports and refuse a package that imports a kernel interface without declaring kernel mode. The deployment refuses it unless root granted kernel mode.
2. The runtime links kernel interfaces only into workers of services that hold kernel mode. Anywhere else those imports cannot be satisfied, so the component does not start.

No kernel primitive adds a center. `process`, `shm` and `resources` act only on their own node. `manage` and `privilege` change the deployment only through quorum-replicated state, so no single worker holds that power alone.
