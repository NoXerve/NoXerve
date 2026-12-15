# NoXerve documentation

| Document | What it covers |
|---|---|
| [architecture.md](architecture.md) | Nodes (hosts) and workers, one process per worker, the WIT boundary, per-host services, kernel mode, NoxSystem, spawning workers, how a call travels |
| [concepts.md](concepts.md) | Every term: node, worker, peer ID, user, service, interface, activity, session, peer call, state, NoxDataType, view |
| [zero-center.md](zero-center.md) | No special node; the coordination ladder; what physics allows; static stability and fencing |
| [placement.md](placement.md) | Computed placement, gossip membership, node profiles, needs, weights and sites |
| [replication.md](replication.md) | State kinds (map, register, later counter, set, lock, queue), stamps and quorums |
| [platform.md](platform.md) | What the runtime needs from a node, link drivers, how NoXerve ships |
| [datatype.md](datatype.md) | Callable values across nodes and languages |
| [updates.md](updates.md) | Availability goal, updates without downtime (majority cutover), NoxSystem updating itself, the rules services follow |
| [packages.md](packages.md) | The `.nox` format, `manifest.toml`, planned declarative install |
| [sdk.md](sdk.md) | The Rust SDK: writing a service with `noxerve::service!`, callables, state, storage, logging, and how it helps with the service rules |
| [security.md](security.md) | Link security, sandboxing, capabilities, threat model |
| [prior-art.md](prior-art.md) | What NoXerve shares with existing systems, and what is new |
| [history.md](history.md) | The 2019–2021 Node.js prototype, its ideas, and what changed |
| [roadmap.md](roadmap.md) | What exists, what is next |
| [glossary.md](glossary.md) | Old and new names side by side |
| [style.md](style.md) | The README, docs and diagram layout every NoXerve repository uses |

## Design principles

These come from the original project's planning board and design, and still hold:

1. **Distributed for scalability and self-adoption, not decentralization for its own sake.** No node is provisioned as a special controller, because that is what blocks a cluster from growing, shrinking and recovering by itself.
2. **Say no to config, say yes to settings.** Operators state facts about a node (its capacity, site and features, which link to listen on, a peer to join). Placement, replicas and every other role are computed.
3. **Distribute by deterministic computation.** When every worker can compute an answer from shared inputs, it does not ask anyone.
4. **No DNS.** Services are found by id, not by DNS names.
5. **Event-based.** Everything a service sees is a call or an event.
6. **Build an ecosystem.** Services are self-contained packages, installed by declaration; base services (files, database, shell, logging, auth) are services too.
7. **Light enough for small computers.** A Raspberry Pi should be able to be a node.
8. **One worker per process.** Each worker is its own operating-system process, on its own copy of the NoXerve runtime, with its own peer key and links, so a crash takes down one worker only. This matches the 2020 design, in which each worker process carried its own copy of the library.

Four principles are new in the rewrite:

9. **Zero center.** No node, process or committee is special, and no role is held by a single process. Agreement uses the weakest correct form: computed, coordination-free, leaderless quorum, leaderless consensus. A leader may only be a speed-up. No single failure, or failure of a minority, blocks the system. See [zero-center.md](zero-center.md).
10. **Platform independence.** The core needs a clock, randomness, a task executor, a way to send frames to a neighbour, and memory. Storage is optional, every transport is an optional link driver, and no operating system is assumed. See [platform.md](platform.md).
11. **Adopt published mechanisms; invent only where there is a gap.** The prior-art survey showed that most of the prototype's algorithms were reinventions. The rewrite uses the known versions (rendezvous hashing, SWIM gossip, CRDTs, ABD quorums, fencing tokens, CapTP semantics) and keeps the novelty for the integration and for storable callables that cross nodes.
12. **One implementation, any language.** The prototype planned a separate native library per language. WebAssembly components make one runtime implementation enough.
