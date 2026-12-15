# Architecture

## Nodes, workers and machines

**A service** is a WebAssembly component. It contains only its own logic: the functions it offers, what it does when called, the callables it hands out. It never opens a socket to another service, never chooses where it runs, and never stores data outside what its node gives it.

**A worker** is one running instance of a service.

**A node** is one operating-system process that runs **exactly one worker**. It contains:

- the **NoXerve runtime**, the library every node carries: links, membership, placement, call routing, NoxDataType tables, declared state;
- a **WebAssembly engine** (wasmtime) that runs the worker in a sandbox, with the limits and capabilities its manifest grants;
- the **worker** itself.

```mermaid
block-beta
    columns 1
    w["Worker of service Y<br/>a WebAssembly component, written in any language"]
    i["WIT interfaces<br/>noxerve:platform plus the service's own"]
    e["wasmtime + WASI<br/>sandbox, memory and CPU limits, declared storage only"]
    k["NoXerve runtime<br/>identity · membership · placement · state · call routing · NoxDataType"]
    l["Links<br/>shared memory · Unix socket · QUIC + mutual TLS"]
    space
    o["Operating system and hardware (not part of the node)"]
    style o stroke-dasharray: 5 5
```

Each node has its own identity (a key pair) and its own links. Every worker is therefore a peer node, including workers on the same machine. Several workers never share one process. The implementation is the `noxerve-runtime` crate.

**A machine** (a host) runs as many nodes as placement assigns to it. One of them is planned to run **NoxHost**, a per-host service (below) that starts and stops the others.

```mermaid
flowchart LR
    subgraph M1["Machine 1"]
        direction TB
        n1["worker of A"]
        n2["worker of B"]
        h1["worker of NoxHost"]
        h1 -. "starts, stops" .-> n1
        h1 -. "starts, stops" .-> n2
        n1 <-- "shared memory" --> n2
    end
    subgraph M2["Machine 2"]
        direction TB
        n3["worker of A"]
        n4["worker of C"]
        h2["worker of NoxHost"]
        h2 -. "starts, stops" .-> n3
        h2 -. "starts, stops" .-> n4
        n3 <-- "shared memory" --> n4
    end
    n1 <-- QUIC --> n3
    n2 <-- QUIC --> n4
    n1 <-- QUIC --> n4
    n2 <-- QUIC --> n3
```

Each box is a node (the stack above), NoxHost included. Nodes talk peer-to-peer over whichever link they share: shared memory (or a Unix socket) on the same machine, QUIC between machines. There is no third layer. No node runs a scheduler, a registry or a broker, and no node or group of nodes coordinates the others. The nodes together are the "service system", which the prototype called NoxServiceSystem and described as an operating system that runs on the network. See [zero-center.md](zero-center.md) for the rule and [platform.md](platform.md) for what a node needs from the machine.

### Why one worker per node

- **A crash takes down one worker only.** A fault in the engine, the runtime or the host code of one worker does not stop any other.
- **Every worker is a full peer.** It has its own identity, its own links and its own view, so the distributed protocols treat all workers alike, whether they share a machine or not.
- **It matches the 2020 design**, in which each worker process carried its own copy of the library.

The cost is memory: one engine per worker process. Compiled components are cached on disk and mapped from there, so nodes that run the same service share the compiled code through the operating system's page cache.

### Distributed core, local edges

NoXerve itself is fully distributed: nothing in the core is tied to one machine. Some things cannot be distributed: a GPU, a disk, a device, a machine's processes, a legacy system that runs as a single instance. Each of these is wrapped in a service that is **deliberately not distributed**, and other services use it through its interface like any other service. The interactions are designed on top. The edge may be local; the core never is.

A service chooses how its workers are placed (planned):

```toml
[workers]
placement = "distributed"   # default: workers anywhere, work placed by key
# placement = "per-host"    # one worker on every host whose profile meets [needs]
```

- **`distributed`** (the default): workers run on hosts chosen by placement, and each call or piece of state goes to the workers responsible for its key.
- **`per-host`**: one worker runs on every host (machine) whose profile meets `[needs]`. A client chooses the host: this host, a named host, or one picked by key over the hosts.
- **A single global instance** is a per-host service whose `[needs]` match exactly one host.

### Kernel mode and user mode (planned)

NoXerve is a service system that runs on the network, and like an operating system it has two modes. As in Linux, where some processes run in kernel mode, some services run in **kernel mode**:

- **Kernel-mode services** form the official service set (the prototype's NoXerveServiceSet): NoxHost, install and deployment, NoxShell, and the base services others build on. The deployment grants them privileged platform interfaces, such as `noxerve:platform/process` to start node processes, or the interfaces that change the deployment itself.
- **User-mode services** are everything else. They see only the platform interfaces every service gets and the interfaces of other services they declare.

```mermaid
block-beta
    columns 1
    user["User mode: services (chat, home lab, your own)"]
    kernel["Kernel mode: the service set (NoxHost, install, NoxShell, base services)"]
    rt["NoXerve runtime in every node: links · membership · placement · routing · state"]
    os["Machines: operating system and hardware"]
    style os stroke-dasharray: 5 5
```

Some mechanisms are **reserved for kernel mode**, so that these services can do their job more efficiently. User-mode services never get them:

- **Direct access to the runtime.** They can read the membership view, the routing table and link statistics, and send frames on a link directly, instead of going through the general call path.
- **Zero-copy local data.** They can share memory regions with the runtime and with other nodes on the same machine, for example to hand a file or a frame to another service without copying it.
- **Fewer checks per call.** Calls into them skip per-call metering and capability checks, and they get higher limits and scheduling priority.
- **Ahead-of-time code.** They can ship precompiled for known machines, so they start at once.

**How a node runs in kernel mode.** There is no separate kernel process and no separate kernel runtime. Every node runs the same NoXerve runtime with wasmtime and one worker. The kernel features are built into every runtime but are switched off, just as a CPU's privileged instructions exist on every core but only work in kernel mode. When the deployment grants a service kernel mode, the runtimes of that service's nodes switch the features on for it. The node is still one process with one worker, so a crash still takes down one worker only.

Kernel mode is a set of granted interfaces, not a place. A kernel-mode service is still a package of ordinary workers, placed and replicated like any other (NoxHost is per-host), so it adds no center. Kernel-mode services can be upgraded, rolled back or replaced like any other package.

### NoxHost (planned)

**NoxHost** is one such per-host service, an ordinary WebAssembly package. On its host it:

- starts and stops worker node processes as placement assigns them;
- keeps the local content-addressed package store;
- reports the host's profile and health;
- answers local discovery: which node on this host serves what.

It starts and stops nodes through the platform interface `noxerve:platform/process` (spawn, stop and watch node processes), which a node grants only to a service with `[capabilities].process`.

Only NoxHost's own node is started by the operating system's service manager (systemd, launchd) at boot. Everything after that is declared, and NoxHost is upgraded and rolled back like any other package. It is local to its host, not a network role: other hosts do not depend on state it holds, and its failure stops no node that is already running.

### Worker-native services (planned)

A service is a set of cooperating workers, as in the 2020 design, and it can grow that set from its own code. The planned platform interface `workers` offers:

| Function | Does |
|---|---|
| `spawn(where, count, args)` | starts `count` more workers of this service: on this host, on a named host, or anywhere, with placement choosing hosts that meet `[needs]` |
| `stop` | stops workers this service spawned |
| `list` | lists the service's workers |

Spawned workers run the same component and receive `args` in `lifecycle.start`. Spawning respects `[workers] max`. On each host, the actual process is started by NoxHost.

None of this is built yet: the manifest does not accept `placement` today, and neither `noxerve:platform/process` nor `workers` is in the WIT.

## Inside a node

```mermaid
flowchart TB
    svc["worker<br/>(service component, its own WIT interfaces)"]
    host["wasmtime host<br/>sandbox, limits, capabilities"]
    calls["call routing<br/>NoxDataType tables"]
    place["placement<br/>(computed)"]
    member["membership<br/>(gossip)"]
    state["declared state<br/>(map, register, ...)"]
    links["link drivers<br/>shared memory, Unix socket, QUIC"]
    svc -- "WIT: noxerve:platform" --> host
    host --> calls
    calls --> place
    calls --> links
    state --> place
    state --> links
    member --> links
    place --> member
```

The runtime:

- implements the `noxerve:platform` WIT interfaces that the worker imports (node information, peer calls, replicated state, dynamic calls, logging) and routes calls to other services' declared interfaces;
- keeps the NoxDataType import and export tables, so a callable created by one worker can be invoked from any other node;
- computes placement and takes part in gossip membership with the other nodes;
- replicates the declared state its worker holds.

## The WIT boundary

Every service has two contracts, both in WIT:

1. **Its own interfaces**, declared in its own WIT package and listed in `manifest.toml`. This is its API: typed functions and sessions (resources). Activities import them and get typed proxies. See [`examples/hello/wit/hello.wit`](../examples/hello/wit/hello.wit).
2. **The platform**, [`wit/noxerve.wit`](../wit/noxerve.wit). The service's world includes `noxerve:platform/service-worker@0.1.0`:

| Imported by the service | Purpose |
|---|---|
| `node` | `my-id`, `peers`, `place` |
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

Because the contracts are WIT, a service can be written in any language with Component Model tooling, and a client in another language calls it with compile-time-checked types. The node does not know or care which language either uses. A component carries the WIT of everything it imports and exports, so `noxerve inspect` reads it back, and `noxerve pack` refuses a component that exports or imports anything the manifest does not declare.

## Everything is declared

A service states what it is and what it needs in its manifest, and the nodes work out the rest:

| Manifest table | Declares |
|---|---|
| `[interfaces]` | the API it exports and the interfaces it imports (also its permission to call them) |
| `[state.<name>]` | replicated objects and their kinds |
| `[needs]` | what a machine must offer to run its workers (features, amounts) |
| `[storage]` | the fixed file spaces it may use |
| `[capabilities]` | outside network, processes, node administration |

Installing is planned to be declarative too: a deployment file pinned by hash, which every node converges on. See [packages.md](packages.md).

## How a call travels

A worker of service A calls a function on a worker of service B. Each runs in its own node:

```mermaid
sequenceDiagram
    participant A as Worker of A (wasm)
    participant NA as Node of A (runtime)
    participant NB as Node of B (runtime)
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

A imports the interface `example:kv/store` and B exports it. Each node encodes and decodes the arguments; callables and resource handles in them become entries in the nodes' tables, so they keep working on the other side.

The path is the same whether the two nodes share a machine or not; only the link differs.

A call is a notification, not a store of record. If losing the call would lose data, the caller writes the data into declared state first and the call only wakes the reader. See [zero-center.md](zero-center.md#rules-that-follow).

### Fast paths (planned)

- **Same machine**: nodes on one machine connect through a shared-memory link, with a Unix-socket link as the fallback. No network stack and no encryption are involved.
- **Co-location**: work and state with the same placement key land on the same machine, so most calls for one key stay on the shared-memory link.

## Comparison with the prototype

| Prototype (Node.js, 2019–2021) | Rewrite |
|---|---|
| Each worker is a Node.js process that loads the NoXerve library (then called the agent) | Each worker is a node process: the NoXerve runtime, wasmtime and one WASM worker. Same shape, any language. |
| One library implementation per language (planned) | One node implementation; services in any language |
| Every socket, scope and activity opens its own tunnel and handshake | One connection per pair of nodes, many streams |
| WebSocket only; TCP, UDP and Unix transports were empty stubs | Link drivers: shared memory and Unix sockets on one machine, QUIC with mutual TLS between machines |
| NoxServiceSystem is one more service | Service management is part of every node; NoxHost, a per-host service, starts node processes (planned) |
| A rotating master group agrees on membership (designed, never built) | Gossip membership; no master |
