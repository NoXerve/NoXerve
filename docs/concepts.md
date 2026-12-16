# Concepts

Every term below has one meaning, and the other documents use it in that meaning only. Each entry says who acts: the **protocol**, the **runtime library**, the **program** that embeds it (a host, a native worker or a client), or a **service** built on top.

## What NoXerve is

**Protocol.** What workers and clients say to each other: peer keys and IDs, links and frames, admission and joining, NoxDataType payloads, placement, state replication, and the `.nox` package format. It is specified in [protocol.md](protocol.md), with the platform interfaces in [WIT](../wit/noxerve.wit) and test vectors in `spec/vectors/`. Anything that follows the protocol can take part, in any language.

**Runtime library.** The Rust library that implements the protocol, the `noxerve-runtime` crate. A program embeds it to become a worker of a service, or a client of one. The runtime library never runs by itself: NoXerve ships no daemon, no command and no process of its own. It contains links, admission, membership, placement, call routing, callable tables, declared state, and wasmtime for hosting WebAssembly components. See [architecture.md](architecture.md#the-runtime-library).

NoXerve is these two things only. Everything that runs is a program that embeds the runtime library: a service manager's daemon, a shell, or any program that is itself a worker.

## What the properties mean

The README names four properties. Each is a precise guarantee with conditions, not a slogan.

**Fully distributed.** Every member of a group runs the same code and holds the same role. Placement spreads calls and state over the members, and any member can serve any call. A service whose workers are on three or more nodes, with state at its default of three replicas, keeps serving when any one worker, node or link fails, and loses no state that had reached a second replica. The guarantee does not cover:

- a deployment smaller than that: one worker, workers all on one node, or `replicas = 1`;
- one switch, power feed or site under every node: placement spreads replicas over sites only when there are several;
- a bug in code that every member runs;
- something that exists once, such as a device attached to one node, or a program that reaches the group only through its own node's worker.

**Zero center.** No member, process or address is special: there is no master, coordinator, registry, leader or name service. Any member can start a group and any member can admit others. A worker joins through the addresses it is given, so it is given several.

**Zero time.** Physical time never decides correctness. Order, uniqueness and authority come from counters: epochs, tokens, versions and incarnations. A member's clock only paces its own loop and is never compared with another member's. `map` and `log` entries are ordered by Lamport counters, a register's fencing epoch comes from an epoch counter that every worker shares, a hold's authority is its epoch, held until a newer epoch supersedes it, and a worker's starts are told apart by its incarnation, not by a clock. Membership counts rounds of each member's own loop and fresh heartbeats of the others, and the fan-out relay, the blob store and watches count ticks, answers and heartbeats. Blob collection still waits a grace period counted in ticks; moving it to counters is under way ([roadmap](roadmap.md)).

**No planned downtime.** Installing, updating, restarting and scaling a service never stop it from serving. Unplanned failures are survived up to the limits in [updates.md](updates.md#the-goal): coordination-free state needs one live worker, quorum state a majority.

## Machines and programs

**Node.** A machine: a computer, a virtual machine or a container that runs worker processes. A node is never a NoXerve process. Its **profile** (relative capacity, site, features such as a GPU, amounts such as RAM) is what placement weighs; the host on the node states it (planned, [placement.md](placement.md#4-profiles-needs-weights-and-sites)). No node is special.

**Worker.** One running instance of a service, and one member of its group. A worker has its own peer key, its own links and its own view. It answers calls in one of two ways:

- a **native worker** is a program that embeds the runtime library and answers calls with its own functions, registered with the library;
- a **hosted worker** is a service's WebAssembly component that a host runs.

**Worker process.** The operating-system process a worker runs in. The rule is one worker per process, so a crash takes down one worker only and every worker is a full peer.

**Host.** A program that embeds the runtime library and runs a service's WebAssembly component in it as a worker, in a sandbox with only what the component's manifest declares. A host that **offers its node** (planned) also states the node's profile and starts worker processes when the runtime library asks it to; a service manager's daemon, such as NoxSystem's `noxsysd`, is the usual one. The `examples/host-wasm` program is a minimal host.

**Client.** A program that calls the workers of a service without being one of them. It connects to any worker over a link, presents a credential, makes calls, and holds the callables and sessions it gets back. A shell is a client; so is a worker of one service when it calls another service (planned). The client side is part of the runtime library.

**Local client.** A client on the same node as the worker it talks to, connected over the worker's Unix socket. The worker learns who it is from the operating system, never from what it sends: its user, group and process id, which the program's admission decision sees. A local client can have a hold through the worker, which lends it for as long as the client's connection is open and the client keeps asking, counted in the worker's rounds. NoXerve's Python client library (`clients/python`) is one. See [protocol.md](protocol.md#97-admission-and-joining).

**Service manager.** A service built on NoXerve, not part of it, that installs, places, starts, stops and updates other services on a set of nodes. It usually has a per-node daemon, started by the operating system (systemd, launchd), which embeds the runtime library, joins the manager's own group and hosts the workers it places; and a command for people, which is a client. NoXerve's own is NoxSystem: the daemon `noxsysd` and the command `noxsys`. NoXerve depends on no particular service manager.

**Shell.** A client for people: it calls any service by name and shows the results. NoXerve's own is NoxShell (`noxshell`), built on the client side of the runtime library.

**Deployment.** The nodes and services that one operator runs together, usually under one service manager. Deployment files (planned) are the service manager's, see [packages.md](packages.md#planned).

## Services and groups

**Service.** Code that a group of workers runs, identified by a reverse-DNS id such as `org.noxerve.file`. A service is shipped as a `.nox` package (a WebAssembly component plus its `manifest.toml`) for hosts to run, or built into a native program. Services are what developers write.

**Peer key and peer ID.** Every worker and client has a key pair, its **peer key**, and is known by the **peer ID** derived from its public key. Links prove the peer ID of each side. A worker's **worker id** (`WorkerId` in code) is derived from its peer ID. A peer key identifies a process, not a person: users are a separate concept.

**Peer.** The other side of a link: a worker or a client, known by its peer ID. The members of a group are peers of each other.

**Group.** The workers of one service, with the same package digest (or build identity), that have admitted and joined each other. A service has one group. A group has no leader and no fixed member: any member can admit a newcomer.

**Member.** A worker in a group, as gossip membership reports it: alive or suspected, not yet declared failed or gone.

**View.** One member's list of the group's members, at an **epoch** (a version number). Membership produces it by gossip; two members may briefly hold different views and can tell from the epoch. Every deterministic computation (placement, replica sets) takes a view as input. `peers()` in the runtime library and `group.peers` in the WIT return it.

**Admission.** A worker's own decision, made by its program, about each peer that opens a link to it: allow or deny, from the peer's peer ID, the **credential** it presents (bytes whose meaning the programs agree on, such as a shared secret or an admission credential) and its **detail** (facts such as a name). The runtime library asks the program on every link, for workers and clients alike; a denied peer gets the reason and the link closes. Every member decides for itself, with no agreement step. A worker that holds the deployment's trust set checks an admission credential for the program first. See [protocol.md](protocol.md#97-admission-and-joining).

**Caller credential.** A signed token that says who a caller is (a user, a machine, an AI agent or a worker) and narrows what it may do; a service such as NoxIdentity issues it. A call presents it, and the worker checks it offline against the deployment's **trust set** (issuer keys, revocations, and a revocation **epoch** that only grows: no clock is read) before the function runs, then who may call the function: the manifest's `[access]` list, or the deployment's **policy**. The function learns who called. Any holder can narrow a credential, never widen it. See [protocol.md](protocol.md#14-caller-credentials-version-0-provisional).

**Joining.** A newcomer contacts members at the addresses it was given, in random order, until one answers. That member admits it and answers with what the newcomer needs (its worker id, the member's view, the group's placement seed), or refuses it with a reason: denied, collision (another live process holds the same worker id), not announced (the member is not in a group now) or unknown. The newcomer then joins the group's gossip membership through that member.

**Event.** What a worker's program learns about its group: a member joined, updated its addresses or detail, or left (by leaving or by failing); the view changed.

**Needs.** What a node must offer to run a service's workers, declared under `[needs]` in the manifest: `features` (such as `gpu`) and `at-least` amounts (such as `ram-mb`). Needs are abstract: they never name a node. Placement only considers nodes that meet them.

**Placement mode.** `[workers] placement` in the manifest: `"distributed"` (the default; workers anywhere, work placed by key) or `"per-node"`.

**Per-node service.** A service that is deliberately not distributed, because what it wraps cannot be: a GPU, a disk, a device, a node's processes, a single-instance system. Declared with `[workers] placement = "per-node"`, it runs one worker on every node whose profile meets its `[needs]`. A client reaches the worker on its own node, found through the group's `members`, or one picked by key. A service that must run as a single instance declares `[workers] max = 1` and holds a `hold`; the runtime library places it and moves it when its node fails. The protocol stays fully distributed; only such edges are local. See [architecture.md](architecture.md#distributed-protocol-local-edges).

**Scaling** (planned). The runtime library keeps a service between `[workers] min` and `max`, starting workers when load rises and stopping them when it falls, on nodes that meet `[needs]`. The decision is a computed choice over the group's shared view and load, so no scheduler makes it.

**Spawn** (planned). A service may also ask for more of its own workers from its code, through the platform interface `workers`: `spawn(count, args)`, `stop` and `list`. It says how many, never where: the runtime library picks nodes that meet `[needs]` by placement and asks the host offering each node to start the process.

## Calls and values

**Link.** A transport between two processes, provided by an optional driver: a Unix socket (and later shared memory) between processes on the same node, QUIC with mutual TLS between nodes, others later. A direct link is pairwise; nothing sits between the two sides. See [platform.md](platform.md).

**Relay.** A member of a group that passes bytes between two other members that have no direct link to each other, such as one behind a NAT or a device that talks only to its hub. The two ends run an end-to-end encrypted, mutually authenticated session through it, a **relayed link**, and decide admission themselves; the relay sees only which members the stream joins. A path has at most two relays, chosen by placement scores keyed by the destination; when one fails, the next takes over, and a call is sent again only if its function's law allows it. Services never see relays. See [protocol.md](protocol.md#44-the-relayed-link).

**Interface.** A service's API, declared in its own WIT package (for example `example:chat/chat@1.0.0`) and listed in the manifest under `[interfaces]`. Functions, records, errors and sessions are all typed. The contract is written once, and code, bindings in every language, permissions and tooling follow from it. `cargo noxerve pack` refuses a component whose interfaces differ from the manifest.

**Session.** A connection between a client and a worker that has state of its own, declared as a WIT `resource`. Opening it is the resource's constructor, whose arguments say who connects and why; the service may refuse. Its methods are the calls, and dropping the handle closes it.

**Peer call.** A call from a worker to another member of its group: a named one (`peer.call` in the WIT, `Worker::call` in the runtime library), the one responsible for a key (`peer.call-key`, `Worker::call_key`), any one (`peer.call-any`, `Worker::call_any`), or all of them (`peer.broadcast`, `Worker::broadcast`).

**Load-aware routing.** How the runtime library picks the worker that runs one call, from what the caller observes itself: its own calls in flight to each worker and a peak-EWMA latency (one that jumps to a slow answer at once and comes down slowly). A call with a key goes to the first worker placement ranks for it, or the next in rank when that one is overloaded (**bounded loads**); a call that any worker may answer goes to the cheaper of two workers drawn at random, with the caller's own worker as a third candidate (**two choices**). There is no balancer: each caller balances its own calls, and the choice decides which worker runs a call, never how many. See [placement.md](placement.md#choosing-by-load).

**NoxDataType.** A value that may contain **callables**. A callable is a function of some worker that can be passed around as data and invoked from anywhere; it always runs on the worker that created it. See [datatype.md](datatype.md).

**Dynamic call.** Calling any service of the deployment by name with NoxDataType values (`dynamic.call`, `dynamic.session`), after reading what it exports (`dynamic.describe`, a **service description**: its functions with their types and laws). For shells, gateways and AI tools that cannot know every interface at build time, in kernel mode only. The runtime library chooses the worker, and the callee's law decides whether a call is sent again. Typed imports are the normal way.

## State and agreement

**State.** A replicated object a service declares (under `[state.<name>]` in a manifest, or with the runtime library's builder) and opens by name. Its `kind` (`map`, `register`, `log`, `hold`, `blob`, later `counter`, `set`, `queue`) picks the weakest coordination that is correct for it. Values may contain callables. See [replication.md](replication.md).

**Blob.** An immutable byte string kept in a declared `blob` object: a file, a snapshot, media, an encrypted value. It is cut into chunks of 1 MiB; its **manifest** lists the hash of every chunk, and its id is the hash of the manifest, so every byte read is checked against the id. A blob is kept on its replica set while a **holder**, whatever references it, pins it, and removed after a grace period once none does. See [replication.md](replication.md#blob-coordination-free).

**Watch.** A stream of the changes to part of a state object, such as the keys of a `map` under a prefix. A watch is a read-only replica of that part: it keeps its own copy, a replica of the state chosen by the runtime library serves it, and it reports only what changed its copy, so a change delivered twice is reported once. Removals arrive as events. See [replication.md](replication.md#watching-state).

**Cursor.** Where a watch resumes. It names writes, never a position on one replica, so any replica can serve it, and a program may store it and resume after a restart. A cursor never goes back; the values a watch reports may be overwritten or removed.

**Coordination ladder.** The four forms of agreement, weakest first: computed, coordination-free (CRDTs), leaderless quorum, leaderless consensus. The protocol always uses the weakest that is correct. See [zero-center.md](zero-center.md).

**Incarnation.** A number that names one start of a worker's process: one more than the last start's, kept in the data directory, or drawn at random without one. Tags, request ids and hold rounds carry it, so nothing a worker sent before a restart is taken for something it sends after. It is not the incarnation that gossip membership uses to refute suspicion. See [protocol.md](protocol.md#25-incarnation).

**Lamport counter.** A worker's counter for the writes it makes: one more at each write, and never below the largest counter it has merged. A `map` entry's tag is (counter, writer, incarnation), so a write made after seeing another always wins over it, whatever the clocks say.

**Epoch counter.** A counter kept by a quorum of replicas, whose values are epochs (number, maker, incarnation): it can be read, incremented and advanced by compare-and-set, increments are unique and ordered in real time, and a replica that lost its state recovers before it answers. Each `register` key has one, and its number fences the key's operations. A runtime primitive, [R10](foundations.md#r10-epoch-counter).

**Epoch of a hold.** The epoch that a grant of a hold names, larger for every grant, carried as the stamp `(epoch, 0)`. A fenced resource refuses a request with an older epoch than one it has seen. In code, a `Stamp`, which the hold API calls a `Token`. See [zero-center.md](zero-center.md#rules-that-follow).

## Permissions

**Capability.** Something a hosted service is allowed to do, declared in its manifest and granted by its host. Calling another service is declared by importing its interface; files only in the fixed spaces declared under `[storage]` (`/data`, `/cache`, read-only `/assets`); reaching outside destinations and starting processes are `[capabilities]`. Reaching across services by name is kernel mode, not a capability. Everything undeclared is denied. A native worker is not sandboxed: it has what its operating-system process has.

**User** (planned). A person or account. Users are managed by an identity service. The **root** user may install packages, change the deployment and have kernel mode granted to services; normal users act within their permissions. Root is a user and kernel mode is a mode of a hosted service, as in Linux, where processes run by root still run in user mode.

**Kernel mode.** A mode a host grants to the WebAssembly services it trusts, such as a service manager or a shell: the host links the kernel world's platform interfaces (`dynamic` and `manage`; later `process`, `introspect` and others; see [architecture.md](architecture.md#kernel-world-kernel-worker)) into their components, and into no others. The package asks for it with `[service] mode = "kernel"`; the host program grants it. The runtime library provides the mechanism, standard WIT interfaces and a linker that offers them only to granted components; the host decides which services get it. Every other hosted service runs in **user mode**. Kernel mode is a set of granted interfaces, not a process: kernel-mode services are ordinary distributed packages.

## Building blocks

**Runtime primitive.** An algebraic object that the protocol and the runtime library are built from, stated with its laws, each law checked by a property test: merge, reduction, stamp order, quorum system, placement, fan-out tree, scoped composition, effect keys, epoch counter, and later agreed sequence. Runtime primitives are for implementers of the protocol and the runtime library; services never use them directly. See [foundations.md](foundations.md).

**Service primitive.** A building block that the SDK and the platform interfaces give services: call, stream, event, peer call, scope, gather, reduce and scan, shared state, choice, hold, lock and queue, fenced effects, workers. Each is built only from runtime primitives, asks the service for the laws it relies on, and refuses code that would break a service rule. Kernel interfaces such as `process` are service primitives that only kernel-mode services may import. See [primitives.md](primitives.md).

**Pattern.** A composition of service primitives, such as a pool or a room. It adds no mechanism; the SDK offers common patterns, and a service can compose its own.

**Law.** An equation an operation satisfies for all inputs, such as associative, commutative, idempotent or read-only. Each law a service declares lets the runtime library change how the operation runs (split, reorder, repeat, run at once) without changing its result; a declared law that is false is a bug in the service. See [foundations.md](foundations.md#laws-and-the-freedoms-they-license).

**Base services** (planned). Services that other services build on: distributed files, a database, logging, identity and permissions, monitoring, HTTP. They are ordinary services, each in its own repository, and NoXerve depends on none of them.
