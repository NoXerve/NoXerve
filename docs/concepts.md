# Concepts

**Deployment.** Every runtime that shares a deployment seed and can reach the others. One deployment can host many services.

**Runtime.** The NoXerve process on one machine. Hosts workers, talks to other runtimes. Identified by its public key.

**Service.** A WebAssembly component plus a `manifest.toml`, shipped as a `.nox` package. Identified by a reverse-DNS id such as `org.noxerve.file`. A service is what developers write.

**Worker.** One running instance of a service on one runtime. A service with five workers runs on up to five machines. Workers of the same service cooperate; the runtime tells each one its id and its peers.

**Interface.** A service's API, declared in its own WIT package (for example `example:chat/chat@1.0.0`) and listed in the manifest under `[interfaces]`. Functions, records, errors and sessions are all typed. NoXerve is declarative: the contract is written once, and code, bindings in every language, permissions and tooling follow from it. `pack` refuses a component whose interfaces differ from the manifest.

**Activity.** Any client of a service: another service, a command-line tool, a browser page. An activity *imports* the service's interface and gets a typed proxy. Which worker answers is the runtime's choice; every worker of a service should give the same answer.

**Session.** A connection between an activity and a service that has state of its own, declared as a WIT `resource`. Opening it is the resource's constructor, whose arguments say who connects and why; the service may refuse. Its methods are the calls, and dropping the handle closes it. The service's end replaces the prototype's ServiceSocket (`ServiceOfActivity`), the activity's end its ActivitySocket (`ActivityOfService`), and the constructor its activity *purpose*.

**Peer call.** A call from a worker to another worker of the same service (`peer.call`), or to all of them (`peer.broadcast`). Replaces the prototype's WorkerSocket and WorkerScope.

**State.** A replicated object declared in the manifest under `[state.<name>]` and opened in code by that name. Its `kind` (`map`, `register`, later `counter`, `set`, `lock`, `queue`) picks the weakest coordination that is correct for it. Values may contain callables. Replaces the prototype's WorkerGroup with its Variable, Locker and queues. See [replication.md](replication.md).

**Dynamic call.** Calling a service by name with NoxDataType values (`dynamic.call`, `dynamic.session`), for shells, gateways and scripts that cannot know every interface at build time. Typed imports are the normal way.

**NoxDataType** (formerly NSDT, *NoXerve Supported Data Type*): a value that may contain **callables**. A callable is a function of some worker that can be passed around as data and invoked from anywhere. See [datatype.md](datatype.md).

**View.** The agreed list of members at a given **epoch**. Every deterministic computation (placement, masters, replica sets) takes a view as input. See [placement.md](placement.md).

**Master group.** A small set of workers that agrees on view changes for one generation, then hands over to the next set. Computed, not configured. Formerly "Random Dynamic Master Group".

**Capability.** Something a service is allowed to do, declared in its manifest. Calling another service is declared by importing its interface; files only in the fixed spaces declared under `[storage]` (`/data`, `/cache`, read-only `/assets`); reaching an outside host, spawning processes and managing the node (`admin`) are `[capabilities]`. Everything undeclared is denied.

**Base services.** Services that other services build on, planned since the prototype: NoxFile (distributed files), NoxDatabase, NoxShell, NoxLogging, NoxAuthenticity, NoxPermission, NoxMonitor, NoxHTTP. They are ordinary packages.
