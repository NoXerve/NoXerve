# History

## 2019–2021: the Node.js prototype

NoXerve started in late 2019 as the successor of an earlier project, NoService, and became a senior project at the Department of Computer Science of National Chiao Tung University in 2020. The project report, *分散式網路服務架構 (Distributed services architecture)*, stated the goal: remove the single point of failure of single-server architectures using microservice ideas, and give service developers an experience "like a game engine", where they focus on the service and not on deployment or networking.

The prototype is preserved under the [`legacy-nodejs`](https://github.com/NoXerve/NoXerve/tree/legacy-nodejs) tag. Unmerged work is kept under the `archive/prototype-2` and `archive/worker-shoaling` tags.

| Part | Size | State |
|---|---|---|
| NoXerve Agent (Node.js) | ~13,500 lines | Worked for its main paths. Only WebSocket and in-process transports were implemented; TCP, UDP and Unix sockets were empty stubs. |
| Protocols | ~7,500 lines | Worker affairs (join, leave, handshakes), worker socket, scope, group, service/activity, NSDT, Global Deterministic Random with ACORN |
| Worker group objects | ~600 lines | Variable (ownership moves to the last writer), Locker, sync and async queues |
| Absence Tolerance Record | ~400 lines | Did not run: reused message codes 0x03 and 0x04, called an undefined `broadcast_record_update()`, referenced a missing `no_enough_alive_peers` code, `syncRecord` empty |
| Random Dynamic Master Group | 0 lines | Designed in handwritten notes; the file was empty |
| NoxServiceSystem | ~1,400 lines | Launcher, CLI, worker affairs manager; installer, hosts manager and fundamental services manager were empty files |
| Worker shoaling | stubs | Interfaces only, never merged (2021; tag `archive/worker-shoaling`) |
| Python, Go, Rust, Deno agents | 0 lines | Placeholders |

The last code change was in February 2021.

Related repositories in the organization: NoXerve-Document (architecture notes and diagrams), NoxCommand (the demo service: shell commands across workers), NoxFileSystem-Service (NoxFile, a distributed file system modelled on Ceph), NoXerveServiceSet, NoxDatabase-Service, NoxServiceSystem-Service, NoXerveAgent-Library, NoXerve-Agent-Snippets. Most stopped in 2020; several contain only an initial commit.

## Ideas that carried over

From the planning board's "philosophy" list:

- **"Distributed not for decentralize but for scalability and self adoption."**
- **"Say no to config, say yes to settings."**
- **"Distributing by deterministic random."**
- **"No DNS."** **"Event-base."** **"Build ecosystem."**

From the design:

- Services made of workers; activities as clients; service functions; worker sockets, scopes, groups.
- Callables as data (NSDT, now [NoxDataType](datatype.md)).
- Placement computed from a shared seed instead of asked of a scheduler.
- A rotating, computed master group instead of a fixed controller.
- Base services as ordinary services: NoxFile, NoxDatabase, NoxShell, NoxLogging, NoxAuthenticity, NoxPermission, NoxMonitor, NoxHTTP; apps such as Talksy.
- Target hardware down to a Raspberry Pi.

## What changed in the rewrite, and why

| Prototype | Rewrite | Reason |
|---|---|---|
| A NoXerve Agent library inside every worker process | One runtime per machine hosting WebAssembly workers | The 2020 roadmap rejected thin wrappers as too heavy for small machines and planned one native agent per language. WebAssembly components remove that tradeoff: one runtime, services in any language. |
| Node.js | Rust | Small footprint, no garbage-collection pauses, wasmtime is Rust |
| Global Deterministic Random: `random(seed=T, 1..N, k)` | Rendezvous hashing over an epoch-numbered view | GDR remapped almost every key when N changed and could pick a worker twice. See [placement.md](placement.md). |
| Each worker's own list of peers | An agreed view with an epoch | "Everyone computes the same answer" needs everyone to have the same input |
| Absence Tolerance Record without epochs | Stamps `(epoch, sequence)`, strict quorums | Split brain after a false absence; reads that could miss writes. See [replication.md](replication.md). |
| RDMG seed chain | Masters computed per (epoch, generation), rotation counted in a replicated log | Agreement on when to rotate and on handing over state. See [placement.md](placement.md). |
| A new "multidirectional NSDT protocol" | Object-capability semantics (CapTP, Cap'n Proto) on WIT resources | Tested semantics for tables, release and third parties. See [datatype.md](datatype.md). |
| Homemade RSA + AES-CBC SecuredNode | QUIC with mutual TLS 1.3 | Forward secrecy and authenticated encryption. See [security.md](security.md). |
| A tunnel and handshake per socket | One connection per machine pair, many streams | Far fewer handshakes |
| NoxServiceSystem as one more service | Service management inside every runtime | No special service to keep alive |
| `settings.json` with "worker rooms" | `settings.toml` and `.nox.tar.zst` packages with `manifest.toml` | Installable, reproducible service packages |

## The prior-art survey (2026)

Before the rewrite, the design was compared against more than thirty systems. Most mechanisms turned out to be independent rediscoveries of published techniques; the combination and the storable cross-machine callables did not. The rewrite therefore adopts the published mechanisms by name. See [prior-art.md](prior-art.md).
