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
| Primitive, layer 0 | [Call](#call), [stream](#stream), [event](#event) | calls built, between processes; streams and events planned |
| Primitive, layer 1 | [Peer call](#peer-call) | built |
| Primitive, layer 2 | [Group and broadcast](#group-and-broadcast), [shared state](#shared-state), [lease and queue](#lease-and-queue) | group, direct broadcast and state kinds `map`, `register` and `lease` built and run by the runtime library; state kind `log`, and broadcast trees and repair, built as state machines, not yet used by the runtime library; queue planned |
| Primitive, layer 3 | [Computed choice](#computed-choice), [spawn](#spawn) | computed choice built; spawn planned |
| Pattern | [Pool](#pool), [room](#room) | planned |

# Primitives

## Layer 0: talking

### Call

- **Use it when:** one party asks another for a result.
- **Limits:** request and response only; a long result is a [stream](#stream).
- **Properties:** typed by WIT; carries [NoxDataType](datatype.md) values, so callables and sessions travel as arguments and results; has a deadline; retried on another worker only if the function is idempotent.
- **Terms:** *function*, *session* (a call target with state of its own, a WIT `resource`), *callable* (a function passed as a value).
- **How it works:** the runtime library sends the call to a worker of the service over a link, and routes it on to the worker placement picks when the call has a key. Many calls share one connection.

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
- **How it works:** an export that a host calls, or a callback that a native worker registers (planned). The runtime library already reports membership events (joined, updated, left, view changed) to the program that embeds it.

## Layer 1: one to one

### Peer call

- **Use it when:** a worker needs one specific worker of its own service, for example the one placement picked for a key. It is also the primitive most new patterns start from.
- **Limits:** the target may be gone; the caller handles the error, or picks another target with [computed choice](#computed-choice).
- **Properties:** a [call](#call) between two workers of the same service, addressed by peer ID.
- **Terms:** *peer* (another worker of the same service), *target*.
- **How it works:** `Worker::call(target, function, args, callables)` in the runtime library, and `peer.call(target, function, args)` in `noxerve:platform/peer` for a hosted component.

## Layer 2: groups

### Group and broadcast

- **Use it when:** workers exchange data often, manage the same entities, or share a goal; or one worker must tell all the others something.
- **Limits:** a small group can keep connections open between all its members; a large one cannot. A broadcast to a large group takes about `log_f(n)` hops. Delivery is eventual and unordered: members deliver a message at different times, and one sender's messages may arrive out of order. A member that both its parent and its grandparent fail to reach depends on gossip, so it receives the message with high probability, not certainty, unless a later message from the same sender reveals the gap. A message that no reachable member holds any more is reported lost.
- **Properties:** every member sees the same member list, from membership; a newcomer joins through any member, which decides admission for itself, and members leave without anyone's permission. A broadcast has no master and no fixed root: the sender of each message is the root of that message's tree. No member forwards more than `f` copies of a message, the load spreads evenly over many messages, and each member delivers each message at most once.
- **Terms:** *member*, *view* (the member list with its epoch), *fan-out* (`f`, the most children a member forwards to), *tree*, *digest*, *pull*.
- **How it works:** the workers of a service are a group, and membership gossip keeps the view. Today `broadcast` (`peer.broadcast` for a component) sends the call to every other member directly. Planned: it sends along a fan-out tree that is a [computed choice](#computed-choice) keyed by the sender and the message, so every member derives the same tree from the same view and forwards to its own children. A group of at most `f + 1` members gets a star: the sender sends to every member directly. Members repair what the tree loses with digests and pulls. The tree and the repair are built as a sans-IO state machine in [`noxerve-placement`](../crates/noxerve-placement/src/fanout.rs); the runtime library does not use them yet.

#### The tree

Each message gets its own tree, computed by every member without a message:

1. **Rank.** Every member other than the sender gets a rendezvous score for the message, keyed by the group's salt, the sender and the message key (the sender's sequence number). Members are sorted by score, highest first; the sender goes first.
2. **Lay out.** The sorted list is read as an implicit `f`-ary heap: the member at position `i` forwards to the members at positions `f·i + 1` to `f·i + f`.

Why this layout:

- **Exactly once.** Every position except 0 has exactly one parent, so every member of the view is reached exactly once, and the root is the sender. A sender outside the view is still the root.
- **Depth.** A heap is as shallow as a tree with fan-out `f` can be: depth `d` is the smallest with `1 + f + … + f^d ≥ n`, so 1,000 members at fan-out 8 are 4 hops deep.
- **Even load.** The scores change with every message, so each member is an inner node of about one tree in `f`, at a random place. This spreads the forwarding work over all members the way SplitStream's many trees do, with no tree to build or repair by negotiation. Over 10,000 messages from one sender to 200 members at fan-out 8, every member but the sender forwarded between 0.92 and 1.08 times the mean; with the sender changing from message to message, between 0.91 and 1.07 times the mean. The tests require 15%.
- **Cost.** A plan made once per view hashes every member; each message then costs one keyed hash and a sort, `O(n log n)`. One tree takes about 80 µs for 1,000 members and 0.7 ms for 10,000, on one core. Trees are cached per view epoch, sender and sequence number.

**Sites.** When members carry sites, the highest-ranked member of each site becomes its *head* for the message. The heads form a small tree of their own, rooted at the sender, with fan-out `ceil(f / 2)`; each head then roots a heap over the rest of its site, using the slots it has left. A message crosses between sites once per site other than the sender's, the least possible, and every guarantee above still holds. The depth is at most the depth of the heads' tree, plus one, plus the depth of a heap over the largest site. The head of a site changes with the message, so the cross-site work rotates through the site.

#### Repair

Each member runs a `Relay`, a state machine that sends the messages it returns and reads no clock. The tree is the fast path; gossip is the safety net, as in Bimodal Multicast (Birman et al., 1999) and Plumtree (Leitão, Pereira and Rodrigues, 2007).

- **Push.** A member that receives a message for the first time delivers it and forwards it to its children, however the message reached it, so a member that was repaired repairs its subtree too.
- **Gaps.** Sequence numbers are per sender. A member that receives message 9 before message 8 waits briefly for the tree, then pulls 8 from its parent in 8's tree.
- **Checks.** Shortly after delivering a message, a member sends its digest (the highest sequence number it has delivered, per sender) to its children in that message's tree, and a little later to its grandchildren. A child that a lost copy missed learns of the message from its parent; a member whose parent crashed learns of it from its grandparent. Either pulls it from whoever told it.
- **Gossip.** For a few rounds after it last delivered something new, a member also sends its digest to one random member per round. This finds what both a parent and a grandparent missed, and the last message of a burst, which no gap reveals.
- **Pulls.** A pull goes first to the member that revealed the message, then to the parent in the tree, then to random members, until a retry limit, after which the message is reported lost.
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
    Note over G: two check delays later
    G->>X: digest: S up to 7
    X->>G: pull S 7
    G->>X: data (S, 7)
    X->>C: data (S, 7): first delivery, so X forwards
```

Members forward with their own view. While two members hold different views, they may compute different trees for the same message; the result is duplicates or gaps, which the repair absorbs.

#### Measured

A deterministic simulation (`crates/noxerve-placement/tests/fanout_sim.rs`) sends one broadcast to 1,000 members. Each message takes 1 to 20 ms, and 5% of messages are lost. Each member's uplink sends one message at a time: a copy of the 64 KiB payload takes 524 µs (1 Gbit/s), a control message 1 µs. 5% of the members crash at random times in the first 40 ms of the broadcast. The same broadcast also goes out as direct sends (one copy from the sender to every member), with the same repair. Medians over 20 seeds, with the range:

| | Tree, fan-out 8 | Direct sends |
|---|---|---|
| half of the live members have it | 45 ms (39 to 104) | 241 ms (236 to 246) |
| 90% have it | 116 ms (59 to 213) | 423 ms (415 to 438) |
| 99% have it | 205 ms (147 to 379) | 537 ms (505 to 548) |
| every live member has it | 389 ms (260 to 639) | 642 ms (554 to 911) |
| copies of the payload sent | 1,061 (1,040 to 1,116) | 1,378 (1,362 to 1,393) |
| copies sent by the sender | 9 (8 to 17) | 1,028 (1,021 to 1,037) |
| duplicate copies received | 11 (0 to 62) | 310 (300 to 328) |
| pulls | 98 (66 to 205) | 401 (381 to 421) |
| digests (checks and gossip) | 11,399 | 10,499 |

Every live member received the message in every run. Without loss or crashes, the tree reaches all 1,000 members in 65 ms with exactly 999 copies and no repair traffic; direct sends take 522 ms, because the last copy leaves the sender's uplink 999 × 524 µs after the first; meanwhile gossip tells the members still waiting, and 387 of them pull their copy from members that already have it. Along the tree, the sender sends 8 copies instead of 999, and no member sends more than 8 per message plus the pulls it answers.

The cost of the safety net is control messages: about 11 digests per member per broadcast, each holding a sender id and a sequence number per sender it lists, which is under 1% of the bytes of the payload copies here. Gossip runs for a fixed number of rounds after the last new delivery, at one digest per round whatever the message rate; checks cost about two digests per member per message, merged per recipient while they wait. The tail ("every live member") is set by gossip, which repairs the members that both their parent and grandparent failed to reach.

### Shared state

- **Use it when:** members must see the same data.
- **Limits:** a `map` merges concurrent writes, last writer wins per key; a `log` is compacted only while every replica of its set answers; a `register` needs a majority of its replicas up.
- **Properties:** declared in the manifest and opened by name; values may hold callables; no owner, no leader.
- **Terms:** *state kind*, *replica*, *stamp* (an epoch and a sequence number that fence old writers).
- **How it works:** see [replication.md](replication.md). `map` is coordination-free; `register` is a leaderless quorum (ABD); `log` is coordination-free: one append-only log per writer, and readers fold all writers' logs by (time, writer, sequence), an order that does not depend on how entries arrived, so no two writers ever contend. `blob` is coordination-free: large immutable objects addressed by their BLAKE3 hash, cut into 1 MiB chunks that replicas pull from each other and check, and kept while a holder pins them. `map`, `register`, `log` (with compaction below a cut chosen by a lease holder) and `blob` are built as sans-IO state machines, not yet wired to links.
- **Typed, labelled, observable (planned):** a state declaration can name a WIT record type as its schema and a validator function that runs before each write commits; each record can carry an access label, checked against the caller's credential on every read; and members can subscribe to changes as events. NoXerve checks types and labels, never what records mean.

### Lease and queue

- **Use it when:** exactly one member may act at a time (lease), or work must be taken exactly once, in order (queue).
- **Limits:** the most expensive rung: several message rounds per operation; needs a majority.
- **Properties:** safe under any minority of failures; a holder that dies loses the lease when it expires; fenced by stamps, so a slow former holder cannot act.
- **Terms:** *lease*, *holder*, *fencing token*, *succession order*.
- **How it works:** state kinds `lease` and `queue` on leaderless quorums. `lease` is built as sans-IO state machines and run by the runtime library between workers, with each voter's state stored in the worker's data directory (see [replication.md](replication.md#lease-leaderless-quorum)); `queue` is planned. A lease follows these rules:
  - **Succession.** Candidates are ordered by placement. Each waits its rank times a step before asking, so the preferred member wins without a race, and a holder yields to a member earlier in the order once it is back.
  - **The holder stops first.** The holder's own deadline is shorter than the lease by a margin, measured from the start of each renewal round on a monotonic clock, so it stops acting before any voter could grant the lease to someone else. This holds while clock rates stay within `±margin / (2 × lease − margin)` of real time.
  - **Voters stay honest.** A voter that restarts refuses grants for one lease period, a voter refuses a candidate whose state is behind its own, and a pre-vote records nothing.
  - **Planned handover.** Moving a lease on purpose (an update, a drained node) reserves it for the successor, so there is neither a gap nor an overlap.
  - **Fencing at the sink.** Effects outside the group carry an id derived from the request they answer, and the receiver takes each id once. A new holder redoes what the old one left unanswered, and nothing happens twice.

## Layer 3: choosing and growing

### Computed choice

- **Use it when:** members must agree on a choice (who owns a key, who runs a job, which replicas hold a value) and the inputs are already shared.
- **Limits:** members agree only while they share the same view; during a view change, two members may briefly choose differently, so the result is fenced by the view's epoch.
- **Properties:** costs no messages; deterministic; stable: when one member joins or leaves, only the keys it wins or loses move; respects node weights, needs and sites.
- **Terms:** *key*, *salt* (derived from the group's placement seed, so groups with different seeds choose differently), *domain* (the service, so different services choose independently).
- **How it works:** rendezvous hashing over the view: `place(key, k)` in the runtime library, `group.place(key, k)` for a hosted component. See [placement.md](placement.md).

### Spawn

- **Use it when:** a service knows it needs more workers than it has, before load shows it. Usually it needs nothing: the runtime library scales the service between `[workers] min` and `max` by itself.
- **Limits:** within `[workers] min` and `max`, and only on nodes whose profile meets `[needs]`.
- **Properties:** spawned workers run the same component, receive their arguments in `lifecycle.start`, and join the group like any other member.
- **Terms:** *spawn*, *scaling*. A service says how many, never where.
- **How it works:** `spawn(count, args)`, `stop` and `list` in the planned `workers` interface. The runtime library places the new workers on nodes that meet `[needs]`, and the host offering each chosen node starts the process.

# Patterns

Patterns are composed from the primitives above. They add no new mechanism, so a service can write its own the same way.


### Pool

- **Use it when:** work arrives faster than one worker can handle, and any worker can do any piece of it.
- **Limits:** pieces of work must be independent, or share state through [shared state](#shared-state).
- **Properties:** the pool grows and shrinks with [spawn](#spawn); work is spread by key with [computed choice](#computed-choice), so there is no dispatcher.
- **Terms:** *pool size*, *spawn*.
- **How it works:** [spawn](#spawn) and [computed choice](#computed-choice): each piece of work goes to the worker placement picks for its key. An SDK helper (planned).

### Room

- **Use it when:** several clients take part in one shared thing: a chat, a document, a game.
- **Limits:** each client is connected to one worker at a time; members of the room on other workers are reached through the group.
- **Properties:** clients join by opening a session; the room survives any worker, because its state is shared state; when its worker goes, a client reconnects to another.
- **Terms:** *room*, *participant*.
- **How it works:** a session per client, a `map` for the room's state, and [broadcast](#group-and-broadcast) to tell participants on other workers. An SDK helper (planned).

# User mode and kernel mode

NoXerve's interfaces (WIT package `noxerve:platform`) come in two worlds. These worlds apply to hosted services. Every hosted service gets the user world; its host links the kernel world only into a few services it marks as kernel mode ([kernel mode](architecture.md#kernel-mode-and-user-mode-planned)). A user primitive reaches only the service's own interfaces, workers, group and state. A kernel primitive reaches across services or into the platform.

## User world: `service-worker`

Imported by every hosted service:

| Interface | Functions | Status |
|---|---|---|
| `types` | `payload`, `callable`, `error` | built |
| `group` | `my-id`, `peers`, `place`, over its own group's view | built |
| `peer` | `call`, `broadcast`, to the other members of its group | built |
| `state` | `store`: its own declared state (`map`, `register`, later `lock`, `queue`) | built, replicated between members |
| `log` | structured logging | built |
| `workers` | `spawn`, `stop`, `list`, its own workers | planned |
| streams and events | WASI 0.3 streams; event exports | planned |

Implemented by every hosted service: `lifecycle` (`start`, `stop`, later `health`, `drain`) and `callables` (`invoke`, `drop`).

Capabilities a manifest declares (`network`, `/data`, `/cache`) are permissions within user mode, like file permissions, not kernel mode.

## Kernel world: `kernel-worker`

The user world plus:

| Interface | Allows | Used by | Status |
|---|---|---|---|
| `dynamic` | `describe`, `call` and `session` on any service by name, on behalf of a user | shells, gateways, AI tools | in the WIT; moves from the user world to the kernel world |
| `process` | starting, stopping and watching any worker process on its node | a service manager | planned |
| `manage` | changing the desired state, installing packages, generations | a service manager | planned |
| `introspect` | any service's view, the routing table, link statistics; sending frames on a link directly | monitoring, debugging, a service manager | planned |
| `shm` | mapping zero-copy memory regions with other worker processes on its node | file and data services | planned |
| `privilege` | granting and revoking capabilities and kernel mode; issuing admission credentials | an identity service | planned |
| `exec` | starting a native program in an operating-system sandbox, with only declared files, devices, limits and outbound reach; watching and stopping it | a service that hosts native programs | planned |
| `resources` | setting other workers' limits and priority; skipping per-call metering for itself; ahead-of-time code | a service manager, services on hot paths | planned |

## How the boundary is enforced

A WebAssembly component lists its imports in its binary, so the boundary is checked before anything runs, at no cost per call:

1. `cargo nox pack` and the runtime library's `PackageStore::install` read the component's imports and refuse a package that imports a kernel interface without declaring kernel mode. A service manager refuses it unless root granted kernel mode.
2. The runtime library's linker links kernel interfaces only into components that their host marks as kernel mode. Anywhere else those imports cannot be satisfied, so the component does not start.

Both steps are planned. The protocol defines the interfaces, the runtime library provides the mechanism, and the host (a service manager's daemon) decides which services it marks.

No kernel primitive adds a center. `process`, `exec`, `shm` and `resources` act only on their own node. `manage` and `privilege` change the deployment only through quorum-replicated state, so no single worker holds that power alone.
