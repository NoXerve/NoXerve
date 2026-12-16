# NoXerve documentation

| Document | What it covers |
|---|---|
| [architecture.md](architecture.md) | The protocol and the runtime library, nodes, workers and hosts, one process per worker, the embedding API, joining, per-node services, kernel mode, what a service manager does, spawning workers, how a call travels |
| [concepts.md](concepts.md) | The glossary: every term in one plain sentence, in the order of the ontology, each linked to its formal definition |
| [zero-center.md](zero-center.md) | No special node; the coordination ladder; what physics allows; static stability and fencing |
| [placement.md](placement.md) | Computed placement, gossip membership, node profiles, needs, weights and clusters |
| [replication.md](replication.md) | State kinds (keyed state, log, blob, later counter, set, queue), tags and quorums |
| [foundations.md](foundations.md) | The ontology: every concept as a mathematical object, stated categorically, from processes, cost and clusters to calls, agreement and faults; then the runtime primitives built from them, each with its laws and the tests that check them: merge, reduction, tag order, quorum system, placement, fan-out tree, task groups, effect keys, agreed sequence, epoch counter; when coordination is needed; composition and cost laws |
| [primitives.md](primitives.md) | The service primitives services are written with, and the laws each asks for: call, stream, event, task group, gather, reduce and scan, state, select, hold, queue, fenced effects, workers. Patterns composed from them: pool, room, scatter-gather, pipeline |
| [platform.md](platform.md) | What the runtime library needs from a node, link drivers, how NoXerve ships |
| [datatype.md](datatype.md) | Callable values across nodes and languages |
| [contract.md](contract.md) | The contract between a service and the runtime library: definitions, the service rules as assumptions, safety and liveness guarantees, what is not guaranteed |
| [updates.md](updates.md) | Availability goal, updates without downtime (majority cutover), the service manager updating itself, the rules services follow |
| [packages.md](packages.md) | The `.nox` format, `manifest.toml`, signatures and revocation, `cargo noxerve`, planned declarative install |
| [sdk.md](sdk.md) | The Rust SDK: writing a service with `noxerve::service!`, callables, state, storage, logging, and how it helps with the service rules |
| [protocol.md](protocol.md) | The NoXerve protocol, version 0 (draft): peer IDs, links (QUIC, Unix sockets) and frames, NoxDataType payloads, placement, tags and quorums, `.nox` packages with their signatures and revocation lists, frames between workers and clients, admission and joining, with test vectors in `spec/vectors/` |
| [security.md](security.md) | Threat model and fault bounds, link security, sandboxing, capabilities, package signatures |
| [roadmap.md](roadmap.md) | What exists, what is next |
| [style.md](style.md) | The README, docs and diagram layout every NoXerve repository uses |

## Design principles

The protocol and the runtime library follow these principles:

1. **Declarative services, with placement transparency.** A service declares only what it is: its interfaces, its state and the kind of that state, what a node must offer to run it (`[needs]`), and how far it may scale (`[workers] min` and `max`). The runtime library alone decides, and hides from the service, which worker serves each call, where workers and copies of state live, and how many workers run and when they start, stop or move. No interface lets a service name a node, an address, a per-node count or a moment to act, and its developer needs no knowledge of the nodes. Failure stays visible: every call returns a result or fails by its deadline. The service follows the [service rules](updates.md#the-rules-every-service-follows); in return the runtime library keeps it correct wherever it runs, and available and elastic while enough eligible nodes are up and connected. See [contract.md](contract.md).
2. **Parallel by default, coordinated only where correctness requires it.** Every operation states the laws it obeys: a function is `read-only`, `idempotent` or `once`; a combiner is associative, has an identity, is commutative; a state kind merges. Each law lets the runtime library change how an operation runs without changing its result: an associative combiner lets it split and regroup work, a commutative one lets it combine parts in any order, an idempotent function or merge lets it repeat them, and any parts may run at once or one after another, on any worker. The runtime library takes those freedoms by default and never takes one the laws do not give. It coordinates only where the declared laws cannot keep a result or a declared invariant correct, and then in the weakest correct form of the coordination ladder. A service's results therefore depend neither on where its work runs (principle 1) nor on its order, grouping, repetition or degree of parallelism. The SDK refuses code that relies on a law it was not given, and packing refuses a function without one; a declared law that is false is a bug in the service. See [foundations.md](foundations.md) and [primitives.md](primitives.md).
3. **Distributed for scalability and self-adoption, not decentralization for its own sake.** No node is provisioned as a special controller, because that is what blocks a root cluster from growing, shrinking and recovering by itself.
4. **State facts, not configuration.** A program states facts to the runtime library (which addresses to listen on, a worker to join through, what it presents for admission), and a host states facts about its node (capacity, cluster, features; planned). Placement, replicas and every other role are computed.
5. **Distribute by deterministic computation.** When every worker can compute an answer from shared inputs, it does not ask anyone. This is the computed rung of principle 2.
6. **No DNS.** Services are found by id, not by DNS names.
7. **Event-based.** Everything a service sees is a call or an event.
8. **Build an ecosystem.** Services are self-contained packages, installed by declaration; base services (files, database, shell, logging, auth) are services too.
9. **Light enough for small computers.** A Raspberry Pi should be able to be a node.
10. **One worker per process.** Each worker is its own operating-system process, which embeds the runtime library, with its own peer key and links, so a crash takes down one worker only.
11. **Zero center.** No node, process or committee is special, and no role is held by a single process. Agreement uses the weakest correct form: computed, coordination-free, leaderless quorum, leaderless consensus, as principle 2 requires. A leader may only be a speed-up. No single failure, or failure of a minority of a key's replicas, blocks that key, and no failure blocks a key none of whose replicas it meets. See [zero-center.md](zero-center.md).
12. **Platform independence.** The runtime library is designed to need only a clock, randomness, a task executor, a way to send frames to a neighbour, and memory. Storage is optional, every transport is an optional link driver, and the design assumes no operating system. See [platform.md](platform.md).
13. **Use published mechanisms; invent only where there is a gap.** NoXerve builds on rendezvous hashing, SWIM gossip, CRDTs, ABD quorums, fencing and CapTP semantics, and adds what they lack: storable callables that cross nodes, and the way the pieces fit together.
14. **One implementation, any language.** Hosted services are WebAssembly components, so one host built on the runtime library runs services written in any language.
15. **A protocol and a library, no program.** NoXerve ships no daemon and no command. Every program that runs (a service manager's daemon, a shell, a program worker) belongs to a service built on NoXerve, and embeds the runtime library.
