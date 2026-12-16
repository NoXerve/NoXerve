# NoXerve documentation

| Document | What it covers |
|---|---|
| [architecture.md](architecture.md) | The protocol and the runtime library, nodes, workers and hosts, one process per worker, the embedding API, joining, per-node services, kernel mode, what a service manager does, spawning workers, how a call travels |
| [concepts.md](concepts.md) | Every term, in one meaning each: protocol, runtime library, node, worker, host, client, service manager, shell, service, group, member, view, admission, peer ID, session, callable, state, kernel mode |
| [zero-center.md](zero-center.md) | No special node; the coordination ladder; what physics allows; static stability and fencing |
| [placement.md](placement.md) | Computed placement, gossip membership, node profiles, needs, weights and sites |
| [replication.md](replication.md) | State kinds (map, register, later counter, set, lock, queue), stamps and quorums |
| [primitives.md](primitives.md) | How the workers of a service cooperate. Primitives NoXerve provides: call, stream, event, peer call, group and broadcast, shared state, lock and queue, computed choice, spawn. Patterns composed from them: pool, room |
| [platform.md](platform.md) | What the runtime library needs from a node, link drivers, how NoXerve ships |
| [datatype.md](datatype.md) | Callable values across nodes and languages |
| [contract.md](contract.md) | The contract between a service and the runtime library: definitions, the service rules as assumptions, safety and liveness guarantees, what is not guaranteed |
| [updates.md](updates.md) | Availability goal, updates without downtime (majority cutover), the service manager updating itself, the rules services follow |
| [packages.md](packages.md) | The `.nox` format, `manifest.toml`, `cargo nox`, planned declarative install |
| [sdk.md](sdk.md) | The Rust SDK: writing a service with `noxerve::service!`, callables, state, storage, logging, and how it helps with the service rules |
| [protocol.md](protocol.md) | The NoXerve protocol, version 0 (draft): peer IDs, links (QUIC, Unix sockets) and frames, NoxDataType payloads, placement, stamps and quorums, `.nox` packages, frames between workers and clients, admission and joining, with test vectors in `spec/vectors/` |
| [security.md](security.md) | Link security, sandboxing, capabilities, threat model |
| [roadmap.md](roadmap.md) | What exists, what is next |
| [style.md](style.md) | The README, docs and diagram layout every NoXerve repository uses |

## Design principles

The protocol and the runtime library follow these principles:

1. **Declarative services, with placement transparency.** A service declares only what it is: its interfaces, its state and the kind of that state, what a node must offer to run it (`[needs]`), and how far it may scale (`[workers] min` and `max`). The runtime library alone decides, and hides from the service, which worker serves each call, where workers and copies of state live, and how many workers run and when they start, stop or move. No interface lets a service name a node, an address, a per-node count or a moment to act, and its developer needs no knowledge of the nodes. Failure stays visible: every call returns a result or fails by its deadline. The service follows the [service rules](updates.md#the-rules-every-service-follows); in return the runtime library keeps it correct wherever it runs, and available and elastic while enough eligible nodes are up and connected. See [contract.md](contract.md).
2. **Distributed for scalability and self-adoption, not decentralization for its own sake.** No node is provisioned as a special controller, because that is what blocks a cluster from growing, shrinking and recovering by itself.
3. **State facts, not configuration.** A program states facts to the runtime library (which addresses to listen on, a member to join through, what it presents for admission), and a host states facts about its node (capacity, site, features; planned). Placement, replicas and every other role are computed.
4. **Distribute by deterministic computation.** When every worker can compute an answer from shared inputs, it does not ask anyone.
5. **No DNS.** Services are found by id, not by DNS names.
6. **Event-based.** Everything a service sees is a call or an event.
7. **Build an ecosystem.** Services are self-contained packages, installed by declaration; base services (files, database, shell, logging, auth) are services too.
8. **Light enough for small computers.** A Raspberry Pi should be able to be a node.
9. **One worker per process.** Each worker is its own operating-system process, which embeds the runtime library, with its own peer key and links, so a crash takes down one worker only.
10. **Zero center.** No node, process or committee is special, and no role is held by a single process. Agreement uses the weakest correct form: computed, coordination-free, leaderless quorum, leaderless consensus. A leader may only be a speed-up. No single failure, or failure of a minority, blocks the system. See [zero-center.md](zero-center.md).
11. **Platform independence.** The runtime library is designed to need only a clock, randomness, a task executor, a way to send frames to a neighbour, and memory. Storage is optional, every transport is an optional link driver, and the design assumes no operating system. See [platform.md](platform.md).
12. **Use published mechanisms; invent only where there is a gap.** NoXerve builds on rendezvous hashing, SWIM gossip, CRDTs, ABD quorums, fencing tokens and CapTP semantics, and adds what they lack: storable callables that cross nodes, and the way the pieces fit together.
13. **One implementation, any language.** Hosted services are WebAssembly components, so one host built on the runtime library runs services written in any language.
14. **A protocol and a library, no program.** NoXerve ships no daemon and no command. Every program that runs (a service manager's daemon, a shell, a native worker) belongs to a service built on NoXerve, and embeds the runtime library.
