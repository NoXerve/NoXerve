# Concepts

**Deployment.** Every node that shares a deployment seed and can reach the others. One deployment can run many services.

**Node.** A host: one machine in the deployment, one node per machine. A node runs as many workers as placement assigns to it, each in its own process. Its facts for placement (`weight`, `site`, `features`, `amounts`) are the node's profile, declared in its `settings.toml` under `[node]`. Every node runs the same software; none is special. See [placement.md](placement.md#4-profiles-needs-weights-and-sites).

**Worker.** One running instance of a service. Each worker is its own operating-system process, on top of its own copy of the NoXerve runtime, with its own peer key and its own links. Every worker is therefore a peer, even next to other workers on the same node. Workers never share a process, so a crash takes down one worker only. A service with five workers has five worker processes, on up to five nodes. Workers of the same service cooperate; the runtime tells its worker its peer ID and its peers.

**Peer key and peer ID.** Every worker process has its own key pair, its **peer key**, and is known to the other workers by the **peer ID** derived from its public key. Links are authenticated with the peer key, and membership views, placement and replica sets list peer IDs (`WorkerId` in code). A peer key identifies a worker, not a person: users are a separate concept.

**User** (planned). A person or account. Users are managed by an identity service, a kernel-mode service that succeeds the 2020 NoxAuthenticity and NoxPermission. The **root** user can install packages, change the deployment and grant kernel mode; normal users act within their permissions. Root is a user and kernel mode is a service mode, as in Linux, where processes run by root still run in user mode.

**Placement mode** (planned). `[workers] placement` in the manifest: `"distributed"` (the default; workers anywhere, work placed by key) or `"per-host"`.

**Per-host service** (planned). A service that is deliberately not distributed, because what it wraps cannot be: a GPU, a disk, a device, a node's processes, a legacy single-instance system. Declared with `[workers] placement = "per-host"`, it runs one worker on every node whose profile meets its `[needs]`. A client chooses the node: this node, a named node, or one picked by key over the nodes. A single global instance is a per-host service whose `[needs]` match one node. NoXerve's core stays fully distributed; only such edges are local. See [architecture.md](architecture.md#distributed-core-local-edges).

**Init service** (planned). The one service a node starts by itself, named in the node's configuration, as the Linux kernel starts `init`. It runs in kernel mode, one worker on every node, and starts the node's other worker processes through `noxerve:platform/process`. NoXerve does not depend on which service it is. See [architecture.md](architecture.md#booting-a-node-and-managing-services-planned).

**Service manager** (planned). A kernel-mode service that implements NoXerve's service management interface: it installs, starts, stops, updates and rolls back services, following the deployment files ([packages.md](packages.md#planned)) and the update procedure ([updates.md](updates.md)). Usually a node's init service is also its service manager. NoXerve defines the interface, the files and the rules, not the manager: any service that implements them can be one. The NoXerve project's own is [NoxSystem](https://github.com/NoXerve/NoxSystem).

**Node profile.** What a node offers and does, which follows from its settings, never from a role it is given. The `[node]` table states its facts for placement (weight, site, features, amounts). A **Full** node runs workers and holds replicated state. A **Host** node runs workers but holds no replicated state. A **Client** node runs no workers and only uses services. Nodes on microcontrollers (Embedded, Leaf) are a future possibility; see [platform.md](platform.md#small-devices).

**Link.** A transport between two workers, provided by an optional driver: shared memory (with a Unix socket as the fallback) between workers on the same node, QUIC with mutual TLS between nodes, others later. Shared memory is pairwise between two worker processes, never a hub or daemon. The core adds whatever a link lacks (framing, retries, encryption). See [platform.md](platform.md).

**Service.** A WebAssembly component plus a `manifest.toml`, shipped as a `.nox` package. Identified by a reverse-DNS id such as `org.noxerve.file`. A service is what developers write.

**Needs.** What a node must offer to run a service's workers, declared under `[needs]` in the manifest: `features` (such as `gpu`) and `at-least` amounts (such as `ram-mb`). Placement only considers nodes that meet them.

**Interface.** A service's API, declared in its own WIT package (for example `example:chat/chat@1.0.0`) and listed in the manifest under `[interfaces]`. Functions, records, errors and sessions are all typed. NoXerve is declarative: the contract is written once, and code, bindings in every language, permissions and tooling follow from it. `pack` refuses a component whose interfaces differ from the manifest.

**Activity.** Any client of a service: another service, a command-line tool, a browser page. An activity *imports* the service's interface and gets a typed proxy. Which worker answers is decided by placement; every worker of a service should give the same answer.

**Session.** A connection between an activity and a service that has state of its own, declared as a WIT `resource`. Opening it is the resource's constructor, whose arguments say who connects and why; the service may refuse. Its methods are the calls, and dropping the handle closes it. The service's end replaces the prototype's ServiceSocket (`ServiceOfActivity`), the activity's end its ActivitySocket (`ActivityOfService`), and the constructor its activity *purpose*.

**Spawn** (planned). A service starts more of its own workers from its code through the platform interface `workers`: `spawn(where, count, args)`, `stop` and `list`. `where` is this node, a named node, or anywhere, with placement choosing nodes that meet `[needs]`. Spawned workers run the same component and get `args` in `lifecycle.start`; spawning respects `[workers] max`. This continues the 2020 model of a service as a set of cooperating workers.

**Peer call.** A call from a worker to another worker of the same service (`peer.call`), or to all of them (`peer.broadcast`). Replaces the prototype's WorkerSocket and WorkerScope.

**State.** A replicated object declared in the manifest under `[state.<name>]` and opened in code by that name. Its `kind` (`map`, `register`, later `counter`, `set`, `lock`, `queue`) picks the weakest coordination that is correct for it. Values may contain callables. Replaces the prototype's WorkerGroup with its Variable, Locker and queues. See [replication.md](replication.md).

**Coordination ladder.** The four forms of agreement, weakest first: computed, coordination-free (CRDTs), leaderless quorum, leaderless consensus. NoXerve always uses the weakest that is correct. See [zero-center.md](zero-center.md).

**Dynamic call.** Calling a service by name with NoxDataType values (`dynamic.call`, `dynamic.session`), for shells, gateways and scripts that cannot know every interface at build time. Typed imports are the normal way.

**NoxDataType** (formerly NSDT, *NoXerve Supported Data Type*): a value that may contain **callables**. A callable is a function of some worker that can be passed around as data and invoked from anywhere. See [datatype.md](datatype.md).

**View.** The list of members (peer IDs) at a given **epoch** (version). Every deterministic computation (placement, replica sets) takes a view as input. Views spread by gossip; two workers may briefly hold different views and can tell from the epoch. See [placement.md](placement.md).

**Fencing token.** An epoch carried by every lease and lock. A resource refuses a request with an older token than one it has seen. In code, a `Stamp`. See [zero-center.md](zero-center.md#rules-that-follow).

**Capability.** Something a service is allowed to do, declared in its manifest. Calling another service is declared by importing its interface; files only in the fixed spaces declared under `[storage]` (`/data`, `/cache`, read-only `/assets`); reaching outside destinations, spawning processes and administration (`admin`) are `[capabilities]`. Everything undeclared is denied.

**NoXerve runtime.** The Rust library inside every worker process, never a process of its own: each worker process runs on its own copy. The 2020 report describes it as "a lightweight core component" for communication between workers, and between activities and services, used as a library. It contains links, membership, placement, call routing, NoxDataType tables, declared state, and wasmtime, which runs the worker. The implementation is the `noxerve-runtime` crate.

**Kernel mode** (planned). As in Linux, where some processes run in kernel mode, some services run in kernel mode: privileged services, such as a node's init service, a service manager, a shell or an identity service, with privileged platform interfaces the deployment grants. Which services get kernel mode is the deployment's choice; NoXerve depends on none of them. A kernel-mode worker runs on the same runtime as any other worker, with the runtime's kernel features switched on for it. Some mechanisms are reserved for kernel mode so these services can do their job more efficiently: direct access to the runtime's view, routes and links, zero-copy shared memory between worker processes on one node, and calls without per-call metering. Every other service runs in **user mode**. Kernel mode is a set of granted interfaces, not a central process: kernel-mode services are ordinary distributed packages.

**Base services.** Services that other services build on, planned since the prototype: NoxFile (distributed files), NoxDatabase, NoxShell, NoxLogging, NoxAuthenticity, NoxPermission, NoxMonitor, NoxHTTP. They are ordinary packages.
