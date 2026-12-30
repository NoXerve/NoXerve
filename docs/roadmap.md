# Roadmap

Terms, boundaries, versions and owners are defined in [model.md](model.md).

Priorities: build the part that is new (callables that cross nodes as handles) on mechanisms that are known to work. Checked items exist in the code and are tested; everything else is planned.

NoXerve is the protocol and a WebAssembly library that each service links, like a shared library, run by a thin host that a program embeds; the node compiles it once and every service shares the compiled code ([decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)). The code today is still the Rust crates that the WebAssembly library is to be made from, so the checked items below describe that Rust code. How it becomes the WebAssembly library is [the move](#the-move-to-the-webassembly-library), the second section below.

## Done

- [x] Cargo workspace and the `noxerve:platform@0.1.0` WIT world (validated in tests)
- [x] `noxerve-placement`: rendezvous placement, views with epochs
- [x] `noxerve-placement`: node profiles and needs, weighted rendezvous in fixed-point arithmetic, `prefer_cluster`
- [x] `noxerve-replication`: stamps, strict quorum checks, stale-write fencing, freshest read
- [x] `noxerve-datatype`: CBOR values with a callable table, nested callables
- [x] `noxerve-pkg`: manifest, reproducible `.nox` pack, inspect, safe unpack
- [x] Package digest over the tar stream, the same whatever compressed it
- [x] Package signatures: Ed25519 over the digest in a `.nox.sig` file next to the package; a package trust set of publisher and revocation keys next to the credential issuers; `PackageStore` admits only trusted, unrevoked packages (fail closed), or unsigned ones when a development host allows them; signed revocation lists of digests and keys, ordered by epoch, never by date; `cargo noxerve keygen`, `sign`, `pack --sign`, `verify`, `revoke`, and the signer in `inspect`; `spec/vectors/signing.json`
- [x] Threshold trust roots: publisher, revocation and issuer keys that any `k` of `n` key holders sign with (FROST, RFC 9591), with ordinary Ed25519 signatures; key records that prove the declared `k`; keys by a dealer, by splitting an existing key, or by distributed key generation; signing rounds driven by `cargo noxerve threshold`, with files passed between holders; package and credential trust sets that list each root's `k` and `n`; `spec/vectors/threshold.json`, refusal tests and fuzzing
- [x] Declarative interfaces: per-service WIT, sessions as resources, `[interfaces]` checked against the component by `cargo noxerve pack`
- [x] Manifest declarations: `[state.<name>]` with kinds, `[needs]`, `[storage]` spaces, `[capabilities]`
- [x] `cargo noxerve`: `pack`, `inspect`, `place`, `keygen`, `sign`, `verify`, `revoke`, `threshold`, `credential prepare`, as build tools for service authors
- [x] Hosting a service's WebAssembly component in today's Rust code (wasmtime, component model, `service-worker` world): typed calls, calls by name, sessions, declared state, `callables.invoke`, a memory limit, declared storage spaces as the only files, no sockets, compiled components cached on disk; tested with the hello example component
- [x] `examples/hello`: a service written against the WIT world, built to `wasm32-wasip2` and packed in CI
- [x] CI: format, clippy and tests on Linux, macOS and Windows
- [x] Fuzzing (`fuzz/`, cargo-fuzz): frames between workers, NoxDataType payloads, membership messages, both sides of the Unix-link handshake, manifests, unpacking a package's tar stream, package signatures and revocation lists, caller credentials, and the values of threshold keys; corpora seeded from `spec/vectors`; every target each night in CI

## The move to the WebAssembly library

NoXerve's architecture is one method. The protocol and a WebAssembly library, NoXerve, are packed with a WebAssembly virtual machine. A program embeds them with a thin host, which gives NoXerve the network, files, clock and entropy through its imports. Services are thin WebAssembly components that link NoXerve like a shared library and use it through the SDK; every worker runs in its own WebAssembly VM instance with NoXerve linked in and does its own membership, links and replication, and workers on a node share only files: the code cache, the package store and the node's folders. NoXerve is never a process: processes are the host's, and a node runs its workers across many of them, and across many cores. The rules for what is WebAssembly and what is host (W1, H1 to H4, D1, S1, S2, M1, U1 and C1) are in [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library).

**What is built today.** Of the steps below, only the first, these docs, is done. The code is still today's Rust code (`noxerve-runtime` and the crates it is built from). A host such as [`examples/host-wasm`](../examples/host-wasm) or NoxSystem's `noxsysd` embeds it and runs one service's component in each worker process, so every worker process carries a whole copy of NoXerve's logic in machine code. The examples `pair`, `hold`, `local` and `challenges` are Rust programs on that code. They test its mechanisms, and are not a way to use NoXerve. Every mechanism the milestones below list (membership, admission, holds, replicated state, placement, routing, effect keys) moves into the WebAssembly library unchanged; only where it runs changes.

The move follows fifteen steps, docs first and then code. Each code step ships alone, with CI's three workflows green, and the old path stays until step 9 deletes it.

0. **Docs.** The docs describe the one method and its rules, and mark plainly what is built.
   - *Today:* this is that step. The intro of the [README](../README.md) states the architecture, and its status line and this section state what is built.
1. **Versions and levels on the wire and in manifests.** A hello carries a range of envelope versions, negotiated per link; member records carry NoXerve's version, the API levels it serves and its health; a manifest states `[service] min-level` and `target-level`; placement keeps every worker on a node that can serve its group's level. Behaviour stays the same until a second level exists. The scheme is in [Versions and levels](#versions-and-levels).
   - *Today:* one envelope version, and a hello with another one ends the link; one platform WIT, `noxerve:platform@0.1.0`, and no level in manifests.
2. **Many workers of many services in one host program,** still compiled into the host as Rust. Each worker keeps its own NoXerve state, membership, links and replication for its group, and the workers share only files: compiled code, the package store and the node's folders. Nothing is shared at run time, so nothing becomes a choke point ([Parallelism on a node](#parallelism-on-a-node)). Memory falls at once.
   - *Today:* each worker process carries its own NoXerve with its own membership and links, and a host runs the workers of one service only.
3. **The core finished, and the host born.** The driver's four interfaces become the host interface, `noxerve-host` starts with its list of modules, each with the rule that places it outside WebAssembly, and a CI check of that list, and the engine settings that D1 needs are fixed. The `Worker` API becomes internal.
   - *Today:* the sans-IO crates (`noxerve-membership`, `noxerve-placement`, `noxerve-replication`, `noxerve-machine`, `noxerve-datatype`) do no IO, every task, listener, link, wait and stored file of a worker goes through the driver's interfaces, and a seeded world runs groups of whole workers in one thread ([Hardening](#hardening)). Splitting the mesh into machines run by one driver loop is in progress.
4. **Five benchmarks** in the costs harness: crypto inside and outside WebAssembly (`crypto-placement`, which decides where checking signatures and hashing run), the QUIC link inside and outside it (`link-placement`, the review condition of QUIC's place in the host), the cost of a crossing, the pause of a live swap, and throughput by cores on one node. They run before the WebAssembly build ([Decisions pending](#decisions-pending)).
   - *Today:* none of the five is measured.
5. **Kernel interfaces in the host:** `process`, `exec`, `sync` and `keys`, each a new import granted only to components in kernel mode.
   - *Today:* the kernel interfaces `dynamic` and `manage` ([architecture.md](architecture.md#kernel-mode-and-user-mode)).
6. **The client component.** The client side of the protocol becomes one WebAssembly component, which every client language loads through its own WebAssembly runtime (wasmtime-py, jco and others). The command lines of NoxSystem, NoxShell and the other sibling repositories move onto it, keeping their behaviour, and the implementations kept for each language go away.
   - *Today:* the client is a module of `noxerve-runtime`, and [`clients/python`](../clients/python) is a client of its own for Python.
7. **The examples move.** `pair`, `hold` and `challenges` become components under a test host; `local` becomes a component plus a Python program that loads the client component; `host-wasm` becomes `examples/host`, the reference host. Then the services of the sibling repositories become components. Each example and each repository moves on its own.
   - *Today:* `hello` is a component; `pair`, `hold`, `local` and `challenges` are Rust programs on today's code.
8. **NoXerve builds as a WebAssembly library.** `noxerve-host` compiles it once per node to machine code, caches it, and links it into each service as it loads, in as many processes and threads as the program chooses. The simulator runs this build, the file that ships, and nothing else; CI compares the traces of one seed between this build and the build compiled into the host while both exist. The build compiled in remains until this one passes.
   - *Today:* the host compiles service components with wasmtime and caches the compiled code on disk; NoXerve's own logic is machine code in each worker process.
9. **The old path deleted:** `Worker`, `WorkerBuilder`, `Functions`, the paths of workers that are Rust programs, the one-service rule of today's host. A CI check keeps any published crate from exporting an API that embeds NoXerve's logic. Nothing uses them after steps 6 to 8.
10. **NoXerve as a signed package:** the package format, a `libraries` signing role, verification in the host, compilation ahead of time, slots and tries, and activation by a rolling restart of workers ([packages.md](packages.md#noxerve-itself-as-a-package), [updates.md](updates.md#updating-noxerve-itself)). Updates work without a live swap.
    - *Today:* signatures, revocation lists and threshold keys are built for services' packages.
11. **Live swap,** an optimization of step 10: a new release of NoXerve takes over a running worker's state in the same process.
12. **Rollouts in NoxSystem:** NoXerve's package in the cluster record's platform entry, waves, gates, and levels shown in NoxShell. It uses steps 1 and 10.
13. **Thin services.** The SDK becomes stubs over NoXerve's imports by level plus law types; encoding leaves the guest; level 1 runs beside level 2, so old packages keep running.
    - *Today:* the Rust SDK refuses at compile time a call without a deadline and code that relies on a law it was not given ([sdk.md](sdk.md#what-does-not-compile)), but still compiles retries, gathers, encoding and the callables registry into each component ([sdk.md](sdk.md#how-the-sdk-is-built)).
14. **NoxSystem's process groupings.** NoxSystem's host groups workers into processes by worker, by service, by publisher, or with declared services isolated, as its policy, and NoXerve works the same under each ([security.md](security.md#process-groupings-the-programs-policy)).

### Decisions pending

The questions the design left to the owner are decided, and one rule waits on a benchmark.

- [x] **QUIC, TLS and operations with secret keys live in the host,** as machine code. QUIC fixes take the host's update track. Which peer to accept stays NoXerve's decision: the TLS verifier's question reaches NoXerve as an event of the worker's loop, which NoXerve answers before any frame ([host-interface.md](host-interface.md#how-each-case-is-served)). The `link-placement` benchmark of step 4 is the condition for review.
- [x] **One client component for every language.** Client programs load one WebAssembly client component through a WebAssembly runtime of their own language, and the client implementations kept for each language go away (step 6).
- [x] **The simulator runs the WebAssembly build only,** so it tests the exact file that ships, with no build in machine code for speed.
- [x] **Many processes per node.** A node runs a service's workers across many processes and cores; every process links NoXerve into each service, with the compiled code shared through the cache, and threads in one process can also run several workers. How workers are grouped into processes is the program's policy ([security.md](security.md#process-groupings-the-programs-policy)).
- [ ] **Checking signatures and hashing** (Ed25519 verification, BLAKE3 over public data) stay in WebAssembly unless the `crypto-placement` benchmark of step 4 shows the need to move them into the host under H4.

### Parallelism on a node

Parallelism is a key feature, and the move must not lose it ([architecture.md](architecture.md#parallelism-on-a-node)). The code steps above meet these requirements:

- [ ] Nothing of NoXerve is shared at run time, so nothing is a choke point: every worker runs in its own WebAssembly VM instance with NoXerve linked in, and does its own membership, links and replication for its group.
- [ ] Calls, replies and state frames go between each worker's own NoXerve and the host's links, whose QUIC connections and streams run on many threads.
- [ ] The workers on a node share only files: the code cache, the package store and the node's folders.
- [ ] Throughput scales with cores on one node, measured as calls per second at 1, 2, 4, 8 and 16 cores ([benchmarks.md](benchmarks.md#parallelism-and-scale)).

### Versions and levels

The scheme is chosen; none of it is built yet. The five version numbers and their owners are in [model.md](model.md#five-version-numbers-each-with-one-owner), and API levels in [packages.md](packages.md#api-levels).

- [ ] **Levels are WIT versions.** Level L is `noxerve:platform@1.L.0`. Each item carries `@since(version = 1.L.0)`, and an unfinished one `@unstable(feature = ...)`. The first release of the WebAssembly library ships `noxerve:platform@1.1.0`, level 1.
- [ ] **A service declares `[service] min-level` and `target-level`.** `min-level` is the oldest level it runs at: the SDK refuses at compile time a call above `min-level` that is not under a typed guard, and the packer checks `min-level` against the component's imports and the manifest's declarations. `target-level` is the level whose behaviour it was built and tested for, and defaults to `min-level`. The two keys are built, and so is the packer's refusal of a platform import above `min-level`.
- [ ] **The level follows the group, not the node.** Each service group runs at one level between `min-level` and `target-level`, held in the group's serving record and raised by a fenced write once every node that hosts the group serves it; guards read it, so every worker gives the same answer at one epoch.
- [ ] **The wire is versioned apart from levels:** a hello carries a range of envelope versions, negotiated per link.
- [ ] **Format changes are one-way.** Once a group has used a change of a stored or replicated format, it does not go back below that level.

### Other open items

- [ ] The cost of a call across the component boundary, and the caching of compiled code
- [ ] How the workers that run in a host outlive the program that embeds it, when a new version of that program takes over the node (supervision handoff)

## M1: workers, admission and calls

The mechanisms of one worker and its calls, built in NoXerve's Rust code today; they move into the WebAssembly library unchanged ([the move](#the-move-to-the-webassembly-library)).

- [x] The worker API of today's Rust code (`Worker::builder`), on which the examples and tests are built: peer key, service id, listen and join addresses, the program's own Rust functions or a hosted component, declared state, `call`, `call_key`, `broadcast`, `callable` and `invoke`, `map`, `register`, `hold` and `blob`, a data directory, `peers`, `place`, `update`, `shutdown`
- [x] Admission: a credential and a detail in every hello, the program's decision on every link, refusals with a typed reason (denied, not announced, unknown); a worker does not start without a decision, and `admit_any` admits every peer only when the program says so; access fails closed: a worker takes no call until its access lists are set, from the manifest's `[access]` or the program's `access`
- [x] Joining through any worker: addresses tried in random order, past every refusal but `denied`, the answer carries the worker id, the worker's view and the group's placement seed
- [x] Events for the program: joined, updated, left or failed, view changed
- [x] An advertised worker address next to the listen addresses, for workers bound to `0.0.0.0` or `[::]`, behind a NAT or on a published port
- [x] The signal that a worker's first view is complete (`view_complete`, `ViewComplete`): the join answered, every listed worker seen, the view unchanged for one full membership round
- [x] Rejoining with the same peer key after a restart: the new start replaces the earlier one at once, by hello incarnation (links of the earlier start close when the new one joins or is pooled), and membership takes the restarted worker back with a higher incarnation
- [x] The client library (`client::Client`): connect to any worker of a service, present a credential, call it, hold callables and sessions, invoke callables
- [x] Callables: closures of the program and a component's own callables, `callables.drop` when the last handle is gone
- [x] Unix-socket and QUIC links between worker processes, with a pool of links that opens them again when needed
- [x] Typed calls between worker processes, to a named worker, by key, by load and to all: a call with a key runs on the worker placement picks, forwarded once; deadlines; retries only where the callee's law allows; broadcast to every other worker directly, one call per worker (not through the fan-out tree)
- [x] Callable import and export tables between worker processes (proxying); release counting so that a release never overtakes a new loan
- [x] Examples that pair: `examples/pair` (Rust programs, two processes) and `examples/host-wasm` (three processes hosting the hello component), tested end to end as separate processes on Linux, macOS and Windows
- [ ] Grant declared `[capabilities]` (today no hosted component gets sockets, even with `network` declared)
- [ ] Sessions passed on to other workers (today a session is returned only to the peer whose connection opened it, a client or a kernel-mode service)
- [ ] Callables that outlive the worker that received them, and a second handle made from a held callable
- [ ] Membership for clients: joins, deaths and departures pushed to a client, also while a call is pending, so that a program learns at once that no member can answer it
- [ ] The management contract follows a service's logs, and its `status` lists the folders the deployment mirrors with `sync`
- [x] Two WIT worlds: `service-worker` (user) and `kernel-worker` (user plus the kernel interfaces `dynamic` and `manage`); `[service] mode = "kernel"` in the manifest asks for kernel mode; `cargo noxerve pack` and `PackageStore::install` refuse a kernel import without it; the host program grants kernel mode (`Wasm::kernel`), and NoXerve links the kernel world only into granted components that declare it
- [x] The `dynamic` interface: list the root cluster's services, describe any of them (a service description with functions, types and laws, from its package or its workers), call any function by name with callables as handles, and open sessions that stay on their worker; the callee's law decides whether a call is sent again
- [x] The service management contract (`manage`: `status`, `start`, `stop`, `apply`, `rollback`, `logs`, each with a fixed law), which the root cluster's service manager implements and kernel-mode services call; tested against a test double
- [x] Caller credentials on `dynamic` and `manage` calls, on behalf of the user a shell or AI tool acts for: the caller's own credential, narrowed to the service called and the calling worker's peer ID; nothing for a call made for no caller
- [x] Caller credential format and offline check (`noxerve-credential`): issue, attenuate, and check signature, revocation by id, issuer and epoch (no clocks), restrictions and policy against a trust set; admission credentials in the same format; test vectors
- [x] Caller credentials on every call: the call frame carries the caller's credential once per connection, NoXerve checks it locally against the root cluster's trust set, then the function's `[access]` list or the policy, before the function runs, and passes it on with forwarded calls; `Request::caller` and `peer.caller` say who called; the Rust and Python clients present one
- [x] Admission credentials on links: checked against the trust set for the peer ID the link proved, given to the program's decision, and `admit_credentials` to admit by them alone
- [x] Floors per subject: a credential names the subject epoch it was issued at, the trust set holds a floor per subject that only grows, and every check refuses a credential below its subject's floor as `revoked`, so a change of an account signs out all of its credentials at once, and closes the links its admission credentials admitted; checkers that predate floors refuse such credentials
- [ ] Handles ([handles.md](handles.md)): handles of every kind across workers, lent, named in the group or sealed between groups, in the value's table of handles; the check at the hosting worker before the service's code runs; the floor and bounded revoked ids of each target, and forwarders for granted lent handles; access lists scoped to the compartment; caller credentials bound to their possessor at the next envelope version; the law tests of handles for every kind
- [ ] Trust sets and policies that a host hands NoXerve, such as those an identity service publishes, specified so that every worker of a group holds the same epoch (item 22)
- [ ] A sequence number of trust sets, so that a stale trust set given again is refused also where the epoch and the revocations cannot tell it, such as an issuer key removed without being revoked and added back (item 22)

## M2: many nodes

- [x] QUIC link driver with mutual TLS 1.3, and a Unix-socket link driver (`noxerve-net`)
- [x] Peer checks after proof: the expected peer ID and the admission hook run only once the handshake has verified the peer's key, on the QUIC link and in the session of a relayed link; a refused QUIC peer gets application error code 2; tested with peers that present a certificate they cannot sign for
- [x] One QUIC stream per link, enforced by the transport parameters: the connecting side may open one bidirectional stream, the accepting side none, and neither a unidirectional one
- [x] Gossip membership (`noxerve-membership`): rank probes, suspicions confirmed by observers and judged by the others' fresh heartbeats, join through any peer, views with epoch and digest; simulated at 1,000 workers, and 5,000 nightly
- [x] Membership on heterogeneous nodes and networks: local health awareness counted in rounds, cluster-aware probing with per-cluster learned round counts; simulated with slow, paused and isolated workers and three distant, lossy clusters
- [x] Membership run over links by NoXerve's Rust code: rounds of each worker's own loop, only admitted workers of the same service and package in one group, `peers` and `place` (`group.peers` for a component) on the live view
- [x] Routing calls and callables between nodes over QUIC (proxying; no third-party handoff)
- [x] Load-aware routing, decided by each caller with no balancer: rendezvous hashing with bounded loads for calls with a key (the first in rank unless it is overloaded), the power of two choices over a peak-EWMA cost for calls that any worker may answer (the `any` flag of the call frame, `Worker::call_any`, `peer.call-any`), `peer.call-key` for components; law-tested, and measured in `noxerve-sim` with a hot key and a slow worker
- [x] Relayed links: workers that cannot link directly reach each other through one or two workers that link to both, with TLS 1.3 end to end inside the relayed stream, admission at the ends, relays ranked by rendezvous score keyed by the destination after a small `via` hint in membership, a hop limit, caps on relayed streams, and failover to the next relay for calls whose law allows a repeat; tested with refused direct links, a killed relay, a relay that changes bytes and the hop limit
- [x] Flow control on relayed streams: credit per stream on each hop (`relay-credit`), a window per direction of each stream a relay passes on and a total for all of them, reserved when the relay accepts a stream (`WorkerBuilder::relay_limits`; 128 KiB and 64 MiB by default); tested with large calls through a relay with a small window, a sender that ignores its credit, and the reservations
- [ ] Load reported by workers in membership, so that a caller also sees the load other callers put on a worker
- [x] State kind `map` (CRDT, last writer wins per key): sans-IO replicas with deltas and digest anti-entropy in `noxerve-replication`, replicated between workers by NoXerve; every worker keeps a full copy of each map, a write goes first to the key's replica set, and every 2 seconds each worker compares the digests of 64 buckets with one random worker
- [x] Listing a map's keys by prefix, a page at a time, from the worker's own copy (`Store::keys`)
- [x] State kind `register` (leaderless quorum, ABD): sans-IO replicas and operations with epoch fencing in `noxerve-replication`, used by NoXerve, which sends a phase again after 30 ticks and fails an operation with `timeout` after 5 seconds
- [x] Register compare-and-set, as a round of single-value Paxos over the same replicas (checked for linearizability in the simulated network with reads and writes), and register replicas kept in the worker's data directory across restarts
- [x] End-to-end test with three worker processes on one machine: the group forms, `whoami` sees three peers, a session on one worker, replicated state read on another, a routed call, a callable invoked through another worker, and a killed worker dropped within the bound while the others keep serving
- [ ] Placement wired to node profiles and service needs, with the profile stated by the host
- [x] The hierarchy and select as runtime primitives (R11 and R5, `noxerve-placement`): the subdominant ultrametric of a declared or measured cost table, its balls and `cover(k)`; select by `N(n)`, exact share and sampled share, at the root, around a node at a radius or at `cover(k)`, and at a key's home, in the global or the local order, naming the view and hierarchy epochs; law-tested, with `spec/vectors/select.json`
- [ ] Select used by NoXerve and the SDK (shares as call targets, scoped replica sets and voters), over an agreed view and an agreed hierarchy
- [x] Placement modes: `[workers] placement = "distributed"` (default) or `"per-node"` in the manifest; the host names each worker's node, the group gossips it, and a client finds the worker of a per-node service on its own node through `members`, or calls one picked by key
- [ ] The `noxerve:platform/process` interface, granted with `[capabilities].process`, for kernel-mode service managers
- [ ] Hosts that offer their node: a host states its node's profile and starts workers when NoXerve asks (the protocol for starting a worker on another node)
- [ ] Scaling: NoXerve keeps each service between `[workers] min` and `max` from load, on nodes that meet `[needs]`, decided by computed choice, with the laws of [adaptation](foundations.md#correctness-data-and-adaptation) checked in `noxerve-sim`: the worker count converges within a stated number of rounds, never oscillates and overshoots by a bounded amount
- [ ] The `workers` interface (`spawn(count, args)`, `stop`, `list`), respecting `[workers] max`; no way to name a node
- [ ] End-to-end test with three nodes

## M3: declarative install

- [ ] `deployment.toml` listing the services to run, and `deployment.lock` pinning each package by BLAKE3 hash, one pair for each user ([users.md](users.md#a-users-deployment))
- [ ] Epochs of each user's deployment, signed by that user, with rollback, committed by compare-and-set on that user's own register
- [ ] Self-hostable sources: any URL, a folder, or other nodes
- [ ] Every user's deployment, and the cluster record, converges on its own, with no control plane, and no node holds them all ([users.md](users.md#how-the-service-manager-reconciles-many-records))
- [ ] Revocation lists passed on between hosts, with the packages they share
- [ ] Limits on publishers: the service ids each publisher of the trust set may sign
- [ ] Content packages ([content.md](content.md)), signed packages with no component, a kind, a format version and a release counter; a signed Merkle tree of files cut into chunks by content, compressed per chunk and kept by each worker once per compartment, with each user's private content in that user's compartment, paid for by the installation's blob pins and each mounting worker's copy, and reached through `content` handles; fetch classes; `[accepts.<kind>]` in a service's manifest, read-only folders under `/content` with an atomic switch, and the `content` events; scoped delegations, content publisher keys in a role of their own, optional witnesses with a co-signed authority head, snapshots and users' deployment epochs, or gossip mode without them, one floor per id, key-scoped revocation, signed lengths and pause records; collection by the blob's pins

## M4: no planned downtime ([updates.md](updates.md))

- [ ] Each worker's package version in membership, and a per-service serving epoch written by fenced quorum
- [x] Health in membership (serving, degraded, draining): keyed calls prefer healthier workers; a draining worker finishes its calls, then leaves
- [ ] `health` and `drain` lifecycle exports; `cargo noxerve pack` requires them
- [x] Function laws in the manifest (`[laws]`: `read-only`, `idempotent` or `once` per function): `#[noxerve::service]` and `cargo noxerve pack` refuse a function without one, and the callee's law alone decides retries
- [x] Effect keys: a `once` function's key taken once by the callee, so that callers may retry it
- [x] Draws by pedigree: every random choice a function of the group's seed and the position of the computation that makes it, so a retried call draws the same workers for the same attempt
- [ ] A `destructive` flag per function for shells and AI tools to show, orthogonal to the laws
- [ ] Routing fenced by the serving epoch: new calls go only to workers of the serving version
- [ ] Supervision handoff: a new version of the program that embeds the host, such as a service manager's daemon, takes over a node's running workers without restarting them
- [ ] `[workers] surge` capacity
- [ ] A majority-cutover test on the simulator, driven by a test service manager
- [ ] Session handoff, or automatic reconnect in the client library
- [x] `cargo noxerve pack --previous` and `inspect --previous` check that a version may follow the previous one: the WIT of every exported interface (a preorder on types, functions and interfaces, property-tested for reflexivity, transitivity and soundness against the decoder), the laws and the state declarations, against the semantic versions of the service and of each interface
- [ ] Chaos tests for services on the deterministic network simulator
- [x] Law tests: one property test per law of each runtime primitive (see [foundations.md](foundations.md#how-the-laws-are-tested))
- [x] Protocol checks (`noxerve-check`): a Stateright model of the real hold voters and candidates under message faults, crashes, stalls and wrong verdicts, and a seeded simulation bus over the hold and `register` with a linearizability check and a liveness phase; on every change and in a nightly sweep (see [foundations.md](foundations.md#how-the-laws-are-tested))
- [x] Performance checks: scale simulations in `noxerve-sim`, deterministic by seed and counted in rounds, ticks and hops, at 1,000 workers on every change and 5,000 nightly (placement and rebalance, bounded loads and two choices, fan-out, relays, membership, and the failure detector under starved observers, lossy and flapping links and a uniform slowdown); benchmarks counted in instructions in `noxerve-bench`, held nightly to a committed baseline; whole workers counted in frames, bytes and syncs in the simulated world, every cost held to a declared growth or limit ([benchmarks.md](benchmarks.md)) (see [foundations.md](foundations.md#how-performance-is-checked))
- [x] Rules checked by `noxerve-check`: a hold voter that missed a grant takes the holder's confirm as that grant, and a holder ignores a refusal of its own older request; a register tag carries the writer's incarnation and operation, so a writer keeps its tags apart across restarts without a data directory
- [x] Logical time, incarnations: every start of a worker has an incarnation, a count that passes every start it has heard of, and a random draw; a start whose state another start passed sets it aside and recovers; `hello` carries it, and register tags, request ids and hold rounds use it
- [x] Logical time, Lamport counters: `map` tags are (counter, writer, incarnation) and `log` keys (counter, writer, sequence), with no wall clock in either; law tests for growth, unique tags and causally later writes
- [x] Mixing rung 3 into rung 2 (mixing rule [M3](foundations.md#mixing-rungs)): a `map` write names the tag of the register value it was made from as its premise, a key's writes are ordered by premise first, and a write made from an older value than the one held is superseded and says so; law tests, a regression run against real registers, `spec/vectors/map.json`
- [x] Logical time, the epoch counter (runtime primitive R10): read, increment and compare-and-set on a quorum, epochs that name their maker, its incarnation and its operation, recovery of a replica that lost its state, stored atomically in the data directory; seven law tests, a Stateright model with planted bugs, the simulation bus, `spec/vectors/epoch.json`; each `register` key is fenced by its own counter, shared by every worker
- [x] Logical time, membership: a heartbeat on every message, rank probes, verdicts after fresh heartbeats of other workers and H-of-K confirmations, local health and joins counted in rounds, `spec/vectors/membership.json`; a paused worker accuses nobody, an isolated one accuses nobody and marks itself degraded (`Worker::is_degraded`), a worker up to eight times slower is never declared dead; after a partition heals, lost workers are tried again every few rounds and the views merge into one, in about 10 rounds at 50 workers and 26 at 1,000 (`noxerve-sim --only partition`); a worker remembers a lost one for 3,600 of its rounds, so a longer partition heals only through a worker that remembers the other side longer, or a restart
- [x] Logical time, ticks in the sans-IO machines: the fan-out relay, the blob store and watches count ticks, answers and heartbeats, with clocks and unseeded randomness denied by lint in the time-free crates
- [x] Logical time, holds: a hold fenced by epoch, with no deadline and no clock drift bound: voters grant the next epoch only once the holder released or membership declared its lifetime over; the holder confirms in rounds of its own and stops when it learns of a newer epoch; voters store before they answer, off the async threads; a Stateright model of the three epoch properties and two calm-time liveness properties, the simulation bus with adversarial pacing and real-time overlap as a metric, `spec/vectors/state.json`
- [x] Reconciliation of copies (runtime primitive R14): contents compared by digests of ranges and taken in pieces, with covered ranges as the test for a whole copy, as a state machine; law tests, a Stateright model with ten planted bugs, and counted costs
- [ ] Maps, the member list and joining workers on reconciliation of copies, under one new envelope version
- [ ] Logical time, fences everywhere: registers and `log` compaction refuse older hold epochs
- [ ] Logical time, replica sets: moving a register or a hold to a new set by compare-and-set on the old set's epoch counter
- [ ] Logical time, calls: a `cancel` frame instead of a deadline on the wire; a call ends with its answer, with the closing of its link or with membership's verdict on the callee, and a link closes after a count of missed answers; a newcomer's attempt to join through a member ends with its link, not after a count of the newcomer's own ticks, so that a member that answers and is still joining itself is waited for
- [ ] Logical time, blob collection by pin version, not by a grace period
- [x] Service primitives that ask for laws, in the Rust SDK: required deadlines, retries and second copies only where the law allows, `scope` and gathers with `reduce`, combiner laws as Rust traits with generated law tests (see [primitives.md](primitives.md))
- [ ] Service primitives that ask for laws, the rest: task groups whose parts run at once (R7), scan, streams, and reduction that splits and regroups across workers (R2)

## M5: data and executables

- [x] State kind `hold`: quorum-held and fenced, with succession by placement order, planned handover and the voter rules in [replication.md](replication.md#hold-leaderless-quorum), and a sink fence for effects (sans-IO)
- [x] Holds run by NoXerve's Rust code: `Worker::builder(..).hold(name)` and `worker.hold(name)` (`acquire`, `try_acquire`, `held`, `confirm`, `observe`, `watch`, `holder`, `release`, `handover`), hold frames between workers, rounds paced by each worker's own loop, membership verdicts for the voters, a pinned voter set, and each voter's durable state stored atomically in the worker's data directory before it replies; tested in one process with 3 and 5 workers and with three processes and a killed holder (`examples/hold`)
- [ ] Moving a hold's voter set safely when workers come and go (today the set is pinned when the hold is first used)
- [x] Holds in the manifest (`[holds.<name>]`) and the WIT (`hold`, `holds`), for hosted components
- [x] State kind `log`: one append-only log per writer, folded by readers in an order-independent way (sans-IO; wiring with routing)
- [x] `log` compaction: entries below a cut, chosen by the holder of the hold from every replica's acks, folded into a snapshot; writers refuse to append below the cut (sans-IO; wiring with routing)
- [x] State kind `blob`: large immutable objects addressed by hash, pulled in checked 1 MiB chunks from several sources, kept while pinned (sans-IO)
- [x] Blobs run by NoXerve's Rust code: `[state.<name>] kind = "blob"` with `replicas`, `Worker::builder(..).blob(name)` and `worker.blob(name)` (`put`, `put_reader`, `get` as a streaming reader, `has`, `pin`, `unpin`, `pin_as`, `unpin_as`, `ids`, `replicas`), `blob` frames with deadlines, items sent in 64 KiB pieces on a bulk queue that gives way to every other frame, also over relayed links; writes stored on the writer and pinned on the replica set of the blob's id, pinners that pin newcomers to the set, reads that cache for the grace period, chunks checked on arrival and on every read, garbage collection, and chunks and pins kept in the data directory; tested in one process with three workers, a writer that stops, a late replica, a damaged chunk, pins and collection, a restart and a relay; `spec/vectors/blob.json`
- [ ] Blobs in the WIT, with streams, for hosted components
- [ ] `map` replicas kept in the worker's data directory, so that a map survives a restart of every worker that holds it
- [ ] The kernel `sync` interface, at the edge, which mirrors read-only content, or a `map` of blob handles, out to a folder of the operating system, and takes one node's folder in with that node as its only writer; driven by events, rescanning only when events were lost or at start; never a folder that many workers write ([handles.md](handles.md#files))
- [ ] Folders of shared data as a `map` from names to blob handles, shown by the SDK as an object store
- [ ] Serving HTTP from a hosted component
- [ ] Typed state: a WIT record type as a state declaration's schema, and a validator function run before each write commits
- [ ] Access labels on records, checked against the caller's credential on every read
- [x] Optimal deltas for `map` and `log`: merge returns exactly the entries that changed the state, with law tests for Δ(a, b) ⊔ b = a ⊔ b, minimality, duplicate delivery and the delta's base
- [x] Watches of a `map` in NoXerve's Rust code (`Store::watch`): a stream over shared state with a cursor that any replica serves, at-least-once delivery applied idempotently, `Removed` events, `synced` batches, failover to another replica and resume from a stored cursor; `log` watches with `Reset` below a compaction cut, built as a state machine
- [x] Queries on replicated state (sans-IO): operators labelled monotone (filter, image, fold and group on sets; filter, rekey, revalue and nest on a `map`) or linear (filter, image and weigh on Z-sets), joins, the edge from lattice deltas to Z-sets, composition by label, derived state kept from changes, partitioned derived state by key, by output group and by join key, and stamped contributions for linear blocks; a property test per law
- [ ] Derived state run by NoXerve: declared in the manifest, blocks placed by key and evaluated under holds, deltas and contributions between workers, queries in the SDK and the WIT
- [ ] Watches with per-writer dots on `map` writes and version-vector cursors; `Stable` for `map`; retention marks that hold `log` compaction for a watcher; `log` and `register` watches between workers; watches in the WIT and the SDK, with handlers that receive net changes
- [x] Local clients: a worker identifies a client on the same node from the operating system (the Unix socket's peer credentials: user, group and process id), never from what it sends, for its admission decision and its functions; it lends a declared hold to such a client, releases it when the client's connection closes or the client asks nothing for a number of the worker's rounds, and confirms it on the client's request (`WorkerBuilder::lend`); tested in one process and end to end with `examples/local`
- [x] The Python client library (`clients/python`): the Unix-socket handshake, the envelope, calls and callables, and holds held through a worker, with `confirm` and a sink fence, and no clock; the protocol's vectors for links and NoxDataType; tested end to end on Linux and macOS, with two Python processes that contend for a hold and a holder killed with `SIGKILL`
- [ ] Clients in every language through the one client component, which client programs load through their own WebAssembly runtime, including clients that reach workers on other nodes (QUIC) (step 6 of [the move](#the-move-to-the-webassembly-library))
- [ ] The kernel `exec` interface: run executables in an operating-system sandbox (namespaces and cgroups on Linux, the system sandbox on macOS) with declared files, devices, limits and outbound reach
- [ ] Platforms: a Nix flake for the host, NoXerve and the examples; Linux, Windows, Raspberry Pi and macOS nodes

## M6: many users

The design is [users.md](users.md); none of it is built.

- [ ] Accounts and compartments. Users, and machine accounts as delegated sub-accounts in their parent's compartment, with account ids fixed by their first key and made by compare-and-set, account key chains that only grow, an owning account recorded beside every object's owning service, in membership records and hellos, and group keys, paths and control sockets that carry the compartment; the reserved compartments `cluster` and `public`, with domain separation in every hash that mixes a compartment
- [ ] One deployment per user and the cluster record. Each user's deployment as a register of the service manager, signed by its account key and moved by its own epochs; the cluster record's entries for accounts, account keys, nodes, shared services, the platform and roles, each with its own epochs; the bound of a deployment by its account entry; reconciliation per record; a worker that checks the signed epoch of its installation before it starts
- [ ] Calls between accounts. Grants declared in the granting user's deployment and given to the grantee's workers at start; state kept for a caller keyed by the calling account, in every installation; revocation of one grant by its id
- [ ] Budgets and credits. The credit ledger as the runtime primitive R15 with its law tests, allotments of bytes, reservations recorded ahead on a quorum and at a finer step in the worker's folder, every charge tagged with the ledger that paid it and a tag unique to the charge, and every free returned to that ledger through the returned totals of the group that kept it, gifts on asks, offers on frees, one mint register per installation, claims after a death that close a row and take the rest from the folder, sharded grow-only returned totals in each group for each paying ledger, taken by the payer from committed totals by the highest it has seen, each charge counted once by the current first replica of its key under the stem set's epoch with recent tags and a counted mark, kept credit returned by the serving side with a recorded lower bound for its claimer, and lost credit never minted again; `quota` refusals
- [ ] The call envelope's calling and originating accounts. The calling account checked against the handle at every worker, the originating account set from the checked calling account wherever the calling account changes
- [ ] The caller pays. Carried credit in the call envelope, each function's most for one caller worked out by the packer and attached by NoXerve, `insufficient-credit` refusals at entry, credit held with each kept resource and given back when it ends, credit passed on along a chain never above what was received and only while the calling account stays the same, each worker's room for kept resources split by weighted shares, with room that does not persist taken back as `reclaimed` and stored state held by refusal only, and credit lent to clients
- [ ] Fair shares and admission. Four bands, a fair order by fuel and weight on every worker, nested by calling user, calling account, originating user and originating account, one rule of room for the queue and kept resources, grants from deeper hops sent to the root over its own link, unused grants counted as room, a fixed allowance per link, grants to a bounded number of waiting roots as room frees, `busy` at once for every sender that is not a root, as a definite failure; scenarios in `noxerve-sim` held to their laws
- [ ] Caches and dedup per compartment. Store ids, effect records, read caches, the package store and the cache of compiled code; refusals that look like absence; `dynamic` listing only the caller's installations and the shared services
- [ ] Administrators, owners and audit. The owner key as a trust set role, the roles entry, approvals and consents used once through each account's consent register, two suspension flags, the administrators' and the user's, erasure by the owners or the user on a flag's epoch, signed parts of account entries with epochs of their own, kernel interfaces beyond a compartment only for packages whose publisher's signature names them, key rotation by compare-and-set on the chain's tip, consents bounded per user, audit logs per account and for the cluster, declared `byzantine`, chained per writer, never compacted, charged to whoever causes each record except a user's own erasure, and appended before any access or change
- [ ] Processes of one compartment. No grouping puts workers of two accounts in one process
- [ ] Erasure that reaches every replica, rejoining nodes, blobs, caches and state kept for the account as a caller, by the erased status of its account entry; and the platform floor, set by k of n owners

## Later

- [ ] State kinds `counter` and `set` (CRDTs), and `queue` (leaderless consensus, fenced by epochs)
- [ ] Calls judged as of what their callers saw ([as-of.md](as-of.md)), with keyed objects (step 12 of the [next SDK](sdk-next.md#order-of-work)). Every call carries an as-of of at most 8 entries, one per object it touches whose type keeps a past, in the envelope version unreleased when it is built; each holder applies calls in its order of admission, keeps a ring of its object's declared lookback, judges each call against the revision its caller saw and applies it to the present, and a lookback of 0 judges every call against the present. Any object type may declare an advance, an event in its admission order with a trigger of every call, every k calls, all of its participants' inputs or a rate, and the schedule base service is an object with a rate trigger, whose jobs run as consequences keyed by (object, revision, index)
- [ ] Joint actions across objects by pledges ([as-of.md](as-of.md#6-actions-across-several-objects)), built only once their model check in `noxerve-check` passes and its plants fail it
- [ ] Replica placement spread across the clusters of the hierarchy, within each key's fault bound
- [ ] Fast paths: calls between workers on one node that never leave the node's NoXerve; co-location by placement key
- [ ] Several QUIC streams per link, so that bulk traffic such as blob chunks also has its own flow control on the wire
- [ ] More link drivers (TCP, WebSocket) with framing and encryption added by NoXerve where needed
- [ ] UI services
- [ ] Generated SDK stubs in more languages: Rust first, then Go, Python and JavaScript ([step 13](#the-move-to-the-webassembly-library))
- [ ] C and C++ ([c-and-cpp.md](c-and-cpp.md)), built for `wasm32-wasip3` once level 2 is released and the host links WASI 0.3. Headers generated from the WIT and the manifest, with a view type for each law, and C++ templates over them; `cargo noxerve bindings c` and `bindings cpp`, and a CMake package; the packer's refusal of a component without the section its NoXerve SDK writes (`noxerve:bindings` for C and C++, and `noxerve:laws` for Rust once the next SDK's migration away from `[laws]` in `manifest.toml` is done); the port layer for existing programs
- [ ] ReGameDLL_CS's game library as a component, in its own repository ([c-and-cpp.md](c-and-cpp.md#worked-case-regamedll_cs)), with an engine outside its scope. First the library built for `wasm32-wasip3` against a stub engine, with no package published while the engine headers carry their vendor's notice
- [ ] Base services: logging, a database, and a schedule that runs jobs once per tick as an object with a declared pace ([as-of.md](as-of.md#2-order-at-each-object)) (each in its own repository)
- [ ] Home lab: packaging and a guide for a few nodes at home
- [ ] Direct third-party handoff of callables
- [ ] Moving a relayed link back to a direct one once a direct link opens again
- [ ] Store and forward for workers that are offline: a per-recipient `log` placed by rendezvous, kept until the recipient has taken it, within a declared size
- [ ] WASI 0.3 streams for yielding data
- [ ] A merge of two groups that formed apart, such as one that a forced founding started next to another: one view, and the state of both reconciled
- [ ] Recursive groups, following Astrolabe's zones
- [ ] Optional OCI publishing of packages
- [ ] Embedded nodes (see [platform.md](platform.md)); a possibility, not yet designed

## Hardening

Tasks that close gaps of the [hardening list](security.md#hardening-list) that no milestone above holds.

- [ ] Eviction: a proof that a key signed two statements no correct worker signs together raises the root cluster's trust epoch, revokes the key's credentials and removes it from every agreed view, after which no correct process applies a statement by the key
- [ ] `byzantine` declarations: masking quorum systems for declared state and holds (every two quorums share f + 1 of 3f + 1 replicas, on distinct nodes), and death verdicts that need more than f confirmations, each signed by a different worker
- [ ] One set per key and per hold also when a worker joins while the only workers pinned to the set are down, and when two groups that formed apart merge: an agreed stem set that placement ranks, started as the founding worker and grown by certified moves ([protocol.md, section 13](protocol.md#13-open-questions), item 26). Once the stem set bounds whom an asker must hear, an answer that left no pin out may name no view, so a catch-up fetches a view only where a leave-out relied on it; until then it may not, as a holder of a pin that only the answerer's view holds, and not the asker's complete first view, would then go unasked
- [x] A signal that a worker which lost its state has caught up on every key and hold (`restored`, `Event::Restored`)
- [x] A catch-up that asks again only when a link to a worker it waits for opens or closes, and an answer in part that is pushed once complete, and an answer that says it cannot be given, in place of the catch-up's resend every 300 ms
- [ ] No admission by a degraded worker: a worker cut off alone admits no newcomer, so that it never forms a second group with them
- [ ] Partitions that heal whatever their length: two sides that were apart for more than `lost_rounds` (3,600 rounds) merge without a restart
- [ ] Checks that the workers of a group decide admission alike and run each hold with the same parameters (items 18 and 28)
- [ ] Settings NoXerve chooses itself: which worker founds a group, the replica count, load and relay limits and the timing of holds computed rather than set by the host program
- [ ] Bounded memory: the `SinkFence` bounded, floors of workers that never return collected (item 36), and the pins of workers that lost their state ended; `map` copies kept only on each key's replica set (item 21) and `map` tombstones collected; a worker's universe, the starts it knows of and its `register` client state bounded, and `passed/` removed once it is of no use; callables kept in replicated state counted and freed
- [ ] Stored `blob` items read back and checked in bounded steps, so that a damaged copy is found and fetched again before it is needed
- [x] The driver's interfaces: every task, listener, link, wait and stored file of a worker goes through them, denied elsewhere by lint, and a seeded world runs groups of whole workers in one thread
- [ ] The deterministic core finished: `replicas`, `holds` and the rest of `links` and `calls` as state machines under the driver's single loop; state operations that end by their caller's deadline or an event, not by fixed durations (the 5-second `register` timeout, the 1-second `map` read per replica); links closed by membership's verdicts, not by QUIC's own idle clock; a pacer that wakes a worker only for work, not about 115 times a second; periodic work on ticks replaced by events; and the driver's clock denied to the other modules by the time lint
- [ ] Protocol version 1, the first stable wire format (not the envelope version in the hello, which only keeps builds that differ apart): a negotiated frame size, strict canonical decoding of NoxDataType, an envelope whose version is negotiated and that skips unknown fields, and membership frames defined field by field with size limits (items 1, 5 and 17)
- [ ] The whole peer ID checked on relayed links, not 63 bits of it (item 30)
- [ ] `quic://` link addresses without DNS names (item 16)
- [ ] Bounds on the evaluation of credentials fixed by the protocol (item 24)
- [x] One service per process in today's Rust code: a host refuses a component of a second service, guests read clocks in steps of 1 ms and get no threads, and the engine's isolation settings are set explicitly; how workers are grouped into processes beyond that is the program's policy ([security.md](security.md#process-groupings-the-programs-policy))
- [ ] Components share nothing (S2), checked by the host: no memory, table or resource passes between two workers
- [ ] Premises in NoXerve (mixing rule M3): register calls that return the tag of the value they read or stored, `map` writes that name it and report a supersession, in the WIT and the SDK, the `premise` field of `map` entries in frames with its vectors, and a check that a key's premises come from one register
- [ ] Labels in the SDK (mixing rules M1, M2, M4 to M7): reads labelled with their rung, sinks that accept only values at or above theirs, the three ways up, folds of gathers bounded by their combiners' laws, and a marker for predicates that stay true under merge
- [ ] Merge reads carried into quorum writes (mixing rule M8): a quorum or consensus write fed by merge reads carries the writes those reads saw, and is not exposed before they are merged
- [ ] A CI check that the workspace builds no program of NoXerve's own: only build tools, test harnesses and examples
- [x] A depth limit on the hot paths: CI counts the modules of code between a hosted service's call and the frames it causes ([foundations.md](foundations.md#depth-and-span)) and fails above four, or above the depth that `.github/deep-paths.txt` lists
- [ ] The hot paths through fewer modules, with the SDK restructured: the `register` and `map` paths within four, and the target of three, the SDK, NoXerve's interface and the state machine; and the same limit for the path from an arriving frame to the function it runs
- [ ] The waits model expresses members apart (links that change, or a voter that relays nothing), so that it finds `ignores-members-apart` as its unit test does
- [ ] The checks checked: one module of generic law checks shared by the runtime primitives and the SDK, and planted bugs that each check must catch, such as a combiner declared commutative that is not and an increment declared idempotent
