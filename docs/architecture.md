# Architecture

Terms, boundaries, versions and owners are defined in [model.md](model.md).

## The protocol and NoXerve

NoXerve is two things, packed with a WebAssembly virtual machine, and nothing that runs by itself:

1. **The protocol**: what workers and clients say to each other, specified in [protocol.md](protocol.md), with the platform interfaces in [WIT](../wit/noxerve.wit) and test vectors in `spec/vectors/`.
2. **A WebAssembly library**, NoXerve itself, that each service links, like a shared library. It holds the protocol's logic (admission, membership, holds, replicated state, placement and routing) and everything services once carried themselves: calls, retries, deadlines, encoding and the caching of state. It is compiled to machine code on the node once and cached, it updates through signed packages ([packages.md](packages.md)), and it is versioned by API level: level L is the WIT package version `noxerve:platform@1.L.0`, and each service declares the oldest level it runs at and the level it was built for ([packages.md](packages.md#api-levels)).

NoXerve is never a process. Each service is linked against NoXerve when it loads: every service shares the compiled code, and each worker gets its own copy of NoXerve's data (its calls, retries, deadlines, encoding and state caching) inside its own sandbox, as each process that loads a shared library gets its own copy of the library's data. Every worker runs in its own WebAssembly VM instance with NoXerve linked in, and that NoXerve runs the worker's membership, links and replication in its service's group, as the protocol says. Nothing of NoXerve runs on its own, and nothing of it runs for a whole node: workers on a node share only files, NoXerve's compiled code in the code cache, the package store and the node's folders.

A **program** embeds NoXerve, the WebAssembly virtual machine (wasmtime), and a thin, multi-threaded **host** of machine code that gives NoXerve the links (QUIC and TLS), files, clock and entropy. The host is part of the program that embeds it, not a process of its own. "NoXerve" names the protocol and the library, never the host. Processes belong to the program that embeds the host: a node runs its workers across many processes and cores, and how they are grouped into processes is the program's policy ([Processes on a node](#processes-on-a-node)).

**What is built.** NoXerve's logic is built today as Rust crates, `noxerve-runtime` and the sans-IO crates under it, which a host such as `examples/host-wasm` embeds in each worker process. Compiling that logic into the WebAssembly library, and the host that compiles it once per node and links it into every service, are in progress; the steps are in [roadmap.md](roadmap.md#the-move-to-the-webassembly-library). This document describes the architecture, and says so where a statement is only about today's code.

NoXerve ships no daemon and nothing that runs on a node by itself; its only programs are build tools (`cargo noxerve`), test harnesses and examples. Every program that runs on a node belongs to a service built on NoXerve, and is one of two kinds:

- a **program** that embeds NoXerve, the WebAssembly VM and the host: a service manager's node program, such as NoxSystem's `noxsysd`, which the operating system starts on each node and whose host runs the workers that the service manager places there, its own worker among them; or any app that runs services of its own;
- a **client**, a program that only calls services, such as NoxShell's `noxshell`, NoxSystem's `noxsys` or a Python script. It speaks the client side of the protocol to one worker, which chooses who runs each call, so it needs no membership, placement or retries. Every client language loads one WebAssembly **client component** through a WebAssembly runtime of its own (wasmtime-py, jco and others), so clients too share one implementation. On its own node a client connects to the host's local socket, and elsewhere over QUIC. Today the Rust client is part of `noxerve-runtime`, and [`clients/python`](../clients/python) is a client of its own; the client component replaces both ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)).

```mermaid
flowchart TB
    subgraph A["Node A (a machine)"]
        subgraph hostA["noxsysd, with its host: links (QUIC and TLS), files, clock"]
            mA["worker of the service manager<br/>NoXerve + WASM VM"]
            xA["worker of service X<br/>NoXerve + WASM VM"]
            yA["worker of service Y<br/>NoXerve + WASM VM"]
        end
    end
    subgraph B["Node B (a machine)"]
        subgraph hostB["noxsysd, with its host: links (QUIC and TLS), files, clock"]
            mB["worker of the service manager<br/>NoXerve + WASM VM"]
            xB["worker of service X<br/>NoXerve + WASM VM"]
        end
    end
    shell["noxshell<br/>(a client: the client component)"]
    xA <-- "X's membership, calls and state, on the host's links" --> xB
    mA <-- "the service manager's membership, calls and state" --> mB
    shell -- "calls, over QUIC<br/>or the host's local socket" --> xB
```

Each service is fully distributed by itself: its workers speak the protocol to each other directly, each through its own NoXerve and the host's links, with nothing in between. The service manager places and starts workers, but it is never in the path of their calls.

## Nodes, workers and hosts

**A node** is a machine: the cluster of the processes on it ([foundations.md, section 2](foundations.md#2-the-hierarchy-clusters-and-nodes)). Its profile (capacity, cluster, features, amounts) is what placement weighs (planned: the host states it, see [placement.md](placement.md#4-profiles-needs-weights-and-clusters)). A node usually runs one host program, its service manager's, and an app is another. The node compiles NoXerve once, and the compiled code is cached as a file that every process loads.

**A service** is code that a group of workers runs. It contains only its own logic: the functions it offers, what it does when called, the callables it hands out. It never chooses where it runs. A service ships as a `.nox` package, a thin WebAssembly component plus its manifest. It reaches NoXerve through the SDK, generated typed stubs plus law types checked at compile time ([sdk.md](sdk.md)), so every language gets the same behaviour: the logic lives once, in NoXerve.

**A worker** is one running copy of a service's component on a node, in a sandbox with only what its manifest declares, running in its own WebAssembly VM instance with NoXerve linked in. It has its own peer ID, its own place in its service's group and its own view, so every worker is a full peer, even next to other workers on the same node. Several workers of one service may run on one node, in one process or in several, and each runs in parallel with the others.

**The host** is the thin, multi-threaded layer of machine code that a program embeds, part of that program and not a process of its own. It holds the WebAssembly virtual machine (wasmtime) and its compiler, verifies a package's signatures before it loads any code, runs the links (QUIC and TLS) on many threads, keeps secret keys by reference, and gives NoXerve the network, files, clock and entropy through its imports. It holds mechanism and no policy: what runs, where, when and with which rights is decided inside WebAssembly, by NoXerve and by the services (such as a service manager), and the host carries it out. Which processes it runs, and which workers share one, is the one policy that belongs to the program that embeds it.

<p align="center"><img width="640" src="../imgs/worker-process.svg" alt="One node. Three workers of services X and Y, each a card of two layers, its service over one amber layer for NoXerve and the WebAssembly VM, one for each worker. Below them, the operating system, through which the workers share only files: the compiled NoXerve, the packages and the node's folders. Links to other nodes run over QUIC with mutual TLS."/></p>

### Processes on a node

Every component runs in its own **store**, the virtual machine's container for one worker's WebAssembly VM instance, with its own memory and limits, and the NoXerve linked into a worker has a memory of its own beside the service's, so no component reads another's (rule S2). A worker that traps, runs out of memory or fuel, or misbehaves stops alone, and reaches other components only by calls that the host copies and tags with its service. Every worker keeps its own peer ID, its own place in its group and its own view, so the distributed protocols treat all workers alike, whether they share a node or not.

NoXerve supports many processes on one node, for parallelism. A node runs a service's workers across many processes and cores, and threads inside one process run several workers in parallel; both work, and the program chooses. Each worker is its own WebAssembly VM instance, in a store of its own with its own memory and limits, with NoXerve linked in. Workers share nothing running and no process: what they share on a node is files, NoXerve's compiled code in the code cache, the package store and the node's folders.

How the host groups workers into processes, one per worker, one per service, one per publisher, one for all, or isolation for the services that declare it, is the policy of the program that embeds the host, and NoxSystem's for its nodes. The default is one process per service, many of its workers on many threads; NoxSystem may choose otherwise. Each grouping weighs cores, memory, isolation from speculative execution and what a crash takes down; the groupings and their trade-offs are in [security.md](security.md#process-groupings-the-programs-policy). Today's code runs one worker process per worker, each with the whole of `noxerve-runtime`, and a host runs the workers of one service only ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)).

## NoXerve and the host

Each part of a node holds what the [WebAssembly-or-host rule](decisions.md#one-method-noxerve-as-a-webassembly-library) gives it:

| Part | What it holds |
|---|---|
| a service, a WebAssembly component | its own logic, with the SDK's generated stubs and law types |
| NoXerve, the WebAssembly library, linked into each worker | membership, links, admission and the view, in each worker's service group; routing, placement, holds, replicated state, effect records, relays; and what services once carried: calls, retries by law, deadlines, the encoding of NoxDataType values, the caching of state |
| the host, machine code | wasmtime and its compiler; QUIC and TLS; the imports NoXerve calls through (the network, files, the clock, entropy, and for kernel mode processes and devices); verifying signatures before loading code, and secret keys, used by reference and kept in hardware where there is some; the processes, grouped by its policy |

The rules that place each piece, with their reasons and their checks, are owned by [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library). In short:

- **W1**: everything is WebAssembly unless H1 to H4 forces it out, and each module of the host names the rule that keeps it there.
- **H1**: what cannot be WebAssembly, which is the virtual machine, its compiler and the cache of compiled code.
- **H2**: every system call (sockets, files, the clock, entropy, processes, devices), which the host grants to one component as an import; the host gives mechanism, and NoXerve makes every NoXerve decision ([platform.md](platform.md#what-crosses-the-host-interface)).
- **H3**: the root of trust, which verifies the signatures and digests of code before it loads, NoXerve's own package included, and uses secret keys only by reference.
- **H4**: a primitive with a measured need, such as instructions WebAssembly lacks or constant time, each with a benchmark in CI; NoXerve's own protocol is never one.
- **D1**: everything inside WebAssembly is deterministic given its imports, so the simulator, standing in for the host, tests the artifact that ships; it runs the WebAssembly build only.
- **S1**: untrusted bytes are parsed only in WebAssembly, or in the host by memory-safe code with no `unsafe` in the parser, fuzzed in CI.
- **S2**: components share nothing; each worker's service and the NoXerve linked into it each have their own memory.
- **M1**: NoXerve's state is in its own memory or in host storage at keys NoXerve names; the host keeps only tables of resources, transport state and caches it can rebuild.
- **U1**: what changes often lives in WebAssembly and updates as a package; the host is small and changes rarely.
- **C1**: every crossing between NoXerve and the host is batched, events in and actions out.

### One owner per mechanism

The owners in short are in [model.md](model.md#one-owner-per-mechanism); this table is the detailed split, with the rule that places each row. In today's code every row but the services' lives in `noxerve-runtime`, in each worker process.

| Mechanism | Owner | Rule |
|---|---|---|
| the process, its supervision and its sandbox in the operating system; how many processes run and which services share one | the program, such as NoxSystem or an app | H2 |
| the virtual machine, the cache of compiled code, stores and their limits, forwarding between stores | the host | H1 |
| sockets, the QUIC link and TLS on many threads, the node port, Unix sockets | the host; QUIC fixes follow the host's update track | H2, H4 |
| the clock, the pacer's ticks, entropy | the host | H2, D1 |
| secret-key operations; verifying packages and the revocation list | the host | H3 |
| storage and services' file spaces | the host's mechanism, NoXerve's grants | H2 |
| the kernel interfaces `process`, `exec`, `sync` and `keys` | the host's mechanism, granted to kernel-mode components only | H2, H3 |
| membership, hellos, admission, which peers a link accepts | each worker's NoXerve, in its service's group | W1 |
| placement, routing, relays, retries by the callee's law, deadlines | each worker's NoXerve | W1 |
| encoding between services' values, NoxDataType and frames | NoXerve | W1, S1 |
| replicated state, holds, what to do with blobs, effect records | each worker's NoXerve, for the replicas that worker holds | W1, M1 |
| law monitoring, access lists, callers' credentials, checking signatures and BLAKE3 digests over public data | NoXerve, unless the `crypto-placement` benchmark shows a need for the host | W1, H4 |
| the handle mechanism, which holds, passes, narrows and checks handles and revokes them by floors, ids and credential floors ([handles.md](handles.md)) | each worker's NoXerve, checking at the worker that hosts the object; the host keeps each store's table of resources | W1, S2 |
| who gets a handle, by the credentials that prove accounts, each service's `[access]` lists, the grants of kernel interfaces and the handles a service gives to its own objects | the services, which are an identity service, the service manager, and each owning service with its owning account | W1 |
| each user's deployment, the cluster record, and the policy of rollouts | a service manager's component | W1 |
| the service's code, combiners, merges of declared lattices | the service | W1 |
| typed stubs, law types, level types | the SDK, compiled into each service | W1 |

The interface between NoXerve and the host, the **host interface**, is today's four driver interfaces written as WIT, listed in [platform.md](platform.md#what-crosses-the-host-interface), and its design is owned by [host-interface.md](host-interface.md).

### How services reach NoXerve

Each service is linked against NoXerve when it loads, as a program is linked against a shared library. The host instantiates NoXerve's compiled code beside the service, in the service's sandbox and with a memory of its own, and links the service's `noxerve:*` imports to the exports of that copy of NoXerve, so a service's calls into NoXerve stay inside its own sandbox. Every worker's NoXerve runs its own membership, links and replication in its service's group, so no worker waits on another's. Where a call leaves the sandbox, to another worker on the node or to the host's links, **the host forwards**: it copies the values and tags them with the caller's service and worker. This buys four things:

- **Limits per service.** Each worker's store has its own memory limit, fuel and interruption, so a service that spins holds up only itself and its own NoXerve, never another worker.
- **No choke point.** Nothing runs for a whole node that every worker waits on; each worker's heartbeats and calls go through its own NoXerve and the host's threads.
- **Handles that survive an update.** Every handle is an entry of the host's table of resources, mapped to NoXerve's ids, so NoXerve can be replaced under them ([updates.md](updates.md)).
- **No confused deputy.** The tag comes from the store, never from an argument (S2; [security.md](security.md#no-confused-deputy)).

Today a component imports the same `noxerve:platform` interfaces, and `noxerve-runtime` serves them from the same process as machine code.

### Parallelism on a node

Parallelism is NoXerve's second [design principle](README.md#design-principles), and the library model keeps it at every level:

- **across nodes**, by placement, which spreads each service's keys and workers over the nodes that meet its needs;
- **across the processes and threads of a node**, by many workers, each in its own WebAssembly VM instance with its own NoXerve, grouped into processes as the program decides ([Processes on a node](#processes-on-a-node));
- **inside a call**, by spreading work, gathering the parts and combining them with combiners declared associative and commutative ([primitives.md](primitives.md)).

One WebAssembly VM instance runs one thing at a time, so no one copy of NoXerve may carry a node's traffic, and none does:

- **Nothing runs for a whole node.** Each worker's own NoXerve runs its membership, its links and the replicas it holds, in its service's group, as the protocol says. Workers on a node share only files: the code cache, the package store and the node's folders.
- **The data path runs through the worker's own NoXerve.** Calls, replies and state frames go between each worker's NoXerve and the host's links, and the host runs its QUIC connections and streams on many threads.

WebAssembly threads stay off inside a component. The declared laws and the determinism rule D1 make parallelism safe by running many workers, not by sharing memory between threads.

This is a design requirement for the code work, with a benchmark: on one node, throughput must grow with the cores, measured as calls per second at 1, 2, 4, 8 and 16 cores ([benchmarks.md](benchmarks.md); not measured yet).

### What a program gives the host

A program gives its host what NoXerve needs to take part in groups. The embedding API of the host is not built yet; today's Rust code takes the same settings on `noxerve_runtime::Worker::builder`, one worker process at a time ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)).

| The program gives | What it is |
|---|---|
| a peer key (or a path to one) | what proves which worker it is; its worker id derives from it |
| listen addresses | `quic://` or `unix://` link addresses |
| a node name | the node the workers run on, as the program names it; required for a per-node service |
| an advertised address | the address the other workers dial, when it differs from the first listen address: a socket bound to `0.0.0.0` or `[::]`, a NAT, a published port |
| join addresses | workers to join through; without any, the worker starts a group |
| a shared secret, an admission credential, a detail | what it proves or presents to every peer: of the secret only a proof bound to the link, of the credential one bound to its peer ID; the detail is gossiped to the group |
| who to admit | the holders of the shared secret, the holders of an admission credential, or every peer, for tests and closed networks; NoXerve asks it on every link |
| packages | the `.nox` packages whose workers it runs, each with the service id its manifest names and the grant of kernel mode where the service manager gave one |
| the node's file tree | the five roots, config, state, cache, logs and run, mapped to the operating system's directories ([Storage spaces](#storage-spaces)); today's Rust code takes one data directory, where it keeps each hold voter's state, each register replica's, and its blobs' chunks and pins |
| a process policy | how it groups workers into processes ([Processes on a node](#processes-on-a-node)) |

### What NoXerve does for a worker

Services reach these through the SDK ([sdk.md](sdk.md)) over the platform interfaces in WIT ([below](#the-wit-boundary)). The names in backticks are those of today's Rust API in `noxerve-runtime`; the WIT does not offer every one of them yet.

| Operation | Does |
|---|---|
| a call to one worker (`call`) | calls one worker of the group, this one included |
| a call by key (`call_key`) | calls the worker responsible for `key`: placement's first, unless it is overloaded |
| a call to any worker (`call_any`) | calls one worker, this one included, chosen by load |
| a broadcast (`broadcast`) | calls every other worker at once |
| callables (`callable`, `invoke`) | lends a callable of the worker; invokes any callable, wherever its owner is |
| declared state (`map`, `register`) | opens declared state, then `get`, `put`, `remove`; a map also lists its keys by prefix, a page at a time, with `keys`, and streams the changes to the keys under a prefix with `watch(prefix, cursor)`, served by a replica NoXerve picks and resumed from any replica; a register also has `compare_and_set` |
| holds (`hold`) | opens a declared hold, then `acquire`, `try_acquire`, `held`, `confirm`, `observe`, `watch`, `holder`, `release`, `handover`, `handover_next` |
| blobs (`blob`) | opens a declared `blob` object, then `put` or `put_reader` (streamed in chunks), `get` (a reader that fetches missing chunks from the replicas), `has`, `pin`, `unpin`, `pin_as`, `unpin_as`, `ids`, `replicas`; see [replication.md](replication.md#running-blobs-between-workers) |
| the group (`peers`, `view`, `peer`, `place`) | the view, what the group knows of a worker (its addresses, detail, node and health), placement |
| the node (`node`, `on_node`) | the node this worker runs on, as its host named it; the healthiest worker on a node |
| health (`health`, `set_health`) | how this worker says it is doing: serving, degraded or draining. Keyed calls, and calls chosen by load, go to serving workers first, then degraded ones, then draining ones |
| events (`events`) | joined, updated, left (or failed), view changed, view complete, superseded by a later start of the same worker |
| draining (`drain(grace)`) | announces draining, waits for the group to hear it and for the calls the worker runs to finish (at most `grace`), then leaves; returns the calls still running and what `shutdown` returns |
| the first view (`view_complete`) | waits until the first view is complete (below) |
| an update (`update(addrs, detail)`) | announces new addresses or detail |
| a shutdown (`shutdown`) | takes no more writes and calls, hands over the worker's `map` entries and assigned holds, leaves the group, tells the others and stops; returns whether a worker that stays holds its entries ([replication.md](replication.md#map-coordination-free)) and whether it owed no worker that catches up an answer ([protocol.md, section 9.5](protocol.md#95-replicated-state)). Once it returns, this start sends, answers and stores nothing more, also through handles kept elsewhere, so the worker may start again with the same key and data directory ([protocol.md, section 2.5](protocol.md#25-incarnation)). Every address it listened on is free by then, so the worker may also start again on the same port ([platform.md](platform.md#the-interface)). In today's code, only this, or the end of the program's async runtime, ends a worker: one whose handles are all dropped still serves, and starting it again with its key fails with `WorkerError::Running`, or with `WorkerError::Locked` if another process runs it |

A client connects to any worker of a service over a link, presents a credential, calls functions, holds the callables and sessions it gets back, and invokes callables. It speaks only the frames of [protocol.md, section 9](protocol.md#9-frames-between-workers-and-clients-version-0-provisional), with no membership, state or placement, so it is not a second implementation of NoXerve. It is one WebAssembly client component, which every client language loads through its own WebAssembly runtime; a shell and a service manager's command are built on it. Today's code has `noxerve_runtime::client::Client` in Rust and [`clients/python`](../clients/python) instead, until the client component replaces them. A client learns whether the worker admitted it from the worker's hello, which comes only once it has, or from a refusal that names the reason. The Python client waits for that answer when it connects. The Rust client waits only with a shared secret, or when the program asks with `Client::admitted`, a wait that ends on the answer or on the end of the link and has no clock of its own; otherwise a refusal is the answer to the first call.

**Joining.** The worker listens first, and answers whoever asks it from then on. It asks several of its join addresses at once, in random order, so newcomers spread over the workers, and the first admission wins; only a denial ends the join early. The worker that answers decides admission on the newcomer's credential and detail, as its host was told whom to admit, then admits it with what it needs to start (its worker id, the worker's view and the group's placement seed) or refuses it with a reason: denied, not announced, or unknown. A worker that is still joining itself says so at once, with what its own join depends on, and the newcomer waits on that link for the answer. An admitted newcomer joins the group's gossip membership through the worker that admitted it.

**Starting a group together.** Workers that start at the same time with each other's addresses find out from these answers when nobody can admit any of them. A setting that the program gives its host says what a worker does then: fail (the default), wait, or start the group, which one worker of the group should be set to (`WorkerBuilder::founding` in today's code). This is a setting, not a fact the program states ([hardening list](security.md#principles-not-yet-enforced)). The others join it on the links they already wait on. A worker founds only if no member of an existing group can still admit any worker it waits for; of several set to found that reach each other, all but one give way, and one whose founding waits says on what, so that the program may force it (`Founder` in today's code). See [protocol.md, section 9.7](protocol.md#97-admission-and-joining).

**The first view.** Right after joining, a worker's view fills in as gossip arrives. A service that decides from the view, such as a service manager that places work on the nodes it sees, waits for the first view to be complete, or for the event that says so, which come once per worker. The view is complete when all of these hold:

1. The worker it joined through answered with its membership. A worker that starts a group has nothing to wait for: its view is complete at once.
2. Every worker named in the join answer is in the view, or the worker learned that it died or left.
3. The view's set of workers then stayed the same for one full round of the worker's membership loop.

**Restarting with the same key.** A worker that keeps its peer key (`key_file`) keeps its worker id across restarts, and with it its place in placement and its hold voter state in its data directory. When it starts again, the group may still remember the start before it, alive or failed. Each start of a worker has its own incarnation, which its hello names, later than that of every start before it that the group knows, also when its data directory was lost ([protocol.md, section 2.5](protocol.md#25-incarnation)). A start that still runs when a later one is known ends, with the event `Superseded`, and its host shuts it down and may start the worker again. The worker it joins through closes at once the links it still has to that worker id from another incarnation: they lead to the earlier start, which is gone, and nothing waits for them to stop answering. The membership the newcomer gets back names its earlier life, at some incarnation, and the newcomer takes a higher one, which brings it back into every view (see [protocol.md, section 9.2](protocol.md#92-membership)).

```mermaid
sequenceDiagram
    participant N as Newcomer
    participant M as Worker (any)
    participant O as Other workers
    N->>M: hello (service, digest, listen, credential, detail)
    Note over M: M's NoXerve decides admission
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
- **A single instance**: `[workers] max = 1` with a `hold`. NoXerve is to start it again on another node when its node fails (planned: it starts no workers yet, see [scaling](#scaling-and-spawning-planned)).

For a per-node service, the program whose host starts a worker names the node it runs on, and NoXerve announces it to the group; a per-node component does not start without it. Service code never names a node. A client asks any worker for the group's `members`, each with its node, its addresses and its health, and connects to the one on its own node (`on_node` does the same inside the group). For work tied to a key, a client calls any worker with the key, and placement picks the worker as for any service. Which nodes get a worker is the service manager's choice: one on every node whose profile meets `[needs]` (`Needs::met_by` in `noxerve-placement`).

### Kernel mode and user mode

Services run in one of two modes. As in Linux, where some processes run in kernel mode, some services run in **kernel mode**:

- **Kernel-mode services** are services that a host trusts, such as a service manager, a shell, an identity service, or base services others build on. The host links privileged platform interfaces into their components: `process` to start workers and processes, `dynamic` to call any service by name, `manage` to change the deployment, and the others in the [kernel world](#kernel-world-kernel-worker).
- **User-mode services** are every other service. They see only the platform interfaces every service gets and the interfaces of other services they declare.

Who does what:

- **The package** asks: its manifest declares `[service] mode = "kernel"`. A package that imports a kernel interface without it does not pack or install.
- **The protocol** defines the kernel interfaces as standard WIT interfaces, in a `kernel-worker` world next to the `service-worker` world ([protocol.md, sections 8.5, 9.9 and 9.10](protocol.md#85-the-component)).
- **NoXerve and the host** provide the mechanism: the host links the kernel world only into a component that was granted kernel mode (`Wasm::kernel` in today's code), and whose manifest declares it. Without both the component does not start.
- **The service manager** decides which services get kernel mode, for example those that a user's deployment granted within what the cluster record allows that user, or that the cluster record granted to a shared service ([users.md](users.md#how-it-bounds-the-users-records)), and the program that embeds the host passes the grant on. The grant also says where the root cluster's services are: the service manager's addresses, or a list the program keeps.

Kernel mode is a mode of a service, not of an account. There is no root user. Each user grants kernel interfaces to their own installations, within what their account entry in the cluster record allows, and interfaces that act on a whole node or over other accounts' state are granted only with k of n owners, or only to a package whose trusted publisher's signature names that interface ([users.md](users.md#the-general-rule)). Kernel mode is the grant of the kernel interfaces' handles ([handles.md](handles.md)). Code outside WebAssembly, the host and the program that embeds it, is not sandboxed at all. It has whatever its operating-system process has, and it is the trusted base ([security.md](security.md)).

<p align="center"><img width="640" src="../imgs/kernel-mode.svg" alt="One node with three workers, each running its own NoXerve and WebAssembly VM, above the operating system and the files they share: two in user mode, into which the host links only the user interfaces, and a trusted service in kernel mode, into which the host also links the kernel interfaces."/></p>

Some mechanisms are **reserved for kernel mode** (planned), so that these services can do their job more efficiently. User-mode services never get them. None of them skips metering, carried credit or fair shares, and none gives priority over other accounts' calls ([users.md](users.md#fair-shares)):

- **Direct access to NoXerve's internals.** They can read the membership view, the routing table and link statistics, and send frames on a link directly, instead of going through the general call path.
- **Zero-copy local data.** They can hand a file or a frame to another service on the same node without copying it. How this fits the rule that components share nothing (S2) is open.
- **Ahead-of-time code.** They can ship precompiled for known targets, so they start at once.

Kernel mode is a set of granted interfaces, not a place. A kernel-mode service is still a package of ordinary workers, placed and replicated like any other, so it adds no center. Kernel-mode services can be upgraded, rolled back or replaced like any other package.

Kernel mode and user mode decide which platform interfaces a host links into a service. They are separate from the two tiers of building block: a kernel interface such as `process` or `exec` is a service primitive (see [primitives.md](primitives.md)) that only kernel-mode services may import.

NoXerve's platform interfaces (WIT package `noxerve:platform`) come in two worlds. Every service gets the user world; the host links the kernel world only into the few services granted kernel mode. A user-world interface reaches only the service's own interfaces, workers, group and state. A kernel-world interface reaches across services or into the platform.

#### User world: `service-worker`

Imported by every service:

| Interface | Functions | Status |
|---|---|---|
| `types` | `payload`, `callable`, `error` | built |
| `group` | `my-id`, `peers`, over its own group's view, for logs and status | built |
| `peer` | `call-key`, `call-any`, `broadcast`, to the other workers of its group, which NoXerve picks | built |
| `hold` | its own declared holds, fenced by epoch | built |
| `state` | `store`: its own declared state (`map`, `register`, later `blob` with streams, `queue`) | built, replicated between workers |
| `log` | structured logging | built |
| `workers` | `spawn`, `stop`, `list`, its own workers | planned |
| streams and events | WASI 0.3 streams; event exports | planned |

Implemented by every service: `lifecycle` (`start`, `stop`; later `health` and `drain`, which NoXerve's health and draining will call) and `callables` (`invoke`, `drop`).

Imports a manifest asks the host for (`network`, `/data`, `/cache`) are permissions within user mode, like file permissions, not kernel mode ([handles.md](handles.md)).

#### Kernel world: `kernel-worker`

The user world plus:

| Interface | Allows | Used by | Status |
|---|---|---|---|
| `dynamic` | `services`, `describe`, `call` and `session` on any service of the root cluster by name, with NoxDataType values; the callee's law decides whether a call is sent again | shells, gateways, AI tools | built |
| `manage` | `status`, `start`, `stop`, `apply`, `rollback` and `logs`: the contract that the root cluster's service manager implements and kernel-mode services call | shells, AI tools | built (the contract; NoXerve implements no service manager) |
| `process` | starting, stopping and watching any worker or process on its node | a service manager | planned |
| `introspect` | any service's view, the routing table, link statistics; sending frames on a link directly | monitoring, debugging, a service manager | planned |
| `shm` | zero-copy data with other workers on its node | file and data services | planned |
| `privilege` | granting and revoking what a host grants, kernel mode among them; issuing admission credentials | an identity service | planned |
| `exec` | starting an executable in an operating-system sandbox, with only declared files, devices, limits and outbound reach; watching and stopping it | a service that runs executables | planned |
| `sync` | at the edge, mirroring read-only content, or a `map` of blob handles, out to a folder of the operating system, and taking one node's folder in, with that node as its only writer; it follows file events and rescans only on an event that says events were lost, or when it starts; never a folder that many workers write ([handles.md](handles.md#files)) | a service manager that applies the deployment's folders; a service that runs executables | planned |
| `resources` | setting other workers' limits within their deployment's bound; ahead-of-time code | a service manager, services on hot paths | planned |

#### How the boundary is enforced

A WebAssembly component lists its imports in its binary, so the boundary is checked before anything runs, at no cost per call:

1. `cargo noxerve pack` and NoXerve's package store (`PackageStore::install` in today's code) read the component's imports and refuse a package that imports a kernel interface without declaring kernel mode.
2. Before a component starts, NoXerve checks its manifest against the grant: a component that declares kernel mode without the grant, or is granted kernel mode it does not declare, does not start.
3. The host keeps two linkers. Only the kernel linker defines the kernel interfaces, and only a granted component is linked with it. Anywhere else those imports cannot be satisfied, so the component does not start.

The protocol defines the interfaces, NoXerve and the host provide the mechanism, and the service manager decides which services get kernel mode.

No kernel interface adds a center. `process`, `exec`, `shm` and `resources` act only on their own node. `dynamic` calls go straight to the workers of the service called, chosen by NoXerve. `manage` reaches the root cluster's service manager, which changes each deployment and the cluster record only through its own quorum-replicated state, and `privilege` will do the same, so no single worker holds that power alone.

### Starting services: the service manager's job

NoXerve has no boot, because nothing of NoXerve runs by itself. What runs on a node, and when, is decided by programs built on it:

1. **The operating system** starts a service manager's node program at boot, as it starts any system service (systemd, launchd). NoxSystem's is `noxsysd`, which embeds the pack.
2. **Its host** checks the signature of NoXerve's package, compiles it once and starts the service manager's own worker, in its own WebAssembly VM instance with NoXerve linked in, which joins the service manager's workers on the other nodes and agrees with them, through the service manager's own replicated state, on which services should run where.
3. **The host runs the workers** placed on its node: it checks their packages and starts each worker's component, with only what its manifest declares, and with kernel mode where the service manager granted it.
4. **People** use the service manager's command (NoxSystem's `noxsys`) and a shell (NoxShell's `noxshell`), which are clients built on the client component.

NoXerve defines the parts every service manager needs: the service management contract (`manage`, which a service manager implements), and, planned, the `process` interface, the deployment files (`deployment.toml`, `deployment.lock` and their epochs; see [packages.md](packages.md#planned)) and the update procedure ([updates.md](updates.md)), so that shells, AI tools and other services work with any service manager. A service manager is never in the path of calls: workers call each other directly, so while its worker restarts on a node every other worker there keeps serving, and only control actions wait. A restart of the host program itself stops the workers of its node, which is one reason the host is thin and rarely changes (U1). It has no master copy: its workers are placed by placement, and its deployment state is replicated state fenced by epochs.

### What a service declares, and what NoXerve decides

A service is declarative: its developer states the desired result (**what**), and NoXerve decides **who, where, when and how**, hiding it from the service (placement transparency; see [contract.md](contract.md)). The developer never names a node and knows nothing about how the nodes are configured.

| The developer declares (what) | NoXerve decides |
|---|---|
| interfaces it exports and imports | who answers each call: the worker placement picks for the key, another when that one is overloaded or fails, and the least loaded worker for a call that any worker may answer |
| state and its kind | where each replica lives, and how replicas agree |
| `[needs]`: abstract features and amounts | which nodes qualify, from the profiles their hosts state |
| `[workers] min` and `max` | how many workers run now, where, and when to start, stop or move them |
| the service rules it follows | how it keeps running through failures, slow nodes, distant clusters and updates |

### Scaling and spawning (planned)

NoXerve keeps each service between `[workers] min` and `max`. When load rises it starts workers, and when load falls it stops them, on nodes whose profiles meet `[needs]`. Which nodes, and which worker of the group asks for them, are to be computed choices over the view and the load each worker reports in membership (planned), so no scheduler exists. The host of each chosen node, for example a service manager's node program, starts the worker.

A service can also ask for workers from its code, through the planned platform interface `workers`:

| Function | Does |
|---|---|
| `spawn(count, args)` | asks for `count` more workers of this service; NoXerve places them on nodes that meet `[needs]` |
| `stop` | stops workers this service spawned |
| `list` | lists the service's workers |

Spawned workers run the same component and receive `args` in `lifecycle.start`. Spawning respects `[workers] max`. There is no way to name a node.

None of this is built yet: NoXerve starts and stops no workers, and neither `noxerve:platform/process` nor `workers` is in the WIT.

## How the whole behaves

The services of a root cluster run side by side on the same nodes: together they are a **chimera**, many groups with different code that share nothing but the nodes. Nothing is in charge of it. Four behaviours come from all the workers together; each is a law with a mechanism that every worker or node runs by itself ([foundations.md, section 17](foundations.md#17-behaviours-of-the-whole)).

| Behaviour | What the system does | Law | Mechanism | Status |
|---|---|---|---|---|
| **Differentiation** | workers with the same code take different roles | a role is a function of the worker and the view | placement | built |
| **Homeostasis** | it returns by itself to what was declared, and stays there | every step comes closer to the declared state, and only that state is left unchanged | reconciliation, on every node | the service manager's part; scaling by NoXerve is planned |
| **Regeneration** | a worker that lost its data gets it back | a recovered replica holds every completed write | recovery from a quorum | built for registers, epoch counters and a hold's voters |
| **Immune response** | a worker that lied is removed | only a worker that signed a contradiction is removed | proofs and eviction | a convicted voter's votes stop counting in its hold; removal from views and the trust set is planned |

## Inside a node

```mermaid
flowchart TB
    subgraph svc["services: WebAssembly components, each in its own sandbox"]
        x["a worker of service X<br/>its own WIT interfaces"]
        y["a worker of service Y<br/>its own WIT interfaces"]
    end
    subgraph nx["each worker's own NoXerve, linked in"]
        calls["call routing<br/>NoxDataType tables"]
        place["placement<br/>(computed)"]
        state["declared state<br/>(map, register, ...)"]
        member["admission, membership<br/>(gossip), the view"]
        frames["frames, relays"]
    end
    subgraph host["the host: machine code, many threads"]
        engine["wasmtime<br/>a WASM VM instance per worker"]
        quic["links: QUIC and TLS"]
        caps["files, clock, entropy"]
    end
    x -- "WIT: noxerve:platform" --> calls
    y -- "WIT: noxerve:platform" --> calls
    calls --> place
    calls --> frames
    state --> place
    state --> frames
    member --> place
    member --> frames
    frames -- "the data path" --> quic
    state --> caps
    engine -.-> svc
    engine -.-> nx
```

Each worker's own NoXerve, for its worker:

- keeps the NoxDataType import and export tables, so a callable created by one worker can be invoked from any other worker;
- computes placement from the view, and routes, retries and ends its calls by their deadlines;
- takes part in its service group's gossip membership, keeps its view, answers the peers that open links after deciding their admission, and keeps its hold voters' bookkeeping;
- replicates the declared state its worker holds;
- implements the `noxerve:platform` WIT interfaces that its component imports (its worker id and peers, calls to other workers of its group, replicated state, logging, and in kernel mode calls to any service by name and the service management contract);
- implements `wasi:filesystem` over the service's storage spaces (below).

The host runs each worker in its own WebAssembly VM instance on wasmtime, runs QUIC and TLS as an H4 standard transport on many threads, and carries out what NoXerve asks of the network, the files, the clock and entropy ([platform.md](platform.md#what-crosses-the-host-interface)). NoXerve decides what goes on each link and which peers a link accepts: the TLS verifier asks the worker's own NoXerve. In today's code these parts are one Rust library, `noxerve-runtime`, in each worker process.

### Storage spaces

**The node's file tree (planned).** One tree per node, in five classes (`config`, `state`, `cache`, `logs` and `run`), which the host maps to the operating system's own directories and NoXerve lays out the same way everywhere; its paths, the package store with its `current` and `previous` pointers, and each worker's folders are in [model.md](model.md#the-nodes-file-tree-design).

**What a service sees.** A service sees fixed folders only, `/data`, `/cache`, `/tmp`, `/assets`, `/spaces/<name>` and `/content/<kind>/<id>`, each only if its manifest declares it, through accessors that the SDK generates ([packages.md](packages.md#storage-fixed-places-not-arbitrary-paths)). Today's code gives each worker the spaces its manifest declares under one data directory.

A component reaches files only through `wasi:filesystem`, and NoXerve implements that interface itself; the rest of WASI comes from wasmtime. One owner, `Spaces`, decides every file operation of a worker: it resolves the descriptor, checks that the space may change, counts what the change costs against the space's size, and only then asks a backend to do it. Nothing else touches the files, so the count cannot drift from what the files hold.

```mermaid
flowchart LR
    guest["a component<br/>std::fs, wasi:filesystem"]
    wasi["wasi:filesystem<br/>descriptors, streams, errors"]
    spaces["Spaces<br/>sizes, read-only, hard links,<br/>open handles"]
    local["Local backend<br/>the host's files, cap-std,<br/>one directory per space"]
    memory["Memory backend<br/>for tests and the fuzzer"]
    guest --> wasi --> spaces
    spaces -- "Backend trait" --> local
    spaces -- "Backend trait" --> memory
```

The `Backend` trait is the file system's operations on open file descriptors and paths relative to a directory descriptor, namely open, stat, read, write, set the size, sync, set times, read a directory, create a directory, remove, rename, and symbolic links. Every node has an id, so `Spaces` knows which space each open file is in and when a removed file's last descriptor closes. The local backend resolves paths with cap-std, beneath each space's directory; the memory backend keeps a tree in memory, with the same answers, and both pass one shared suite of tests. A read-only backend over a blob, which shows the blob as a folder, is planned over the same trait. The read-only folders of content packages are another backend over the same trait, whose tree is a package's signed file tree and whose files are read from the chunks in the worker's own storage ([content.md](content.md#the-mount-and-the-switch), planned). There is no backend that many workers write. NoXerve's core has no shared writable filesystem, since a shared file tells NoXerve nothing of its laws ([handles.md](handles.md#files)).

Wrapping wasmtime's own `wasi:filesystem` would leave two owners of the same files. Its file descriptors are operating system files, so it could serve neither the memory backend nor one over a blob, and its output streams write in the background and report a failure on a later call, after the bytes are counted or not. Implementing the interface over `Spaces` keeps the checks in one module of NoXerve that checks every operation synchronously, before it happens, with no timers and no clock reads, and leaves the host only the file operations themselves, through the local backend.

## What workers on a node share

This is the design. Workers on one node share files only, and nothing running and no process of NoXerve:

- **NoXerve's compiled code**, in the code cache, compiled once per node and loaded by every process that runs a worker;
- **the package store**, every package by digest, NoXerve's own included, immutable;
- **the node's folders**, the five classes of the node's tree ([Storage spaces](#storage-spaces)).

Everything that runs is the worker's own. Each worker's NoXerve keeps its membership, its links and the replicas it holds in its service's group, as the protocol says ([protocol.md](protocol.md)), so no worker waits on another and no part of a node is a choke point. Worker ids stay one per worker, derived from peer keys that the host keeps by reference, and a group's key stays its package digest, never the NoXerve version, so updating NoXerve never splits a group. Each worker's CPU and memory are limited by its own store, and its durable files sit under its own directory in the node's tree.

**The limits of one worker.** 32-bit WebAssembly memory stops at 4 GiB, and 64-bit memory costs more for every access. So bulk values live in host storage at keys NoXerve names (M1), and keeping a map's copies only on each key's replica set moves up the order of work.

## The deterministic core

Every part of NoXerve that decides anything is a **state machine** ([foundations.md, section 16](foundations.md#16-state-machines-and-drivers)): a state, and a step `step(state, input) → (state, outputs)` that reads nothing else. All of them implement one small trait, `Machine` in the `noxerve-machine` crate, and obey its two laws: equal sequences of inputs give equal sequences of outputs, and the state is the whole state. A worker's **core** is the composite of nine state machines, one for each object of the ontology a worker keeps state for. One **driver** per worker is the only code that acts on the world: it alone touches the executor, the clock, links, storage and the operating system's randomness. It turns what happens into inputs, and the outputs into actions. In the one method, what the driver touches is exactly what the host gives NoXerve: everything inside WebAssembly is deterministic, and all nondeterminism enters through the host's imports (D1), so a simulated host runs the artifact that ships. Today's driver is Rust code in `noxerve-runtime` (`src/driver.rs`), in each worker process, and the core is partly built: today `replicas`, `holds` and parts of `links` and `calls` still run under locks, outside the core (see the status below).

```mermaid
flowchart LR
    program["the worker's code<br/>its requests, its functions"]
    subgraph driver["Driver: the only code that acts on the world"]
        pacer["pacer<br/>one tick every PACE"]
        platform["Platform<br/>clock, storage, randomness for keys"]
        linkd["Link<br/>QUIC, Unix sockets,<br/>memory"]
        engine["Engine<br/>components"]
        executor["Executor<br/>link readers and writers,<br/>the worker's functions, writes"]
    end
    subgraph core["Core: state machines, with no clock, task or lock"]
        links["links"]
        view["view"]
        pins["pins"]
        leave["leave"]
        calls["calls"]
        replicas["replicas"]
        holds["holds"]
        blobs["blobs"]
        effects["effects"]
    end
    program <-- "requests and answers,<br/>events" --> driver
    driver -- "inputs: frames, links opened and closed, ticks,<br/>writes done, functions returned, the worker's requests" --> core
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
    view -- "view changes, the first view's completion" --> pins
    links -- "pins and workers that others named" --> pins
    pins -- "whom to ask for pins, sets learned, settled" --> replicas
    pins -- "sets learned, settled, the universe grew" --> holds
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
| `links` | each link's peer, hello, admission decision and role; the pool of one link per member; dial gates and the failures counted per address; relayed links: paths, streams and their credit, and the relays this worker lists | links opened and closed, every frame, admission decisions, ticks | frames, links to open or close, the frames for the other machines |
| `view` | membership, the view and its epoch, the members' metadata and what the program last heard of each, the first view's completion | membership frames, ticks, the worker's updates and its leave | membership frames, events, view changes and verdicts for the other machines |
| `pins` | the universe (every worker seen), the catch-up of a worker that started without state, whether a first set may be chosen; one rule for a register key's replicas and a hold's voters | view changes, the first view's completion, workers named in requests, the pins and workers others named, writes done, ticks | whom to ask for pins and for workers, the universe to store, the sets learned, settled, the universe grew |
| `leave` | the workers asked to hold the maps of this worker as it leaves, what each showed to hold, the attempts made | the start of the leave, answers, links that closed or did not open, members that left or joined, ticks | whom to ask, whom to send what it lacks, and the end: which worker holds the maps, or none |
| `calls` | the choice of a worker (key order, two choices, bounded loads, latency samples); attempts and retries by the callee's law; requests waiting for replies; the callable tables of each link; the credentials presented on each link; deadlines as counts of ticks | the worker's calls and invocations, call, invoke, reply and release frames, functions returned, view changes, ticks | frames, functions to run, answers |
| `replicas` | `map`, `register` and `log` replicas and operations, watches, the rounds of anti-entropy | state frames, writes done, view changes, the worker's reads and writes, ticks | frames, the durable state to store before a reply leaves, answers |
| `holds` | hold voters, candidates and fences, and the holds lent to local clients | hold frames, lifetimes, verdicts, writes done, the worker's requests, ticks | frames, writes, events, answers |
| `blobs` | blob replicas: the chunks wanted and served, pins, repair, collection | blob frames, chunk writes and reads done, view changes, the worker's requests, ticks | bulk frames, chunk reads and writes, answers |
| `effects` | the effect records of `once` functions that name an effect key, the roots and marks of calls, the sweeps of records | calls with an effect key, reads and compare-and-sets done, marks, ticks | reads and compare-and-sets on the reserved register, functions to run, answers |

**The pacer.** The driver has one timer, the pacer, which ticks every `PACE` (10 ms); a tick is an input that carries no value. Every machine counts ticks, and none has a timer of its own: membership runs a round every 100 ticks (one second), a hold's candidate every `HoldOptions::pace` rounded up to whole ticks, blob replicas every 10 ticks, register operations send again after 30, maps compare digests every 200 and watches resync every 100. Only membership's rounds are a rhythm the design keeps; the other counts are timeouts, not events, and known debt ([decisions.md](decisions.md#round-counts-being-removed)). The time left that a call or an invocation carries on the wire becomes a count of ticks when its frame arrives, and that count is all the core knows of it. Every deadline is a tick of the pacer: a call's, a quorum operation's, a dial's (300 ticks), a join attempt's (500); a wait ends when the pacer reaches it, and the time left becomes a duration again only when a frame carries it. The pacer keeps an anchored schedule: a wake that comes late gives every tick that fell due meanwhile, up to `CATCH_UP` (10 ticks), so that a coarse system timer (about 15.6 ms on Windows) or a busy executor does not stretch the rounds. Ticks missed in a longer pause are not made up: the driver gives the frames that waited first, then at most `CATCH_UP` ticks. The schedule is the driver's alone; the state machines see only the ticks, never a duration. A wait that ends on an event takes no tick at all: a call waiting for an effect record's outcome is woken by the write of the outcome, not by reading the record again.

**Randomness.** Every choice the core makes that looks random is a draw by pedigree ([foundations.md, R5](foundations.md#r5-placement)), a function of the group's draw key and the computation that chooses. The operating system's randomness, which the host gives as entropy, is used only by the driver, before the core starts: for a peer key a worker does not have yet, and for the draw in its incarnation.

**The driver's interfaces.** The driver acts only through four interfaces, so the same core runs on an operating system and in a simulation. In the one method they become the host interface, written as WIT and batched (C1). NoXerve exports one `run`, the worker's one loop, which waits on the completions of the host's streams and async calls, takes every completion that is ready, steps the core once over all of them, and hands the host everything that step produced in one write ([host-interface.md](host-interface.md)). The names are today's Rust traits:

| Interface | Gives the driver | On an operating system | In a simulation | In the one method |
|---|---|---|---|---|
| `Platform` | the clock the pacer reads, storage (whole files, written atomically), randomness for keys | tokio's clock, the data directory, the operating system | the simulation's clock, which moves only when no task can go on, files in memory that outlive a crash, the seed | the host's clock, files and entropy |
| `Link` | dialing and listening by address, connections that carry frames | `noxerve-net`'s link drivers: QUIC and Unix sockets (its shared-memory driver is not used yet) | links in memory that the simulation delays, cuts and breaks | the host's network |
| `Engine` | runs the calls of a component | wasmtime | none: today's simulation runs workers written in Rust | the host's wasmtime, which runs NoXerve as well as the services |
| `Executor` | runs tasks, and work that blocks its thread | tokio | one task at a time, drawn from those that can go on | the host's scheduling |

**A worker's requests.** Each request a worker makes (today a `Worker` method of the Rust API) is a request with an id that the driver gives the core, and the request waits for the answer with that id, which the core gives as an output. The worker's functions run as tasks on the executor, and what they return comes back as an input. Admission is decided on each hello before the core sees it: the driver gives the core the hello with the decision.

**Simulation.** Two simulations run the workers of a group in one thread, each from one seed. The bus of the state machines (`src/machines/sim.rs`) gives the cores their inputs and acts as their driver, so it meets every order of inputs, lost and doubled messages included. The world of whole workers (`src/sim.rs`) implements the interfaces instead, and runs the driver with the core: link readers and writers, pacers, writes to storage and the tasks of the programs are tasks of one executor, which draws at each step which of those that can go on does, and a machine of the world can crash, or be cut off from another. One seed decides every event, so a run that fails replays exactly, and two runs of one seed take the same steps. For that, no other part of a worker may start a task, read a clock or iterate in an order that the operating system's randomness gives: a lint denies it everywhere but in the driver. In the one method the simulator stands in for the host, and runs the WebAssembly build only: it tests the exact file that ships, with no build of NoXerve as machine code for speed.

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
| the universe, the catch-up of pins, when a first replica or voter set may be chosen | `pins` |
| map and register replicas, watches, anti-entropy, durable register state | `replicas` |
| who holds the maps of a worker that leaves | `leave` |
| hold voters and their desk, candidates, lending, local hold requests | `holds` |
| blob replicas, chunk transfers on the bulk queue, pins, repair, collection | `blobs` |
| effect records, roots and marks, sweeps | `effects` |
| the channel of events to the worker | driver |

**Status, in today's code.** The `Machine` trait and its laws are built (`noxerve-machine`), and membership, the `register` and epoch counter replicas, the hold voter and candidate, and the blob store implement it; the hold's voters and candidates, and three blob stores, are law-tested as composites under random schedules of delivery and loss. The driver is built (`src/driver.rs`): the pacer, deadlines counted in its ticks, and the four interfaces with their implementations on an operating system. Every wait of a worker counts the pacer's ticks, and listening, dials, the join, every task of a worker, its stable storage (`src/storage.rs`: the incarnation, hold voters, register replicas, blobs and pins), and the measures of how long a call took go through the interfaces; outside the driver, only the engine's own timer, which interrupts a component that runs too long, the file times that storage spaces keep, the local client library, which runs in its program's process, and the integration tests, which act as programs do, read a clock. Of the core's machines, `view`, `leave`, `pins`, `calls`, `effects` and `blobs` are built, and beside the core, before the view starts, `join` decides which member a newcomer asks next and when its join ends: on an answer, or once every address refused or had its 3 attempts. `calls` chooses the worker of each attempt of a call (key order and bounded loads, or two choices), keeps the load it knows of each worker, and decides each retry by the callee's law and the deadline, counted in ticks; the driver sends the attempts and measures how long they took. An attempt of a call with an effect key is a state machine that asks the driver for reads and compare-and-sets of its slot, for its function to run and for waits, and the `Core` composite keeps the attempts of a worker by number. A worker has one `blobs` machine for each `blob` object it declares: it wraps the blob store and decides the replica sets, the pins and their repair, the items that arrive in pieces, the reads and the collections, and it holds no item. What it gives is queued in the order of the core's steps and carried out once the core is free: the driver stores, reads, checks and removes the items and writes the pins, and sends no message about a blob whose pins it could not write; the machine gives those again. `leave` decides whom a worker that leaves asks to hold its maps, whom it asks next, and when that is over: once one worker that stays holds them all, or none can; the driver compares the digests and sends the entries. `links` holds its two gates, which end on events, never on a count: an address that failed is not dialed again until the next membership round, and a member that a direct link failed to is unlinked until the next round, news of it from membership, or a direct link with it that opens: it is reached through relays, and not dialed as a relay, meanwhile. `Mesh` drives them as one composite, behind one lock, and a seeded bus in `noxerve-runtime`'s tests runs the composite of five workers through lost, duplicated and delayed messages, crashes with restarts, calls with effect keys, blobs and the first uses of an object, acting as the driver of each (it carries the frames, keeps the register of effect records, runs the functions, wakes the attempts that wait, and keeps each worker's storage across its crashes), and checks that one seed gives one trace of every step, that every view converges once the faults end, that effect records keep their rules, and that blobs do: a pin a program was told is stored keeps the blob whole on its replica set, and a blob nobody pins leaves nothing behind. It also grows a group from one worker to two, three and five, with first uses of one object on every side of the joins and joiners that crash and restart, and checks that every worker uses it on one set; a search of every order of three workers checks the same. The world of whole workers runs groups of four on the same driver code as on an operating system: they call each other, add to a register, write a map and blobs and call a function with an effect key, while machines are cut off from each other and crash, and start again from their data directories; it checks that one seed gives one run, step by step, and that once the faults end every view is whole, every write that was told done is there, and no keyed function ran twice. Workers also leave there, one or two at once, with a link cut or still being opened, and down to the last: a write that a worker was told done before it left is there too, unless the worker says that nobody holds it. The pacer is the worker's one timer: it drives the `view`, `pins` and `blobs` machines, the maps' digest rounds, the rounds of holds (and so of lending), the resyncs of watches, and the retries of effect records after a failed read or write; an attempt that waits for another's outcome takes no ticks: the end of that attempt wakes it, on its own worker or through an `effect-done`. The other machines (`replicas` and `holds` as today's code drives them, the rest of `links`, and of `calls` the requests that wait for replies and the callable tables of links), are planned: today a worker's `Mesh` drives those parts under locks, from several tasks.

## The WIT boundary

A service has two contracts, both in WIT:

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

Because the contracts are WIT, a service can be written in any language for which NoXerve generates bindings over that language's Component Model tooling, and a client in another language calls it with compile-time-checked types. Every component must carry the section its NoXerve SDK writes, which records its laws and is what the packer checks. That section is `noxerve:bindings` for C and C++ (planned), and `noxerve:laws` for Rust, which the attribute form writes today. The packer's refusal of a component without its section is planned, and applies to Rust once the next SDK's migration away from `[laws]` in `manifest.toml` is done ([c-and-cpp.md](c-and-cpp.md#laws-without-a-type-system)). Neither NoXerve nor the host knows or cares which language either uses, and every language gets the same behaviour, because retries, deadlines, encoding and state live once, in NoXerve; a language's SDK is generated stubs plus law types ([sdk.md](sdk.md)). A component carries the WIT of everything it imports and exports, so `cargo noxerve inspect` reads it back, and `cargo noxerve pack` refuses a component that exports or imports anything the manifest does not declare.

## Everything is declared

A service states what it is and what it needs in its manifest, and NoXerve and its host work out the rest:

| Manifest table | Declares |
|---|---|
| `[interfaces]` | the API it exports and the interfaces it imports (also its permission to call them) |
| `[state.<name>]` | replicated objects and their kinds |
| `[holds.<name>]` | holds: at most one holder per epoch |
| `[needs]` | what a node must offer to run its workers (features, amounts) |
| `[storage]` | the fixed file spaces it may use |
| `[service]` | its id, version and world, and `mode`: `kernel` asks its host for kernel mode |
| `[capabilities]` | outside network, processes |

Installing is planned to be declarative too: a deployment file pinned by hash, which a service manager's workers converge on. See [packages.md](packages.md).

## How a call travels

Every call that crosses a link is a frame on it: a client's call to a worker, a worker's call to another worker of its group on another node, and an invocation of a callable. The frames are defined in [protocol.md, section 9](protocol.md#9-frames-between-workers-and-clients-version-0-provisional).

**The group.** Each worker greets every peer with a hello that names its service and package digest, and NoXerve decides admission about each peer, as the program told its host whom to admit. Only admitted workers of the same service and package form a group. The workers run gossip membership over their links, in rounds of each worker's own loop. The result is each worker's **view**: the workers it considers alive. `peers()` and `place()` read it (`group.peers` for a component, which has no `place`), and a crashed worker leaves every view within a number of rounds that grows with the logarithm of the group's size (12 rounds, 12 seconds at the default pace, for three workers).

**Choosing the worker.** Every caller balances its own calls, from what it observes itself: there is no balancer, and no worker balances for others. For each worker it routes calls to, the caller's NoXerve keeps two numbers, the calls it has in flight there, and a peak estimate, in its own membership rounds, of how many rounds those calls took, which jumps to a slow sample at once and comes down one round at a time, with the rounds since that worker's last heartbeat added, so no clock is read (planned; today's code keeps a peak EWMA of measured latency). The worker itself is one of these workers, with no heartbeat to wait for.

- **A call with a key** goes to the first worker of placement's ranking for that key, over the receiving worker's view, with the service id as the domain, unless that worker is overloaded: rendezvous hashing with bounded loads. A worker is skipped when its calls in flight from this worker, with the new call counted, would exceed ⌈c × mean⌉ over the view, and the call goes to the next in rank (c = 1.25 by default, set with `WorkerBuilder::loads` in today's code). With equal load, and so with no overload, the choice is the first in rank, which keeps a key's calls on one worker and its caches warm. Key affinity is a matter of speed, never of correctness: a function that must run on one worker at a time has a hold.
- **A call without a key** runs where it arrives, unless its sender lets the worker choose (the call frame's `any` flag, `Options::any` in the client library, and the SDK's `call_any`). Then the worker draws two workers of its view at random and takes the one with the lower cost, (calls in flight + 1) × (1 + the rounds its calls took + the rounds since its last heartbeat), by the power of two choices ([protocol.md, section 6.9](protocol.md#69-choosing-by-load)). The worker itself is a third candidate when the call may run there, so an idle worker keeps its own calls and saves the hop, and a busy or slow one passes them on. A call that takes or returns a session, and a call from a local client, always runs where it arrives.

If the chosen worker is another one, the receiving worker forwards the call once, over a pooled link to that worker, and passes its reply back; a forwarded call runs where it arrives. A client does not pick a worker per call: its connection, which holds its sessions and callables, goes to one worker, and that worker chooses for it. Every call has a deadline, and the time left travels with each hop. Only a call to a function that may repeat is tried again, on another worker (the next in rank for a key, a new choice among the workers not tried yet otherwise), when its worker cannot be reached or does not answer in time: one whose declared law is `read-only` or `idempotent`, or a `once` function that names an effect key, whose records on the callee's side let the first copy run and answer every other with its outcome ([foundations.md, R8](foundations.md#r8-effect-keys)). The callee's law decides, not the caller. Balancing chooses which worker runs a call, never how many: any other `once` function goes to exactly one. Every attempt and copy of a call carries one request id, and the choices that route it are drawn at that id, so a retry draws for each attempt what its first try drew ([foundations.md, R5](foundations.md#r5-placement)).

```mermaid
sequenceDiagram
    participant C as Client
    participant R2 as Worker 2's NoXerve
    participant R1 as Worker 1's NoXerve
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

**Callables.** A callable always belongs to the worker that created it. When one crosses a link, the sending side adds it to that connection's export table and the receiving side to its import table; a worker that passes on a callable it borrowed lends it as a proxy, and invocations follow the chain back to the owner. When the last holder on a connection lets go, its side releases the import, counting what it received so that a release never overtakes a new loan. When no table, handle or stored value refers to a callable any more, the owner frees it: NoXerve calls its component's `callables.drop`.

**Sessions.** A function of a component that returns a session to a client returns it as an opaque handle that stays valid while the client's connection is open; the session's methods run on the worker that holds it.

**Calls within the group.** A component never names the worker it calls: it calls `peer.call-any` when any worker will do, `peer.call-key` for the worker responsible for a key, and `peer.broadcast` to send the same call frame to every other worker in the view at once; NoXerve chooses by load as above, among the other workers. A component's call ends by the component's own deadline: each of the three has a `-within` form, which takes the time left until it, and NoXerve counts that time in ticks of the pacer and sends it on with the call. The SDK uses these forms. A deadline more than a day away is refused with `invalid`, which names the limit; the forms without a deadline, for components that give none, end by a deadline of 10 seconds that NoXerve gives them.

**Relayed links.** When a worker cannot open a link to another worker of its group, because that worker is behind a NAT, on a link only its hub has, or across a partial partition, NoXerve reaches it through one or two workers that link to both. It picks the relay by a rendezvous score keyed by the destination, trying first the workers the destination lists in its metadata as holding a direct link to it. The two ends run TLS 1.3 inside the relayed stream and then exchange hellos, so admission and every frame are end to end; the relays pass on ciphertext. The relayed link is pooled like a direct one and carries calls, callables, sessions, state and membership. If a relay fails during a call, the call is sent again through the next relay only when its function may repeat. None of this reaches service code: a service never names a path or a relay.

```mermaid
sequenceDiagram
    participant RA as Worker A's NoXerve
    participant RB as Worker B (relay)
    participant RC as Worker C's NoXerve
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

**State.** A write to declared state is not a call to a particular worker. NoXerve applies it and replicates it. A `map` sends the change at once to the key's replica set, which placement picks from the view, and anti-entropy, a comparison of digests with one other worker every 2 seconds, spreads it further. Today every worker keeps a full copy of every map. A map read on a worker outside the key's set asks the set's replicas one at a time, up to 1 second each, then returns its own copy. A `register` reads and writes through majority quorums of the replica set pinned when its key was first used, fenced by the key's epoch ([replication.md](replication.md#register-leaderless-quorum)); an operation fails with `timeout` after a fixed 5 seconds, whatever the call's deadline. A `blob` is stored on the writer, then pulled in checked chunks by the replica set of its id. A blob's chunks travel on each link's bulk queue, a piece at a time between other frames, so a large transfer never holds up calls. See [replication.md](replication.md).

A component runs one call or invocation at a time. While it waits for the reply to its own outgoing call, NoXerve keeps forwarding calls, answering membership and replicating state for its worker.

### Calls to other services (planned)

A worker of service A calls a function on a worker of service B in the same way: as a client of B. A imports the interface `example:kv/store` and B exports it; each side encodes and decodes the arguments, and callables and resource handles in them become entries in the two sides' tables, so they keep working on the other side:

```mermaid
sequenceDiagram
    participant A as Worker of A (component)
    participant NA as A's NoXerve
    participant NB as B's NoXerve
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

When the two workers run in one process on one node, the call crosses the host's link driver for the same process, which copies its frames from one worker's store into the other's (planned, [host-interface.md](host-interface.md#how-each-case-is-served)); between processes of one node it crosses the shared-memory link, and between nodes a link between nodes.

A call is a notification, not a store of record. If losing the call would lose data, the caller writes the data into declared state first and the call only wakes the reader. See [zero-center.md](zero-center.md#rules-that-follow).

### Fast paths (planned)

- **Same node**: workers in one process reach each other over the host's link driver for the same process, which copies each frame from one worker's store into the other's, with no network stack, as one more link under the same rules of credit and counting. Two processes on one node, such as the processes into which a host groups its workers ([security.md](security.md#process-groupings-the-programs-policy)), two programs and, in today's code, two worker processes, connect through a pairwise shared-memory link, with a Unix-socket link as the fallback. No network stack and no encryption are involved, and nothing sits between them.
- **Co-location**: work and state with the same placement key land on the same node, so most calls for one key stay on it.
