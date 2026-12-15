# Concepts

**Deployment.** Every runtime that shares a deployment seed and can reach the others. One deployment can host many services.

**Runtime.** The NoXerve process on one machine. Hosts workers, talks to other runtimes. Identified by its public key.

**Service.** A WebAssembly component plus a `manifest.toml`, shipped as a `.nox.tar.zst` package. Identified by a reverse-DNS id such as `org.noxerve.file`. A service is what developers write.

**Worker.** One running instance of a service on one runtime. A service with five workers runs on up to five machines. Workers of the same service cooperate; the runtime tells each one its id and its peers.

**Activity.** Any client of a service: another service, a command-line tool, a browser app. An activity opens a **session** with a service and calls its functions. Which worker answers is the runtime's choice; every worker of a service should give the same answer.

**Service function.** A named function a service offers to activities or to its own peers. The prototype used `Service.define(name, fn)`; in the rewrite the runtime calls the service's `handle-call` export with the name.

**Worker socket.** A one-to-one channel between two workers of the same service, opened for a named purpose. Used for calls between peers.

**Scope.** A named set of workers addressed together. Used to broadcast a request and collect every reply. In the prototype, scopes also carried locks and queues ("LockerScope", "QueueScope").

**Group.** A named set of workers that share replicated objects. A group keeps its objects available while a minority of its members fail.

**Variable.** A replicated value inside a group. Any member can read or write it; the value may contain callables. See [replication.md](replication.md).

**NoxDataType** (formerly NSDT, *NoXerve Supported Data Type*): a value that may contain **callables**. A callable is a function of some worker that can be passed around as data and invoked from anywhere. See [datatype.md](datatype.md).

**View.** The agreed list of members at a given **epoch**. Every deterministic computation (placement, masters, replica sets) takes a view as input. See [placement.md](placement.md).

**Master group.** A small set of workers that agrees on view changes for one generation, then hands over to the next set. Computed, not configured. Formerly "Random Dynamic Master Group".

**Capability.** Something a service is allowed to do, declared in its manifest: call another service, reach an outside host, keep storage, spawn processes. Everything undeclared is denied.

**Base services.** Services that other services build on, planned since the prototype: NoxFile (distributed files), NoxDatabase, NoxShell, NoxLogging, NoxAuthenticity, NoxPermission, NoxMonitor, NoxHTTP. They are ordinary packages.
