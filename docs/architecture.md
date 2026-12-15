# Architecture

## Nodes and workers

**A service** is a WebAssembly component. It contains only its own logic: the functions it offers, what it does when called, the callables it hands out. It never opens a socket to another service, never chooses where it runs, and never stores data outside what its runtime gives it.

**A node** is a host: one machine in the deployment, one node per machine. The `[node]` table of its `settings.toml` is the node's profile (weight, site, features, amounts), which placement uses. A node runs as many workers as placement assigns to it.

**A worker** is one running instance of a service. Each worker is its own operating-system process, which contains:

- its own copy of the **NoXerve runtime**, the Rust library: links, membership, placement, call routing, NoxDataType tables, declared state;
- **wasmtime**, the WebAssembly engine inside the runtime, which runs the worker in a sandbox, with the limits and capabilities its manifest grants;
- the **worker** itself.

<p align="center"><img width="640" src="../imgs/worker-process.svg" alt="One worker process: the worker, its WIT interfaces, wasmtime with WASI, the NoXerve runtime and its links, on the node's operating system."/></p>

Each worker process has its own peer key and its own links, so every worker is a peer, including workers on the same node. Workers never share a process, and a crash takes down one worker only. The runtime is the `noxerve-runtime` crate.

One worker on each node is planned to be **NoxSystem**, a kernel-mode per-host service (below) that starts and stops the other worker processes there.

<p align="center"><img width="980" src="../imgs/nodes-and-noxsystem.svg" alt="Two nodes. On each, a NoxSystem worker in kernel mode starts and stops the other worker processes. Every worker is its own process on its own NoXerve runtime."/></p>

Each stack is one worker process (the stack above), NoxSystem's included. On each node, NoxSystem starts and stops the other worker processes. Workers talk peer-to-peer over whichever link they share: shared memory (or a Unix socket) between two worker processes on the same node, QUIC with mutual TLS between nodes. Shared memory is pairwise between two worker processes; there is no hub or daemon on a node. There is no third layer. No worker runs a scheduler, a registry or a broker, and no node, worker or group of them coordinates the others. The workers together are the "service system", which the prototype called NoxServiceSystem and described as an operating system that runs on the network. See [zero-center.md](zero-center.md) for the rule and [platform.md](platform.md) for what the runtime needs from a node.

### Why one process per worker

- **A crash takes down one worker only.** A fault in wasmtime, in the runtime or in the platform interfaces serving one worker does not stop any other.
- **Every worker is a full peer.** It has its own peer key, its own links and its own view, so the distributed protocols treat all workers alike, whether they share a node or not.
- **It matches the 2020 design**, in which each worker process carried its own copy of the library.

The cost is memory: one runtime and one engine per worker process. Compiled components are cached on disk and mapped from there, so worker processes that run the same service share the compiled code through the operating system's page cache.

### Distributed core, local edges

NoXerve itself is fully distributed: nothing in the core is tied to one node. Some things cannot be distributed: a GPU, a disk, a device, a node's processes, a legacy system that runs as a single instance. Each of these is wrapped in a service that is **deliberately not distributed**, and other services use it through its interface like any other service. The interactions are designed on top. The edge may be local; the core never is.

A service chooses how its workers are placed (planned):

```toml
[workers]
placement = "distributed"   # default: workers anywhere, work placed by key
# placement = "per-host"    # one worker on every node whose profile meets [needs]
```

- **`distributed`** (the default): workers run on nodes chosen by placement, and each call or piece of state goes to the workers responsible for its key.
- **`per-host`**: one worker runs on every node whose profile meets `[needs]`. A client chooses the node: this node, a named node, or one picked by key over the nodes.
- **A single global instance** is a per-host service whose `[needs]` match exactly one node.

### Kernel mode and user mode (planned)

NoXerve is a service system that runs on the network, and like an operating system it has two modes. As in Linux, where some processes run in kernel mode, some services run in **kernel mode**:

- **Kernel-mode services** form the official service set (the prototype's NoXerveServiceSet): NoxSystem, install and deployment, NoxShell, the identity service, and the base services others build on. The deployment grants them privileged platform interfaces, such as `noxerve:platform/process` to start worker processes, or the interfaces that change the deployment itself.
- **User-mode services** are everything else. They see only the platform interfaces every service gets and the interfaces of other services they declare.

Kernel mode is a service mode, not a user: the root user (planned, see [concepts.md](concepts.md)) is who may grant it, just as in Linux, where processes run by root still run in user mode.

<p align="center"><img width="640" src="../imgs/kernel-mode.svg" alt="One node running three worker processes: two in user mode, with the runtime's kernel features off, and NoxSystem in kernel mode, with them on."/></p>

Some mechanisms are **reserved for kernel mode**, so that these services can do their job more efficiently. User-mode services never get them:

- **Direct access to the runtime.** They can read the membership view, the routing table and link statistics, and send frames on a link directly, instead of going through the general call path.
- **Zero-copy local data.** They can share memory regions with their runtime and with other worker processes on the same node, for example to hand a file or a frame to another service without copying it.
- **Fewer checks per call.** Calls into them skip per-call metering and capability checks, and they get higher limits and scheduling priority.
- **Ahead-of-time code.** They can ship precompiled for known targets, so they start at once.

**How a worker runs in kernel mode.** There is no separate kernel process and no separate kernel runtime. Every worker process runs one worker on its own NoXerve runtime with wasmtime. The kernel features are built into every runtime but are switched off, just as a CPU's privileged instructions exist on every core but only work in kernel mode. When the deployment grants a service kernel mode, the runtimes of that service's worker processes switch the features on for it. Each worker is still its own process, so a crash still takes down one worker only.

Kernel mode is a set of granted interfaces, not a place. A kernel-mode service is still a package of ordinary workers, placed and replicated like any other (NoxSystem is per-host), so it adds no center. Kernel-mode services can be upgraded, rolled back or replaced like any other package.

### NoxSystem (planned)

**NoxSystem** manages services the way systemd manages a Linux machine, but across the whole deployment and with no center. It is a kernel-mode, per-host service: one NoxSystem worker runs on every node. It is the successor of the prototype's NoxServiceSystem (its worker manager and service manager), and it lives in its own repository, [NoXerve/NoxSystem](https://github.com/NoXerve/NoxSystem).

| systemd | NoxSystem |
|---|---|
| systemd on each machine | the NoxSystem worker on each node |
| unit file | the service's `manifest.toml`: workers, needs, limits, restart policy |
| enabled units | `deployment.toml`: which packages and versions should run |
| `systemctl start / stop / restart / status` | `noxerve start / stop / restart / status` (CLI or NoxShell) |
| `After=` / `Requires=` | derived from the interfaces a service imports |
| socket activation | a worker starts on its first call, so idle services can scale to zero |
| journald | per-worker logs, queryable across the deployment |
| timers | scheduled jobs; placement picks the worker that runs each one |
| NixOS generations | every applied deployment is a numbered generation; rollback is atomic |

How it works without a center:

1. **Boot.** The operating system's service manager (systemd, launchd) starts only NoxSystem's own process. It reads the last applied generation from local disk and starts what its node should run at once, even before it reaches any other node (static stability).
2. **Desired state.** The deployment (packages, versions, generation) is replicated state held by all NoxSystem workers and fenced by epochs. No copy is the master.
3. **Who runs what.** Each NoxSystem worker computes its own node's share with the placement function every worker uses, then starts, stops and restarts local worker processes to match, through the platform interface `noxerve:platform/process` (granted only with `[capabilities].process`). No scheduler assigns work.
4. **Apply.** Root runs `noxerve apply`. Any NoxSystem worker checks the request (permissions, package hashes, signatures) and writes the new generation. Every node learns it by gossip, fetches packages by hash from any peer that has them, and reconciles.
5. **Updates without downtime.** Services and NoxSystem itself are updated by majority cutover; see [updates.md](updates.md).
6. **Failures.** Crashed worker processes restart with backoff, as the manifest's restart policy says. When a node dies, placement moves its share to the remaining nodes.

NoxSystem is never in the data path: workers call each other directly. While NoxSystem is down or restarting on a node, every worker there keeps serving; only control actions on that node wait.

### Worker-native services (planned)

A service is a set of cooperating workers, as in the 2020 design, and it can grow that set from its own code. The planned platform interface `workers` offers:

| Function | Does |
|---|---|
| `spawn(where, count, args)` | starts `count` more workers of this service: on this node, on a named node, or anywhere, with placement choosing nodes that meet `[needs]` |
| `stop` | stops workers this service spawned |
| `list` | lists the service's workers |

Spawned workers run the same component and receive `args` in `lifecycle.start`. Spawning respects `[workers] max`. On each node, the actual process is started by NoxSystem.

None of this is built yet: the manifest does not accept `placement` today, and neither `noxerve:platform/process` nor `workers` is in the WIT.

## Inside a worker process

```mermaid
flowchart TB
    svc["worker<br/>(service component, its own WIT interfaces)"]
    subgraph rt["NoXerve runtime (this process's own copy)"]
        engine["wasmtime<br/>sandbox, limits, capabilities"]
        calls["call routing<br/>NoxDataType tables"]
        place["placement<br/>(computed)"]
        member["membership<br/>(gossip)"]
        state["declared state<br/>(map, register, ...)"]
        links["link drivers<br/>shared memory, Unix socket, QUIC"]
    end
    svc -- "WIT: noxerve:platform" --> engine
    engine --> calls
    calls --> place
    calls --> links
    state --> place
    state --> links
    member --> links
    place --> member
```

The runtime:

- implements the `noxerve:platform` WIT interfaces that the worker imports (its peer ID and peers, peer calls, replicated state, dynamic calls, logging) and routes calls to other services' declared interfaces;
- keeps the NoxDataType import and export tables, so a callable created by one worker can be invoked from any other worker;
- computes placement and takes part in gossip membership with the runtimes of the other workers;
- replicates the declared state its worker holds.

## The WIT boundary

Every service has two contracts, both in WIT:

1. **Its own interfaces**, declared in its own WIT package and listed in `manifest.toml`. This is its API: typed functions and sessions (resources). Activities import them and get typed proxies. See [`examples/hello/wit/hello.wit`](../examples/hello/wit/hello.wit).
2. **The platform**, [`wit/noxerve.wit`](../wit/noxerve.wit). The service's world includes `noxerve:platform/service-worker@0.1.0`:

| Imported by the service | Purpose |
|---|---|
| `node` | `my-id` (this worker's peer ID), `peers`, `place` |
| `peer` | `call` one peer, `broadcast` to all, by `interface.function` |
| `state` | `store`: the replicated objects declared under `[state.<name>]` |
| `dynamic` | `describe`, `call` and `session` by name with NoxDataType values, for shells and gateways |
| `log` | structured logging |
| `types` | `payload`, `callable`, `error` |

| Exported by the service | Purpose |
|---|---|
| `lifecycle.start` / `stop` | lifecycle |
| `callables.invoke` | someone invoked an untyped callable this worker created |
| `callables.drop` | the last handle to such a callable is gone |
| its own interfaces | everything activities call |

```wit
world service {
    include noxerve:platform/service-worker@0.1.0;
    export greet;                        // example:hello/greet
    // import example:chat/chat@1.0.0;   // another service it uses
}
```

Because the contracts are WIT, a service can be written in any language with Component Model tooling, and a client in another language calls it with compile-time-checked types. The runtime does not know or care which language either uses. A component carries the WIT of everything it imports and exports, so `noxerve inspect` reads it back, and `noxerve pack` refuses a component that exports or imports anything the manifest does not declare.


## Everything is declared

A service states what it is and what it needs in its manifest, and the runtimes work out the rest:

| Manifest table | Declares |
|---|---|
| `[interfaces]` | the API it exports and the interfaces it imports (also its permission to call them) |
| `[state.<name>]` | replicated objects and their kinds |
| `[needs]` | what a node must offer to run its workers (features, amounts) |
| `[storage]` | the fixed file spaces it may use |
| `[capabilities]` | outside network, processes, administration |

Installing is planned to be declarative too: a deployment file pinned by hash, which every node converges on. See [packages.md](packages.md).

## How a call travels

A worker of service A calls a function on a worker of service B. Each is its own process, with its own runtime:

```mermaid
sequenceDiagram
    participant A as Worker of A (wasm)
    participant NA as Runtime of A (same process)
    participant NB as Runtime of B (same process)
    participant B as Worker of B (wasm)
    A->>NA: put(k, v) on its import of example:kv/store
    Note over NA: pick B's worker by placement<br/>(a session stays with its worker)<br/>export callables and handles in the arguments
    NA->>NB: the call, on a stream of their link
    Note over NB: import those callables and handles as proxies
    NB->>B: put(k, v) on its export of example:kv/store
    B-->>NB: result
    NB-->>NA: result
    NA-->>A: result
```

A imports the interface `example:kv/store` and B exports it. Each runtime encodes and decodes the arguments; callables and resource handles in them become entries in the runtimes' tables, so they keep working on the other side.

The path is the same whether the two workers share a node or not; only the link differs.

A call is a notification, not a store of record. If losing the call would lose data, the caller writes the data into declared state first and the call only wakes the reader. See [zero-center.md](zero-center.md#rules-that-follow).

### Fast paths (planned)

- **Same node**: two worker processes on one node connect through a pairwise shared-memory link, with a Unix-socket link as the fallback. No network stack and no encryption are involved, and no hub or daemon sits between them.
- **Co-location**: work and state with the same placement key land on the same node, so most calls for one key stay on shared-memory links.

## Comparison with the prototype

| Prototype (Node.js, 2019–2021) | Rewrite |
|---|---|
| Each worker is a Node.js process that loads the NoXerve library | Each worker is its own process: one WebAssembly worker on its own copy of the NoXerve runtime, with wasmtime. Same shape, any language. |
| One library implementation per language (planned) | One runtime implementation; services in any language |
| Every socket, scope and activity opens its own tunnel and handshake | One connection per pair of workers that talk, many streams |
| WebSocket only; TCP, UDP and Unix transports were empty stubs | Link drivers: shared memory and Unix sockets between workers on one node, QUIC with mutual TLS between nodes |
| NoxServiceSystem is one more service | Service management is part of every runtime; NoxSystem, a per-host service, starts worker processes on each node (planned) |
| A rotating master group agrees on membership (designed, never built) | Gossip membership; no master |
