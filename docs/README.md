# NoXerve documentation

| Document | What it covers |
|---|---|
| [architecture.md](architecture.md) | Nodes (hosts) and workers, one process per worker, the WIT boundary, per-host services, kernel mode, booting a node and service managers, spawning workers, how a call travels |
| [concepts.md](concepts.md) | Every term: node, worker, peer ID, user, service, interface, activity, session, peer call, state, NoxDataType, view |
| [zero-center.md](zero-center.md) | No special node; the coordination ladder; what physics allows; static stability and fencing |
| [placement.md](placement.md) | Computed placement, gossip membership, node profiles, needs, weights and sites |
| [replication.md](replication.md) | State kinds (map, register, later counter, set, lock, queue), stamps and quorums |
| [primitives.md](primitives.md) | How the workers of a service cooperate. Primitives NoXerve provides: call, stream, event, peer call, group and broadcast, shared state, lock and queue, computed choice, spawn. Patterns composed from them: pool, room |
| [platform.md](platform.md) | What the runtime needs from a node, link drivers, how NoXerve ships |
| [datatype.md](datatype.md) | Callable values across nodes and languages |
| [updates.md](updates.md) | Availability goal, updates without downtime (majority cutover), the service manager updating itself, the rules services follow |
| [packages.md](packages.md) | The `.nox` format, `manifest.toml`, planned declarative install |
| [sdk.md](sdk.md) | The Rust SDK: writing a service with `noxerve::service!`, callables, state, storage, logging, and how it helps with the service rules |
| [protocol.md](protocol.md) | The NoXerve protocol, version 0 (draft): peer IDs, links (QUIC, Unix sockets) and frames, NoxDataType payloads, placement, stamps and quorums, `.nox` packages, with test vectors in `spec/vectors/` |
| [security.md](security.md) | Link security, sandboxing, capabilities, threat model |
| [roadmap.md](roadmap.md) | What exists, what is next |
| [style.md](style.md) | The README, docs and diagram layout every NoXerve repository uses |

## Design principles

NoXerve follows these principles:

1. **Distributed for scalability and self-adoption, not decentralization for its own sake.** No node is provisioned as a special controller, because that is what blocks a cluster from growing, shrinking and recovering by itself.
2. **Say no to config, say yes to settings.** Operators state facts about a node (its capacity, site and features, which link to listen on, a peer to join). Placement, replicas and every other role are computed.
3. **Distribute by deterministic computation.** When every worker can compute an answer from shared inputs, it does not ask anyone.
4. **No DNS.** Services are found by id, not by DNS names.
5. **Event-based.** Everything a service sees is a call or an event.
6. **Build an ecosystem.** Services are self-contained packages, installed by declaration; base services (files, database, shell, logging, auth) are services too.
7. **Light enough for small computers.** A Raspberry Pi should be able to be a node.
8. **One worker per process.** Each worker is its own operating-system process, on its own copy of the NoXerve runtime, with its own peer key and links, so a crash takes down one worker only.

9. **Zero center.** No node, process or committee is special, and no role is held by a single process. Agreement uses the weakest correct form: computed, coordination-free, leaderless quorum, leaderless consensus. A leader may only be a speed-up. No single failure, or failure of a minority, blocks the system. See [zero-center.md](zero-center.md).
10. **Platform independence.** The core needs a clock, randomness, a task executor, a way to send frames to a neighbour, and memory. Storage is optional, every transport is an optional link driver, and no operating system is assumed. See [platform.md](platform.md).
11. **Use published mechanisms; invent only where there is a gap.** NoXerve builds on rendezvous hashing, SWIM gossip, CRDTs, ABD quorums, fencing tokens and CapTP semantics, and adds what they lack: storable callables that cross nodes, and the way the pieces fit together.
12. **One implementation, any language.** Services are WebAssembly components, so one runtime implementation serves every language.
