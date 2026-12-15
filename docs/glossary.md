# Glossary

Old names (Node.js prototype) and new names (Rust rewrite).

| Prototype | Rewrite | Meaning |
|---|---|---|
| NoXerve Agent | NoXerve runtime | The thing that runs on each machine. The agent was a library inside each worker; the runtime hosts many workers. |
| NoxServiceSystem (NSSystem) | the runtimes, together | Installing, starting and scaling services |
| Worker | Worker | One instance of a service on one machine |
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
| Global Deterministic Random (GDR) | `place` (rendezvous hashing) | Deterministic placement |
| Static global random seed (4096 bytes) | Deployment seed → `ClusterSalt` | Shared input to placement |
| Worker peers list | `View` (epoch + members) | Who exists |
| Random Dynamic Master Group (RDMG), MGMC, MGOTTL, MGGSeed | `MasterSchedule`, `master-group-size`, rotation interval, generation | The rotating group that agrees on views |
| Absence Tolerance Record (ATR), on-duty peer, iteration, absence challenge | Replicated record, owner, `Stamp`, epoch change | Quorum-replicated records |
| SecuredNode | QUIC + mutual TLS | Encrypted transport |
| Node / tunnel / interface | `noxerve-net` connection / stream | Transport |
| Worker shoaling | recursive groups (planned) | Groups of groups |
| `settings.json` | `settings.toml` | Runtime settings |
| Service manifest (`manifest.json`) | `manifest.toml` in a `.nox` | Service package |
