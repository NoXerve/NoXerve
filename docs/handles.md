# Handles

Terms, boundaries, versions and owners are defined in [model.md](model.md).

Status: planned. Some parts are built today and keep working as they do. They are callables and their export tables, sessions, caller credentials with attenuation and revocation by epoch, the access lists checked before a function runs, kernel mode, and the SDK's typed handles to state ([What exists today](#what-exists-today)). Everything else here is design.

Everything a worker uses, it uses through a **handle** it holds. A service's interface, a session or a callable, an object of one of the state kinds a service owns, a hold and an installed content package are each used only that way. A handle says what kind of thing it points to, and the kind's laws tell NoXerve how to distribute the thing. Holding a handle is the permission to use it, and nothing else is. There is no ambient authority, and no name grants anything. The mechanism has an established name, **object capabilities**, and this document is its design in NoXerve. The definitions are in the [ontology](foundations.md#13-links-admission-and-permissions), and the principle is [design principle 19](README.md#design-principles).

Accounts, compartments, owning accounts, grants between accounts, who a call acts for and who pays, budgets and credits, fair shares, administrators and owners, reads of a user's data, audit logs and what whoever runs a node can read are designed in [users.md](users.md). This document points to that design wherever the two meet and defines none of it again.

Two rules govern the design. A service's author writes business logic only, so handles never appear in what an author writes; the SDK holds and passes them. And NoXerve takes the complexity at a low cost, keeping only what the laws below make unavoidable.

## Decisions to confirm

Each item is **proposed, the owner confirms**.

1. **Interface handles come from the access lists, scoped to the compartment.** A service's `[access]` lists issue its interface handles to accounts of its owning compartment and to accounts that hold a grant of it; a shared service's lists issue them to every account. A call with no credential acts for no account and holds no handle, and may call only functions of shared services open to `anyone` ([below](#interface-handles-and-caller-credentials)).
2. **Caller credentials become bound to their possessor** at the next envelope version. Until then they are bearer tokens, and that is a stated [known limit](security.md#known-limits).
3. **No key is shared by a group.** A handle needs no signature inside its group. A pass to another group is signed by the passing worker's own peer key, with its admission credential as proof that it is a worker of that group, once over a value's whole table of handles, and checked once per connection.
4. **One floor per target, raised only by NoXerve.** A target's floor rises when its object is removed or made again, when its interface's access lists change, and when its revoked ids come to a fixed bound. Revoking one account's handles needs no floor of its own; it is done by the ids of grants and by the account's credential floor.
5. **The host grants again after a floor rises**, what it granted at start, as far as the declaration and the deployment still allow it.
6. **Nine kinds.** A device is used through the `interface` of the per-node service that wraps it, and a worker's own local files through the host's outer wall, so neither is a kind of its own ([The kinds](#the-kinds)).

## What a handle is

A handle carries seven things.

| Field | Meaning |
|---|---|
| **kind** | what it points to, one of the [kinds](#the-kinds); the kind fixes the operations and their laws |
| **target** | an object, or a service's interface, a session or a callable |
| **rights** | which of the kind's operations it allows; rights only narrow |
| **account** | the one account it acts for, or the cluster, with the subject epoch of the credential that proved that account ([users.md](users.md)) |
| **epoch** | its target's floor when it was issued ([below](#the-rule-of-revocation)) |
| **possessor** | the group and account that may use it |
| **chain id** | the id made from its issue and each pass, so that it, and every handle passed on from it, can be revoked alone |

An **object** is a declared state object of a service (a `map`, a `log`, a `blob` object, a `register` or a hold) or an installed content package (planned, a signed package that holds content and no component). Every object has one **owning service**, whose code keeps it, and one owning account, or belongs to the cluster, as [users.md](users.md) defines.

**A worker's handles** are the set of handles one worker holds, written H(w) for a worker w in the ontology. A worker adds a handle to its set in exactly four ways, and in no other.

1. **It issues one** to an object or an interface of its own service, by the rules of its kind and its access lists.
2. **It receives one** in the arguments of a call or in a reply, from a possessor that passed it on, narrowed or whole.
3. **The host grants it** when the worker starts, acting for the installation's owning account at that account's subject epoch as the host reads it from the trust set, within what the worker's manifest declares and its deployment grants. Those are its declared state and holds, the interfaces of the services it imports, the grants of other accounts ([users.md](users.md)), and in kernel mode the kernel interfaces.
4. **Its parent passes it** when the worker is started for another worker or a service manager (planned with `workers.spawn`), always a narrowing of the parent's own handles.

A worker loses a handle when it drops it, when the handle is revoked, or when the worker ends.

**The outer wall is not made of handles.** The host's imports decide which interfaces a component may use at all, such as `wasi:filesystem` over the worker's own storage spaces, sockets with `network`, and the clock in steps. Those imports, the keys the host uses by reference and the descriptors of open files are the host's mechanism, below NoXerve, and none of them is a handle. A worker's own local files, which no other worker can use and which never leave their node, are used through that wall and need no handle.

## The rule of revocation

A handle is checked at the worker that hosts its target, inside NoXerve, before the service's code runs. It is valid while three things hold, and every rule below follows from them.

- **Its epoch is at least its target's floor.** A **floor** is the lowest value still accepted (the [glossary](concepts.md#permissions) gives the word one meaning). Each target t has one floor φ(t). A handle is issued at φ(t), and raising φ(t) by one revokes every handle to t at once, wherever its copies are.
- **No id of its chain is revoked.** Removing a grant revokes that grant's id, and with it every handle passed on from it, and leaves every other handle to the same target alone ([users.md](users.md)).
- **Its account's subject epoch is at least that subject's credential floor** in the trust set, for a handle that acts for an account. Credential floors are built ([protocol.md, section 14.10](protocol.md#1410-floors)), and their check of handles is planned with handles. Suspending an account, or any change of it that raises its subject epoch, revokes every handle that acts for it, of every target, in the same step that revokes its credentials.

**Who revokes.** Accounts and administrators revoke, through the service manager, by removing grants and by suspending accounts ([users.md](users.md)). NoXerve raises a target's floor by itself when the target's object is removed or made again, when the access lists of an interface change in a new deployment epoch, and when the target's revoked ids come to their bound. No service's code revokes anything, and a service's author sees no revocation at all.

**Where floors live.** A floor and its revoked ids are one entry, merged by the largest floor and the union of ids, with no version and no compare-and-set. It is kept by the workers that serve its target, which are a key's replicas for a target of one key, the replicas of each of its keys for an object of many keys, and every worker of the group for an interface. It spreads among them by anti-entropy and as an event to a worker that serves the target. No other worker keeps it, and no group-wide table exists.

**Revoked ids stay bounded.** A target keeps at most a fixed number of revoked ids, a constant of NoXerve. A revoker reads the target's ids from a quorum before it adds one, and raises the floor instead once they reach the bound. Revocations made at once by several revokers can pass the bound by at most their number, since the union of their writes holds each one's id; the next revocation, which sees the union, raises the floor and empties the ids. An id whose handle was issued below the floor, or whose account was erased, is dropped, since the floor or the account's credential floor already refuses it.

**When it is done.** A revocation writes the raised floor, or the revoked id, to a quorum of each replica set that keeps the entry, and is done once those writes are stored. A use that needs a quorum of the target's replicas, such as a `register` operation or a hold's grant, meets that quorum in at least one replica, which refuses it, so it is refused from then on. A use that one replica serves, such as a `map` read, a piece of a blob or a merge write, is refused by that replica as soon as it holds the entry. A merge write a replica took before then stays, because it was made while the handle was valid. **Under a partition** the bound is not in time. A replica cut off from every quorum write of the revocation goes on taking merge writes and serving reads under the revoked handle for as long as it is cut off, and those merge writes stay once it heals. Only a use that needs a quorum is refused from the moment the revocation is done, wherever it is tried.

**What the possessor sees.** Nothing is sent to possessors, and no clock runs anywhere. One rule decides the answer for every form of handle, named, sealed or lent. A handle that was valid once and is now revoked fails with `denied` and the reason `revoked`. A handle that was never valid, whose seal does not check, whose target never existed, or that names another possessor, gets the answer of absence, the same as a use of a handle to no object ([users.md](users.md#refusal-looks-like-absence)). The next use of a revoked handle that arrives at a worker holding the entry fails that way. A watch or a stream is checked when it opens, and ends with `revoked` when its replica takes the entry, which is an event, so an idle watch ends too.

**Lent handles.** A callable or a session lives on one worker, and that worker revokes a handle it lent by removing its export entry and keeping its id among the entry's revoked ids, so the next invocation fails with `revoked`, by the rule above. An export id that was never lent on that connection gets the answer of absence. A grant of a lent handle is made through a **revocable forwarder**, a callable of NoXerve on the granting worker that forwards each use and that NoXerve drops when the grant is removed. Forwarders are NoXerve's own tool, never part of what a service writes.

**Running handles and a floor.** A handle that a running worker holds is checked at each use, so a raised floor, of its target or of its account's credentials, refuses its next use, with nothing sent to the worker. **Granted again.** When a floor rises, the host grants each affected worker again what it granted at start, as far as the manifest and the newest deployment still allow it, so a revocation that was not meant for a worker, such as one caused by the bound of revoked ids, costs it one refused use at most of the handles the host granted. Handles it received in calls or from another group are not granted again, and stay revoked until their possessor gets them passed again, so a floor raised by the bound revokes those for every possessor of the target.

**Cached checks.** A worker that keeps a checked handle for a connection drops that one entry when its target's floor or revoked ids change, or when its account's credential floor changes, and keeps every other.

## The kinds

Each kind has a small set of operations, and each operation is declared **monotone**, which needs no coordination, or **coordinating**. The kind's laws are what let NoXerve distribute its objects with no work from the service. A removal written as a tombstone is monotone, since it merges. Freeing what a removal left, an answer that something is absent given to a possessor that acts on it, and every operation of a hold are coordinating.

| Kind | Points to | Monotone operations | Coordinating operations | How NoXerve distributes it |
|---|---|---|---|---|
| `interface` | a service's exported interface, or a per-node service's, such as one that wraps a device | calls of `read-only` and `idempotent` functions | calls of `once` functions, through their effect key | calls are routed by key or by load to any worker of the group, or to the worker on that node for a per-node service, and sent again as the callee's law allows |
| `session` | an instance of a resource on one worker | method calls by their laws | ending the session | it stays on its worker and ends with that worker or its link |
| `callable` | a function of the worker that made it | invoking it by its law | dropping the last handle, by release counting | it runs on the worker that made it |
| `map` | keyed state that merges | `put`, a removal as a tombstone, reads | freeing what removals left; an answer that a key is absent, to a possessor that acts on it | each key on its replica set, coordination-free (rung 2) |
| `log` | one append-only log per writer | appends, reads | compaction below a cut, under a hold | as `map` (rung 2) |
| `blob` | large immutable bytes, by content | `put`, reads, `pin` | `unpin` and collection | each blob on the replica set of its id (rung 2) |
| `register` | a linearizable value | none | every operation | each key's quorum (rung 3) |
| `hold` | one holder per epoch | none | acquiring, releasing, handing over, and reading who holds | its voters' quorum (rung 3) |
| `content` | an installed content package (planned) | reads | none, since contents never change | from any node that holds the package by its digest (rung 1) |

**Keeping coordination off the hot path.** A coordinating operation never puts a quorum round in front of the monotone ones.

- **Epochs on handles.** A use carries its handle's epoch, and the hosting worker compares it with the floor it holds, a local read. Only a revocation, which is rare, writes to a quorum.
- **Tombstones go by causal stability.** What a removal left is freed once every replica of its key has the removal, as for any tombstone, and never by a floor.
- **Answers that carry their version.** An answer that something is absent names the replica state it was given at, and a possessor that acts on it is refused by any replica that has since moved past it.

**Keep the kinds few.** Every new kind is one more set of laws that NoXerve must keep for every service. Adding a kind needs its operations, each declared monotone or coordinating, the laws of each with their tests, a model check in `noxerve-check` where its safety depends on schedules, and the owner's decision, by the [decision checklist](decisions.md#the-decision-checklist). The planned state kinds `counter`, `set` and `queue` become kinds of handle by the same path.

## What a service author sees

- **What an author writes.** Nothing new. An author declares state, interfaces and laws as today, and calls, reads and writes through the SDK.
- **What the SDK does.** It holds every handle the worker has and passes each one with the call that needs it, narrowed to the type the callee's WIT signature names and to nothing finer. When a call returns a handle, the SDK keeps it, typed as the value it is, such as a `Callable` or a field of declared state.
- **What an author never does.** Acquire, refresh, present, narrow or revoke a handle by hand.
- **What an author sees.** Only the failure `denied`, with the reason `revoked`, when a handle a call used was valid and is revoked, and the answer of absence when it never was valid, by the [one rule](#the-rule-of-revocation), as any other failure of a call.

## Where the mechanism lives

The handle mechanism is in NoXerve, the WebAssembly library linked into every worker, together with the thin host. It is not a service, for three reasons.

- **No extra hop to one place.** Every use of a handle would otherwise go first to the handle service, a serial choke point and a center, both of which NoXerve forbids ([zero-center.md](zero-center.md)). In NoXerve, the check runs in the hosting worker's own NoXerve, on the path the use already takes.
- **No bootstrap circle.** Handles are how services are used at all. A handle service would need handles before anyone could use it, and those handles would need the service.
- **Isolation needs a trusted enforcer.** The mechanism that keeps accounts and services apart must be inside what every worker already runs and trusts, which is NoXerve, from a signed package, and the host, the trusted base ([security.md](security.md#inside-the-host)).

| Mechanism, in NoXerve and the host | Policy, in services and records |
|---|---|
| holding, in the instance's table of resources, which the host keeps | the identity service, NoxIdentity, says which account a caller is, by the credentials it issues |
| passing, in the table of handles beside every value on a link | each service's `[access]` lists issue its interface handles, within its compartment and its grants |
| narrowing, a meet of rights that never widens | each account's deployment grants handles to other accounts ([users.md](users.md)) |
| checking, at the hosting worker, before the service's code runs | the service manager, NoxSystem, grants kernel interfaces as each deployment and the cluster record allow ([users.md](users.md)) |
| revoking, by floors, ids and credential floors | accounts and administrators, through grants and suspensions |

## In one worker

Inside one worker, a handle is a resource of the WebAssembly component model, an index into the instance's own table of resources, which the host keeps. A component cannot make an index that points into another instance's table, and an index it makes up names nothing or names one of its own handles, so a handle cannot be forged inside a worker. An **owned** handle moves with the call it is passed to and leaves the caller's table; a **borrowed** one lasts for that call only. Streams and futures are owned handles too, and move with a call in the same way. Each entry of the table is mapped to NoXerve's ids, so NoXerve can be replaced under it during an update ([architecture.md](architecture.md#how-services-reach-noxerve)).

## Across workers

A handle crosses to another worker only inside a value, in the value's table, as a callable does today ([datatype.md](datatype.md)), and the value's data names each handle by its index in the table. This is the one path by which handles are delegated. An entry of the table has one of three forms.

- **Lent**, for a handle whose target lives on the sender, a callable or a session. The entry is an export id of the sender's export table on that connection, as for callables today ([protocol.md, section 9.4](protocol.md#94-callables-across-workers)). Its rights stay in the sender's NoXerve, and an export id means something only on the connection it was lent on.
- **Named in the group**, for a handle passed between two workers of one group. The group's workers trust each other ([security.md](security.md#known-limits)), so the entry is the handle's fields, with no signature, and the chain it came with if it came from another group, so that it can be passed on again. This is also how a handle is kept in the group's replicated state, since its possessor is the group, not a worker that may leave.
- **Sealed**, for a handle passed to another group or to a client. The entry carries the seven fields and a chain of blocks, the issue first and then one block for each pass to another group, which narrows the rights and names the next possessor. A chain holds at most a fixed number of blocks, a constant of NoXerve, and a value whose chain is longer is refused. The sender signs once over the whole table of the value, with its own peer key, which the host keeps by reference, and adds its admission credential ([protocol.md, section 14.8](protocol.md#148-admission-credentials)), which binds that peer key to its group. No key is shared by a group, so nothing but peer keys is ever rotated, and a node that is removed has its admission credentials revoked and signs nothing more that verifies.

**How the possessor is proven.** The group part is proven by the link's admission ([protocol.md, section 9.7](protocol.md#97-admission-and-joining)), which names the peer's service and, in [users.md](users.md), its owning account and installation. The account part is proven by the caller credential presented on that connection, or, for a worker that acts for its own installation, by the owning account its admission names.

**Who checks.** The worker of the target's group where the use enters checks a handle, in the same place where it checks caller credentials today ([protocol.md, section 14.9](protocol.md#149-credentials-on-calls)). It accepts a sealed handle only if the issue is signed by a worker of the target's group, each later block by a worker of the possessor the block before it names, each signer's admission credential is valid in the trust set, the rights of each block lie within those of the block before, the last possessor named is the group and account the link proved, and the [rule of revocation](#the-rule-of-revocation) allows it. A receiver therefore cannot forge a handle, since the issue needs an admitted worker of the target's group; cannot widen one, since every block only narrows; and cannot replay one from another link, since a link from any other group or account fails the possessor check. A use forwarded inside the target's group is a named handle there, and the worker that runs it checks it against the floor again.

**What a use costs.** A use inside one group costs a lookup in a table and three comparisons, all local. A sealed table costs one signature check per block and one check of each new admission credential, once per connection, and that work counts as the caller's, in the fuel of the caller's fair share ([users.md](users.md#fair-order-on-a-worker)). The hosting worker keeps the checked handle for that connection, and later uses name it by a short reference, as `credential-ref` does for credentials today. Both costs must be measured before the format is frozen ([open questions](#open-questions)).

**Uses that are not calls.** A read of a blob's piece, an item of a watch and a frame of a stream travel on a call or a stream that was opened under the handle, and are covered by the check at the opening and by the end of the stream when its replica takes the entry.

## Interface handles and caller credentials

**Today.** A caller credential is a bearer token in the format of [protocol.md, section 14](protocol.md#14-caller-credentials-version-0-provisional), signed by an issuer key of the trust set. It says which account a caller is. The worker where a call enters checks it, then the function's `[access]` list or the root cluster's policy, before the function runs ([section 14.9](protocol.md#149-credentials-on-calls)), and keeps the result for that connection.

**The design.** That check is the issue of an interface handle. The caller credential proves the account, the service's `[access]` lists decide the rights, and the result, kept for the connection, is the interface handle, bound to that account on that link. The lists issue handles only within a scope, as follows.

- a user's installation issues them to the accounts of its owning compartment, and to accounts that hold a grant of it ([users.md](users.md));
- a shared service issues them to every account, and its functions open to `anyone` also serve a call with no credential;
- the root cluster's policy applies only to the `cluster` compartment and the shared services, and to no user's installation.

**A call with no credential** acts for no account and holds no handle. It may call only functions of shared services open to `anyone`, and carries no credit, so it makes them keep nothing for it. Every handle acts for one account, or for the cluster.

**What protocol.md becomes** (planned, at the envelope version). Section 14.5's policy is narrowed to the `cluster` compartment and the shared services. Section 14.7's check stays the proof of the account, and its result becomes the interface handle. Section 14.9's credential narrowed and sent on with a call becomes an interface handle in the value's table, the one path of delegation.

**The gap.** A caller credential is a bearer token today. Whoever holds its bytes can present it, unless it names peers. At the next envelope version, caller credentials become bound to their possessor, the group and account that may present them, as every other handle is. Until then their bearer nature is a stated [known limit](security.md#known-limits).

## Passing and narrowing

Rights only narrow. When a worker passes a handle, its NoXerve takes the meet of the handle's rights and the rights the callee's signature names; no pass, and no composite of passes, can add a right. Narrowing twice by the same rights is narrowing once, and two narrowings give the same handle in either order.

A parent narrows its child's handles. A worker started for another worker, or a service started by a service manager, begins with handles that are each below one of its starter's, and with the host's grant, which is below what its manifest declares. A kernel-mode service that acts for an account, such as a shell, passes that account's handles on, narrowed to the service it calls, and never a handle of its own in their place.

**Across accounts.** Passing a handle never changes the account it acts for. A handle goes to another account only by a grant of the owning account, as [users.md](users.md) designs it. A service that holds a handle for one account cannot use it for another.

## Accounts

Who a call acts for, who pays and how, what a read of a user's data needs, how a consent is used once, who keeps the audit logs, which code may run over other accounts' state, who changes node entries and what whoever runs a node can read are all [users.md](users.md)'s. Handles add one rule to it. **Every use is checked against its handle's account**, so the hosting worker refuses a call whose envelope names another calling account than its handle does ([users.md](users.md#who-a-call-acts-for-and-who-pays)).

## Handles in front of handles

Audit records and reads with approval or consent are not code in services, and not services of their own. Each is a handle that NoXerve places in front of another handle. The worker holds only the outer handle, and every use goes through a step that the hosting worker's NoXerve runs before the inner handle is used. No service code takes part, and the service whose data is read sees an ordinary use.

- **Audit.** The hosting worker appends a record to the account's audit log, with its own handle that may only append, and uses the inner handle only once the append is stored ([users.md](users.md)).
- **Approved access.** The outer handle holds the approval or the consent, uses it once in the account's consent register, and only then passes the use on ([users.md](users.md)).

These compose. A read of a user's data under an approval is the approval in front of an audit record in front of the read.

## One owner for each piece of data, shared by handle

- **One owning service per object.** Other services use an object only through handles, never by a path, a name or a copy of its storage.
- **A content hash is never a read permission.** A blob's id, a package's digest and a chunk's hash name contents; knowing one grants nothing. Reading needs a handle of kind `blob` or `content`, and a worker serves bytes to another group only for a handle.
- **Large immutable data is shared, never copied.** A service passes a handle of kind `blob`, narrowed to reading, and the receiver reads the same replicas.
- **Large changing data becomes its own service.** Data that many services change belongs to one service whose interface states the laws of each change, and the others hold handles to that interface.
- **The kind's laws, not the service, decide distribution.** A service picks kinds and declares laws, and NoXerve runs each operation on the lowest rung its laws allow. The service code never names a replica, a quorum or a node.

## Files

NoXerve's core has no shared writable filesystem. A file that many workers write tells NoXerve nothing about its laws, such as whether two writes merge, which one wins, or what a reader may see between them. Without laws, NoXerve cannot distribute it safely. So files appear in only two forms.

- **Read-only content.** A content package, or a blob shown as a folder (planned), whose contents never change, read through a handle of kind `content` or `blob`.
- **A worker's own local files**, its storage spaces, which no other worker uses and which stay on their node, behind the [outer wall](#what-a-handle-is).

A "folder" of shared data is a `map` from names to blob handles. The SDK can show it as an object store, with list, get, put and remove by name, each with the laws of a `map` and a `blob`.

**`sync`, at the edge.** `sync` mirrors read-only content, or a `map` of blobs, out to a folder of the operating system, as a copy kept up to date. It also takes a folder of one node in, into a `map` of blobs that only that node's `sync` writes. With a single writer there is nothing to merge, and the map's laws hold. It follows the folder by the operating system's file events, and rescans only on an event that says events were lost, or when it starts, never on a timer. It never makes a folder that many workers write.

**Programs that insist on shared files** go through a planned service that runs existing programs and presents a shared folder to them. It states its limits. NoXerve distributes nothing behind it automatically, and no database may keep its files on such a folder.

## What exists today

| Today | Its kind | What changes |
|---|---|---|
| A callable, a NoxDataType value's function ([datatype.md](datatype.md)) | `callable`, lent | Nothing in how it works. The `callables` table of a value becomes the value's table of handles of every kind, with callables as one kind, at an envelope version (planned). A callable named in replicated state is invoked by name only by workers of its own group. |
| A WIT resource, and a session opened through `dynamic` | `session`, lent | Nothing inside a worker. Passing a session to another worker, planned in the [roadmap](roadmap.md#m1-workers-admission-and-calls), becomes passing a lent handle. |
| A caller credential, with attenuation and revocation by epoch ([security.md](security.md#caller-credentials)) | none, since it proves an account | It stays the proof of the account a caller acts for. The check that follows it, against `[access]`, becomes the issue of an interface handle. It becomes bound to its possessor at the next envelope version. |
| `[access]` lists and the root cluster's policy | the issuing policy of `interface` handles | Their meaning stays within their scope, and their result is kept as the connection's interface handle. |
| What the host links into a component from its manifest | the outer wall, and handles to declared state, holds and imported interfaces | The imports stay the outer wall. The declared state, holds and imported interfaces become handles the host grants at start. |
| Kernel mode and the kernel interfaces | `interface`, granted by the host | Kernel mode is the grant of the kernel interfaces' handles, and its check before a component starts stays as it is ([architecture.md](architecture.md#kernel-mode-and-user-mode)). `dynamic` finds a service by its id, a public lookup that grants nothing, and the call it makes is checked as any call. |
| The SDK's `map` and `register` handles, and its function handles | `map`, `register`, `interface` | Nothing inside one worker, since they are the typed form of handles there. Their floors, revoked ids and passing to other groups are planned. |

Much is reused. The lent form is the callables' export tables, the issue of interface handles is today's access check, revocation of lent handles is the removal of export entries, narrowing is attenuation's rule, and the account's revocation is the credential floor. The new parts are the sealed form signed by peer keys, the floor and revoked ids of each target, the forwarders of granted lent handles, and handles to declared state that cross to other groups.

## The decision checklist

1. **Tier.** A handle is a runtime primitive, an object of the [ontology](foundations.md#13-links-admission-and-permissions) with its laws. What the SDK gives a service, typed handles and their refusals, is a service primitive built on it.
2. **Rung.** Issuing, holding, passing, narrowing and checking are local (rung 1). Floors and revoked ids merge (rung 2); a revocation is a write to a quorum of the replicas that keep them, with no compare-and-set. Holds and `register` operations stay on their own rungs.
3. **Logical time.** No handle expires by date and no wait is timed. Validity is an epoch compared with a floor, a revocation is done when its quorum writes are stored, and a revoked possessor learns of it at its next use.
4. **One owner.** The mechanism is NoXerve's, with the host keeping tables of resources. Each object has one owning service; its owning account, and the policy of who gets handles, are [users.md](users.md)'s and the services' access lists.
5. **Laws and tests.** The laws are in the [ontology](foundations.md#13-links-admission-and-permissions), and their tests [below](#laws-and-tests).
6. **Declare what.** A service declares the kinds of its objects and the laws of its operations. It never names a worker, a replica or a node, and a handle names a target, never where it lives.
7. **Depth and span.** A use checks its handle in the hosting worker's NoXerve, on the path the call already takes, so no module and no wait is added; a sealed table is checked once per connection.

## Laws and tests

The laws are stated in the [ontology](foundations.md#13-links-admission-and-permissions). Their tests are planned, except where named as built.

- **Narrowing never widens, is idempotent, and narrowings commute.** `narrowing_never_widens`, `narrowings_commute`; for caller credentials today, `attenuation_cannot_widen` and `attenuation_never_widens`.
- **No ambient authority.** `a_worker_gains_handles_only_in_four_ways`, in the seeded simulation, which checks every handle a worker holds against how it got it.
- **Revocation.** `a_handle_below_the_floor_is_refused`, `a_quorum_use_after_a_done_revocation_is_refused`, `a_suspended_accounts_handles_are_refused`, `an_idle_watch_ends_when_its_replica_takes_the_floor`; for caller credentials today, `raising_the_epoch_revokes` and `no_clock_is_read`.
- **Bound to its possessor.** `a_sealed_handle_from_another_group_is_refused`, with a planted bug that skips the possessor check.
- **One owning service.** `every_object_has_one_owning_service`.
- **Isolation.** `a_service_cannot_name_another_services_object`, already in the [hardening list](security.md#hardening-list).

## What NoXerve does not build

These are listed with their reasons in [decisions.md](decisions.md#what-noxerve-does-not-build).

- no central handle service, and no global registry of handles;
- no name used as a permission, since a service id is a public lookup and using what it finds needs a handle;
- no shared writable filesystem in the core;
- no expiry by clock, since a handle is valid by epoch, never by date.

## Open questions

- **Workers that lie inside one root cluster.** Handles give no protection against a worker that lies from inside. A worker of a target's group can issue handles with any rights, since a group's workers trust each other, and any worker can misuse what its handles allow. Handles limit what a liar can get at, not what it does with what it holds. Protection there is a separate design, built on signed statements and eviction ([foundations.md, section 15](foundations.md#15-faults)).
- **Checking that each kind obeys its laws.** Each kind's operations are declared monotone or coordinating, and NoXerve relies on the declaration. How each kind's implementation is checked against its declared laws, beyond the law tests of the runtime primitives, is open.
- **The envelope's cost.** The sealed form adds signatures, blocks and admission credentials to a connection's first use, and every use compares epochs. Their bytes, instructions and time must be measured in the costs harness before the format is frozen.
- **The encoding of the sealed form.** Whether it shares the caller credentials' token format or has one of NoXerve's own is open.
- **The manifest's `[capabilities]`.** Its name no longer matches the glossary. Renaming it changes code and the manifest's schema.
- **Third-party handoff.** A lent handle passed on to a third worker is proxied by the worker in between, as callables are. Direct handoff is planned for callables and would serve every lent handle.
