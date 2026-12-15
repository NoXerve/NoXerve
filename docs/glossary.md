# Glossary

Old names (Node.js prototype) and new names (Rust rewrite).

| Prototype | Rewrite | Meaning |
|---|---|---|
| NoXerve Agent | **NoXerve runtime** | The library inside each worker process, now in Rust. Every worker process runs on its own copy, which includes wasmtime. The old name is retired. |
| NoXerveServiceSet | **the service set**, running in **kernel mode** (planned) | The official services with privileged interfaces, like processes in Linux kernel mode |
| (none) | shared runtime process → **one process per worker** | Early drafts of the rewrite ran one runtime process per node that ran many workers. That model was dropped: each worker is its own process on its own copy of the NoXerve runtime (the `noxerve-runtime` crate). |
| (none) | **node** | A host: one machine in the deployment. Its `[node]` settings are its profile for placement. Not the 2020 transport "Node" (below). |
| NoxServiceSystem (NSSystem) | **NoxSystem**, a kernel-mode per-host service (planned) | The report's "operating system running on the network", with kernel space and user space. Its worker manager and service manager (installing, updating, starting, stopping, scaling), plus the old launcher, become a service manager. NoXerve itself only provides the mechanisms (init service, process interface, management interface); NoxSystem, in its own repository, is the project's own service manager. |
| Worker | Worker | One instance of a service, running as its own process |
| Service / Activity | Service / Activity | A service and a client of it |
| `Service.define(name, fn)` / `Activity.call(name, …)` | functions of the service's own WIT interface, called through typed proxies | Service functions, declared instead of registered |
| ServiceSocket (`ServiceOfActivity`) and ActivitySocket (`ActivityOfService`) | **Session**: a WIT `resource`, the service's end and the activity's handle | A connection with state of its own |
| Activity purpose and parameters | the session's constructor and its arguments | Why and as whom an activity connects |
| WorkerSocket | `peer.call` | Calls between workers of one service |
| WorkerScope | `peer.broadcast` | One-to-many calls |
| WorkerGroup | the service's workers, sharing its declared state | Workers sharing replicated objects |
| Variable, Locker, SyncQueue, AsyncQueue | **State**: `[state.<name>]` with a `kind` (`map`, `register`; counters, sets, locks and queues planned) | Replicated objects |
| NSDT (NoXerve Supported Data Type) | NoxDataType | Values that can contain callables |
| Callable structure | `callable` | A function passed as a value |
| `handleYielding` / `startYielding` | `stream<T>` in WIT (WASI 0.3); callable sinks until then | Streaming data |
| Global Deterministic Random (GDR) | `place`, `place_on` (rendezvous hashing, weighted by node profile) | Deterministic placement |
| Static global random seed (4096 bytes) | Deployment seed → `ClusterSalt` | Shared input to placement |
| Worker peers list | `View` (epoch + members), spread by gossip | Who exists |
| Random Dynamic Master Group (RDMG), MGMC, MGOTTL, MGGSeed | dropped | A rotating master group, designed in notes but never built. Dropped because a master group is still a center: it must be reachable for membership to change. Gossip membership and the coordination ladder replace it. See [zero-center.md](zero-center.md). |
| Absence Tolerance Record (ATR), on-duty peer, iteration, absence challenge | state kinds; `Stamp` as ordering tag and fencing token; `Quorum` checks | Replicated state without an owner per record. See [replication.md](replication.md). |
| SecuredNode | QUIC + mutual TLS; Noise or EDHOC on links that lack encryption | Encrypted links |
| Node / tunnel / interface (transport layer) | link driver / connection / stream | Transport. Note that "node" now means a host in the deployment, not a transport object. |
| Worker shoaling | recursive groups (planned) | Groups of groups |
| `settings.json` | `settings.toml` | Settings: the node's profile in `[node]`, links, peers to join |
| Service manifest (`manifest.json`) | `manifest.toml` in a `.nox` | Service package |
