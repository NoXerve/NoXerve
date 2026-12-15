# NoXerve documentation

| Document | What it covers |
|---|---|
| [architecture.md](architecture.md) | The runtime, services and workers, the WIT boundary, how a call travels |
| [concepts.md](concepts.md) | Every term: service, worker, interface, activity, session, peer call, state, NoxDataType, view |
| [placement.md](placement.md) | Coordinator-free placement, membership views, the rotating master group |
| [replication.md](replication.md) | Epoch-fenced quorum records, migrating ownership |
| [datatype.md](datatype.md) | Callable values across machines and languages |
| [packages.md](packages.md) | The `.nox` format and `manifest.toml` |
| [security.md](security.md) | Transport security, sandboxing, capabilities, threat model |
| [prior-art.md](prior-art.md) | What NoXerve shares with existing systems, and what is new |
| [history.md](history.md) | The 2019–2021 Node.js prototype, its ideas, and what changed |
| [roadmap.md](roadmap.md) | What exists, what is next |
| [glossary.md](glossary.md) | Old and new names side by side |

## Design principles

These come from the original project's planning board and still hold:

1. **Distributed for scalability and self-adoption, not decentralization for its own sake.** No machine is provisioned as a special controller, because that is what blocks a cluster from growing, shrinking and recovering by itself.
2. **Say no to config, say yes to settings.** Operators state facts (where to store data, which address to listen on, a peer to join). Roles such as placement, masters and replicas are computed.
3. **Distribute by deterministic computation.** When every node can compute an answer from shared inputs, it does not ask anyone.
4. **No DNS.** Services are found by id through the runtimes, not by host names.
5. **Event-based.** Everything a service sees is a call or an event.
6. **Build an ecosystem.** Services are self-contained packages, installed by declaration; base services (files, database, shell, logging, auth) are services too.
7. **Light enough for small machines.** A Raspberry Pi should be able to run a runtime.

Two principles are new in the rewrite:

8. **Adopt published mechanisms; invent only where there is a gap.** The prior-art survey showed that most of the prototype's algorithms were reinventions. The rewrite uses the known versions (rendezvous hashing, epoch-fenced quorums, rotating coordinators, CapTP semantics) and keeps the novelty for the integration and for storable cross-machine callables.
9. **One runtime, any language.** The prototype planned a separate native agent per language. WebAssembly components make one runtime enough.
