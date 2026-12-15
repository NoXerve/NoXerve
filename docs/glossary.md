# Glossary

Old names (Node.js prototype) and new names (Rust rewrite).

| Prototype | Rewrite | Meaning |
|---|---|---|
| NoXerve Agent | NoXerve runtime | The thing that runs on each machine. The agent was a library inside each worker; the runtime hosts many workers. |
| NoxServiceSystem (NSSystem) | the runtimes, together | Installing, starting and scaling services |
| Worker | Worker | One instance of a service on one machine |
| Service / Activity | Service / Activity | A service and a client of it |
| `Service.define` / `Activity.call` | `service.handle-call` / `session.call` | Service functions |
| WorkerSocket | `worker-socket` | One-to-one channel between workers |
| WorkerScope | `scope` | One-to-many broadcast |
| WorkerGroup | `group` | Workers sharing replicated objects |
| Variable, Locker, SyncQueue, AsyncQueue | `variable` (locker and queues planned) | Replicated objects |
| NSDT (NoXerve Supported Data Type) | NoxDataType | Values that can contain callables |
| Callable structure | `callable` | A function passed as a value |
| `handleYielding` / `startYielding` | planned (WASI streams) | Streaming data |
| Global Deterministic Random (GDR) | `place` (rendezvous hashing) | Deterministic placement |
| Static global random seed (4096 bytes) | Deployment seed → `ClusterSalt` | Shared input to placement |
| Worker peers list | `View` (epoch + members) | Who exists |
| Random Dynamic Master Group (RDMG), MGMC, MGOTTL, MGGSeed | `MasterSchedule`, `master-group-size`, rotation interval, generation | The rotating group that agrees on views |
| Absence Tolerance Record (ATR), on-duty peer, iteration, absence challenge | Replicated record, owner, `Stamp`, epoch change | Quorum-replicated records |
| SecuredNode | QUIC + mutual TLS | Encrypted transport |
| Node / tunnel / interface | `noxerve-net` connection / stream | Transport |
| Worker shoaling | recursive groups (planned) | Groups of groups |
| `settings.json` | `settings.toml` | Runtime settings |
| Service manifest (`manifest.json`) | `manifest.toml` in a `.nox.tar.zst` | Service package |
