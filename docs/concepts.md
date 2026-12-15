# Concepts

**Deployment.** Every node that shares a deployment seed and can reach the others. One deployment can host many services.

**Node.** One NoXerve process that runs exactly one worker: the NoXerve runtime, a WebAssembly engine and that worker. Each node has its own identity (its public key) and its own links, so every worker is a peer node, even next to others on the same machine. Every node runs the same program; none is special. The implementation is the `noxerve-runtime` crate.

**Machine.** A computer that runs nodes. Its facts for placement (`weight`, `site`, `features`, `amounts`) are the machine's profile, declared in settings under `[node]`. See [placement.md](placement.md#4-profiles-needs-weights-and-sites).

**Placement mode** (planned). `[workers] placement` in the manifest: `"distributed"` (the default; workers anywhere, work placed by key) or `"per-host"`.

**Per-host service** (planned). A service that is deliberately not distributed, because what it wraps cannot be: a GPU, a disk, a device, a machine's processes, a legacy single-instance system. Declared with `[workers] placement = "per-host"`, it runs one worker on every host (machine) whose profile meets its `[needs]`. A client chooses the host: this host, a named host, or one picked by key over the hosts. A single global instance is a per-host service whose `[needs]` match one host. NoXerve's core stays fully distributed; only such edges are local. See [architecture.md](architecture.md#distributed-core-local-edges).

**NoxHost** (planned). A per-host service: an ordinary WebAssembly package that starts and stops worker node processes on its machine as placement assigns them, keeps the machine's content-addressed package store, reports the machine's profile and health, and answers local discovery (which node on this machine serves what). It uses the platform interface `noxerve:platform/process`, granted only with `[capabilities].process`. Only NoxHost's own node is started by the OS service manager (systemd, launchd) at boot; everything after that is declared, and NoxHost upgrades and rolls back like any other package. It is local plumbing, not a network role: no other machine depends on state it holds.

**Node profile.** What a node does, which follows from settings, never from a role it is given. A **Full** node runs a worker and holds replicated state. A **Host** node runs a worker but holds no replicated state. A **Client** node runs no worker and only uses services. Nodes on microcontrollers (Embedded, Leaf) are a future possibility; see [platform.md](platform.md#small-devices).

**Link.** A transport between two nodes, provided by an optional driver: shared memory or a Unix socket between nodes on one machine, QUIC between machines, others later. The core adds whatever a link lacks (framing, retries, encryption). See [platform.md](platform.md).

**Service.** A WebAssembly component plus a `manifest.toml`, shipped as a `.nox` package. Identified by a reverse-DNS id such as `org.noxerve.file`. A service is what developers write.

**Worker.** One running instance of a service. Each worker runs in its own node, so a crash takes down one worker only. A service with five workers has five nodes, on up to five machines. Workers of the same service cooperate; the node tells its worker its id and its peers.

**Needs.** What a machine must offer to run a service's workers, declared under `[needs]` in the manifest: `features` (such as `gpu`) and `at-least` amounts (such as `ram-mb`). Placement only considers machines that meet them.

**Interface.** A service's API, declared in its own WIT package (for example `example:chat/chat@1.0.0`) and listed in the manifest under `[interfaces]`. Functions, records, errors and sessions are all typed. NoXerve is declarative: the contract is written once, and code, bindings in every language, permissions and tooling follow from it. `pack` refuses a component whose interfaces differ from the manifest.

**Activity.** Any client of a service: another service, a command-line tool, a browser page. An activity *imports* the service's interface and gets a typed proxy. Which worker answers is decided by placement; every worker of a service should give the same answer.

**Session.** A connection between an activity and a service that has state of its own, declared as a WIT `resource`. Opening it is the resource's constructor, whose arguments say who connects and why; the service may refuse. Its methods are the calls, and dropping the handle closes it. The service's end replaces the prototype's ServiceSocket (`ServiceOfActivity`), the activity's end its ActivitySocket (`ActivityOfService`), and the constructor its activity *purpose*.

**Spawn** (planned). A service starts more of its own workers from its code through the platform interface `workers`: `spawn(where, count, args)`, `stop` and `list`. `where` is this host, a named host, or anywhere, with placement choosing hosts that meet `[needs]`. Spawned workers run the same component and get `args` in `lifecycle.start`; spawning respects `[workers] max`. This continues the 2020 model of a service as a set of cooperating workers.

**Peer call.** A call from a worker to another worker of the same service (`peer.call`), or to all of them (`peer.broadcast`). Replaces the prototype's WorkerSocket and WorkerScope.

**State.** A replicated object declared in the manifest under `[state.<name>]` and opened in code by that name. Its `kind` (`map`, `register`, later `counter`, `set`, `lock`, `queue`) picks the weakest coordination that is correct for it. Values may contain callables. Replaces the prototype's WorkerGroup with its Variable, Locker and queues. See [replication.md](replication.md).

**Coordination ladder.** The four forms of agreement, weakest first: computed, coordination-free (CRDTs), leaderless quorum, leaderless consensus. NoXerve always uses the weakest that is correct. See [zero-center.md](zero-center.md).

**Dynamic call.** Calling a service by name with NoxDataType values (`dynamic.call`, `dynamic.session`), for shells, gateways and scripts that cannot know every interface at build time. Typed imports are the normal way.

**NoxDataType** (formerly NSDT, *NoXerve Supported Data Type*): a value that may contain **callables**. A callable is a function of some worker that can be passed around as data and invoked from anywhere. See [datatype.md](datatype.md).

**View.** The list of members at a given **epoch** (version). Every deterministic computation (placement, replica sets) takes a view as input. Views spread by gossip; two nodes may briefly hold different views and can tell from the epoch. See [placement.md](placement.md).

**Fencing token.** An epoch carried by every lease and lock. A resource refuses a request with an older token than one it has seen. In code, a `Stamp`. See [zero-center.md](zero-center.md#rules-that-follow).

**Capability.** Something a service is allowed to do, declared in its manifest. Calling another service is declared by importing its interface; files only in the fixed spaces declared under `[storage]` (`/data`, `/cache`, read-only `/assets`); reaching an outside host, spawning processes and managing the node (`admin`) are `[capabilities]`. Everything undeclared is denied.

**NoXerve runtime.** The library inside every node, never a process of its own. The 2020 report, which called it the NoXerve Agent, describes it as "a lightweight core component" for communication between workers, and between activities and services, used as a library. It contains links, membership, placement, call routing, NoxDataType tables and declared state.

**Kernel mode** (planned). As in Linux, where some processes run in kernel mode, some services run in kernel mode: the official service set (NoxHost, install and deployment, NoxShell, base services), with privileged platform interfaces the deployment grants. A kernel-mode node runs the same runtime as any other node, with the runtime's kernel features switched on for it. Some mechanisms are reserved for kernel mode so these services can do their job more efficiently: direct access to the runtime's view, routes and links, zero-copy shared memory on one machine, and calls without per-call metering. Every other service runs in **user mode**. Kernel mode is a set of granted interfaces, not a central process: kernel-mode services are ordinary distributed packages.

**Base services.** Services that other services build on, planned since the prototype: NoxFile (distributed files), NoxDatabase, NoxShell, NoxLogging, NoxAuthenticity, NoxPermission, NoxMonitor, NoxHTTP. They are ordinary packages.
