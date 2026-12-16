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

One worker on each node is planned to belong to the node's **init service** ([below](#booting-a-node-and-managing-services-planned)), which starts and stops the other worker processes there. Every worker process, the init service's included, is a stack like the one above. Workers talk peer-to-peer over whichever link they share: shared memory (or a Unix socket) between two worker processes on the same node, QUIC with mutual TLS between nodes. Shared memory is pairwise between two worker processes; there is no hub or daemon on a node. There is no third layer. No worker runs a scheduler, a registry or a broker, and no node, worker or group of them coordinates the others. Together, the workers form a service system: an operating system that runs on the network. See [zero-center.md](zero-center.md) for the rule and [platform.md](platform.md) for what the runtime needs from a node.

### Why one process per worker

- **A crash takes down one worker only.** A fault in wasmtime, in the runtime or in the platform interfaces serving one worker does not stop any other.
- **Every worker is a full peer.** It has its own peer key, its own links and its own view, so the distributed protocols treat all workers alike, whether they share a node or not.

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

- **Kernel-mode services** are privileged services, such as a node's init service, a service manager, a shell, an identity service, or base services others build on. NoXerve depends on none of them in particular: the deployment decides which services run in kernel mode and grants them privileged platform interfaces, such as `noxerve:platform/process` to start worker processes, or the interfaces that change the deployment itself.
- **User-mode services** are everything else. They see only the platform interfaces every service gets and the interfaces of other services they declare.

Kernel mode is a service mode, not a user: the root user (planned, see [concepts.md](concepts.md)) is who may grant it, just as in Linux, where processes run by root still run in user mode.

<p align="center"><img width="640" src="../imgs/kernel-mode.svg" alt="One node running three worker processes: two in user mode, with the runtime's kernel features off, and a system service in kernel mode, with them on."/></p>

Some mechanisms are **reserved for kernel mode**, so that these services can do their job more efficiently. User-mode services never get them:

- **Direct access to the runtime.** They can read the membership view, the routing table and link statistics, and send frames on a link directly, instead of going through the general call path.
- **Zero-copy local data.** They can share memory regions with their runtime and with other worker processes on the same node, for example to hand a file or a frame to another service without copying it.
- **Fewer checks per call.** Calls into them skip per-call metering and capability checks, and they get higher limits and scheduling priority.
- **Ahead-of-time code.** They can ship precompiled for known targets, so they start at once.

**How a worker runs in kernel mode.** There is no separate kernel process and no separate kernel runtime. Every worker process runs one worker on its own NoXerve runtime with wasmtime. The kernel features are built into every runtime but are switched off, just as a CPU's privileged instructions exist on every core but only work in kernel mode. When the deployment grants a service kernel mode, the runtimes of that service's worker processes switch the features on for it. Each worker is still its own process, so a crash still takes down one worker only.

Kernel mode is a set of granted interfaces, not a place. A kernel-mode service is still a package of ordinary workers, placed and replicated like any other (an init service is per-host), so it adds no center. Kernel-mode services can be upgraded, rolled back or replaced like any other package.

### Booting a node and managing services (planned)

NoXerve provides mechanisms; services provide policy. As the Linux kernel starts one `init` program and leaves the rest to it, a node starts one service and leaves the rest to services. NoXerve depends on no particular service.

1. **Boot.** The operating system's service manager (systemd, launchd) starts one worker process: the node's **init service**, named in the node's configuration (`init = "<package>"`), in kernel mode. It is per-host, so every node runs one of its workers.
2. **Processes.** The init service starts, stops and watches the node's other worker processes through `noxerve:platform/process`, granted only with `[capabilities].process`. A worker process is never a child that exits with the process that started it, so the init service can restart, or be replaced, while the workers keep serving.
3. **Management.** NoXerve defines a service management interface in WIT (install, start, stop, status, apply, roll back), the deployment files (`deployment.toml`, `deployment.lock` and generations; see [packages.md](packages.md#planned)) and the update procedure ([updates.md](updates.md)). A **service manager** is any kernel-mode service that implements them. A service manager ships its own command for people (as systemd ships `systemctl`); shells, AI tools and other services use the interface, so they work with any manager. The `noxerve` command itself stays local and low-level: it packs and installs packages, starts one worker on this node (`noxerve run`) and calls services. Usually the init service is also the service manager.
4. **No center.** A service manager is a service like any other: its workers are placed by placement, its deployment state is replicated state fenced by epochs, and no copy is the master. It is never in the data path: workers call each other directly, so while it restarts on a node every worker there keeps serving, and only control actions wait.

### Worker-native services (planned)

A service is a set of cooperating workers, and it can grow that set from its own code. The planned platform interface `workers` offers:

| Function | Does |
|---|---|
| `spawn(where, count, args)` | starts `count` more workers of this service: on this node, on a named node, or anywhere, with placement choosing nodes that meet `[needs]` |
| `stop` | stops workers this service spawned |
| `list` | lists the service's workers |

Spawned workers run the same component and receive `args` in `lifecycle.start`. Spawning respects `[workers] max`. On each node, the actual process is started by the init service.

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

Every call between processes is a frame on a link: a client's call to a worker, a worker's call to another worker of its service, and an invocation of a callable. The frames are defined in [protocol.md, section 9](protocol.md#9-frames-between-runtimes-version-0-provisional).

**Joining.** A worker starts with the addresses of one or more workers of its service (`noxerve run <service> --join <link-addr>`, or `join` in the settings) and joins through any of them; no worker is special. Its runtime greets every peer with a hello that names the service and its package digest, so only workers of the same service and package form a group. The runtimes then run gossip membership over their links, with a timer driving the protocol periods. The result is the **view**: the workers each runtime considers alive. `node.peers` and `node.place` read it, and a crashed worker leaves every view within a bound that grows with the logarithm of the group's size (10 seconds for three workers).

**Choosing the worker.** A call that carries a key runs on the worker that placement ranks first for that key, over the receiving runtime's view, with the service id as the domain. If that is another worker, the receiving runtime forwards the call once, over a pooled link to that worker, and passes its reply back. A call without a key runs where it arrives. Every call has a deadline, and the time left travels with each hop. Only a call marked idempotent is tried again, on the next worker in placement order, when its worker cannot be reached or does not answer in time.

```mermaid
sequenceDiagram
    participant C as Client
    participant R2 as Runtime of worker 2
    participant R1 as Runtime of worker 1
    participant W1 as Worker 1 (wasm)
    C->>R2: call greet.greeter, key "ada"
    Note over R2: placement ranks worker 1 first for "ada"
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

**Callables.** A callable always belongs to the worker that created it. When one crosses a link, the sending runtime adds it to that connection's export table and the receiving runtime to its import table; a runtime that passes on a callable it borrowed lends it as a proxy, and invocations follow the chain back to the owner. When the last holder on a connection lets go, its runtime releases the import, counting what it received so that a release never overtakes a new loan. When no table, handle or stored value refers to a callable any more, the owner's runtime calls the worker's `callables.drop`.

**Sessions.** A function that returns a session to a client returns it as an opaque handle that stays valid while the client's connection is open; the session's methods run on the worker that holds it.

**Peer calls.** A worker calls another worker of its service with `peer.call`, which sends the same call frame to that worker without a key, and `peer.broadcast`, which sends it to every other worker in the view at once.

**State.** A write to declared state is not a call to a particular worker. The runtime applies it and replicates it to the key's replica set, which placement picks from the view: a `map` sends the change to the other replicas at once and repairs any difference by comparing digests on a timer, and a `register` reads and writes through majority quorums of its replica set, fenced by the view epoch. See [replication.md](replication.md).

A worker runs one call or invocation at a time. While it waits for the reply to its own outgoing call, its runtime keeps forwarding calls, answering membership and replicating state.

### Calls to other services (planned)

A worker of service A calls a function on a worker of service B in the same way. A imports the interface `example:kv/store` and B exports it; each runtime encodes and decodes the arguments, and callables and resource handles in them become entries in the runtimes' tables, so they keep working on the other side:

```mermaid
sequenceDiagram
    participant A as Worker of A (wasm)
    participant NA as Runtime of A (same process)
    participant NB as Runtime of B (same process)
    participant B as Worker of B (wasm)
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

- **Same node**: two worker processes on one node connect through a pairwise shared-memory link, with a Unix-socket link as the fallback. No network stack and no encryption are involved, and no hub or daemon sits between them.
- **Co-location**: work and state with the same placement key land on the same node, so most calls for one key stay on shared-memory links.
