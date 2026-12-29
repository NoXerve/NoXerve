# Concepts

Terms, boundaries, versions and owners are defined in [model.md](model.md).

This is the glossary. Every concept NoXerve uses is a defined mathematical object, or is built from defined ones, with its laws; a term that cannot be defined this way is not used. Each object has exactly one term, and each term below has one meaning, which the other documents use only in that meaning. Each entry says it in one plain sentence and links to its formal definition in the [ontology](foundations.md#ontology), or to the document that owns it. The entries follow the ontology's order.

## What NoXerve is

**Protocol.** What workers and clients say to each other, specified in [protocol.md](protocol.md), with the platform interfaces in [WIT](../wit/noxerve.wit) and test vectors in `spec/vectors/`; anything that follows it can take part, in any language.

**NoXerve.** The protocol and the WebAssembly library that implements it, never the host. Each service links the library like a shared library, and it is never a process: every worker runs its own copy, and nothing of NoXerve runs per node or on its own. It holds the protocol's logic (membership, holds, replication, placement, routing) and what services once carried themselves (calls, retries, deadlines, encoding, state caching); a node compiles it once and keeps the compiled code as a file, and it updates through signed packages. Today its logic is the Rust code of `noxerve-runtime` and the crates it builds on ([model.md](model.md#one-meaning-per-word), [roadmap.md](roadmap.md#the-move-to-the-webassembly-library)).

**Host.** The thin part of machine code inside a process: wasmtime, plus the network (QUIC and TLS), files, the clock and secret keys, which it gives NoXerve through its imports; it holds no policy and is exactly what implements the `noxerve:host` world (crate `noxerve-host`, planned) ([model.md](model.md#one-meaning-per-word)).

**Virtual machine.** wasmtime, inside the host: it compiles NoXerve and every service to machine code, caches the result as a file, and runs each worker in a WebAssembly VM instance of its own ([architecture.md](architecture.md#noxerve-and-the-host)).

**Store.** The virtual machine's container for one worker's WebAssembly VM instance, with its own memory and limits; workers share nothing but files, the compiled code in the code cache among them ([decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library), rule S2).

**Host interface.** The WIT imports that NoXerve takes from the host, through which NoXerve gets everything the host gives, the outer wall below its handles, batched so that one crossing carries many events or actions ([platform.md](platform.md#what-crosses-the-host-interface)).

**Trust domain.** The services whose workers a program runs in one operating-system process. Grouping is NoxSystem's policy, never a package's: by default one process per service, many of its workers on many threads, and NoxSystem may choose otherwise; NoXerve works the same under each grouping ([security.md](security.md#process-groupings-the-programs-policy)).

**Program.** A process that embeds NoXerve, the WebAssembly VM and the host; NoxSystem's node program is one, and any app can be another ([model.md](model.md#one-meaning-per-word)).

**WebAssembly-or-host rule.** Everything is WebAssembly unless it cannot be (H1), it calls the operating system (H2), it is the root of trust (H3), or a CI benchmark shows a measured need for a hardware primitive (H4); everything inside WebAssembly is deterministic (D1), untrusted input is parsed only inside it (S1), components share nothing (S2), NoXerve's state lives in one place (M1), what changes often lives in WebAssembly (U1), and crossings between NoXerve and the host are batched (C1) (rule W1 and the rest in [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)).

**API level.** A version of the platform's WIT package: level L is `noxerve:platform@1.L.0`, and each item carries the level it came in; a service declares `[service] min-level`, the oldest level it runs at, and `target-level`, the level it was built and tested for (today's WIT is `noxerve:platform@0.1.0`, level 1) ([roadmap.md](roadmap.md#versions-and-levels)).

**Group level** (planned). The one API level a service's group runs at, between its `min-level` and `target-level`, held in the group's serving record and raised by a fenced write once every node that hosts the group serves it, so that every worker gives the same answer at one epoch ([roadmap.md](roadmap.md#versions-and-levels)).

**Live swap** (planned). Replacing the NoXerve linked into a running worker with a new release, its state carried across ([updates.md](updates.md)).

**Rolling restart of workers** (planned). How a NoXerve release reaches a group: its workers restart one after another on the new release, from their durable state and their peers, with nothing carried across, by the same cutover as a service update ([updates.md](updates.md)).

## What the properties mean

The README names four properties. Each is a precise guarantee with conditions, not a slogan.

**Fully distributed.** Every worker of a group runs the same code and holds the same role. Placement spreads calls and state over the workers, and any worker can serve any call. A service whose workers are on three or more nodes, with state at its default of three replicas, keeps serving when any one worker, node or link fails, and loses no state that had reached a second replica. The guarantee does not cover:

- a group smaller than that: one worker, workers all on one node, or `replicas = 1`;
- one switch or power feed under every node: replicas are spread over the clusters of the hierarchy only when it has several, which is planned;
- a bug in code that every worker runs;
- something that exists once, such as a device attached to one node, or a program that reaches the group only through its own node's worker.

**Enforced by:** the end-to-end tests of the examples, in which a killed worker leaves every view while the others keep serving, and the [challenge suite](../examples/challenges/README.md), under crashes, restarts and partitions. **Not yet enforced:** replicas spread over the clusters of the hierarchy (see the [hardening list](security.md#hardening-list)).

**Zero center.** No worker, process or address is special: there is no master, coordinator, registry, leader or name service. Any worker can start a group and any worker can admit others. A worker joins through the addresses it is given, so it is given several. **Enforced by:** the protocol, which has no role for a single process and lets a newcomer join through any worker ([protocol.md, section 9.7](protocol.md#97-admission-and-joining)), and the quorum laws of [R4](foundations.md#r4-quorum-system).

**Logical time.** Physical time never decides correctness. Order, uniqueness and authority come from counters: Lamport counters, epochs and incarnations. A process's clock only paces its own loop and is never compared with another process's. `map` and `log` entries are ordered by Lamport counters, a register's fencing epoch comes from an epoch counter that every worker shares, a hold's authority is its epoch, held until a newer epoch supersedes it, and a worker's starts are told apart by its incarnation, not by a clock. Membership counts rounds of each worker's own loop and fresh heartbeats of the others, and the fan-out relay, the blob store and watches count ticks, answers and heartbeats. Blob collection still waits a grace period counted in ticks; moving it to counters is under way ([roadmap](roadmap.md)). **Enforced by:** the [time lint](decisions.md#the-time-lint) and the determinism law of state machines. **Not yet enforced:** in the rest of today's Rust code (`noxerve-runtime`), where timers still bound some waits (see the [hardening list](security.md#hardening-list)).

**No planned downtime.** Installing, updating, restarting and scaling a service never stop it from serving. Unplanned failures are survived up to the limits in [updates.md](updates.md#the-goal): coordination-free state needs one live worker, quorum state a majority. **Not yet enforced:** majority cutover, and its test on the simulator, are planned (see the [hardening list](security.md#hardening-list)).

## Processes and cost

**Process.** One participant that speaks the protocol, either a worker or a client, with its own state and steps; a process in the sense of the ontology, not an operating-system process, since the workers on a node are sandboxed components in one host ([definition](foundations.md#1-processes-and-cost)).

**Cost.** What sending a message from one process to another costs, the same in both directions, and zero exactly between processes on the same machine; correctness reads it only from an agreed snapshot, so it can decide speed but never safety ([definition](foundations.md#1-processes-and-cost)).

## The hierarchy

**Hierarchy.** The tree of clusters that the cost defines, with the cheapest groupings of processes at the bottom and everything one operator runs at the top ([definition](foundations.md#2-the-hierarchy-clusters-and-nodes)).

**Cluster.** A set of processes that are all within some cost of each other, such that any two clusters are either nested or apart ([definition](foundations.md#2-the-hierarchy-clusters-and-nodes)).

**Root cluster.** The cluster of every process one operator runs ([definition](foundations.md#2-the-hierarchy-clusters-and-nodes)).

**Node.** One machine, with one operating system and one shared file tree; in the ontology, the cluster of the processes on that machine, of height 0. Nothing of NoXerve runs per node, and no node is special ([model.md](model.md#one-meaning-per-word), [definition](foundations.md#2-the-hierarchy-clusters-and-nodes)).

**Profile.** What a node offers, stated by the host on it (planned): its relative capacity (**weight**), the cluster it belongs to, its **features** such as a GPU, and its **amounts** such as RAM ([placement.md](placement.md#4-profiles-needs-weights-and-clusters)).

## Scopes

**Scope.** The cluster around a caller that an operation is limited to, chosen by how far it may reach; every caller inside the same scope sees the same one (computed by select in the placement crate; today every operation of NoXerve's Rust code acts on the whole group) ([definition](foundations.md#3-scopes)).

**Home.** The cluster of a given radius that a key ranks first, the same for every caller, where state or a hold anchored to the key gathers its replicas or voters ([definition](foundations.md#3-scopes)).

## Groups, workers and clients

**Group.** All the workers of one service, with the same package digest or build, that have admitted and joined each other; membership, holds and replication live here, and a group has no leader and no fixed worker ([model.md](model.md#one-meaning-per-word), [definition](foundations.md#4-groups-workers-and-clients)).

**Worker.** One running copy of a service, in its own WebAssembly VM instance with NoXerve linked in, sharing nothing with any other worker but files; it takes part in its service's group with its own peer ID and view, and several workers of one service may run on one node ([model.md](model.md#one-meaning-per-word), [definition](foundations.md#4-groups-workers-and-clients)).

**Chimera.** All the workers on a set of nodes, each marked with the service it runs, so the groups of many services live side by side on the same nodes and share nothing else ([definition](foundations.md#4-groups-workers-and-clients)).

**Client.** NoXerve and the WebAssembly VM, calling workers and serving nothing: no membership and no state of its own. Every client language loads the same client component through a WebAssembly runtime of its own (planned); today's clients are the Rust client in `noxerve-runtime` and the Python client library ([model.md](model.md#one-meaning-per-word), [roadmap.md](roadmap.md#the-move-to-the-webassembly-library)).

**Local client.** A program outside WebAssembly on the same node that reaches NoXerve through the host's Unix socket, whose user, group and process id the host learns from the operating system, never from what it sends ([protocol.md](protocol.md#97-admission-and-joining)).

**Peer.** The process at the other end of a link ([definition](foundations.md#4-groups-workers-and-clients)).

**Peer key and peer ID.** The key pair every worker and client has, and the ID derived from its public key, which links prove; a peer key names a worker or a client, never a person ([protocol.md](protocol.md#2-identities)).

**Worker id.** The 64-bit number derived from a worker's peer ID, by which views and placement name it (`WorkerId` in code) ([protocol.md](protocol.md#24-worker-id)).

**Service.** A signed `.nox` package: its code, a thin WebAssembly component, plus its declarations, identified by a reverse-DNS id such as `org.noxerve.file`. It holds only its own logic and reaches NoXerve through the SDK, at the API level it declares; a `.nox` never contains NoXerve ([model.md](model.md#one-meaning-per-word)).

**Service manager.** A service built on NoXerve, not part of it, that installs, places, starts, stops and updates other services on the nodes of a root cluster; NoxSystem is one, with the daemon `noxsysd` and the command `noxsys` ([architecture.md](architecture.md#starting-services-the-service-managers-job)).

**Deployment** (planned). One user's record of the installations, grants, machine accounts and allotments it runs, signed by that user and moved forward by epochs of its own, which the service manager keeps and applies; no user's change waits for another's ([users.md](users.md#deployments-one-per-user)).

**Cluster record** (planned). The administrators' record beside the users' deployments, one signed entry per account, per account's keys, per node and per shared service, the identity service among them, one for the platform with its floor, and one for the roles, each with epochs of its own; a change that reaches beyond its compartment needs k of n owners or the account's signature, or, for a kernel interface, a package whose trusted publisher's signature names it; it bounds what each user's deployment may run ([users.md](users.md#the-cluster-record)).

**Shell.** A client for people, which calls any service by name and shows the results; NoxShell (`noxshell`) is one.

## Counters, epochs, incarnations and tags

**Counter.** A number that only grows with the events it counts, and is only ever compared with another value of the same counter, never with a clock ([definition](foundations.md#5-counters-epochs-incarnations-and-tags)).

**Lamport counter.** A worker's counter for its writes, one more at each write and never below the largest it has merged, so a write made after seeing another always wins over it ([definition](foundations.md#5-counters-epochs-incarnations-and-tags)).

**Incarnation.** The number that names one start of a worker, a count of its starts and a random draw, so nothing sent before a restart is taken for something sent after it ([definition](foundations.md#5-counters-epochs-incarnations-and-tags)).

**Epoch.** A value of a counter that orders authority, so that whoever holds a larger epoch supersedes whoever holds a smaller one ([definition](foundations.md#5-counters-epochs-incarnations-and-tags)).

**Epoch counter.** A counter kept by a quorum of replicas that every worker shares, whose increments are unique and ordered in real time ([R10](foundations.md#r10-epoch-counter)).

**Tag.** The ordered name of one write, unique to it, by which replicas pick the winner without asking each other ([definition](foundations.md#5-counters-epochs-incarnations-and-tags)).

**Premise.** The tag of the register value a `map` write was made from; a key's writes are ordered by premise before their tags, so the map keeps the register's order ([definition](foundations.md#mixing-rungs)).

**Stamp.** The part of a tag made of an epoch and a sequence number (`Stamp` in code) ([definition](foundations.md#5-counters-epochs-incarnations-and-tags)).

**Version vector.** One counter per writer, compared and merged writer by writer ([definition](foundations.md#5-counters-epochs-incarnations-and-tags)).

## Membership and views

**Membership.** What a group knows about its workers, one record per worker, merged by keeping the newer record, and spread by gossip ([definition](foundations.md#6-membership-and-views)).

**View.** The set of workers one worker currently counts as in its group, together with its view epoch ([definition](foundations.md#6-membership-and-views)).

**Agreed view** (planned). A view whose epoch comes from an epoch counter, so that every worker that holds the epoch holds the same set of workers ([definition](foundations.md#6-membership-and-views)).

**View epoch.** The count of one worker's own view changes, which never leaves that worker; two workers compare views by their digest instead ([definition](foundations.md#6-membership-and-views)).

**Digest.** A short summary of a state, equal for equal states, by which two processes compare what they hold without sending it ([definition](foundations.md#6-membership-and-views)).

**Admission.** A process's own decision, made by its program, about every process that opens a link to it, from that process's peer ID, the credential it presents and its detail ([definition](foundations.md#13-links-admission-and-permissions)).

**Joining.** How a newcomer enters a group: it asks workers at the addresses it was given, several at once, until one admits it and answers with its worker id, its view and the group's seed ([protocol.md](protocol.md#97-admission-and-joining)).

**Founding.** What a worker does when nobody can admit it, because every worker it waits for is joining itself: it fails, waits, or starts a group ([foundations.md, section 13](foundations.md#13-links-admission-and-permissions)).

**Event.** What a worker learns about its group: a worker joined, updated its addresses or detail, or left; the view changed ([architecture.md](architecture.md#what-noxerve-does-for-a-worker)).

## Keys and rankings

**Key.** The bytes a call or a piece of state is placed by ([definition](foundations.md#7-keys-and-rankings)).

**Ranking.** The order of a set of workers for a key, computed by every worker alike, such that leaving workers out never changes the order of the others ([definition](foundations.md#7-keys-and-rankings)).

**Placement.** The first workers of a key's ranking, which every worker computes without a message ([R5](foundations.md#r5-placement)).

**Select.** A cut of a key's ranking at a scope by a count: the first n workers, an **exact share** (a fixed fraction of the workers in scope), or a **sampled share** (each worker in by its own score, with a chance set by the share and its weight, and no view needed) ([R5](foundations.md#r5-placement)).

**Seed, salt and domain.** The group's random seed, the salt derived from it, and the domain that keeps unrelated uses of keys apart, which together make a ranking ([definition](foundations.md#7-keys-and-rankings)).

**Shard.** The keys that one worker ranks first for ([definition](foundations.md#7-keys-and-rankings)).

**Needs.** What a node must offer to run a service's workers, declared under `[needs]` as features and amounts, never naming a node ([placement.md](placement.md#4-profiles-needs-weights-and-clusters)).

**Per-node service.** A service with one worker on every node whose profile meets its needs, declared with `[workers] placement = "per-node"`, for what cannot be distributed: a GPU, a disk, a device ([architecture.md](architecture.md#distributed-protocol-local-edges)).

**Load-aware routing.** How a caller picks the worker for one call from what it observes itself: the first in a key's ranking unless that one is overloaded (**bounded loads**), or the cheaper of two drawn for the call when any worker will do (**two choices**) ([R5](foundations.md#r5-placement)).

**Scaling** (planned). NoXerve keeps a service between `[workers] min` and `max`, starting and stopping workers by a computed choice over the view and load ([architecture.md](architecture.md#scaling-and-spawning-planned)).

**Spawn** (planned). A service asks for more of its own workers by count, never by place, through the platform interface `workers` ([architecture.md](architecture.md#scaling-and-spawning-planned)).

## Replica sets and quorum systems

**Replica set.** The workers that keep the copies of one key's state: the first ones of its ranking, among the view for a `map`, and for a `register` among every worker this worker has seen, which only grows, pinned when the key is first used. In NoXerve a `map` key's replica set takes its writes first and answers its reads, and every worker also keeps a full copy of each `map` ([definition](foundations.md#8-replica-sets-and-quorum-systems)).

**Stem set.** The one agreed set of workers that a group takes the first replicas of every key and the first voters of every hold from; it starts as the worker that founded the group (planned) ([definition](foundations.md#8-replica-sets-and-quorum-systems)).

**Quorum system.** The choice of which subsets of a replica set may answer for it, such that any two that must agree share a replica ([R4](foundations.md#r4-quorum-system)).

## State

**Keyed state.** Values under keys that a service declares and opens by name, either `merge`, where any replica accepts a write and copies merge, or `linearizable`, where a read always sees the latest write (planned as one declaration; today the kinds `map` and `register`) ([definition](foundations.md#9-state)).

**State kind.** What a declared state object is: keyed state, `log`, `blob`, and later `counter`, `set` and `queue`, each on the cheapest rung that is correct for it ([replication.md](replication.md)).

**Merge.** Combining two copies of a state into the least state that contains both, which gives the same result in any order, grouping or repetition ([R1](foundations.md#r1-merge)).

**Reconciliation of copies.** Two copies of a state compare digests of ranges of their names and take what differs in pieces, so the cost follows what differs, not the size of the state; built as a runtime primitive, and not yet used by NoXerve, whose maps compare 64 buckets ([R14](foundations.md#r14-reconciliation)).

**Blob.** An immutable byte string kept in a declared `blob` object, cut into chunks, listed by its **chunk list**, and named by the hash of that list ([replication.md](replication.md#blob-coordination-free)).

**Pinner.** Whatever references a blob and keeps it by a root of its own, such as a pin, a snapshot or an installation's content, so the blob is kept while any root reaches it ([replication.md](replication.md#blob-coordination-free), [users.md](users.md#shared-stored-data)).

**Watch.** A read-only copy of part of a state object, which reports what changes it, so a change delivered twice is reported once ([definition](foundations.md#9-state)).

**Cursor.** Where a watch resumes, which names writes, never a position on one replica, and never goes back ([definition](foundations.md#9-state)).

**Rows.** What a state holds, one by one: the present keys of a `map` with their values, the entries of a `log` ([definition](foundations.md#9-state)).

**Z-set.** A change of rows: each row with an integer weight, +1 for an insert and −1 for a removal, so an overwrite is the old value out and the new one in ([R12](foundations.md#r12-change-group)).

**Edge.** Where a delta of state becomes the change it makes to the rows, computed against the state it is joined into, so a delta that arrives twice changes nothing the second time ([R12](foundations.md#r12-change-group)).

**Query.** A computation over state whose result is kept up to date from changes. It is labelled **monotone** when its result only grows and is kept by joining changes, which may arrive any number of times and need no coordination, or **linear** when its result is a sum of signed changes, such as a count, each taken once ([R13](foundations.md#r13-query)).

**Operator.** A query whose result for two inputs together is the combination of its results for each: a monotone operator commutes with joins, a linear one distributes over sums. Filters, images, folds and groups are operators; a join and the edge are not ([R13](foundations.md#r13-query)).

**Derived state.** The result of a query, kept up to date from the changes of its input. **Partitioned derived state** keeps it per **block** of the input's keys and combines the blocks ([R13](foundations.md#r13-query)).

**Contribution.** A block's partial linear result, stamped by the epoch of the hold under which a worker keeps the block and the number of changes that worker took, so that the newest partial of each block wins whatever order they arrive in ([R13](foundations.md#r13-query)).

## Holds and fences

**Hold.** The right of one worker at a time to act, named by an epoch, which lasts until a newer epoch exists; the state kind `hold` ([definition](foundations.md#10-holds-and-fences)).

**Holder.** The worker an epoch of a hold names ([definition](foundations.md#10-holds-and-fences)).

**Certificate.** The signed votes of a quorum of a hold's voters for one epoch and one holder, which anyone who knows the voters' keys checks from them alone; certificates of replicated writes are planned ([definition](foundations.md#10-holds-and-fences)).

**Fence.** A sink's record of the largest epoch and the effect ids it has taken, by which it refuses a former holder's late effects and takes each effect once; a certified fence takes an epoch only with a valid certificate from the voters it pinned ([definition](foundations.md#10-holds-and-fences)).

**Effect key.** The value that names one effect, such as an order id, so that the receiver takes it once and the call may be retried ([R8](foundations.md#r8-effect-keys)).

**Effect record.** What NoXerve on the callee's node keeps for one effect key: the arguments that claimed it, the call trees that used it, and the claim of the run or its outcome. Records are collected by counted calls, never by time ([R8](foundations.md#r8-effect-keys)).

**Root and mark.** A root is a call that begins a call tree on a worker, numbered among that start's roots; the mark is the number of its oldest root still open. Every call carries its root and its root's mark, and a root below its mark is closed: no copy of its calls will be sent again ([R8](foundations.md#r8-effect-keys)).

**Request id.** The id of one call, the same for every attempt and copy of it: a root's derives from the root, and a call made while another runs derives from its parent's id, its function and its arguments ([R5](foundations.md#r5-placement)).

**Draw.** A random number as a function of the group's seed and the position of the computation that draws it (a call's request id, a worker's loop or a message), a purpose and a counter, so it never depends on what else was drawn first ([R5](foundations.md#r5-placement)).

## Calls

**Call.** A request to a service's function, with a target and a reply ([definition](foundations.md#11-calls)).

**Target.** Which workers a call goes to: a named worker, the worker for a key, any worker chosen by load, or all of them (planned as one call; today `call`, `call_key`, `call_any` and `broadcast`) ([definition](foundations.md#11-calls)).

**Reply.** What a call returns: one value, none, or a stream ([definition](foundations.md#11-calls)).

**Task group.** Several calls or tasks that run at once and end by one deadline, none of which outlives the group (planned; today the SDK's `scope`) ([R7](foundations.md#r7-task-groups-partly-planned)).

**Gather.** The results of several calls, which arrive in any order, and how many of them a caller waits for ([definition](foundations.md#11-calls)).

**Reduction.** Combining many parts into one result with a combiner whose laws allow the order the parts come in ([R2](foundations.md#r2-reduction-planned)).

**Law.** What running a function twice does, `read-only`, `idempotent` or `once`, or an equation a combiner or a state satisfies; each law lets NoXerve change how an operation runs without changing its result ([definition](foundations.md#11-calls)).

**Link.** A connection between two processes, QUIC with mutual TLS between nodes or a Unix socket to a program on the same node, with nothing between the two; how the workers of one node share the links to another node is open ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)) ([definition](foundations.md#13-links-admission-and-permissions)).

**Relay.** A worker that passes the bytes of an encrypted session between two workers of its group that share no link, seeing neither its content nor its keys ([definition](foundations.md#13-links-admission-and-permissions)).

**Interface.** A service's API, declared in its own WIT package and listed in its manifest under `[interfaces]` ([definition](foundations.md#14-packages-interfaces-and-values)).

**Session.** A connection between a client and a worker with state of its own, declared as a WIT `resource` ([definition](foundations.md#14-packages-interfaces-and-values)).

**NoxDataType.** A value that may contain callables ([definition](foundations.md#14-packages-interfaces-and-values)).

**Callable.** A function of some worker passed around as a value, which any process that holds it can call and which always runs on the worker that created it ([definition](foundations.md#14-packages-interfaces-and-values)).

**Pattern.** A composition of service primitives, such as a pool or a room, which adds no mechanism ([primitives.md](primitives.md#patterns)).

## Agreement

**Coordination ladder.** The four ways workers can agree, cheapest first: computed, coordination-free, leaderless quorum and leaderless consensus; each operation uses the cheapest that is correct ([definition](foundations.md#12-agreement)).

**Rung.** One step of the coordination ladder ([definition](foundations.md#12-agreement)).

**A computed answer is only as agreed as its inputs.** Workers that compute from the same inputs get the same answer, and workers whose inputs differ may not ([definition](foundations.md#12-agreement)).

## Permissions

**Handle.** How a worker uses anything, a service's interface, a session, a callable, a state object, a hold or an installed content package (planned). It names its kind, its target, its rights, the account it acts for, or the cluster, the epoch it was issued at, its **possessor**, the group and account that may use it, and its chain id, and holding it is the permission to use it, with no ambient authority; the mechanism is called object capabilities. Callables, sessions and the SDK's typed handles to state are built; handles of the other kinds, and handles that cross to other groups, are planned. The host's imports, the outer wall below handles, are not handles ([definition](foundations.md#13-links-admission-and-permissions), [handles.md](handles.md)).

**A worker's handles.** The set of handles one worker holds, written H(w). It grows only when the worker issues a handle to its own service's object, receives one in a call, is granted one by the host at start, or is given one by the worker that started it (planned; [definition](foundations.md#13-links-admission-and-permissions)).

**Floor.** The lowest value still accepted, of a counter that only grows, so that raising it refuses everything below it at once, with no clock. A target of a handle has one floor (planned), and a trust set keeps a credential floor for each subject ([protocol.md, section 14.10](protocol.md#1410-floors)). A replica's floor in a log's compaction ([replication.md](replication.md)) is the same idea seen from the writer, since the replica appends nothing more with a counter at or below it ([definition](foundations.md#13-links-admission-and-permissions)).

**Owning service.** The one service whose code keeps an object; other services use the object only through handles. It differs from the owner of a mechanism, the part of NoXerve or the host that [model.md](model.md) names for it, and from the owners who hold the root cluster's owner key (planned).

**Kernel mode.** A mode a host grants to the WebAssembly services it trusts, such as a service manager or a shell, by linking the kernel interfaces into their components; every other service runs in **user mode** ([definition](foundations.md#13-links-admission-and-permissions)).

**User** (planned). A person, with an identity, who runs services in a deployment of their own and owns their data; users and machine accounts are the accounts that handles act for, no user is root, and installing, changing a deployment or granting kernel mode is each user's for their own installations, within what the administrators allow them ([users.md](users.md#who-acts)).

**Caller credential.** A signed credential that says who a caller is, a user, a machine, an AI tool or a worker, and narrows what it may do; any bearer can narrow it and none can widen it. It proves the account a call acts for, and the callee's access list then issues the caller's interface handle ([definition](foundations.md#13-links-admission-and-permissions), [handles.md](handles.md#interface-handles-and-caller-credentials)).

**Trust set.** The issuer keys, revocations, revocation epoch and floors a root cluster's processes check credentials and packages against, with no clock ([definition](foundations.md#13-links-admission-and-permissions)).

**Floor.** The least subject epoch a trust set accepts in one subject's credentials. The issuer raises a subject's counter on every change of its account, and the trust set, which a quorum of the trust roots changes, raises the floor with it. That revokes every credential of that subject issued before, and no other subject's ([definition](foundations.md#13-links-admission-and-permissions)).

## Faults

**Crash.** A process stops and takes no further step ([definition](foundations.md#15-faults)).

**Crash-recovery.** A process stops and starts again from its durable state under a new incarnation; with **amnesia** it has lost part or all of that state, and counts as faulty until it has recovered from a quorum ([definition](foundations.md#15-faults)).

**Byzantine.** A process that may do anything at all except forge another process's signature; NoXerve detects and evicts such a worker by the proofs it signs, and masks it only for state a service declares `byzantine` (planned) ([definition](foundations.md#15-faults)).

**Fault bound.** How many replicas of one key's replica set may be faulty at once while the key keeps its laws: fewer than half under crash faults, fewer than a third under `byzantine`; there is no bound for the root cluster as a whole ([definition](foundations.md#15-faults)).

**Statement.** A replicated write, a quorum answer or a vote, signed by the process that makes it (planned) ([definition](foundations.md#15-faults)).

**Proof.** Two statements signed by one key that no correct process signs together, such as two votes for two holders of one epoch; it convicts the key's owner, and any process checks it from the key alone, without trusting whoever passes it on ([definition](foundations.md#15-faults)).

**Eviction.** The removal of a worker's key from the trust set on a proof, by raising the root cluster's trust epoch, which also revokes its credentials and drops it from every agreed view (planned) ([definition](foundations.md#15-faults)).

**Fault model.** The pair of an object's quorum system and how many of its replicas may lie: none by default, where liars are detected afterwards, and up to f under `byzantine` ([definition](foundations.md#15-faults)).

**Trust root.** An issuer, publisher or revocation key, the only thing every process of a root cluster trusts: a threshold key that any k of its n key holders sign with, or a single key ([definition](foundations.md#15-faults)).

**Threshold key.** A key whose secret exists only as n shares, one for each key holder, of which any k sign together and fewer than k cannot; its signatures are ordinary Ed25519 signatures, and its key record states k and n ([definition](protocol.md#810-threshold-keys)).

**Evolution.** The preorder on versions of a service in which a later version accepts every call of an earlier one, gives only results its callers read, keeps its laws and reads its state; a change is same, compatible or breaking, and needs a version step to match ([definition](foundations.md#14-packages-interfaces-and-values)).

## Behaviours of the whole

What all the workers do together and none does alone. These four names describe the system; code, commands and messages name the mechanism instead.

**Differentiation.** Workers that run the same code take different roles, each decided only by who the worker is and which workers it sees; the mechanism is placement ([definition](foundations.md#17-behaviours-of-the-whole)).

**Homeostasis.** The system returns by itself to what was declared, and then changes nothing until something disturbs it; the mechanism is reconciliation of each deployment ([definition](foundations.md#17-behaviours-of-the-whole)).

**Reconciliation of each deployment** (planned). The service manager's workers that hold a deployment, a user's or the cluster record's, compare its installations with the workers that run, compute where each runs, and the service manager's worker on each node chosen starts or stops its own; each record is reconciled on its own, and no node holds them all ([definition](foundations.md#17-behaviours-of-the-whole)).

**Regeneration.** A replica that lost its state gets back every completed write from a quorum of the others before it answers again; the mechanism is recovery ([definition](foundations.md#17-behaviours-of-the-whole)).

**Immune response.** A worker that signed two statements that contradict each other is removed on that proof, and a correct worker never is; the mechanism is eviction, which is planned beyond holds ([definition](foundations.md#17-behaviours-of-the-whole)).

## Accounts and shares

Planned, in [users.md](users.md).

**Account.** A user or a machine account, the one term for whoever a credential or a handle acts for; in a caller credential it is the subject, and an account id is fixed by its first key ([definition](foundations.md#18-accounts-compartments-and-credits)).

**Machine account.** A program, such as a build pipeline, that acts as a delegated sub-account of its parent user, or of the cluster, in its parent's compartment, with rights narrowed from its parent's and a weight inside its parent's; an installation's own work acts for its owning account, not for a machine account ([users.md](users.md#who-acts)).

**Calling account and originating account.** The calling account is the account the handle a call presents acts for, which alone decides the call's authority, who pays and how what it keeps is keyed; the originating account is set, at each hop where the calling account changes, to the calling account checked on the call being served, and only splits the calling account's fair share ([users.md](users.md#who-a-call-acts-for-and-who-pays)).

**Account key.** The key an account signs its decisions with, its deployment's epochs and its consents among them; only the current key adds the next one, or k of n owners in a recovery ([users.md](users.md#what-an-administrator-cannot-do)).

**Owners.** The k of n people who hold shares of the root cluster's owner key, a threshold key in the trust set, who grant and revoke the administrator role, approve reads and erasures of a user's data and recover lost account keys, and act only together ([users.md](users.md#who-acts)).

**Administrator.** A user that the owners granted the role, revocably, who manages accounts, budgets and shared services and drains nodes through the cluster record, never changing where an account's data may go, signs each action with their own account key, and reads no user's data by holding the role ([users.md](users.md#who-acts)).

**Installation.** One entry of a deployment that runs one service for its owning account; its workers form one group, keyed by the compartment, the installation's name and the package digest ([users.md](users.md#the-owning-account)).

**Owning account.** The one account, or the cluster, that an object belongs to, pays for it and alone gives handles to it, recorded beside its owning service; state kept for a caller is owned by the calling account, and an object's compartment is its owning account's ([definition](foundations.md#18-accounts-compartments-and-credits)).

**Shared service.** An installation owned by the cluster, which the administrators publish in the cluster record and every account may call; what it keeps for each caller is that caller's, paid by the caller's carried credit ([users.md](users.md#calls-between-accounts)).

**Compartment.** Everything named under one user and their machine accounts, or under one of the reserved compartments `cluster` and `public`; every name is a pair of a compartment and a name inside it, so two compartments never share a name, and no cache or dedup of private data crosses one ([definition](foundations.md#18-accounts-compartments-and-credits)).

**Budget and allotment.** The bytes an account may make the cluster keep at once, its stored data and what other workers keep for it as a caller, set in its account entry, and the part of it the account's deployment gives each installation; worker memory and workers are bounded by a computed rule, not by credits ([users.md](users.md#budgets-and-allotments)).

**Credit.** A unit of a bounded total that the party keeping it may spend without asking anyone, which moves between parties by events and whose total is conserved; an installation's allotment is held as credits of bytes by its workers, each reserved on a quorum ahead of use so a death only loses credit, a call carries credits to pay for what it makes another worker keep, and every free goes back to the ledger that paid; room in a worker's queue is granted, not paid for ([R15](foundations.md#r15-credits-planned)).

**Kept resource.** Anything lasting that a call makes the serving worker keep for its caller, such as a session, a hold lent, a watch, a callable, a handle lent, or state kept for that caller; the caller pays for it, never the service ([users.md](users.md#the-caller-pays-for-what-it-makes-a-service-keep)).

**Carried credit.** The credit a call brings in its envelope, from the calling account's ledger, which the serving worker spends on what it keeps for that caller and which goes back to whoever paid when that ends; it is counted in bytes, NoXerve attaches what the callee may keep and passes it along a chain by itself while the calling account stays the same, never more than it received, and takes it from the installation's own allotment where the calling account changes, and a call that brings too little is refused at once with `insufficient-credit` ([users.md](users.md#the-caller-pays-for-what-it-makes-a-service-keep)).

**Fair share.** The part of a worker's service, and of its room for kept resources, that each party with work there gets, in proportion to its weight, nested by calling user, calling account, originating user and originating account, and counted in fuel by each worker on its own ([users.md](users.md#fair-shares)).

**Approval and consent.** A signature of k of n owners, or of the user themselves, that names an account's objects, the operations and the receiver, and lets one read of that user's data happen once its record is stored; its id is marked used, or withdrawn, once and forever in the account's consent register ([users.md](users.md#reading-a-users-data)).

**Audit log.** An account's append-only `log` of the administrators' changes, approvals, consents and accesses that concern it, which that account reads, chained by hash, never compacted, and declared `byzantine`; the cluster audit log holds the changes that concern no account ([users.md](users.md#audit)).

## Building blocks

**Runtime primitive.** An object of the ontology that the protocol and NoXerve are built from, stated with its laws, each checked by a property test; services never use one directly ([foundations.md](foundations.md#runtime-primitives)).

**Service primitive.** A building block that the SDK and the platform interfaces give services, built only from runtime primitives, which asks the service for the laws it relies on and refuses code that would break a service rule ([primitives.md](primitives.md)).

**Deterministic core.** The state machines of one worker, which the driver steps and which reach each other only through their outputs; NoXerve keeps one for each worker, deterministic as everything inside WebAssembly is (rule D1), and it is never a process or program of its own ([architecture.md](architecture.md#the-deterministic-core)).

**Base services** (planned). Ordinary services that other services build on, such as a database, logging, identity and monitoring, each in its own repository.

## Guarantees and their measures

**Kinds of guarantee.** Every guarantee is about correctness, what may and must happen, stated as invariants and temporal properties; about data, what combining values gives, stated as equations; or about adaptation, how fast and how steadily the whole follows a change, stated in membership rounds ([definition](foundations.md#correctness-data-and-adaptation)).

**Depth.** The number of modules of code between a service's call and the system call or frame it causes ([definition](foundations.md#depth-and-span)).

**Span.** The longest chain of steps that a call waits through, counted in messages, syncs and instructions ([definition](foundations.md#depth-and-span)).
