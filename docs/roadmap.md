# Roadmap

Priorities: build the part that is new (the capability layer) on mechanisms that are known to work. Checked items exist in the code and are tested; everything else is planned.

## Done

- [x] Cargo workspace and the `noxerve:platform@0.1.0` WIT world (validated in tests)
- [x] `noxerve-placement`: rendezvous placement, views with epochs
- [x] `noxerve-placement`: node profiles and needs, weighted rendezvous in fixed-point arithmetic, `prefer_site`
- [x] `noxerve-replication`: stamps, strict quorum checks, stale-write fencing, freshest read
- [x] `noxerve-datatype`: CBOR values with a callable table, nested callables
- [x] `noxerve-pkg`: manifest, reproducible `.nox` pack, inspect, safe unpack
- [x] Declarative interfaces: per-service WIT, sessions as resources, `[interfaces]` checked against the component by `pack`
- [x] Manifest declarations: `[state.<name>]` with kinds, `[needs]`, `[storage]` spaces, `[capabilities]`
- [x] Settings: the node's profile in `[node]`, `[links.quic]`, link-qualified `join` addresses, used by `run`
- [x] `noxerve` CLI: `pack`, `inspect`, `place`
- [x] `noxerve-runtime`: the NoXerve runtime hosts one WebAssembly worker in wasmtime (component model, `service-worker` world): typed and dynamic calls, sessions, declared state, `callables.invoke`, a memory limit, declared storage spaces as the only files, no sockets, compiled components cached on disk; tested with the hello example component
- [x] `examples/hello`: a service written against the WIT world, built to `wasm32-wasip2` and packed in CI
- [x] CI: format, clippy and tests on Linux, macOS and Windows

## M1: one node

Next is networking between workers, starting with the workers on one node.

- [x] CLI: `install` verifies a package and stores it in the node's content-addressed package store; `run` starts one worker process with its own peer key, listening on a Unix socket or QUIC, until Ctrl-C; `call` calls a worker's functions over that link, with JSON arguments and results (provisional call protocol)
- [x] Callables: the SDK runs a worker's own callables directly; the worker's `callables.drop` runs when the host releases the last handle it took
- [ ] Grant declared `[capabilities]` (today no worker gets sockets, even with `network` declared)
- [x] Unix-socket link between worker processes on one node, with a pool of links that opens them again when needed
- [x] Route typed calls and peer calls between those worker processes: `call --key` runs on the worker placement picks, forwarded once; deadlines; retries only for calls marked idempotent; `peer.broadcast` to every other worker directly
- [x] Callable import and export tables between worker processes (proxying); `callables.drop` when the last remote handle is gone
- [ ] Sessions held by other workers (today a session is returned only to a client connected directly to its worker)
- [ ] The `dynamic` interface: describe, call and open sessions by name, granted with the `admin` capability (what shells and gateways use)
- [ ] Client library for activities (Rust first): connect to any worker of a service, call it, hold callables and sessions

## M2: many nodes

- [x] QUIC link driver with mutual TLS 1.3, and a Unix-socket link driver (`noxerve-net`)
- [x] Gossip membership (SWIM style, `noxerve-membership`): probing, suspicion with Lifeguard timeouts, join through any peer, views with epoch and digest; simulated at 1,000 members
- [x] Membership wired to links: `run --join` through any worker, a timer driving the protocol, only workers of the same service and package in one group, `node.peers` and `node.place` on the live view
- [ ] Admission credentials for links and membership
- [ ] Placement wired to node profiles and service needs
- [ ] Placement modes: `[workers] placement = "distributed"` (default) or `"per-host"`; clients choose the node of a per-host service (this node, a named node, or by key)
- [ ] The `noxerve:platform/process` interface, granted with `[capabilities].process`
- [ ] Booting a node: the OS service manager starts the init service named in the node's configuration, in kernel mode; worker processes outlive the process that started them
- [x] Routing calls and callables between nodes over QUIC (proxying; no third-party handoff)
- [ ] Worker-native services: the `workers` interface (`spawn(where, count, args)`, `stop`, `list`), respecting `[workers] max`
- [x] State kind `map` (CRDT, last writer wins per key): sans-IO replicas with deltas and digest anti-entropy in `noxerve-replication`, replicated between workers by the runtime
- [x] State kind `register` (leaderless quorum, ABD): sans-IO replicas and operations with epoch fencing in `noxerve-replication`, used by the runtime with timeouts and resends
- [x] End-to-end test with three worker processes on one host: join, `whoami`, replicated state, a routed call, a callable invoked through another worker, and a crash detected within the bound
- [ ] End-to-end test with three nodes

## M3: declarative install

- [ ] `deployment.toml` listing the services to run, and `deployment.lock` pinning each package by BLAKE3 hash
- [ ] Generations with rollback
- [ ] Self-hostable sources: any URL, a folder, or other nodes
- [ ] Every node converges on the deployment, with no control plane
- [ ] Package signatures (ed25519)
- [ ] The service management interface (WIT) that the CLI and shells call, implemented by any service manager

## M4: no planned downtime ([updates.md](updates.md))

- [ ] Worker version (generation) in membership, and a per-service serving epoch written by fenced quorum
- [ ] `health` and `drain` lifecycle exports; `pack` requires them
- [ ] Call hints in the manifest (`read-only`, `idempotent`, `destructive` per function): the SDK retries only idempotent calls, and shells and AI tools show the hints
- [ ] Routing fenced by the serving epoch: new calls go only to workers of the serving version
- [ ] Supervision handoff: a new init service takes over a node's running worker processes without restarting them
- [ ] `[workers] surge` capacity
- [ ] A majority-cutover test on the simulator, driven by a test service manager
- [ ] Session handoff, or automatic reconnect in the SDK
- [ ] `pack` checks compatibility with the previous version (WIT and state declarations)
- [ ] `noxerve test --chaos` on the deterministic network simulator

## Later

- [ ] State kinds `counter` and `set` (CRDTs), `lock` and `queue` (leaderless consensus with fencing tokens)
- [ ] Replica placement spread across sites and failure domains
- [ ] Fast paths: a shared-memory link, pairwise between worker processes on one node, co-location by placement key
- [ ] More link drivers (TCP, WebSocket) with framing and encryption added by the core where needed
- [ ] UI services
- [ ] SDK helpers in more languages: Rust first, then Go, Python and JavaScript
- [ ] Base services: distributed files, logging, a database (each in its own repository)
- [ ] Home-lab deployment: packaging and a guide for a few nodes at home
- [ ] Direct third-party handoff of callables
- [ ] WASI 0.3 streams for yielding data
- [ ] Recursive groups, following Astrolabe's zones
- [ ] Optional OCI publishing of packages
- [ ] Embedded nodes (see [platform.md](platform.md)); a possibility, not yet designed
