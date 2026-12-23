# Architecture

## The protocol and the runtime library

NoXerve is two things:

1. **The protocol**: what workers and clients say to each other, specified in [protocol.md](protocol.md), with the platform interfaces in [WIT](../wit/noxerve.wit) and test vectors in `spec/vectors/`.
2. **The runtime library**: the Rust library that implements the protocol (`noxerve-runtime`). A program embeds it to become a worker of a service, or a client of one.

NoXerve ships no daemon and nothing that runs on a node; its only programs are build tools (`cargo noxerve`), test harnesses and examples. Every program that runs on a node belongs to a service built on NoXerve, and embeds the runtime library:

- a **service manager's daemon**, such as NoxSystem's `noxsysd`, which the operating system starts on each node. It is a worker of the service manager's own group, and the **host** of the workers it places on its node;
- a **shell's client**, such as NoxShell's `noxshell`, which calls services for people;
- **any program that is itself a worker** of its own service, written in Rust against the runtime library.

```mermaid
flowchart TB
    subgraph A["Node A (a machine)"]
        sysdA["noxsysd<br/>(service manager's daemon)<br/>embeds the runtime library"]
        wA["worker of service X<br/>(hosted by noxsysd)"]
        appA["a program worker<br/>of service Y<br/>embeds the runtime library"]
    end
    subgraph B["Node B (a machine)"]
        sysdB["noxsysd<br/>embeds the runtime library"]
        wB["worker of service X<br/>(hosted by noxsysd)"]
        shell["noxshell<br/>(a client)<br/>embeds the runtime library"]
    end
    sysdA <-- "protocol: the service manager's group" --> sysdB
    wA <-- "protocol: X's group" --> wB
    shell -- "protocol: calls" --> wB
```

Each service is fully distributed by itself: its workers speak the protocol to each other directly, over links between their processes, with nothing in between. The service manager places and starts workers, but it is never in the path of their calls.

## Nodes, workers and hosts

**A node** is a machine: the cluster of the processes on it ([foundations.md, section 2](foundations.md#2-the-hierarchy-clusters-and-nodes)). Its profile (capacity, cluster, features, amounts) is what placement weighs (planned: the host states it, see [placement.md](placement.md#4-profiles-needs-weights-and-clusters)). A node runs any number of worker processes.

**A service** is code that a group of workers runs. It contains only its own logic: the functions it offers, what it does when called, the callables it hands out. It never chooses where it runs. A service is either shipped as a `.nox` package, a WebAssembly component plus its manifest, or built into a program that embeds the runtime library.

**A worker** is one running instance of a service, in its own operating-system process. It has its own peer key, its own links and its own view, so every worker is a full peer, even next to other workers on the same node. A worker answers calls in one of two ways:

- **Program worker**: the program embeds the runtime library and registers its own functions with it, and those functions answer calls. This is how a worker is written in Rust; no WebAssembly is involved. The `examples/pair` program is one.
- **Hosted worker**: a **host**, a program that embeds the runtime library, loads a service's WebAssembly component and runs it in wasmtime, in a sandbox with only what its manifest declares. A service manager's daemon is the usual host; the `examples/host-wasm` program is a minimal one.

In both cases the runtime library does the same work for the worker: links, admission, membership, placement, call routing, callable tables and declared state. Hosting WebAssembly is one capability of the library, not the only one.

<p align="center"><img width="640" src="../imgs/worker-process.svg" alt="One worker process of a hosted service: the component, its WIT interfaces, wasmtime with WASI, the NoXerve runtime library that the host embeds, and its links, on the node's operating system."/></p>

### Why one worker per process

- **A crash takes down one worker only.** A fault in wasmtime, in the runtime library or in the platform interfaces serving one worker does not stop any other.
- **Every worker is a full peer.** It has its own peer key, its own links and its own view, so the distributed protocols treat all workers alike, whether they share a node or not.
- **A service's secrets stay its own.** Speculative execution can let a guest read its process outside the sandbox, so a process holds one service only: a host refuses a component of a second service (see [security.md](security.md#inside-a-worker-process)).

The cost is memory: one copy of the library and one engine per worker process. Compiled components are cached on disk and mapped from there, so worker processes that run the same service share the compiled code through the operating system's page cache. A host that runs several workers on a node is to start a worker process for each; today the runtime library can still run several workers of one service in one process ([hardening list](security.md#principles-not-yet-enforced)).

## The runtime library

A program builds a worker with `noxerve_runtime::Worker::builder` and starts it:

```rust
use noxerve_runtime::{Event, Functions, Reply, SharedSecret, Worker};

let functions = Functions::new().add("greet.echo", |req| async move {
    Ok(Reply::new(req.arg(0)?.clone()))
});
// At least 16 random bytes, the same in every worker of the group.
let secret = SharedSecret::new(std::fs::read("greeter.secret")?)?;
let worker = Worker::builder("org.example.greeter")
    .key_file("greeter.key")                 // its peer key, created if missing
    .listen("quic://0.0.0.0:43100")          // also unix:///path; repeat for more
    .advertise("quic://192.168.1.11:43100")  // the address the others dial
    .join("quic://192.168.1.10:43100")       // any worker will do
    .admit_shared_secret(secret)              // only proofs of it cross a link
    .detail("name", "office")
    .map("visitors")                          // declared state
    .hold("scheduler")                       // a hold fenced by epoch, one holder per epoch
    .blob("files")                            // content-addressed blobs, in chunks
    .data_dir("greeter-data")                 // durable state: a hold voter's, blobs
    .on_event(|e| if let Event::Joined(peer) = e { println!("{} joined", peer.worker) })
    .functions(functions)                     // or .wasm(component) to host one
    .start()
    .await?;
```

| The program gives | What it is |
|---|---|
| a peer key (or a path to one) | what proves which worker it is; its worker id derives from it |
| a service id | which group it belongs to; a hosted component's manifest names it |
| listen addresses | `quic://` or `unix://` link addresses |
| a node name | the node the worker runs on, as its host names it; required for a per-node service |
| an advertised address | the address the other workers dial, when it differs from the first listen address: a socket bound to `0.0.0.0` or `[::]`, a NAT, a published port |
| join addresses | workers to join through; without any, the worker starts a group |
| a shared secret, an admission credential, a detail | what it proves or presents to every peer: of the secret only a proof bound to the link, of the credential one bound to its peer ID; the detail is gossiped to the group |
| an admission decision | `(peer ID, role, credential, proof of the secret, detail) -> allow or deny`, asked on every link; required: `admit_shared_secret` admits the holders of the secret, `admit_credentials` those of an admission credential, and `admit_any` every peer, for tests and closed networks |
| an event callback, or a stream with `events()` | joined, updated, left (or failed), view changed, view complete, superseded by a later start of the same worker |
| the program's own functions, or a WebAssembly component | what answers calls |
| declared state | `map`, `register` and `blob` objects, and holds; a component's manifest declares the objects |
| a data directory | where the worker keeps durable state: each hold voter's, each register replica's, and its blobs' chunks and pins |

| The program calls | Does |
|---|---|
| `call(worker, function, args, callables)` | calls one worker, this one included |
| `call_key(key, ...)` | calls the worker responsible for `key`: placement's first, unless it is overloaded |
| `call_any(function, ...)` | calls one worker, this one included, chosen by load |
| `broadcast(function, ...)` | calls every other worker at once |
| `callable(f)`, `invoke(callable, arg, ...)` | lends a callable of the program; invokes any callable, wherever its owner is |
| `map(name)`, `register(name)` | opens declared state, then `get`, `put`, `remove`; a map also lists its keys by prefix, a page at a time, with `keys`, and streams the changes to the keys under a prefix with `watch(prefix, cursor)`, served by a replica the runtime library picks and resumed from any replica; a register also has `compare_and_set` |
| `hold(name)` | opens a declared hold, then `acquire`, `try_acquire`, `held`, `confirm`, `observe`, `watch`, `holder`, `release`, `handover`, `handover_next` |
| `blob(name)` | opens a declared `blob` object, then `put` or `put_reader` (streamed in chunks), `get` (a reader that fetches missing chunks from the replicas), `has`, `pin`, `unpin`, `pin_as`, `unpin_as`, `ids`, `replicas`; see [replication.md](replication.md#running-blobs-between-workers) |
| `peers()`, `view()`, `peer(worker)`, `place(key, k)` | the view, what the group knows of a worker (its addresses, detail, node and health), placement |
| `node()`, `on_node(name)` | the node this worker runs on, as its host named it; the healthiest worker on a node |
| `health()`, `set_health(health)` | how this worker says it is doing: serving, degraded or draining. Keyed calls, and calls chosen by load, go to serving workers first, then degraded ones, then draining ones |
| `drain(grace)` | announces draining, waits for the group to hear it and for the calls it runs to finish (at most `grace`), then leaves; returns the calls still running and what `shutdown` returns |
| `view_complete()` | waits until the first view is complete (below) |
| `update(addrs, detail)` | announces new addresses or detail |
| `shutdown()` | takes no more writes and calls, hands over its `map` entries and assigned holds, leaves the group, tells the others and stops; returns whether a worker that stays holds its entries ([replication.md](replication.md#map-coordination-free)). Once it returns, this start sends, answers and stores nothing more, also through handles the program kept, so the worker may start again with the same key and data directory ([protocol.md, section 2.5](protocol.md#25-incarnation)). Only this, or the end of the program's async runtime, ends a worker: one whose handles are all dropped still serves, and `start()` with its key fails with `WorkerError::Running`, or with `WorkerError::Locked` if another process runs it |

The client side is in the same library: `noxerve_runtime::client::Client::connect` connects to any worker of a service over a link, presents a credential, calls functions, holds the callables and sessions it gets back, and invokes callables. A shell and a service manager's command are built on it.

**Joining.** The worker listens first, and answers whoever asks it from then on. It asks several of its join addresses at once, in random order, so newcomers spread over the workers, and the first admission wins; only a denial ends the join early. The worker that answers runs its program's admission decision on the newcomer's credential and detail, then admits it with what it needs to start (its worker id, the worker's view and the group's placement seed) or refuses it with a reason: denied, not announced, or unknown. A worker that is still joining itself says so at once, with what its own join depends on, and the newcomer waits on that link for the answer. An admitted newcomer joins the group's gossip membership through the worker that admitted it.

**Starting a group together.** Workers that start at the same time with each other's addresses find out from these answers when nobody can admit any of them. `WorkerBuilder::founding` says what a worker does then: fail (`Founding::Fail`, the default), wait (`Founding::Wait`), or start the group (`Founding::Found`), which one worker of the group should be set to. This is a setting of the program, not a fact it states ([hardening list](security.md#principles-not-yet-enforced)). The others join it on the links they already wait on. A worker founds only if no member of an existing group can still admit any worker it waits for; of several set to found that reach each other, all but one give way, and one whose founding waits says on what, so that its program may force it (`Founder`). See [protocol.md, section 9.7](protocol.md#97-admission-and-joining).

**The first view.** Right after joining, a worker's view fills in as gossip arrives. A program that decides from the view, such as a service manager that places work on the nodes it sees, waits for `view_complete()`, or the `ViewComplete` event, which come once per worker. The view is complete when all of these hold:

1. The worker it joined through answered with its membership. A worker that starts a group has nothing to wait for: its view is complete at once.
2. Every worker named in the join answer is in the view, or the worker learned that it died or left.
3. The view's set of workers then stayed the same for one full round of the worker's membership loop.

**Restarting with the same key.** A worker that keeps its peer key (`key_file`) keeps its worker id across restarts, and with it its place in placement and its hold voter state in its data directory. When it starts again, the group may still remember the process before it, alive or failed. Each start of a worker has its own incarnation, which its hello names, later than that of every start before it that the group knows, also when its data directory was lost ([protocol.md, section 2.5](protocol.md#25-incarnation)). A start that still runs when a later one is known ends, with the event `Superseded`: the program shuts it down and may start the worker again. The worker it joins through closes at once the links it still has to that worker id from another incarnation: they lead to the earlier start, which is gone, and nothing waits for them to stop answering. The membership the newcomer gets back names its earlier life, at some incarnation, and the newcomer takes a higher one, which brings it back into every view (see [protocol.md, section 9.2](protocol.md#92-membership)).

```mermaid
sequenceDiagram
    participant N as Newcomer
    participant M as Worker (any)
    participant O as Other workers
    N->>M: hello (service, digest, listen, credential, detail)
    Note over M: admission decision of M's program
    N->>M: join
    M-->>N: admitted (worker id, view, placement seed)
    N->>M: membership join
    M-->>N: membership sync (every worker)
    M-)O: gossip: the newcomer joined
    N->>O: hello (each worker decides admission for itself)
```

Admission is local: every worker decides about every peer that opens a link to it, with no agreement step, so it scales with the group. The workers of a group should decide alike: a worker that refuses a peer the others admit cannot reach it, and suspects it.

### Distributed protocol, local edges

The protocol is fully distributed: nothing in it is tied to one node. Some things cannot be distributed: a GPU, a disk, a device, a node's processes, a system that runs as a single instance. Each of these is wrapped in a service that is **deliberately not distributed**, and other services use it through its interface like any other service. The edge may be local; the protocol never is.

A service chooses how its workers are placed:

```toml
[workers]
placement = "distributed"   # default: workers anywhere, work placed by key
# placement = "per-node"    # one worker on every node whose profile meets [needs]
```

- **`distributed`** (the default): workers run on nodes chosen by placement, and each call or piece of state goes to the workers responsible for its key.
- **`per-node`**: one worker runs on every node whose profile meets `[needs]`. A client reaches the worker on its own node, or one picked by key. The manifest takes no `[workers] max`: the eligible nodes decide how many run.
- **A single instance**: `[workers] max = 1` with a `hold`. The runtime library is to start it again on another node when its node fails (planned: it starts no workers yet, see [scaling](#scaling-and-spawning-planned)).

For a per-node service, the host that starts a worker names the node it runs on (`node(name)` on the worker builder), and the runtime library announces it to the group; a hosted per-node component does not start without it. Service code never names a node. A client asks any worker for the group's `members`, each with its node, its addresses and its health, and connects to the one on its own node (`on_node(name)` does the same inside the group). For work tied to a key, a client calls any worker with the key, and placement picks the worker as for any service. Which nodes get a worker is the host's part: one on every node whose profile meets `[needs]` (`Needs::met_by` in `noxerve-placement`).

### Kernel mode and user mode

Hosted services run in one of two modes. As in Linux, where some processes run in kernel mode, some hosted services run in **kernel mode**:

- **Kernel-mode services** are services that a host trusts, such as a service manager, a shell, an identity service, or base services others build on. The host links privileged platform interfaces into their components: `process` to start worker processes, `dynamic` to call any service by name, `manage` to change the deployment, and the others in the [kernel world](#kernel-world-kernel-worker).
- **User-mode services** are every other hosted service. They see only the platform interfaces every service gets and the interfaces of other services they declare.

Who does what:

- **The package** asks: its manifest declares `[service] mode = "kernel"`. A package that imports a kernel interface without it does not pack or install.
- **The protocol** defines the kernel interfaces as standard WIT interfaces, in a `kernel-worker` world next to the `service-worker` world ([protocol.md, sections 8.5, 9.9 and 9.10](protocol.md#85-the-component)).
- **The runtime library** provides the mechanism: it links the kernel world only into a component whose host program granted it kernel mode (`Wasm::kernel`), and whose manifest declares it. Without both the component does not start.
- **The host**, typically a service manager's daemon, decides which services it grants kernel mode, for example those that root granted it in the deployment. The grant also says where the root cluster's services are: the service manager's addresses, or a list the host keeps.

Kernel mode is a mode of a hosted service, not a user: the root user (planned, see [concepts.md](concepts.md)) is who may grant it, just as in Linux, where processes run by root still run in user mode. A program worker is not sandboxed at all: it has whatever its operating-system process has, and kernel mode does not apply to it.

<p align="center"><img width="640" src="../imgs/kernel-mode.svg" alt="One node running three worker processes: two in user mode and a trusted service in kernel mode. The host that runs them links the kernel interfaces only into the kernel-mode service's component."/></p>

Some mechanisms are **reserved for kernel mode** (planned), so that these services can do their job more efficiently. User-mode services never get them:

- **Direct access to the runtime library.** They can read the membership view, the routing table and link statistics, and send frames on a link directly, instead of going through the general call path.
- **Zero-copy local data.** They can share memory regions with their host and with other worker processes on the same node, for example to hand a file or a frame to another service without copying it.
- **Fewer checks per call.** Calls into them skip per-call metering, and they get higher limits and scheduling priority.
- **Ahead-of-time code.** They can ship precompiled for known targets, so they start at once.

Kernel mode is a set of granted interfaces, not a place. A kernel-mode service is still a package of ordinary workers, placed and replicated like any other, so it adds no center. Kernel-mode services can be upgraded, rolled back or replaced like any other package.

Kernel mode and user mode decide which platform interfaces a host links into a service. They are separate from the two tiers of building block: a kernel interface such as `process` or `exec` is a service primitive (see [primitives.md](primitives.md)) that only kernel-mode services may import.

NoXerve's platform interfaces (WIT package `noxerve:platform`) come in two worlds. Every hosted service gets the user world; its host links the kernel world only into the few services it grants kernel mode. A user-world interface reaches only the service's own interfaces, workers, group and state. A kernel-world interface reaches across services or into the platform.

#### User world: `service-worker`

Imported by every hosted service:

| Interface | Functions | Status |
|---|---|---|
| `types` | `payload`, `callable`, `error` | built |
| `group` | `my-id`, `peers`, over its own group's view, for logs and status | built |
| `peer` | `call-key`, `call-any`, `broadcast`, to the other workers of its group, which the runtime library picks | built |
| `hold` | its own declared holds, fenced by epoch | built |
| `state` | `store`: its own declared state (`map`, `register`, later `blob` with streams, `queue`) | built, replicated between workers |
| `log` | structured logging | built |
| `workers` | `spawn`, `stop`, `list`, its own workers | planned |
| streams and events | WASI 0.3 streams; event exports | planned |

Implemented by every hosted service: `lifecycle` (`start`, `stop`; later `health` and `drain`, which the runtime library's `set_health` and `drain` will call) and `callables` (`invoke`, `drop`).

Capabilities a manifest declares (`network`, `/data`, `/cache`) are permissions within user mode, like file permissions, not kernel mode.

#### Kernel world: `kernel-worker`

The user world plus:

| Interface | Allows | Used by | Status |
|---|---|---|---|
| `dynamic` | `services`, `describe`, `call` and `session` on any service of the root cluster by name, with NoxDataType values; the callee's law decides whether a call is sent again | shells, gateways, AI tools | built |
| `manage` | `status`, `start`, `stop`, `apply`, `rollback` and `logs`: the contract that the root cluster's service manager implements and kernel-mode services call | shells, AI tools | built (the contract; NoXerve implements no service manager) |
| `process` | starting, stopping and watching any worker process on its node | a service manager | planned |
| `introspect` | any service's view, the routing table, link statistics; sending frames on a link directly | monitoring, debugging, a service manager | planned |
| `shm` | mapping zero-copy memory regions with other worker processes on its node | file and data services | planned |
| `privilege` | granting and revoking capabilities and kernel mode; issuing admission credentials | an identity service | planned |
| `exec` | starting an executable in an operating-system sandbox, with only declared files, devices, limits and outbound reach; watching and stopping it | a service that runs executables | planned |
| `sync` | binding a directory of the operating system to a replicated file space, as a synced copy or a mount | a service manager that applies the deployment's directories; a service that runs executables | planned |
| `resources` | setting other workers' limits and priority; skipping per-call metering for itself; ahead-of-time code | a service manager, services on hot paths | planned |

#### How the boundary is enforced

A WebAssembly component lists its imports in its binary, so the boundary is checked before anything runs, at no cost per call:

1. `cargo noxerve pack` and the runtime library's `PackageStore::install` read the component's imports and refuse a package that imports a kernel interface without declaring kernel mode.
2. Before a component starts, the runtime library checks its manifest against its host program's grant: a component that declares kernel mode without the grant, or is granted kernel mode it does not declare, does not start.
3. The runtime library keeps two linkers. Only the kernel linker defines the kernel interfaces, and only a granted component is linked with it. Anywhere else those imports cannot be satisfied, so the component does not start.

The protocol defines the interfaces, the runtime library provides the mechanism, and the host (a service manager's daemon) decides which services it grants kernel mode.

No kernel interface adds a center. `process`, `exec`, `shm` and `resources` act only on their own node. `dynamic` calls go straight to the workers of the service called, chosen by the runtime library. `manage` reaches the root cluster's service manager, which changes the deployment only through its own quorum-replicated state, and `privilege` will do the same, so no single worker holds that power alone.

### Starting services: the service manager's job

NoXerve has no boot, because nothing of NoXerve runs by itself. What runs on a node, and when, is decided by programs built on it:

1. **The operating system** starts a service manager's daemon at boot, as it starts any system service (systemd, launchd). NoxSystem's daemon is `noxsysd`.
2. **The daemon** embeds the runtime library. It joins the group of the service manager's daemons on the other nodes, and agrees with them, through the service manager's own replicated state, on which services should run where.
3. **The daemon hosts the workers** it places on its node: it installs their packages and runs each worker in a worker process of its own, which it starts (for example, its own program started again for that one worker). It decides which services run in kernel mode.
4. **People** use the service manager's command (NoxSystem's `noxsys`) and a shell (NoxShell's `noxshell`), which are clients.

NoXerve defines the parts every service manager needs: the service management contract (`manage`, which a service manager implements), and, planned, the `process` interface, the deployment files (`deployment.toml`, `deployment.lock` and their epochs; see [packages.md](packages.md#planned)) and the update procedure ([updates.md](updates.md)), so that shells, AI tools and other services work with any service manager. A service manager is never in the path of calls: workers call each other directly, so while it restarts on a node every worker there keeps serving, and only control actions wait. It has no master copy: its workers are placed by placement, and its deployment state is replicated state fenced by epochs.

### What a service declares, and what the runtime library decides

A service is declarative: its developer states the desired result (**what**), and the runtime library decides **who, where, when and how**, hiding it from the service (placement transparency; see [contract.md](contract.md)). The developer never names a node and knows nothing about how the nodes are configured.

| The developer declares (what) | The runtime library decides |
|---|---|
| interfaces it exports and imports | who answers each call: the worker placement picks for the key, another when that one is overloaded or fails, and the least loaded worker for a call that any worker may answer |
| state and its kind | where each replica lives, and how replicas agree |
| `[needs]`: abstract features and amounts | which nodes qualify, from the profiles their hosts state |
| `[workers] min` and `max` | how many workers run now, where, and when to start, stop or move them |
| the service rules it follows | how it keeps running through failures, slow nodes, distant clusters and updates |

### Scaling and spawning (planned)

The runtime library keeps each service between `[workers] min` and `max`. When load rises it starts workers, and when load falls it stops them, on nodes whose profiles meet `[needs]`. Which nodes, and which worker of the group asks for them, are to be computed choices over the view and the load each worker reports in membership (planned), so no scheduler exists. The host offering each chosen node, for example a service manager's daemon, starts the worker process.

A service can also ask for workers from its code, through the planned platform interface `workers`:

| Function | Does |
|---|---|
| `spawn(count, args)` | asks for `count` more workers of this service; the runtime library places them on nodes that meet `[needs]` |
| `stop` | stops workers this service spawned |
| `list` | lists the service's workers |

Spawned workers run the same component and receive `args` in `lifecycle.start`. Spawning respects `[workers] max`. There is no way to name a node.

None of this is built yet: the runtime library starts and stops no workers, and neither `noxerve:platform/process` nor `workers` is in the WIT.

## How the whole behaves

The services of a root cluster run side by side on the same nodes: together they are a **chimera**, many groups with different code that share nothing but the nodes. Nothing is in charge of it. Four behaviours come from all the workers together; each is a law with a mechanism that every worker or node runs by itself ([foundations.md, section 17](foundations.md#17-behaviours-of-the-whole)).

| Behaviour | What the system does | Law | Mechanism | Status |
|---|---|---|---|---|
| **Differentiation** | workers with the same code take different roles | a role is a function of the worker and the view | placement | built |
| **Homeostasis** | it returns by itself to what was declared, and stays there | every step comes closer to the declared state, and only that state is left unchanged | reconciliation, on every node | the service manager's part; scaling by the runtime library is planned |
| **Regeneration** | a worker that lost its data gets it back | a recovered replica holds every completed write | recovery from a quorum | built for registers and epoch counters |
| **Immune response** | a worker that lied is removed | only a worker that signed a contradiction is removed | proofs and eviction | a convicted voter's votes stop counting in its hold; removal from views and the trust set is planned |

## Inside a worker process

```mermaid
flowchart TB
    svc["the worker's code<br/>the program's functions, or a hosted component<br/>with its own WIT interfaces"]
    subgraph rt["NoXerve runtime library (embedded in this process)"]
        engine["wasmtime, for a hosted component<br/>sandbox, limits, capabilities"]
        admit["admission<br/>(the program's decision)"]
        calls["call routing<br/>NoxDataType tables"]
        place["placement<br/>(computed)"]
        worker["membership<br/>(gossip)"]
        state["declared state<br/>(map, register, ...)"]
        links["link drivers<br/>Unix socket, QUIC"]
    end
    svc -- "Rust API, or WIT: noxerve:platform" --> calls
    svc -.-> engine
    engine --> calls
    calls --> place
    calls --> links
    state --> place
    state --> links
    worker --> links
    admit --> links
    place --> worker
```

The runtime library:

- answers the peers that open links, after the program's admission decision;
- keeps the NoxDataType import and export tables, so a callable created by one worker can be invoked from any other worker;
- computes placement and takes part in gossip membership with the other workers;
- replicates the declared state its worker holds;
- for a hosted component, implements the `noxerve:platform` WIT interfaces that the component imports (its worker id and peers, calls to other workers of its group, replicated state, logging, and in kernel mode calls to any service by name and the service management contract);
- for a hosted component, implements `wasi:filesystem` over the service's storage spaces (below).

### Storage spaces

A hosted component reaches files only through `wasi:filesystem`, and the runtime library implements that interface itself; the rest of WASI comes from wasmtime. One owner, `Spaces`, decides every file operation of a worker: it resolves the descriptor, checks that the space may change, counts what the change costs against the space's size, and only then asks a backend to do it. Nothing else touches the files, so the count cannot drift from what the files hold.

```mermaid
flowchart LR
    guest["hosted component<br/>std::fs, wasi:filesystem"]
    wasi["wasi:filesystem<br/>descriptors, streams, errors"]
    spaces["Spaces<br/>sizes, read-only, hard links,<br/>open handles"]
    local["Local backend<br/>cap-std, one directory per space"]
    memory["Memory backend<br/>for tests and the fuzzer"]
    guest --> wasi --> spaces
    spaces -- "Backend trait" --> local
    spaces -- "Backend trait" --> memory
```

The `Backend` trait is the file system's operations on handles and paths relative to a directory handle: open, stat, read, write, set the size, sync, set times, read a directory, create a directory, remove, rename, and symbolic links. Every node has an id, so `Spaces` knows which space each open file is in and when a removed file's last handle closes. The local backend resolves paths with cap-std, beneath each space's directory; the memory backend keeps a tree in memory, with the same answers, and both pass one shared suite of tests. A replicated file space (planned) is a third backend over the same trait, keeping its tree in a `log` and its contents as `blob`s, with `Spaces` counting it as it counts the others.

Wrapping wasmtime's own `wasi:filesystem` would leave two owners of the same files. Its file descriptors are operating system files, so it could serve neither the memory backend nor a replicated one, and its output streams write in the background and report a failure on a later call, after the bytes are counted or not. Implementing the interface over `Spaces` keeps the trusted part to one module that checks every operation synchronously, before it happens, with no timers and no clock reads.

## The deterministic core

Every part of the runtime library that decides anything is a **state machine** ([foundations.md, section 16](foundations.md#16-state-machines-and-drivers)): a state, and a step `step(state, input) → (state, outputs)` that reads nothing else. All of them implement one small trait, `Machine` in the `noxerve-machine` crate, and obey its two laws: equal sequences of inputs give equal sequences of outputs, and the state is the whole state. A worker's **core** is the composite of eight state machines, one for each object of the ontology a worker keeps state for. One **driver** per worker process is the only code that acts on the process: it alone touches tokio, the clock, links, storage and the operating system's randomness. It turns what happens to the process into inputs, and the outputs into actions. This is partly built: today `replicas`, `holds` and parts of `links` and `calls` still run under locks, outside the core (see the status below).

```mermaid
flowchart LR
    program["the program<br/>Worker API, its functions,<br/>its admission decision"]
    subgraph driver["Driver: the only code that acts on the process"]
        pacer["pacer<br/>one tick every PACE"]
        platform["Platform<br/>clock, storage, randomness for keys"]
        linkd["Link<br/>QUIC, Unix sockets,<br/>memory"]
        engine["Engine<br/>hosted components"]
        executor["Executor<br/>link readers and writers,<br/>the program's functions, writes"]
    end
    subgraph core["Core: state machines, with no clock, task or lock"]
        links["links"]
        view["view"]
        leave["leave"]
        calls["calls"]
        replicas["replicas"]
        holds["holds"]
        blobs["blobs"]
        effects["effects"]
    end
    program <-- "requests and answers,<br/>events" --> driver
    driver -- "inputs: frames, links opened and closed, ticks,<br/>writes done, functions returned, the program's requests" --> core
    core -- "outputs: frames, links to open or close, writes,<br/>functions to run, answers, events" --> driver
```

Inside the core, a machine reaches another only through an output that the core's wiring carries to it as an input, in the same step and in order; no machine reads another's state, so the core has no locks:

```mermaid
flowchart LR
    links -- "membership frames" --> view
    links -- "call, invoke, reply and release frames" --> calls
    links -- "state frames" --> replicas
    links -- "hold frames, lifetimes" --> holds
    links -- "blob frames" --> blobs
    view -- "view changes, verdicts" --> calls
    view -- "view changes" --> replicas
    view -- "view changes, verdicts" --> holds
    view -- "view changes, verdicts" --> blobs
    view -- "members that join and leave" --> leave
    calls -- "calls with an effect key" --> effects
    effects -- "reads and compare-and-sets of noxerve:effects" --> replicas
    view -- "frames to send" --> links
    calls -- "frames to send" --> links
```

| State machine | Owns | Takes | Gives |
|---|---|---|---|
| `links` | each link's peer, hello, admission decision and role; the pool of one link per member; dial gates and the failures counted per address; relayed links: paths, streams and their credit, and the relays this worker lists | links opened and closed, every frame, the program's admission decisions, ticks | frames, links to open or close, the frames for the other machines |
| `view` | membership, the view and its epoch, the members' metadata and what the program last heard of each, the first view's completion | membership frames, ticks, the program's updates and its leave | membership frames, events, view changes and verdicts for the other machines |
| `leave` | the workers asked to hold the maps of this worker as it leaves, what each showed to hold, the attempts made | the start of the leave, answers, links that closed or did not open, members that left or joined, ticks | whom to ask, whom to send what it lacks, and the end: which worker holds the maps, or none |
| `calls` | the choice of a worker (key order, two choices, bounded loads, latency samples); attempts and retries by the callee's law; requests waiting for replies; the callable tables of each link; the credentials presented on each link; deadlines as counts of ticks | the program's calls and invocations, call, invoke, reply and release frames, functions returned, view changes, ticks | frames, functions to run, answers |
| `replicas` | `map`, `register` and `log` replicas and operations, watches, the rounds of anti-entropy | state frames, writes done, view changes, the program's reads and writes, ticks | frames, the durable state to store before a reply leaves, answers |
| `holds` | hold voters, candidates and fences, and the holds lent to local clients | hold frames, lifetimes, verdicts, writes done, the program's requests, ticks | frames, writes, events, answers |
| `blobs` | blob replicas: the chunks wanted and served, pins, repair, collection | blob frames, chunk writes and reads done, view changes, the program's requests, ticks | bulk frames, chunk reads and writes, answers |
| `effects` | the effect records of `once` functions that name an effect key, the roots and marks of calls, the sweeps of records | calls with an effect key, reads and compare-and-sets done, marks, ticks | reads and compare-and-sets on the reserved register, functions to run, answers |

**The pacer.** The driver has one timer, the pacer, which ticks every `PACE` (10 ms); a tick is an input that carries no value. Every machine counts ticks, and none has a timer of its own: membership runs a round every 100 ticks (one second), a hold's candidate every `HoldOptions::pace` rounded up to whole ticks, blob replicas every 10 ticks, register operations send again after 30, maps compare digests every 200 and watches resync every 100. The time left that a call or an invocation carries on the wire becomes a count of ticks when its frame arrives, and that count is all the core knows of it. Every deadline is a tick of the pacer: a call's, a quorum operation's, a dial's (300 ticks), a join attempt's (500); a wait ends when the pacer reaches it, and the time left becomes a duration again only when a frame carries it. The pacer keeps an anchored schedule: a wake that comes late gives every tick that fell due meanwhile, up to `CATCH_UP` (10 ticks), so that a coarse system timer (about 15.6 ms on Windows) or a busy executor does not stretch the rounds. Ticks missed in a longer pause are not made up: the driver gives the frames that waited first, then at most `CATCH_UP` ticks. The schedule is the driver's alone; the state machines see only the ticks, never a duration. A wait that ends on an event takes no tick at all: a call waiting for an effect record's outcome is woken by the write of the outcome, not by reading the record again.

**Randomness.** Every choice the core makes that looks random is a draw by pedigree ([foundations.md, R5](foundations.md#r5-placement)), a function of the group's draw key and the computation that chooses. The operating system's randomness is used only by the driver, before the core starts: for a peer key a worker does not have yet, and for the draw in its incarnation.

**The driver's interfaces.** The driver acts only through four interfaces, so the same core runs on an operating system and in a simulation:

| Interface | Gives the driver | On an operating system | In a simulation |
|---|---|---|---|
| `Platform` | the clock the pacer reads, storage (whole files, written atomically), randomness for keys | tokio's clock, the data directory, the operating system | the simulation's clock, which moves only when no task can go on, files in memory that outlive a crash, the seed |
| `Link` | dialing and listening by address, connections that carry frames | `noxerve-net`'s link drivers: QUIC and Unix sockets (its shared-memory driver is not used yet) | links in memory that the simulation delays, cuts and breaks |
| `Engine` | runs the calls of a hosted component | wasmtime | none: the simulation runs program workers |
| `Executor` | runs tasks, and work that blocks its thread | tokio | one task at a time, drawn from those that can go on |

**The program's requests.** Each `Worker` method is a request with an id that the driver gives the core, and the method's future waits for the answer with that id, which the core gives as an output. The program's functions run as tasks on the executor, and what they return comes back as an input. The program's admission decision is a function of the program too: the driver asks it about each hello, and gives the core the hello with the decision.

**Simulation.** Two simulations run the workers of a group in one thread, each from one seed. The bus of the state machines (`src/machines/sim.rs`) gives the cores their inputs and acts as their driver, so it meets every order of inputs, lost and doubled messages included. The world of whole workers (`src/sim.rs`) implements the interfaces instead, and runs the driver with the core: link readers and writers, pacers, writes to storage and the tasks of the programs are tasks of one executor, which draws at each step which of those that can go on does, and a machine of the world can crash, or be cut off from another. One seed decides every event, so a run that fails replays exactly, and two runs of one seed take the same steps. For that, no other part of a worker may start a task, read a clock or iterate in an order that the operating system's randomness gives: a lint denies it everywhere but in the driver.

**Where each part of a worker goes.**

| Part of a worker | Owner |
|---|---|
| peer key, incarnation, worker id, service, package digest, the group's seed | the core's fixed configuration, made by the driver before the core starts |
| functions, their laws, the functions whose sessions stay on their worker, the service's description, who may call each function | the core's fixed configuration, for `calls`, complete before the first input |
| listeners, accepting, dialing, the QUIC endpoint, each link's reader, writer and queues | driver: `Link` and `Executor` |
| hellos, admission, refusals, join answers, the pool of member links, dial gates | `links` |
| relayed links: reachability, paths, the relay hop, stream credit, the relays a worker lists | `links` |
| membership, the view, metadata and announcements, events about members, the first view's completion, draining's wait | `view` |
| the choice of a worker, load, retries, broadcast, requests waiting for replies, callables, caller credentials, local and forwarded calls | `calls` |
| map and register replicas, watches, anti-entropy, durable register state | `replicas` |
| who holds the maps of a worker that leaves | `leave` |
| hold voters and their desk, candidates, lending, local hold requests | `holds` |
| blob replicas, chunk transfers on the bulk queue, pins, repair, collection | `blobs` |
| effect records, roots and marks, sweeps | `effects` |
| the event channel and the program's event callback | driver |

**Status.** The `Machine` trait and its laws are built (`noxerve-machine`), and membership, the `register` and epoch counter replicas, the hold voter and candidate, and the blob store implement it; the hold's voters and candidates, and three blob stores, are law-tested as composites under random schedules of delivery and loss. The driver is built (`src/driver.rs`): the pacer, deadlines counted in its ticks, and the four interfaces with their implementations on an operating system. Every wait of a worker counts the pacer's ticks, and listening, dials, the join, every task of a worker, its stable storage (`src/storage.rs`: the incarnation, hold voters, register replicas, blobs and pins), and the measures of how long a call took go through the interfaces; outside the driver, only the engine's own timer, which interrupts a component that runs too long, the file times that storage spaces keep, the local client library, which runs in the program's process, and the integration tests, which act as programs do, read a clock. Of the core's machines, `view`, `leave`, `calls`, `effects` and `blobs` are built, and beside the core, before the view starts, `join` decides which member a newcomer asks next and when its join ends: on an answer, or once every address refused or had its 3 attempts. `calls` chooses the worker of each attempt of a call (key order and bounded loads, or two choices), keeps the load it knows of each worker, and decides each retry by the callee's law and the deadline, counted in ticks; the driver sends the attempts and measures how long they took. An attempt of a call with an effect key is a state machine that asks the driver for reads and compare-and-sets of its slot, for its function to run and for waits, and the `Core` composite keeps the attempts of a worker by number. A worker has one `blobs` machine for each `blob` object it declares: it wraps the blob store and decides the replica sets, the pins and their repair, the items that arrive in pieces, the reads and the collections, and it holds no item. What it gives is queued in the order of the core's steps and carried out once the core is free: the driver stores, reads, checks and removes the items and writes the pins, and sends no message about a blob whose pins it could not write; the machine gives those again. `leave` decides whom a worker that leaves asks to hold its maps, whom it asks next, and when that is over: once one worker that stays holds them all, or none can; the driver compares the digests and sends the entries. `links` holds its two gates, which end on events, never on a count: an address that failed is not dialed again until the next membership round, and a member that a direct link failed to is unlinked until the next round, news of it from membership, or a direct link with it that opens: it is reached through relays, and not dialed as a relay, meanwhile. `Mesh` drives them as one composite, behind one lock, and a seeded bus in the runtime library's tests runs the composite of five workers through lost, duplicated and delayed messages, crashes with restarts, calls with effect keys and blobs, acting as the driver of each (it carries the frames, keeps the register of effect records, runs the functions, wakes the attempts that wait, and keeps each worker's storage across its crashes), and checks that one seed gives one trace of every step, that every view converges once the faults end, that effect records keep their rules, and that blobs do: a pin a program was told is stored keeps the blob whole on its replica set, and a blob nobody pins leaves nothing behind. The world of whole workers runs groups of four on the same driver code as on an operating system: they call each other, add to a register, write a map and blobs and call a function with an effect key, while machines are cut off from each other and crash, and start again from their data directories; it checks that one seed gives one run, step by step, and that once the faults end every view is whole, every write that was told done is there, and no keyed function ran twice. Workers also leave there, one or two at once, with a link cut or still being opened, and down to the last: a write that a worker was told done before it left is there too, unless the worker says that nobody holds it. The pacer is the worker's one timer: it drives the `view` and `blobs` machines, the maps' digest rounds, the rounds of holds (and so of lending), the resyncs of watches, and the retries of effect records after a failed read or write; an attempt that waits for another's outcome takes no ticks: the end of that attempt wakes it, on its own worker or through an `effect-done`. The other machines (`replicas` and `holds` as the runtime library drives them, the rest of `links`, and of `calls` the requests that wait for replies and the callable tables of links), are planned: today a worker's `Mesh` drives those parts under locks, from several tasks.

## The WIT boundary

A hosted service has two contracts, both in WIT:

1. **Its own interfaces**, declared in its own WIT package and listed in `manifest.toml`. This is its API: typed functions and sessions (resources). Clients import them and get typed proxies. See [`examples/hello/wit/hello.wit`](../examples/hello/wit/hello.wit).
2. **The platform**, [`wit/noxerve.wit`](../wit/noxerve.wit). The service's world includes `noxerve:platform/service-worker@0.1.0`:

| Imported by the service | Purpose |
|---|---|
| `group` | `my-id` (this worker's id), `peers`, for logs and status |
| `peer` | `call-key` the worker responsible for a key, `call-any` one by load, `broadcast` to all, by `interface.function`; no call names its worker |
| `state` | `store`: the replicated objects declared under `[state.<name>]` |
| `hold` | `holding`: a hold declared under `[holds.<name>]`, fenced by epoch |
| `log` | structured logging |
| `types` | `payload`, `callable`, `error` |

| Exported by the service | Purpose |
|---|---|
| `lifecycle.start` / `stop` | lifecycle |
| `callables.invoke` | someone invoked an untyped callable this worker created |
| `callables.drop` | the last handle to such a callable is gone |
| its own interfaces | everything clients call |

```wit
world service {
    include noxerve:platform/service-worker@0.1.0;
    export greet;                        // example:hello/greet
    // import example:chat/chat@1.0.0;   // another service it uses
}
```

A kernel-mode service includes `noxerve:platform/kernel-worker@0.1.0` instead, which adds `dynamic` and `manage` (see [kernel mode](#kernel-mode-and-user-mode)).

Because the contracts are WIT, a service can be written in any language with Component Model tooling, and a client in another language calls it with compile-time-checked types. The host does not know or care which language either uses. A component carries the WIT of everything it imports and exports, so `cargo noxerve inspect` reads it back, and `cargo noxerve pack` refuses a component that exports or imports anything the manifest does not declare.

## Everything is declared

A hosted service states what it is and what it needs in its manifest, and its host and the runtime library work out the rest:

| Manifest table | Declares |
|---|---|
| `[interfaces]` | the API it exports and the interfaces it imports (also its permission to call them) |
| `[state.<name>]` | replicated objects and their kinds |
| `[holds.<name>]` | holds: at most one holder per epoch |
| `[needs]` | what a node must offer to run its workers (features, amounts) |
| `[storage]` | the fixed file spaces it may use |
| `[service]` | its id, version and world, and `mode`: `kernel` asks its host for kernel mode |
| `[capabilities]` | outside network, processes |

Installing is planned to be declarative too: a deployment file pinned by hash, which a service manager's daemons converge on. See [packages.md](packages.md).

## How a call travels

Every call between processes is a frame on a link: a client's call to a worker, a worker's call to another worker of its group, and an invocation of a callable. The frames are defined in [protocol.md, section 9](protocol.md#9-frames-between-workers-and-clients-version-0-provisional).

**The group.** Each worker greets every peer with a hello that names its service and package digest, and its program decides admission about each peer. Only admitted workers of the same service and package form a group. The workers run gossip membership over their links, in rounds of each worker's own loop. The result is each worker's **view**: the workers it considers alive. `peers()` and `place()` read it (`group.peers` for a component, which has no `place`), and a crashed worker leaves every view within a number of rounds that grows with the logarithm of the group's size (12 rounds, 12 seconds at the default pace, for three workers).

**Choosing the worker.** Every caller balances its own calls, from what it observes itself: there is no balancer, and no worker balances for others. For each worker it routes calls to, the runtime library keeps two numbers: the calls it has in flight there, and a peak EWMA of their latency, which jumps to a slow sample at once and comes down slowly. The worker itself is one of these workers, with no link in its latency.

- **A call with a key** goes to the first worker of placement's ranking for that key, over the receiving worker's view, with the service id as the domain, unless that worker is overloaded: rendezvous hashing with bounded loads. A worker is skipped when its calls in flight from this worker, with the new call counted, would exceed ⌈c × mean⌉ over the view, and the call goes to the next in rank (c = 1.25 by default, set with `WorkerBuilder::loads`). With equal load, and so with no overload, the choice is the first in rank, which keeps a key's calls on one worker and its caches warm. Key affinity is a matter of speed, never of correctness: a function that must run on one worker at a time has a hold.
- **A call without a key** runs where it arrives, unless its sender lets the worker choose (the call frame's `any` flag, `Options::any` in the client library, `Worker::call_any`, and the SDK's `call_any`). Then the worker draws two workers of its view at random and takes the one with the lower cost, (calls in flight + 1) × latency: the power of two choices. The worker itself is a third candidate when the call may run there, so an idle worker keeps its own calls and saves the hop, and a busy or slow one passes them on. A call that takes or returns a session, and a call from a local client, always runs where it arrives.

If the chosen worker is another one, the receiving worker forwards the call once, over a pooled link to that worker, and passes its reply back; a forwarded call runs where it arrives. A client does not pick a worker per call: its connection, which holds its sessions and callables, goes to one worker, and that worker chooses for it. Every call has a deadline, and the time left travels with each hop. Only a call to a function that may repeat is tried again, on another worker (the next in rank for a key, a new choice among the workers not tried yet otherwise), when its worker cannot be reached or does not answer in time: one whose declared law is `read-only` or `idempotent`, or a `once` function that names an effect key, whose records on the callee's side let the first copy run and answer every other with its outcome ([foundations.md, R8](foundations.md#r8-effect-keys)). The callee's law decides, not the caller. Balancing chooses which worker runs a call, never how many: any other `once` function goes to exactly one. Every attempt and copy of a call carries one request id, and the choices that route it are drawn at that id, so a retry draws for each attempt what its first try drew ([foundations.md, R5](foundations.md#r5-placement)).

```mermaid
sequenceDiagram
    participant C as Client
    participant R2 as Worker 2 (runtime library)
    participant R1 as Worker 1 (runtime library)
    participant W1 as Worker 1's component
    C->>R2: call greet.greeter, key "ada"
    Note over R2: placement ranks worker 1 first for "ada"<br/>and worker 1 is within the load bound
    R2->>R1: call greet.greeter (forwarded once, remaining deadline)
    R1->>W1: greet.greeter()
    W1-->>R1: a callable
    Note over R1: export it on the link to worker 2
    R1-->>R2: reply with the callable lent
    Note over R2: import it, and lend it on to the client as a proxy
    R2-->>C: reply with the callable lent
    C->>R2: invoke the callable
    R2->>R1: invoke it
    R1->>W1: callables.invoke(local id)
    W1-->>R1: "hello from worker 1"
    R1-->>R2: reply
    R2-->>C: reply
```

**Callables.** A callable always belongs to the worker that created it. When one crosses a link, the sending side adds it to that connection's export table and the receiving side to its import table; a worker that passes on a callable it borrowed lends it as a proxy, and invocations follow the chain back to the owner. When the last holder on a connection lets go, its side releases the import, counting what it received so that a release never overtakes a new loan. When no table, handle or stored value refers to a callable any more, the owner frees it: a program worker drops its closure, and a host calls its component's `callables.drop`.

**Sessions.** A function of a hosted component that returns a session to a client returns it as an opaque handle that stays valid while the client's connection is open; the session's methods run on the worker that holds it.

**Calls within the group.** A program worker calls another worker of its group with `call`, which sends the same call frame to that worker without a key, and `broadcast` (`peer.broadcast` for a component), which sends it to every other worker in the view at once. A component never names the worker: it calls `peer.call-any` when any worker will do, and `peer.call-key` for the worker responsible for a key; the runtime library chooses by load as above, among the other workers. A component's call ends by the component's own deadline: each of the three has a `-within` form, which takes the time left until it, and the host counts that time in ticks of the pacer and sends it on with the call. The SDK uses these forms. A deadline more than a day away is refused with `invalid`, which names the limit; the forms without a deadline, for components that give none, end by the host's own, 10 seconds.

**Relayed links.** When a worker cannot open a link to another worker of its group, because that worker is behind a NAT, on a link only its hub has, or across a partial partition, the runtime library reaches it through one or two workers that link to both. It picks the relay by a rendezvous score keyed by the destination, trying first the workers the destination lists in its metadata as holding a direct link to it. The two ends run TLS 1.3 inside the relayed stream and then exchange hellos, so admission and every frame are end to end; the relays pass on ciphertext. The relayed link is pooled like a direct one and carries calls, callables, sessions, state and membership. If a relay fails during a call, the call is sent again through the next relay only when its function may repeat. None of this reaches service code: a service never names a path or a relay.

```mermaid
sequenceDiagram
    participant RA as Worker A (runtime library)
    participant RB as Worker B (relay)
    participant RC as Worker C (runtime library)
    participant WC as Worker C's component
    Note over RA: no direct link to C opens
    RA->>RB: relay-open to C
    RB->>RC: relay-open to C
    RC-->>RA: relay-opened (through B)
    RA->>RC: TLS 1.3 handshake, hellos and admission (through B, encrypted end to end)
    RA->>RC: call greet.whoami (through B)
    RC->>WC: greet.whoami()
    WC-->>RC: result
    RC-->>RA: reply (through B)
    Note over RB: B fails during a later read-only call
    RA->>RC: the same call again, through the next relay
```

**State.** A write to declared state is not a call to a particular worker. The runtime library applies it and replicates it. A `map` sends the change at once to the key's replica set, which placement picks from the view, and anti-entropy, a comparison of digests with one other worker every 2 seconds, spreads it further. Today every worker keeps a full copy of every map. A map read on a worker outside the key's set asks the set's replicas one at a time, up to 1 second each, then returns its own copy. A `register` reads and writes through majority quorums of the replica set pinned when its key was first used, fenced by the key's epoch ([replication.md](replication.md#register-leaderless-quorum)); an operation fails with `timeout` after a fixed 5 seconds, whatever the call's deadline. A `blob` is stored on the writer, then pulled in checked chunks by the replica set of its id. A blob's chunks travel on each link's bulk queue, a piece at a time between other frames, so a large transfer never holds up calls. See [replication.md](replication.md).

A hosted component runs one call or invocation at a time. While it waits for the reply to its own outgoing call, its host keeps forwarding calls, answering membership and replicating state. A program worker runs each call in a task of its own.

### Calls to other services (planned)

A worker of service A calls a function on a worker of service B in the same way: as a client of B. A imports the interface `example:kv/store` and B exports it; each side encodes and decodes the arguments, and callables and resource handles in them become entries in the two sides' tables, so they keep working on the other side:

```mermaid
sequenceDiagram
    participant A as Worker of A (component)
    participant NA as A's host (same process)
    participant NB as B's host (same process)
    participant B as Worker of B (component)
    A->>NA: put(k, v) on its import of example:kv/store
    Note over NA: pick B's worker by placement<br/>(a session stays with its worker)<br/>export callables and handles in the arguments
    NA->>NB: the call, on their link
    Note over NB: import those callables and handles as proxies
    NB->>B: put(k, v) on its export of example:kv/store
    B-->>NB: result
    NB-->>NA: result
    NA-->>A: result
```

The path is the same whether the two workers share a node or not; only the link differs.

A call is a notification, not a store of record. If losing the call would lose data, the caller writes the data into declared state first and the call only wakes the reader. See [zero-center.md](zero-center.md#rules-that-follow).

### Fast paths (planned)

- **Same node**: two worker processes on one node connect through a pairwise shared-memory link, with a Unix-socket link as the fallback. No network stack and no encryption are involved, and nothing sits between them.
- **Co-location**: work and state with the same placement key land on the same node, so most calls for one key stay on shared-memory links.
