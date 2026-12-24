# Roadmap

Priorities: build the part that is new (callables that cross nodes as capabilities) on mechanisms that are known to work. Checked items exist in the code and are tested; everything else is planned.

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
- [x] Hosting a WebAssembly component in the runtime library (wasmtime, component model, `service-worker` world): typed calls, calls by name, sessions, declared state, `callables.invoke`, a memory limit, declared storage spaces as the only files, no sockets, compiled components cached on disk; tested with the hello example component
- [x] `examples/hello`: a service written against the WIT world, built to `wasm32-wasip2` and packed in CI
- [x] CI: format, clippy and tests on Linux, macOS and Windows
- [x] Fuzzing (`fuzz/`, cargo-fuzz): frames between workers, NoxDataType payloads, membership messages, both sides of the Unix-link handshake, manifests, unpacking a package's tar stream, package signatures and revocation lists, caller credentials, and the values of threshold keys; corpora seeded from `spec/vectors`; every target each night in CI

## M1: the runtime library

A program embeds the runtime library to become a worker of a service, or a client of one.

- [x] The embeddable worker API (`Worker::builder`): peer key, service id, listen and join addresses, the program's own Rust functions or a hosted component, declared state, `call`, `call_key`, `broadcast`, `callable` and `invoke`, `map`, `register`, `hold` and `blob`, a data directory, `peers`, `place`, `update`, `shutdown`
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
- [x] Examples that pair: `examples/pair` (program workers, two processes) and `examples/host-wasm` (three processes hosting the hello component), tested end to end as separate processes on Linux, macOS and Windows
- [ ] Grant declared `[capabilities]` (today no hosted component gets sockets, even with `network` declared)
- [ ] Sessions passed on to other workers (today a session is returned only to the peer whose connection opened it, a client or a kernel-mode service), and sessions for program workers
- [ ] Callables that outlive the worker that received them, and a second handle made from a held callable
- [ ] Membership for clients: joins, deaths and departures pushed to a client, also while a call is pending, so that a program learns at once that no member can answer it
- [ ] The management contract follows a service's logs, and its `status` lists the directories the deployment binds to replicated file spaces
- [x] Two WIT worlds: `service-worker` (user) and `kernel-worker` (user plus the kernel interfaces `dynamic` and `manage`); `[service] mode = "kernel"` in the manifest asks for kernel mode; `cargo noxerve pack` and `PackageStore::install` refuse a kernel import without it; the host program grants kernel mode (`Wasm::kernel`), and the runtime library links the kernel world only into granted components that declare it
- [x] The `dynamic` interface: list the root cluster's services, describe any of them (a service description with functions, types and laws, from its package or its workers), call any function by name with callables as handles, and open sessions that stay on their worker; the callee's law decides whether a call is sent again
- [x] The service management contract (`manage`: `status`, `start`, `stop`, `apply`, `rollback`, `logs`, each with a fixed law), which the root cluster's service manager implements and kernel-mode services call; tested against a test double
- [x] Caller credentials on `dynamic` and `manage` calls, on behalf of the user a shell or AI tool acts for: the caller's own credential, narrowed to the service called and the calling worker's peer ID; nothing for a call made for no caller
- [x] Caller credential format and offline check (`noxerve-credential`): issue, attenuate, and check signature, revocation by id, issuer and epoch (no clocks), restrictions and policy against a trust set; admission credentials in the same format; test vectors
- [x] Caller credentials on every call: the call frame carries the caller's credential once per connection, the runtime library checks it locally against the root cluster's trust set, then the function's `[access]` list or the policy, before the function runs, and passes it on with forwarded calls; `Request::caller` and `peer.caller` say who called; the Rust and Python clients present one
- [x] Admission credentials on links: checked against the trust set for the peer ID the link proved, given to the program's decision, and `admit_credentials` to admit by them alone
- [ ] Trust sets and policies that a program hands its runtime library, such as those an identity service publishes, specified so that every worker of a group holds the same epoch (item 22)

## M2: many nodes

- [x] QUIC link driver with mutual TLS 1.3, and a Unix-socket link driver (`noxerve-net`)
- [x] Peer checks after proof: the expected peer ID and the admission hook run only once the handshake has verified the peer's key, on the QUIC link and in the session of a relayed link; a refused QUIC peer gets application error code 2; tested with peers that present a certificate they cannot sign for
- [x] One QUIC stream per link, enforced by the transport parameters: the connecting side may open one bidirectional stream, the accepting side none, and neither a unidirectional one
- [x] Gossip membership (`noxerve-membership`): rank probes, suspicions confirmed by observers and judged by the others' fresh heartbeats, join through any peer, views with epoch and digest; simulated at 1,000 workers, and 5,000 nightly
- [x] Membership on heterogeneous nodes and networks: local health awareness counted in rounds, cluster-aware probing with per-cluster learned round counts; simulated with slow, paused and isolated workers and three distant, lossy clusters
- [x] Membership run over links by the runtime library: rounds of each worker's own loop, only admitted workers of the same service and package in one group, `peers` and `place` (`group.peers` for a component) on the live view
- [x] Routing calls and callables between nodes over QUIC (proxying; no third-party handoff)
- [x] Load-aware routing, decided by each caller with no balancer: rendezvous hashing with bounded loads for calls with a key (the first in rank unless it is overloaded), the power of two choices over a peak-EWMA cost for calls that any worker may answer (the `any` flag of the call frame, `Worker::call_any`, `peer.call-any`), `peer.call-key` for components; law-tested, and measured in `noxerve-sim` with a hot key and a slow worker
- [x] Relayed links: workers that cannot link directly reach each other through one or two workers that link to both, with TLS 1.3 end to end inside the relayed stream, admission at the ends, relays ranked by rendezvous score keyed by the destination after a small `via` hint in membership, a hop limit, caps on relayed streams, and failover to the next relay for calls whose law allows a repeat; tested with refused direct links, a killed relay, a relay that changes bytes and the hop limit
- [x] Flow control on relayed streams: credit per stream on each hop (`relay-credit`), a window per direction of each stream a relay passes on and a total for all of them, reserved when the relay accepts a stream (`WorkerBuilder::relay_limits`; 128 KiB and 64 MiB by default); tested with large calls through a relay with a small window, a sender that ignores its credit, and the reservations
- [ ] Load reported by workers in membership, so that a caller also sees the load other callers put on a worker
- [x] State kind `map` (CRDT, last writer wins per key): sans-IO replicas with deltas and digest anti-entropy in `noxerve-replication`, replicated between workers by the runtime library; every worker keeps a full copy of each map, a write goes first to the key's replica set, and every 2 seconds each worker compares the digests of 64 buckets with one random worker
- [x] Listing a map's keys by prefix, a page at a time, from the worker's own copy (`Store::keys`)
- [x] State kind `register` (leaderless quorum, ABD): sans-IO replicas and operations with epoch fencing in `noxerve-replication`, used by the runtime library, which sends a phase again after 30 ticks and fails an operation with `timeout` after 5 seconds
- [x] Register compare-and-set, as a round of single-value Paxos over the same replicas (checked for linearizability in the simulated network with reads and writes), and register replicas kept in the worker's data directory across restarts
- [x] End-to-end test with three worker processes on one machine: the group forms, `whoami` sees three peers, a session on one worker, replicated state read on another, a routed call, a callable invoked through another worker, and a killed worker dropped within the bound while the others keep serving
- [ ] Placement wired to node profiles and service needs, with the profile stated by the host
- [x] The hierarchy and select as runtime primitives (R11 and R5, `noxerve-placement`): the subdominant ultrametric of a declared or measured cost table, its balls and `cover(k)`; select by `N(n)`, exact share and sampled share, at the root, around a node at a radius or at `cover(k)`, and at a key's home, in the global or the local order, naming the view and hierarchy epochs; law-tested, with `spec/vectors/select.json`
- [ ] Select used by the runtime library and the SDK (shares as call targets, scoped replica sets and voters), over an agreed view and an agreed hierarchy
- [x] Placement modes: `[workers] placement = "distributed"` (default) or `"per-node"` in the manifest; the host names each worker's node, the group gossips it, and a client finds the worker of a per-node service on its own node through `members`, or calls one picked by key
- [ ] The `noxerve:platform/process` interface, granted with `[capabilities].process`, for kernel-mode service managers
- [ ] Hosts that offer their node: a host states its node's profile and starts worker processes when the runtime library asks (the protocol for starting a worker on another node)
- [ ] Scaling: the runtime library keeps each service between `[workers] min` and `max` from load, on nodes that meet `[needs]`, decided by computed choice, with the laws of [adaptation](foundations.md#correctness-data-and-adaptation) checked in `noxerve-sim`: the worker count converges within a stated number of rounds, never oscillates and overshoots by a bounded amount
- [ ] The `workers` interface (`spawn(count, args)`, `stop`, `list`), respecting `[workers] max`; no way to name a node
- [ ] End-to-end test with three nodes

## M3: declarative install

- [ ] `deployment.toml` listing the services to run, and `deployment.lock` pinning each package by BLAKE3 hash
- [ ] Epochs of the deployment, with rollback
- [ ] Self-hostable sources: any URL, a folder, or other nodes
- [ ] Every node converges on the deployment, with no control plane
- [ ] Revocation lists passed on between hosts, with the packages they share
- [ ] Limits on publishers: the service ids each publisher of the trust set may sign

## M4: no planned downtime ([updates.md](updates.md))

- [ ] Each worker's package version in membership, and a per-service serving epoch written by fenced quorum
- [x] Health in membership (serving, degraded, draining): keyed calls prefer healthier workers; a draining worker finishes its calls, then leaves
- [ ] `health` and `drain` lifecycle exports; `cargo noxerve pack` requires them
- [x] Function laws in the manifest (`[laws]`: `read-only`, `idempotent` or `once` per function): `service!` and `cargo noxerve pack` refuse a function without one, and the callee's law alone decides retries
- [x] Effect keys: a `once` function's key taken once by the callee, so that callers may retry it
- [x] Draws by pedigree: every random choice a function of the group's seed and the position of the computation that makes it, so a retried call draws the same workers for the same attempt
- [ ] A `destructive` flag per function for shells and AI tools to show, orthogonal to the laws
- [ ] Routing fenced by the serving epoch: new calls go only to workers of the serving version
- [ ] Supervision handoff: a new version of a service manager's daemon takes over a node's running worker processes without restarting them
- [ ] `[workers] surge` capacity
- [ ] A majority-cutover test on the simulator, driven by a test service manager
- [ ] Session handoff, or automatic reconnect in the client library
- [x] `cargo noxerve pack --previous` and `inspect --previous` check that a version may follow the previous one: the WIT of every exported interface (a preorder on types, functions and interfaces, property-tested for reflexivity, transitivity and soundness against the decoder), the laws and the state declarations, against the semantic versions of the service and of each interface
- [ ] Chaos tests for services on the deterministic network simulator
- [x] Law tests: one property test per law of each runtime primitive (see [foundations.md](foundations.md#how-the-laws-are-tested))
- [x] Protocol checks (`noxerve-check`): a Stateright model of the real hold voters and candidates under message faults, crashes, stalls and wrong verdicts, and a seeded simulation bus over the hold and `register` with a linearizability check and a liveness phase; on every change and in a nightly sweep (see [foundations.md](foundations.md#how-the-laws-are-tested))
- [x] Performance checks: scale simulations in `noxerve-sim`, deterministic by seed and counted in rounds, ticks and hops, at 1,000 workers on every change and 5,000 nightly (placement and rebalance, bounded loads and two choices, fan-out, relays, membership, and the failure detector under starved observers, lossy and flapping links and a uniform slowdown); benchmarks counted in instructions in `noxerve-bench`, held nightly to a committed baseline; whole workers counted in frames, bytes and syncs in the simulated world, every cost held to a declared growth or limit ([benchmarks.md](benchmarks.md)) (see [foundations.md](foundations.md#how-performance-is-checked))
- [x] Rules checked by `noxerve-check`: a hold voter that missed a grant takes the holder's confirm as that grant, and a holder ignores a refusal of its own older request; a register tag carries the writer's incarnation and operation, so a writer keeps its tags apart across restarts without a data directory
- [x] Zero time, incarnations: every start of a worker has an incarnation, a count that passes every start it has heard of, and a random draw; a start whose state another start passed sets it aside and recovers; `hello` carries it, and register tags, request ids and hold rounds use it
- [x] Zero time, Lamport counters: `map` tags are (counter, writer, incarnation) and `log` keys (counter, writer, sequence), with no wall clock in either; law tests for growth, unique tags and causally later writes
- [x] Mixing rung 3 into rung 2 (mixing rule [M3](foundations.md#mixing-rungs)): a `map` write names the tag of the register value it was made from as its premise, a key's writes are ordered by premise first, and a write made from an older value than the one held is superseded and says so; law tests, a regression run against real registers, `spec/vectors/map.json`
- [x] Zero time, the epoch counter (runtime primitive R10): read, increment and compare-and-set on a quorum, epochs that name their maker, its incarnation and its operation, recovery of a replica that lost its state, stored atomically in the data directory; seven law tests, a Stateright model with planted bugs, the simulation bus, `spec/vectors/epoch.json`; each `register` key is fenced by its own counter, shared by every worker
- [x] Zero time, membership: a heartbeat on every message, rank probes, verdicts after fresh heartbeats of other workers and H-of-K confirmations, local health and joins counted in rounds, `spec/vectors/membership.json`; a paused worker accuses nobody, an isolated one accuses nobody and marks itself degraded (`Worker::is_degraded`), a worker up to eight times slower is never declared dead; after a partition heals, lost workers are tried again every few rounds and the views merge into one, in about 10 rounds at 50 workers and 26 at 1,000 (`noxerve-sim --only partition`); a worker remembers a lost one for 3,600 of its rounds, so a longer partition heals only through a worker that remembers the other side longer, or a restart
- [x] Zero time, ticks in the sans-IO machines: the fan-out relay, the blob store and watches count ticks, answers and heartbeats, with clocks and unseeded randomness denied by lint in the time-free crates
- [x] Zero time, holds: a hold fenced by epoch, with no deadline and no clock drift bound: voters grant the next epoch only once the holder released or membership declared its lifetime over; the holder confirms in rounds of its own and stops when it learns of a newer epoch; voters store before they answer, off the async threads; a Stateright model of the three epoch properties and two calm-time liveness properties, the simulation bus with adversarial pacing and real-time overlap as a metric, `spec/vectors/state.json`
- [x] Reconciliation of copies (runtime primitive R14): contents compared by digests of ranges and taken in pieces, with covered ranges as the test for a whole copy, as a state machine; law tests, a Stateright model with ten planted bugs, and counted costs
- [ ] Maps, the member list and joining workers on reconciliation of copies, under one new envelope version
- [ ] Zero time, fences everywhere: registers and `log` compaction refuse older hold epochs
- [ ] Zero time, replica sets: moving a register or a hold to a new set by compare-and-set on the old set's epoch counter
- [ ] Zero time, calls: a `cancel` frame instead of a deadline on the wire; a call ends with its answer, with the closing of its link or with membership's verdict on the callee, and a link closes after a count of missed answers; a newcomer's attempt to join through a member ends with its link, not after a count of the newcomer's own ticks, so that a member that answers and is still joining itself is waited for
- [ ] Zero time, blob collection by pin version, not by a grace period
- [x] Service primitives that ask for laws, in the Rust SDK: required deadlines, retries and second copies only where the law allows, `scope` and gathers with `reduce`, combiner laws as Rust traits with generated law tests (see [primitives.md](primitives.md))
- [ ] Service primitives that ask for laws, the rest: task groups whose parts run at once (R7), scan, streams, and reduction that splits and regroups across workers (R2)

## M5: data and executables

- [x] State kind `hold`: quorum-held and fenced, with succession by placement order, planned handover and the voter rules in [replication.md](replication.md#hold-leaderless-quorum), and a sink fence for effects (sans-IO)
- [x] Holds run by the runtime library: `Worker::builder(..).hold(name)` and `worker.hold(name)` (`acquire`, `try_acquire`, `held`, `confirm`, `observe`, `watch`, `holder`, `release`, `handover`), hold frames between workers, rounds paced by each worker's own loop, membership verdicts for the voters, a pinned voter set, and each voter's durable state stored atomically in the worker's data directory before it replies; tested in one process with 3 and 5 workers and with three processes and a killed holder (`examples/hold`)
- [ ] Moving a hold's voter set safely when workers come and go (today the set is pinned when the hold is first used)
- [x] Holds in the manifest (`[holds.<name>]`) and the WIT (`hold`, `holds`), for hosted components
- [x] State kind `log`: one append-only log per writer, folded by readers in an order-independent way (sans-IO; wiring with routing)
- [x] `log` compaction: entries below a cut, chosen by the holder of the hold from every replica's acks, folded into a snapshot; writers refuse to append below the cut (sans-IO; wiring with routing)
- [x] State kind `blob`: large immutable objects addressed by hash, pulled in checked 1 MiB chunks from several sources, kept while pinned (sans-IO)
- [x] Blobs run by the runtime library: `[state.<name>] kind = "blob"` with `replicas`, `Worker::builder(..).blob(name)` and `worker.blob(name)` (`put`, `put_reader`, `get` as a streaming reader, `has`, `pin`, `unpin`, `pin_as`, `unpin_as`, `ids`, `replicas`), `blob` frames with deadlines, items sent in 64 KiB pieces on a bulk queue that gives way to every other frame, also over relayed links; writes stored on the writer and pinned on the replica set of the blob's id, pinners that pin newcomers to the set, reads that cache for the grace period, chunks checked on arrival and on every read, garbage collection, and chunks and pins kept in the data directory; tested in one process with three workers, a writer that stops, a late replica, a damaged chunk, pins and collection, a restart and a relay; `spec/vectors/blob.json`
- [ ] Blobs in the WIT, with streams, for hosted components
- [ ] `map` replicas kept in the worker's data directory, so that a map survives a restart of every worker that holds it
- [ ] Replicated file spaces, a service primitive: a `[storage]` space whose files every worker of the service shares, a tree folded from a `log` with contents as `blob`s, both versions kept on a conflict, history and restore by revision
- [ ] The kernel `sync` interface: a directory of the operating system bound to a replicated file space, as a synced copy or a mount, driven by file events and counted rescans
- [ ] Serving HTTP from a hosted component
- [ ] Typed state: a WIT record type as a state declaration's schema, and a validator function run before each write commits
- [ ] Access labels on records, checked against the caller's credential on every read
- [x] Optimal deltas for `map` and `log`: merge returns exactly the entries that changed the state, with law tests for Δ(a, b) ⊔ b = a ⊔ b, minimality, duplicate delivery and the delta's base
- [x] Watches of a `map` in the runtime library (`Store::watch`): a stream over shared state with a cursor that any replica serves, at-least-once delivery applied idempotently, `Removed` events, `synced` batches, failover to another replica and resume from a stored cursor; `log` watches with `Reset` below a compaction cut, built as a state machine
- [x] Queries on replicated state (sans-IO): operators labelled monotone (filter, image, fold and group on sets; filter, rekey, revalue and nest on a `map`) or linear (filter, image and weigh on Z-sets), joins, the edge from lattice deltas to Z-sets, composition by label, derived state kept from changes, partitioned derived state by key, by output group and by join key, and stamped contributions for linear blocks; a property test per law
- [ ] Derived state run by the runtime library: declared in the manifest, blocks placed by key and evaluated under holds, deltas and contributions between workers, queries in the SDK and the WIT
- [ ] Watches with per-writer dots on `map` writes and version-vector cursors; `Stable` for `map`; retention marks that hold `log` compaction for a watcher; `log` and `register` watches between workers; watches in the WIT and the SDK, with handlers that receive net changes
- [x] Local clients: a worker identifies a client on the same node from the operating system (the Unix socket's peer credentials: user, group and process id), never from what it sends, for its admission decision and its functions; it lends a declared hold to such a client, releases it when the client's connection closes or the client asks nothing for a number of the worker's rounds, and confirms it on the client's request (`WorkerBuilder::lend`); tested in one process and end to end with `examples/local`
- [x] The Python client library (`clients/python`): the Unix-socket handshake, the envelope, calls and callables, and holds held through a worker, with `confirm` and a sink fence, and no clock; the protocol's vectors for links and NoxDataType; tested end to end on Linux and macOS, with two Python processes that contend for a hold and a holder killed with `SIGKILL`
- [ ] Client libraries in more languages, and Python clients that reach workers on other nodes (QUIC)
- [ ] The kernel `exec` interface: run executables in an operating-system sandbox (namespaces and cgroups on Linux, the system sandbox on macOS) with declared files, devices, limits and outbound reach
- [ ] Platforms: a Nix flake for the runtime library and the examples; Linux, Windows, Raspberry Pi and macOS nodes

## Later

- [ ] State kinds `counter` and `set` (CRDTs), and `queue` (leaderless consensus, fenced by epochs)
- [ ] Replica placement spread across the clusters of the hierarchy, within each key's fault bound
- [ ] Fast paths: the shared-memory link driver of `noxerve-net` used by the runtime library, pairwise between worker processes on one node; co-location by placement key
- [ ] Several QUIC streams per link, so that bulk traffic such as blob chunks also has its own flow control on the wire
- [ ] More link drivers (TCP, WebSocket) with framing and encryption added by the runtime library where needed
- [ ] UI services
- [ ] SDK helpers in more languages: Rust first, then Go, Python and JavaScript
- [ ] Base services: logging, a database (each in its own repository)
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
- [ ] Hold voters that lost their state recover from a quorum before they vote, as `register` replicas do, also when their data directory is present but holds no state of an earlier start
- [ ] One set per key and per hold whatever views the workers that first use it hold: no two replica sets pinned for one key across a partition, and no two voter sets chosen from different views ([protocol.md, section 13](protocol.md#13-open-questions), item 26)
- [ ] A signal that a worker which lost its state has caught up on every key
- [ ] No admission by a degraded worker: a worker cut off alone admits no newcomer, so that it never forms a second group with them
- [ ] Partitions that heal whatever their length: two sides that were apart for more than `lost_rounds` (3,600 rounds) merge without a restart
- [ ] Checks that the workers of a group decide admission alike and run each hold with the same parameters (items 18 and 28)
- [ ] Settings the runtime library chooses itself: which worker founds a group, the replica count, load and relay limits and the timing of holds computed rather than set by the program
- [ ] Bounded memory: the `SinkFence` bounded, floors of workers that never return collected (item 36), and the pins of workers that lost their state ended; `map` copies kept only on each key's replica set (item 21) and `map` tombstones collected; a worker's universe, the starts it knows of and its `register` client state bounded, and `passed/` removed once it is of no use; callables kept in replicated state counted and freed
- [ ] Stored `blob` items read back and checked in bounded steps, so that a damaged copy is found and fetched again before it is needed
- [x] The driver's interfaces: every task, listener, link, wait and stored file of a worker goes through them, denied elsewhere by lint, and a seeded world runs groups of whole workers in one thread
- [ ] The deterministic core finished: `replicas`, `holds` and the rest of `links` and `calls` as state machines under the driver's single loop; state operations that end by their caller's deadline or an event, not by fixed durations (the 5-second `register` timeout, the 1-second `map` read per replica); links closed by membership's verdicts, not by QUIC's own idle clock; a pacer that wakes a worker only for work, not about 115 times a second; periodic work on ticks replaced by events; and the driver's clock denied to the other modules by the time lint
- [ ] Protocol version 1, the first stable wire format (not the envelope version in the hello, which only keeps builds that differ apart): a negotiated frame size, strict canonical decoding of NoxDataType, an envelope whose version is negotiated and that skips unknown fields, and membership frames defined field by field with size limits (items 1, 5 and 17)
- [ ] The whole peer ID checked on relayed links, not 63 bits of it (item 30)
- [ ] `quic://` link addresses without DNS names (item 16)
- [ ] Bounds on the evaluation of credentials fixed by the protocol (item 24)
- [x] One service per process: a host refuses a component of a second service, guests read clocks in steps of 1 ms and get no threads, and the engine's isolation settings are set explicitly
- [ ] One worker per process, checked by the runtime library outside its own tests
- [ ] Premises in the runtime library (mixing rule M3): register calls that return the tag of the value they read or stored, `map` writes that name it and report a supersession, in the WIT and the SDK, the `premise` field of `map` entries in frames with its vectors, and a check that a key's premises come from one register
- [ ] Labels in the SDK (mixing rules M1, M2, M4 to M7): reads labelled with their rung, sinks that accept only values at or above theirs, the three ways up, folds of gathers bounded by their combiners' laws, and a marker for predicates that stay true under merge
- [ ] Merge reads carried into quorum writes (mixing rule M8): a quorum or consensus write fed by merge reads carries the writes those reads saw, and is not exposed before they are merged
- [ ] A CI check that the workspace builds no program of NoXerve's own: only build tools, test harnesses and examples
- [x] A depth limit on the hot paths: CI counts the modules of code between a hosted service's call and the frames it causes ([foundations.md](foundations.md#depth-and-span)) and fails above four, or above the depth that `.github/deep-paths.txt` lists
- [ ] The hot paths through fewer modules, with the SDK restructured: the `register` and `map` paths within four, and the target of three, the SDK, the runtime library's interface and the state machine; and the same limit for the calls of program workers and for the path from an arriving frame to the function it runs
- [ ] The waits model expresses members apart (links that change, or a voter that relays nothing), so that it finds `ignores-members-apart` as its unit test does
- [ ] The checks checked: one module of generic law checks shared by the runtime primitives and the SDK, and planted bugs that each check must catch, such as a combiner declared commutative that is not and an increment declared idempotent
