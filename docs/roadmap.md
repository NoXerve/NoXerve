# Roadmap

Priorities follow the prior-art survey: build the part that is new (the capability layer) on mechanisms that are known to work.

## Done

- [x] Cargo workspace and the `noxerve:agent@0.1.0` WIT world (validated in tests)
- [x] `noxerve-placement`: rendezvous placement, views with epochs, rotating master schedule
- [x] `noxerve-replication`: stamps, strict quorum checks, stale-write fencing, freshest read
- [x] `noxerve-datatype`: CBOR values with a callable table, nested callables
- [x] `noxerve-pkg`: manifest, reproducible `.nox` pack, inspect, safe unpack
- [x] `noxerve` CLI: `pack`, `inspect`, `place`
- [x] `examples/hello`: a service written against the WIT world

## Milestone 1: one machine

- [ ] Host services in wasmtime (component model, `service-worker` world)
- [ ] Install, start, stop packages from `.nox`
- [ ] Enforce manifest capabilities and memory limits
- [x] Declarative interfaces: per-service WIT, sessions as resources, `[interfaces]` and `[state]` in the manifest, checked by `pack`
- [ ] Route typed calls, sessions and peer calls between local workers (in memory)
- [ ] Callable tables within one runtime; `callables.invoke` and `callables.drop`
- [ ] Build the hello example to `wasm32-wasip2` in CI

## Milestone 2: many machines

- [ ] `noxerve-net`: QUIC with mutual TLS 1.3, one connection per peer, multiplexed streams
- [ ] Join credentials and view changes agreed by the master group
- [ ] Cross-runtime calls and callable import/export tables (proxying; no third-party handoff yet)
- [ ] Failure domains in settings and replica placement

## Milestone 3: replicated state

- [ ] Per-group replication with an embedded Raft
- [ ] `variable` with migrating ownership, hysteresis and a home node
- [ ] Locker and queues (the prototype's LockerScope and QueueScope)
- [ ] Callables stored in variables

## Milestone 4: ecosystem

- [ ] Package signatures (ed25519) and peer-to-peer package distribution
- [ ] Base services: NoxFile, NoxLogging, NoxShell (with the `process` capability), NoxDatabase
- [ ] SDK helpers for Rust, then Go, Python and JavaScript service authors
- [ ] Optional OCI publishing of packages

## Later

- [ ] Recursive groups ("worker shoaling"), following Astrolabe's zones
- [ ] Direct third-party handoff of callables
- [ ] WASI 0.3 streams for yielding data (the prototype's `startYielding`)
- [ ] A browser activity library
