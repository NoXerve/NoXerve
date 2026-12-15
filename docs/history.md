# History

## 2019–2021: the Node.js prototype

NoXerve started in late 2019 as the successor of an earlier project, NoService, and became a senior project at the Department of Computer Science of National Chiao Tung University in 2020. The project report, *分散式網路服務架構 (Distributed services architecture)*, stated the goal: remove the single point of failure of single-server architectures using microservice ideas, and give service developers an experience "like a game engine", where they focus on the service and not on deployment or networking.

The prototype is preserved under the [`legacy-nodejs`](https://github.com/NoXerve/NoXerve/tree/legacy-nodejs) tag. Unmerged work is kept under the `archive/prototype-2` and `archive/worker-shoaling` tags.

| Part | Size | State |
|---|---|---|
| Runtime library (Node.js; then called NoXerve Agent) | ~13,500 lines | Worked for its main paths. Only WebSocket and in-process transports were implemented; TCP, UDP and Unix sockets were empty stubs. |
| Protocols | ~7,500 lines | Worker affairs (join, leave, handshakes), worker socket, scope, group, service/activity, NSDT, Global Deterministic Random with ACORN |
| Worker group objects | ~600 lines | Variable (ownership moves to the last writer), Locker, sync and async queues |
| Absence Tolerance Record | ~400 lines | Did not run: reused message codes 0x03 and 0x04, called an undefined `broadcast_record_update()`, referenced a missing `no_enough_alive_peers` code, `syncRecord` empty |
| Random Dynamic Master Group | 0 lines | Designed in handwritten notes; the file was empty. Dropped in the rewrite (see below). |
| NoxServiceSystem | ~1,400 lines | Launcher, CLI, worker affairs manager; installer, hosts manager and fundamental services manager were empty files |
| Worker shoaling | stubs | Interfaces only, never merged (2021; tag `archive/worker-shoaling`) |
| Python, Go, Rust, Deno versions of the library | 0 lines | Placeholders |

The last code change was in February 2021.

The prototype had related repositories: NoXerve-Document (architecture notes and diagrams), NoxCommand (the demo service: shell commands across workers), NoxFileSystem-Service (NoxFile, a distributed file system modelled on Ceph), NoXerveServiceSet, NoxDatabase-Service, NoxServiceSystem-Service, NoXerveAgent-Library and NoXerve-Agent-Snippets. Most stopped in 2020, and several held only an initial commit. They were removed from GitHub in 2026; the prototype code itself is kept at the `legacy-nodejs` tag.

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
- Each worker as its own process carrying its own copy of the library, so workers are peers. The rewrite keeps this: each worker is its own process, on its own copy of the NoXerve runtime.
- Base services as ordinary services: NoxFile, NoxDatabase, NoxShell, NoxLogging, NoxAuthenticity, NoxPermission, NoxMonitor, NoxHTTP; apps such as Talksy.
- Target hardware down to a Raspberry Pi.

## What changed in the rewrite, and why

| Prototype | Rewrite | Reason |
|---|---|---|
| The library (then called NoXerve Agent) inside every worker process, one implementation per language (planned) | A process per worker: one WebAssembly worker on its own copy of the NoXerve runtime, which includes wasmtime | Same shape as 2020: each worker is a peer process with its own runtime, and a crash takes down one worker only. The 2020 roadmap rejected thin wrappers as too heavy for small devices and planned one native agent per language. WebAssembly components remove that tradeoff: one runtime implementation, services in any language. An early draft of the rewrite put many workers in one shared process per node; it was rejected to keep crash isolation and to keep every worker a full peer. |
| Node.js | Rust | Small footprint, no garbage-collection pauses, wasmtime is Rust |
| Global Deterministic Random: `random(seed=T, 1..N, k)` | Rendezvous hashing over an epoch-numbered view | GDR remapped almost every key when N changed and could pick a worker twice. See [placement.md](placement.md). |
| Each worker's own list of peers | An agreed view with an epoch | "Everyone computes the same answer" needs everyone to have the same input |
| Absence Tolerance Record: an owner per record, without epochs | State kinds on a coordination ladder (CRDT maps, leaderless quorum registers); stamps `(epoch, sequence)` as fencing tokens; strict quorums | Split brain after a false absence; reads that could miss writes; an owner whose failure blocks writes. See [replication.md](replication.md). |
| Random Dynamic Master Group: a rotating, computed master group that agreed on membership | Dropped. SWIM-style gossip membership; the coordination ladder for everything that needs agreement | A rotating master group is still a center. Membership changes would stop whenever the current group could not be reached, and the handover between groups needed its own agreement. Gossip needs no designated agreer, and rendezvous placement tolerates the brief disagreement gossip allows. An early draft of the rewrite kept the group (computed per epoch and generation); it was removed from the design and the code. See [zero-center.md](zero-center.md). |
| A new "multidirectional NSDT protocol" | Object-capability semantics (CapTP, Cap'n Proto) on WIT resources | Tested semantics for tables, release and third parties. See [datatype.md](datatype.md). |
| Homemade RSA + AES-CBC SecuredNode | QUIC with mutual TLS 1.3; Noise or EDHOC on links without their own encryption | Forward secrecy and authenticated encryption. See [security.md](security.md). |
| A tunnel and handshake per socket; WebSocket only | Link drivers; one connection per pair of workers that talk, many streams; shared memory between workers on one node | Far fewer handshakes; no transport assumed by the core. See [platform.md](platform.md). |
| NoxServiceSystem as one more service, with a launcher | Mechanisms in every runtime, service management in services: each node's init service, a per-host kernel-mode service, starts its worker processes (planned; the project's own service manager is NoxSystem) | No special service to keep alive for the deployment; the init service is local to its node and upgrades like any package |
| `settings.json` with "worker rooms" | `settings.toml` and `.nox` packages with `manifest.toml` | Installable, reproducible service packages |

## The prior-art survey (2026)

Before the rewrite, the design was compared against more than thirty systems. Most mechanisms turned out to be independent rediscoveries of published techniques; the combination and the storable callables that cross nodes did not. The rewrite therefore adopts the published mechanisms by name. See [prior-art.md](prior-art.md).
