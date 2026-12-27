# Users

Terms, boundaries, versions and owners are defined in [model.md](model.md).

Status: planned. Caller credentials, their check on every call, their revocation by epoch and the credential floor of each subject are built ([security.md](security.md#caller-credentials), [protocol.md, section 14.10](protocol.md#1410-floors)); everything else here is design. The defaults this design chooses are listed under [Decisions to confirm](#decisions-to-confirm), each proposed until the owner confirms it.

Many users share one root cluster. Every design in NoXerve therefore keeps users apart, serves them fairly and counts what each one uses, and none of it adds a center, a node-wide counter or a queue that every user waits in. A service's author learns none of it. They write functions, calls, state, objects and the caller, and NoXerve does the rest, at a cost small enough for every call ([What a service author sees](#what-a-service-author-sees)). Only what isolation, fairness and accounting cannot do without is built. This document owns those mechanisms. The handles that every use goes through are designed in [handles.md](handles.md); this document adds the accounts they act for and the budgets they count against.

## Who acts

| Role | Who | Powers | Signs with |
|---|---|---|---|
| **User** | a person, with an identity | runs services in their own deployment, owns their data, grants handles to other accounts, consents to reads of their data | their account key |
| **Machine account** | a program acting for a user, such as a build pipeline | what its parent user delegated to it, never more | its account key, for the entries of its parent's deployment that its parent delegated |
| **Administrator** | a user granted the role by the owners, revocably | manages accounts, budgets, nodes and shared services through the cluster record, within what the entries [below](#the-cluster-record) leave to administrators; reads no user's data by holding the role | their own account key, for each action |
| **Owners** | the k of n people who hold shares of the root cluster's owner key, a [threshold key](security.md#threshold-keys) in the trust set | grant and revoke the administrator role, approve a read of a user's data, approve an erasure, change node entries that may hold other accounts' data, set the platform floor, recover an account whose key was lost, change the trust set | the owner key, k of them together |

- **An account** is a user or a machine account. It is the one term for whoever a credential or a handle acts for, and in a caller credential it is the credential's subject. The identity service keeps accounts' credentials ([security.md](security.md#caller-credentials)). "Identity" is used for users only.
- **An account id** names an account. It is the first 12 bytes of the BLAKE3 hash of the account's first account key, written as 24 hexadecimal digits, so it is one path segment of fixed length on every system. An account is made by a compare-and-set that refuses an id that already exists. A human name is a label in the cluster record, which administrators set, and never part of a path, a key or a hash.
- **A machine account is a delegated sub-account of its parent user**, or of the cluster for the cluster's own programs. It lives in its parent's compartment, its rights are a narrowing of its parent's, and its weight for fair shares is a part of its parent's. A worker's fair order groups accounts by user, both as calling accounts and as originating accounts ([below](#fair-order-on-a-worker)), so a user who makes a thousand machine accounts gets no more of any worker than one, whether those accounts call or are called for. An installation's own work, done for no caller, acts for the installation's owning account, never for an account of its own.
- **No root account.** No account, key or role may do everything. The owner key acts only with k signatures, and only on what this document lists for it. An administrator acts only through signed changes of the cluster record, each recorded in an audit log. A root cluster run by one person has an owner key of 1 of 1, and that person's actions are still signed and recorded like any other.

## Who owns what

### The owning account

Every installation, group, worker, state object, hold, blob, package and content package installed, and every piece of state inside them, has exactly one **owning account**, or belongs to the cluster. The owning account pays for the object, sees it, and is the only account that can give handles to it. Every object also has an **owning service**, the one service whose code keeps it ([decisions.md](decisions.md#the-decision-checklist), question 4), and the two are recorded together.

- **An installation** is one entry of a deployment that runs one service. Its owning account is the user whose deployment names it, or the cluster for a shared service. Its workers form one group, and what they keep as the service's own belongs to the installation's owning account.
- **State kept for a caller** belongs to the caller. A service keeps something for its caller when it keys it by the caller, the one value the SDK gives every function for who called it. NoXerve then keys it by the calling account ([below](#who-a-call-acts-for-and-who-pays)), so a service cannot mix two callers' data by a slip; the caller pays for it with the credit its calls carry; and erasing the caller erases it. Everything else a service keeps is its own, whoever it is about. The rule is the same for every installation, shared or not, and nothing in a manifest or a deployment switches it.
- **Where the owner is recorded.** A worker's membership record and its hello carry its owning account and installation name beside its service id, so every worker of its group, and every caller that sees its record, knows whose it is. The deployment names the same pair. A worker refuses a hello whose owning account or installation differs from its own group's, as it refuses one of another service today.

### Names carry the account

A user's **compartment** is everything named under that user and their machine accounts, which is their installations, those installations' state and holds, their caches, their store ids and their audit log. Every name NoXerve keeps is a pair of a compartment and a name inside it, so names in two compartments never meet, whatever their text. Two users who both install `org.example.db` run two groups, shown by a shell as `alice/org.example.db` and `bob/org.example.db`, with two seeds, two views and two sets of state. The word "scope" keeps its one meaning, the cluster an operation is limited to ([concepts.md](concepts.md#scopes)).

- **Reserved compartments.** Two compartments belong to no user. `cluster` holds the cluster record, the shared services, the service manager and the audit logs. `public` holds packages and content that their publisher signed as public, the only bytes that may be shared across compartments. A reserved compartment is a different kind of compartment, not an account with a special name ([Domain separation](#domain-separation)).
- **Group keys.** A group is keyed by its compartment, its installation name and its package digest. Two users' groups of one package are disjoint, as the groups of two services are ([foundations.md, section 4](foundations.md#4-groups-workers-and-clients)).
- **Paths.** Each worker's folders sit under `accounts/<account-id>/services/<installation>/<worker-id>/` in each class of the node's tree, and under `accounts/_cluster/` or `accounts/_public/` for the reserved compartments ([model.md](model.md#the-nodes-file-tree-design)). An account id is hexadecimal digits, so no user's folder can be a reserved one. A control socket's name hashes the compartment with the installation and the worker id.
- **Names resolve in the caller's compartment.** A service id that a caller names resolves to its own installation of it, then to a shared service of that id, and to nothing else. Another user's installation is never reached by name.

### Calls between accounts

A user's service calls another user's service in one of two ways, and in no other.

- **A handle that user granted.** The granting user names the grant in their own deployment, with the installation, the interface, the rights and the account it goes to. The host gives the handle, narrowed to those rights and bound to the grantee, to each worker of the grantee's installations that imports that interface, when the worker starts ([handles.md](handles.md#what-a-handle-is), the third way). Removing the grant revokes that grant's handle by its id, and every handle passed on from it, so the grantee loses it at once wherever its copies are, and every other grantee keeps theirs. A running service may also pass on a handle it holds inside a call's value, narrowed, as any handle is passed.
- **A shared service.** The administrators publish it in the cluster record, owned by the cluster, and every account's workers that import its interface get a handle to it. What it keeps for each caller is that caller's, and is paid for by the credit that caller's calls carry.

A grant to an account id that does not exist commits like any other, so a grant tells its maker nothing about whether the account is there.

### Who a call acts for, and who pays

Every call names two accounts in its envelope, which are different things.

- **The calling account** is the account that the handle or credential the call presents acts for. It alone decides the call's authority, since the callee checks the handle; who pays, since the call's carried credit comes from that account's ledger ([below](#the-caller-pays-for-what-it-makes-a-service-keep)); and how what the callee keeps for its caller is keyed. A worker that calls with its installation's own handles calls as its installation's owning account, or as the cluster for a shared service. A worker that presents a handle passed to it, such as a shell passing its user's, calls as that handle's account.
- **The originating account** says whom the calling account works for. At the root of a call tree it is the calling account. At each hop where the calling account changes, the worker sets it to the calling account it checked on the call it is serving, never to a value copied from that call's envelope. Where the calling account does not change, the worker carries the originating account on unchanged. It counts for one thing only, how a worker splits the calling account's fair share between the users and accounts it works for ([below](#fair-order-on-a-worker)).

So when Bob calls Alice's service, through a handle Alice granted him, and Alice's service calls its own database to answer, the database sees Alice as the calling account and Bob as the originating one. It checks Alice's handle and refuses nothing for Bob's sake, keys what it keeps for its caller under Alice, is paid with credit from Alice's installation, and serves the call out of Alice's share, split between the accounts Alice works for. A shared service that keeps its own records about Bob keeps them as its own state, paid from its own allotment, never in Bob's part. A worker refuses with `denied` a call whose envelope names a calling account other than the one its handle or credential acts for. NoXerve sets the originating account, not the service's code. And a wrong one, whoever wrote it, can only move work around inside the calling account's share, since the originating account divides that share and nothing else. A call with no credential acts for no account, carries no credit, and may call only the functions of shared services open to `anyone` ([handles.md](handles.md#interface-handles-and-caller-credentials)).

## Deployments, one per user

Each user has one **deployment**, their own record of the installations, grants, machine accounts and allotments they run, signed and moved forward by that user alone. The administrators keep one **cluster record** beside them, for accounts, budgets, nodes, shared services and the platform. No user's change waits for another's, and none rolls another's back. There is no single queue of epochs.

### A user's deployment

- **Its content.** A `deployment.toml` that lists installations, each with its service, its version, its allotment of the user's budget and the kernel interfaces granted to it, the grants to other accounts, the machine accounts with what each may sign, and the content packages installed; and a `deployment.lock` that pins each package by its BLAKE3 digest ([packages.md](packages.md#planned)). It never names a node.
- **Its epochs.** Each change is a new epoch of that user's deployment. An epoch names the account, its number, the digest of its content and the digest of the epoch before it, so the epochs form a hash chain. It is signed by the user's account key, or by a machine account of theirs, for the entries the user delegated to it. Rolling back writes an earlier content under a new epoch. Epochs of two users' deployments are never compared.
- **Where it is kept.** The service manager keeps each user's deployment as a `register` of its own replicated state, keyed by the account id, with the content as a blob that the register names. A new epoch commits by compare-and-set on the epoch before it ([R10](foundations.md#r10-epoch-counter)), on that key's replica set alone. So the only changes that contend are two changes of one user's own deployment, such as two shells of theirs, and one of them is told to start again from the newer epoch, never silently lost. Two users' commits run on different replica sets at once.

### The cluster record

The cluster record is a set of entries, each a signed `register` of the service manager with its own epochs, so that no change of it waits for an unrelated one.

| Entry | Holds | Changed by |
|---|---|---|
| **account**, one per account | its suspension, with an epoch of its own, and whether it was erased; budget of bytes, weight for fair shares, the kernel interfaces its installations may be granted, the nodes it may use, the client allotment, and its label | an administrator, except that narrowing the nodes it may use needs the account's own signature or k of n owners; the suspension also by the account's own user, and a suspension the user made is lifted only by that user or k of n owners; erasure as [below](#erasure) |
| **account keys**, one per account | the account's key chain, a set of signed statements that only grows | the account itself; the owners for a recovery ([below](#what-an-administrator-cannot-do)) |
| **node**, one per node | the node, and the accounts it serves if it is reserved to some | k of n owners, for a node that may hold other accounts' data, since whoever runs it can read that data; for a node reserved to one account, that account's signature or k of n owners, since reserving a node is how a user keeps their data off other operators' nodes |
| **shared service**, one per shared service | an installation owned by the cluster, as in a deployment | an administrator, within the packages trusted publishers signed |
| **platform** | NoXerve's release, the service manager's own installation with its kernel grants, the cluster's weight as a calling account, and the **platform floor**, the oldest release of each that may be installed | an administrator, within the packages that trusted publishers signed and at or above the platform floor; the floor only by k of n owners, so no administrator can roll back past a security fix |
| **roles** | the administrators, by account id | the owners, k of n |

An administrator's change names the epoch of the roles entry it was made under, and is signed by that administrator's account key. A replica takes it only if its roles epoch is the newest that replica holds and names its signer. Replicas pass roles entries to each other by merge, since a roles entry is ordered by its epoch, so a revoked administrator's change that raced the revocation may still be taken; it is signed and recorded like any other, and an administrator can undo it.

#### How it bounds the users' records

The service manager applies a user's deployment epoch only as far as that user's account entry allows, and the bound is a pure function of the two signed records (rung 1), so every worker that computes it gets the same.

- An installation granted a kernel interface that the account entry does not allow does not start, and the service manager's status says why.
- Allotments are scaled, each by min(1, B / S), where B is the account's budget and S the sum of the allotments its deployment declares, so they never add up past the budget whatever order the two records changed in. Installations that declare no allotment share what is left equally.
- Workers go only on nodes the account may use, and their memory and number stay within what the deployment declares and the account entry allows, by this rule alone.
- A suspended account runs nothing. Suspending a user suspends their machine accounts with them, and suspending a machine account suspends it alone. The identity service raises the suspended account's credential floor, which is built ([protocol.md, section 14.10](protocol.md#1410-floors)), so its credentials stop working at once, and every handle that acts for it once handles check it ([handles.md](handles.md#the-rule-of-revocation)).

A change of the account entry is an event for every worker of that account, which watches its entry and applies the new bound at once.

### How the service manager reconciles many records

Reconciliation ([foundations.md, section 17](foundations.md#17-behaviours-of-the-whole)) works on each record on its own, and no node holds every deployment. The service manager's workers that hold a user's deployment register compute, from its newest epoch, the account entry, the node entries and the view, which nodes run each of that user's installations, and the service manager's worker on each node chosen learns of it as an event and starts or stops its own workers. A new epoch of one user's deployment reconciles that user's installations only, and touches no other user's workers. A node holds only the assignments that name it.

When a node has no room for every worker assigned to it, its service manager's worker refuses new workers of any account at or above its weighted share of the node's slots, and the service manager's workers that keep the deployment place each refused worker on the next node of their ranking, again computed. Workers already running stay, unless an account below its share has a worker refused by that node; then the node stops one worker of the account furthest above its share, and that worker goes to the next node of its own ranking. Each such step brings both accounts nearer their shares and moves no account away from its share, so the assignment converges and then holds. While the cluster has room, each user's installations reach what their newest epoch declares, within its bound, and then nothing changes until a record, a node or the view does.

### How a worker learns which record governs it

When the service manager starts a worker, the host grants it its **installation**, the owning account and installation name, together with the signed deployment epoch that names it, or the cluster record's entry for a shared service or the platform. The worker's NoXerve checks the epoch's signature against the account's key chain, inside WebAssembly (rule S1), and refuses to start if the epoch does not name its installation and package. So no program can start a worker as part of another user's installation without that user's signed epoch. From then on the worker watches two registers, its account entry and its deployment, and learns of each new epoch as an event. It never takes an epoch lower than one it holds, and its group passes the newest epoch it has seen in membership, so a worker started from an older epoch catches up.

## Quotas

### Budgets and allotments

An account entry gives its account a **budget** of bytes, what the account may make the cluster keep at once. It counts the account's data in state, blobs, storage spaces and content, once for each replica kept, and what the account makes other workers keep for it as a caller ([below](#the-caller-pays-for-what-it-makes-a-service-keep)), at its size whether it is kept in memory or on disk. Credits count those bytes only. Worker memory and the number of workers are bounded by the computed rule [above](#how-it-bounds-the-users-records), and what an account does over time, calls and the bytes they send, is shared by [fair shares](#fair-shares), since a rate would be decided by a clock. The user's deployment splits the budget into **allotments**, one per installation. The budgets of all accounts may add up to more than the cluster has; that is the administrators' choice, and fair shares decide who is served when the cluster is short.

### Credits

An installation's allotment is held by its workers as **credits**, which a worker uses without asking anyone. A worker charges to its own credits what it stores and what its calls carry, a local step with no message, and refuses a write it cannot cover with `quota`. No counter is shared between workers, and no cluster-wide or per-node counter is kept. This is the established mechanism called escrow, the runtime primitive [R15](foundations.md#r15-credits-planned), and it is the one part of quotas that cannot be done without, since a stock budget kept with no escrow would coordinate every write.

**One rule for every charge.** Every charge, for a stored value, a kept resource or credit a call carries, is tagged with the ledger and the start that paid it and that start's count of what it had used. Every free, by an overwrite, a removal, a compaction, a collection or the end of a kept resource, goes back to that ledger and start, or, if the start is dead, to the worker its group ranks first for it. Nothing freed goes to whoever discarded the bytes.

**The ledger.** The credits of one installation are its **credit ledger**, part of the group's state that NoXerve keeps and the service never sees. It has one row for each start of each worker, kept on the row's replica set like any key and written by compare-and-set. A row holds two counters, what came to the start, by mints, gifts, frees and claims, and what the start reserved. What came in minus what was reserved is what the start may still reserve.

**Record ahead.** A start uses credit, to spend, give or burn it, only out of a reservation already written to a quorum of its row. It reserves a step at a time, the next one before the current one runs out, so its charges stay local. What comes to it is added to its row when it next writes it. So a row always shows at least what its start used and at most what came to it, and a death can lose credit, the safe direction, but never make any. In its worker folder on its node ([model.md](model.md#the-nodes-file-tree-design)), a start keeps the same two counters at a finer step, written the same way, what it may use before it uses it and what came in after.

- **Conservation.** Every credit is in one place, unreserved in a row, reserved and not yet used, stored as a charge, carried by a call, in the installation's mint register, or lost at a death. Burns remove credit only when the allotment shrinks. So what an installation's rows, charges and carried credit hold together is never more than its allotment.
- **Never below zero.** Only a start reserves from its row, and only what its row shows unreserved.
- **Size.** One row per live start, and one per dead start until its claim is done ([below](#a-worker-that-dies-holding-credits)). The ledger never grows with pairs of workers.

**Mints and burns.** Each installation has one **mint register**, which holds the allotment its ledger was last set to and the credit still to mint, or to burn when it is below zero. A worker that sees a new allotment moves the register to it by compare-and-set and adds the difference, so a change is applied once however many workers see it. A worker short of credit takes up to one step from a register above zero, by compare-and-set, and then adds it to its row. A worker with credit above its reserve, seeing the register below zero, burns into it, reserving the credit in its row first. Until a burn is done the installation keeps what it already keeps, and nothing stored is deleted. The register is overwritten in place, so it never grows.

A worker's **reserve** is what it used since it last asked or gave, but never more than its even share, the allotment divided by the workers in its view.

### How credits move

Credits move between workers of one installation by events, never on a timer.

- **Asking.** A worker that cannot cover a charge asks the mint register, and then each worker that a draw for the charge picks ([R5](foundations.md#r5-placement)), once. A worker asked gives what it holds above its reserve, reserving it in its row first, as for any use. The receiver writes the gift to a quorum of its own row before it uses it, and takes each answer to its own ask once, so a repeated answer gives nothing. If that does not cover the charge, it fails with `quota`, or, while the call that made it has time left before its deadline, waits for an offer.
- **Offers.** A worker freed above its reserve offers the surplus to the workers that asked it and were left short, which it remembers until they are served or gone. The free is the event.
- **Leaving.** A worker that drains gives all it holds to the worker its group ranks first for it, before it leaves.

A gift in flight when its giver or receiver dies is lost, the safe direction. No record of a gift is kept once it is made.

### Who frees discarded bytes

Each stored value records its charge, the bytes times its replicas, with its tag. A write is charged once, by the worker that makes it, which for a quorum write is its coordinator, and the charge is tied to the write's effect key or request id, so a repeated write or a retried answer carries no new charge. A write that replaces a value is answered with the charges the key held, and its writer frees them; a removal does the same, and its tombstone is itself charged a small fixed size. Two writes that race leave the merge's loser as a charge the key keeps beside its value. Every replica reaches the same merged outcome, and the loser's charge is freed once, by the replica that the key's ranking puts first, when it takes the outcome, or by the key's next write, removal or collection if that comes first; the key records that it was freed. Compaction of a `log` frees what it folds, and the snapshot it writes is charged to the installation like a write. Collecting a tombstone or an unpinned blob frees its charge. A storage space is charged its declared size when its worker starts and freed when it stops. Each free goes where its tag says, by the one rule, so every discarded byte goes back once to whoever paid for it, by the step that discards it. A free sent to another group is sent at most once, so a free lost on the way loses credit, the safe direction, and never counts twice. Credit returned for a kept resource is never more than its call carried.

### A worker that dies holding credits

When membership declares a start dead, the worker its group ranks first for it claims what it held.

1. **Close.** It closes the start's row by compare-and-set, so that the row takes no later reservation from the dead start, and takes what the row shows unreserved.
2. **The rest.** If the start's folder survives, as it does when a worker crashes and restarts on its node, whoever next opens or removes that folder on the node sends its finer counters to the claimer. The claimer takes what was reserved and not used, by a second compare-and-set on the closed row, and then removes the row.
3. **Frees.** Frees of the dead start's charges come to the claimer, by the one rule, as they happen.

A worker that comes back after a wrong verdict comes back as a new start with a row of its own. A closed row is removed once its folder reports, or once its node leaves the cluster record, so the closed rows kept are those of dead starts whose folders have not yet been opened or removed. **The bound.** A death loses what was in flight to or from the dead start, and a finer step each way. Only a node lost with its disk loses more, at most one step for each start that was on it. So a worker that crashes in a loop loses at most a finer step each way per crash, and nothing is ever counted twice.

## The caller pays for what it makes a service keep

A call can leave something behind on the worker that serves it, which outlasts the call. Such a **kept resource** is a session (a connection between a client and a worker with state of its own, declared as a WIT resource, [concepts.md](concepts.md#calls)), a hold lent, a watch, a callable, a handle lent, or state kept for that caller. The caller pays for every kept resource, never the service that keeps it.

- **Credit in the envelope.** A call carries **carried credit**, a field of its envelope beside its accounts and deadline, counted in bytes like an allotment. It comes from the calling account's ledger. A worker that calls as its own installation takes it from its own credits, a charge with its tag like any other. A call that leaves nothing behind carries none.
- **Along a chain.** A worker that calls while serving a call, with the same calling account as that call, passes on part of the credit that call brought, never more. When the calling account changes, as when Alice's service calls its database as Alice's installation, the new call's credit comes from the calling installation's own allotment, never from what its caller brought. A worker that calls through a handle passed to it, outside any call it serves, also pays from its own installation's allotment, since it holds no credit of that handle's account. So credit carried for an account never adds up to more than that account's ledger gave.
- **What the serving worker does with it.** The serving worker spends the carried credit on what it keeps for that caller. Writes a service makes while serving a call are charged to the call's carried credit when it keeps them for its caller, keyed by the caller, and to its own allotment when it keeps them as its own. For state kept for a caller, which is replicated and outlives any one worker, the charge is recorded with the state and its tag, and moves with it. What the call brought and did not need goes back in the reply's envelope.
- **Refused at once.** Each function, and each resource a service exports, has a most that it may keep for one caller, which NoXerve knows from the package ([below](#what-a-service-author-sees)). A call that carries less is refused at once, before the service's code runs, with `insufficient-credit`, which names what the call needed. It is never queued, and a service whose code tries to keep more than its call brought is refused in the same way. A caller's NoXerve attaches the credit by itself, so a calling worker that cannot cover it fails its own charge with `quota` before sending, and `insufficient-credit` reaches only a caller that sent too little anyway.
- **The serving worker's own room.** Carried credit pays for what a worker keeps, but a worker's memory and storage are fixed. So each worker splits its room for kept resources between the calling accounts that keep something there, by their weights. While other accounts wait for room, an account above its share gets no new kept resource. Its call is refused with `busy`, and its sender is noted as waiting and granted room in fair order as room frees, by the same mechanism as the queue ([Admission](#admission)).
- **Back to the payer.** When a kept resource ends, because its caller drops it, closes it or removes it, or because the link or the worker it is tied to ends, its credit goes back by the one rule to the ledger and start that paid it, or to that start's claimer. Where the serving worker is the one that ended, the caller learns it from the closing of the link or membership's verdict, and frees the credit itself.
- **Lent handles.** A lent handle, such as a callable or a session passed to another worker, stays alive on the worker that lent it ([handles.md](handles.md#across-workers)). The credit the possessor's call carried keeps it alive, and dropping the last handle, by release counting, returns that credit to whoever paid it.
- **Clients.** A client is no worker, so it holds no credits of its own. Its account entry names a client allotment, which the identity service's part for that account holds as credits and lends to each of the account's clients for each connection. The credit goes with the client's calls to the workers that keep things for it, and each of them returns it by the one rule when the client's link to it closes, which is the event even when the client vanishes. The lender never takes it back on its own, so nothing is counted twice.

So no caller can make a service keep for it more than it paid, or more than its share of a worker that is full. What a service keeps as its own, even about its callers, is paid from its own allotment, and a caller can use that up as it can for any service; the service's author bounds it by keying such state by the caller. Credits pay for bytes kept, by an installation's workers or for a caller, and for nothing else. Fair shares decide whose waiting calls a worker runs next, and room in a worker's queue is granted, never bought, so bringing more credit lets a service keep more for a caller, and never serves it sooner.

### What it costs at scale

- **Weights.** A worker learns a calling account's weight from its account entry, which it reads once and watches while that account has calls there, and keeps per compartment. A call never carries a weight, which a caller could forge. So a worker reads one entry per active account, not per call.
- **The mint register** is one hot key per installation, touched when the allotment changes and when short workers take from it, at most one step each, so after a large growth it sees at most one take per worker.
- **Frees routed back.** A free that crosses groups is one message to the paying worker, or to its claimer, and frees of one destination are batched on a link.
- **Floors.** Credential floors ([protocol.md, section 14.10](protocol.md#1410-floors)) grow with the accounts whose credentials were ever revoked, one id and one counter each, and never shrink, since a trust set that drops a floor above 0 is never taken. An erased account keeps its floor, which also keeps its id from being made again. Their size in the trust set is measured with the costs of decision 8.
- **Erasure across installations** costs each installation what it keeps for the account, in each at once, never a pass over the cluster.

## Fair shares

### Bands

A worker serves four bands, in a fixed order that no caller chooses. The **protocol** band carries membership, holds, votes and credit gifts. The **replication** band carries the writes, answers and repairs of replicated state. The **call** band carries calls. The **bulk** band carries blob pieces and reconciliation, as the bulk queue of a link does today ([replication.md](replication.md#running-blobs-between-workers)). It has a fixed minimum share of each worker's service and of each link, which the bands before it cannot take, so bulk work is slowed by the others and never starved. There is no priority a caller can set on a call, and kernel mode gives none, since a priority anyone could set would be set by everyone. Within the call band, accounts share by their weights as calling accounts. Within the replication and bulk bands, they share by the weights of the accounts whose state the frames carry.

### Fair order on a worker

Each worker keeps a counter of the service it has given each party whose work it has waiting, measured in the fuel its calls burned divided by the party's weight. It counts fuel, never time, so the counters are deterministic (rule D1). The parties nest in four levels. First come calling users, with the cluster as one more, by the weights their account entries and the cluster record give. Within a user come the calling accounts, the user and each of their machine accounts, whose weights are parts of the user's. Within a calling account come the originating users, equally, and within each of those its originating accounts, again by their parts of that user's weight. So no user gets more of another account's share by working through many machine accounts. At each level the worker runs next the party with the smallest counter, and within one originating account it runs calls in the order they came. A party that comes back after being idle starts at the smallest counter of the parties waiting beside it, so idleness saves up nothing, and a worker drops the counter of a party with nothing waiting. The counters are each worker's own, and no worker asks another about them. This is the established method of fair queuing. One account cannot starve another on a shared service. Each account's calls in a worker's queue are held to its weighted share of the queue ([Admission](#admission)), and while both have calls waiting, each gets the share of the worker's service its weight gives it, on every worker. An account whose calls all go to one key's worker gets that worker's share only.

### Admission

A worker's queue never overflows, no sender waits on a timer, and no cycle of waits can form. The queue's room is shared by the same weighted rule as the room for kept resources.

- **A fixed allowance.** Every link may carry a small fixed number of calls to a worker before any grant. The worker queues such a call if it has room and the call's account holds less than its weighted share of the queue, taken over the accounts with calls there, so an account alone may fill it. Otherwise it refuses the call with `busy` at once.
- **Only roots wait.** A **root** is a client, or a worker calling for no call it serves, such as work it started itself. A root with more to send than its allowance says so, and the worker notes it as waiting, under its calling account, up to a fixed bound for each account. A root past that bound gets `busy` as a definite answer and is not noted, and it does not ask again by itself; it returns `busy` to whatever started it. A worker that sends while it serves a call never waits for a grant. When its allowance is used and the callee has no room, it gets `busy` at once and fails the call it serves, and so on up to the root.
- **The root waits where the room is short.** The worker that refused with `busy` notes the root as waiting there, if that root's account is within its bound, and its `busy` says so as it travels back. So a root refused at a deeper hop waits for that hop's room, and its grant comes from there, not from the first hop. When it comes, the root sends its call again from the top.
- **What reaches the root.** A refusal at a worker's entry, before the call runs, keeps its kind. A failure that comes back from a call that already ran at some hop is no refusal before the run. It reaches the root as `busy` only if no hop on the way took an effect claim ([R8](foundations.md#r8-effect-keys)), and otherwise as an outcome that may or may not have taken effect, so no caller hears a definite answer after a partial change. A root holds no room on any worker while it waits, so services that call each other in a cycle cannot wait on each other.
- **Grants as room frees.** When a call ends and room frees, which is the event, the worker grants room to waiting roots, at most a small bounded number at once beyond its room, chosen by the fair order above. A waiting root sends when its grant comes, with no retry and no clock.
- **Release.** A worker drops a grant or a waiting entry when the link it came on closes or membership ends the sender's start.
- **`busy` is definite.** A call refused with `busy` never ran, and the refusal is never recorded, never passes an effect claim, and so is never replayed to a later copy of the call. Any caller may send it again, at once to another worker, or, as a root, when its grant comes.

A worker keeps state only for its queue, the roots waiting on it, at most a bound for each account, and the few grants outstanding, never for each pair of a caller and an account. So the cost does not grow with the nodes of the cluster or the accounts it serves, and a shared service that forwards calls for thousands of accounts keeps state only for the calling accounts waiting on it, with their originating accounts counted inside each one's share.

## Isolation

### Caches and dedup per compartment

A cache or a dedup shared by two compartments tells one of them, by how fast it answers, what the other holds. So every cache and every dedup that NoXerve keeps is keyed by compartment, and nothing private is shared across compartments.

- **Stored bytes.** A blob or a content chunk is stored and asked for by a store id that hashes its compartment with its content hash. Two users who store the same bytes keep two copies with two ids. Only the `public` compartment's bytes keep one id for everyone.
- **Effect keys.** An effect record is keyed by the calling account and the effect key, so another account that sends the same order id learns nothing about whether it was taken ([R8](foundations.md#r8-effect-keys)).
- **The package store and the cache of compiled code.** A node keeps a private package, and the code compiled from it, once per compartment that installs it. NoXerve itself, the shared services and packages signed as public are kept once for the node.
- **Read caches and checked credentials.** A worker's caches of state it read, of blobs, and of credentials and handles it has checked are each worker's own and keyed by compartment.

### Refusal looks like absence

Where telling a refusal apart from absence would tell one account that another's object exists, the refusal is absence. A name in another compartment resolves to nothing, with the same answer as a name nobody has, because a name is looked up only in the caller's compartment and the shared services, and another compartment is never consulted. `dynamic`'s list of services shows the caller's own installations and the shared services only. A grant to an unknown account commits as any grant does. A use of a sealed handle whose target is in another compartment, but whose check fails, gets the same answer, on the same path, as a use of a handle to no object. Accounts and their labels are known to the administrators and to each account itself; one user learns another's account id only from that user.

### Domain separation

Every hash that mixes a compartment into its input derives its key from a context string of its own purpose, in BLAKE3's key derivation mode, such as `noxerve 2026 compartment store`, and encodes the compartment so that no two compartments give the same bytes. A user's compartment is the byte 0 followed by the 12 bytes of the user's account id. A reserved compartment is the byte 1, then one byte that holds the length of its name, then the name. Every field of the input after the compartment carries its length in front of it in the same way, as 4 bytes. The encoding is injective, and a user's compartment never encodes like a reserved one, whatever the user's id or label, so a user labelled `public` or `cluster` gets nothing of those compartments. The same holds for store ids, effect records, cache keys, control sockets and group keys.

### Processes

A trust domain never holds workers of two compartments ([security.md](security.md#process-groupings-the-programs-policy)). Speculative execution reads across stores within a process, so a program puts workers of different users, and of a user and the cluster, in different processes, under every grouping it offers.

## Administrators and owners

### Reading a user's data

An administrator manages freely, and reads nothing. Being an administrator gives no handle to any account's objects. Reading a user's data, for anyone but that user, needs one of two things.

- **An approval** signed by k of n owners with the owner key, which names the account, the objects, the operations, who receives the result, and an approval id.
- **A consent** signed by the user with their account key, which names the same.

Each is used once, and the mark of its use is permanent. Each account has a **consent register**, kept by the service manager in that account's compartment, in which an approval id is set once by compare-and-set and never collected. It grows by one small entry per approval or consent, which is charged like its audit record ([Audit](#audit)). The worker where the read enters, which hosts the first object it names, does the following in its NoXerve, as the authority for one handle placed in front of the read ([handles.md](handles.md#handles-in-front-of-handles)).

1. It checks the signature, the account and the objects named.
2. It sets the approval id as used in the account's consent register, naming the read's request id and the versions of the objects it reads. If the id is already set for another request, or withdrawn, the read is refused with `denied`. The hosting worker keeps those versions readable for that request until the requester acknowledges the reply. A repeat of the same request, after a lost reply, finds its own request id and reads the same versions again, so a retry never spends a second use or reads newer data, and it appends no second audit record, since the first names the request.
3. It appends a record of the access to the user's audit log and waits until the append is stored.
4. Only then does it read, and every other worker that serves a part of the same read checks that the register names that request.

Before it is used, an approval is withdrawn by k of n owners, and a consent by the user, by setting its id as withdrawn in the same register. The register and the audit record name the objects and operations, never the data read, which goes only to the receiver named, over its link. The owning service's code takes no part, and sees an ordinary use.

```mermaid
sequenceDiagram
    participant R as Requester
    participant W as Hosting worker's NoXerve
    participant C as Account's consent register
    participant A as User's audit log
    participant S as Service's state
    R->>W: read, with an approval or a consent
    W->>W: check the signature, the account and the objects named
    W->>C: set the approval id as used, for this request
    C-->>W: set, or already set for this request
    W->>A: append the access
    A-->>W: stored
    W->>S: read the objects named
    S-->>W: data
    W-->>R: data, to the receiver named
```

### What an administrator cannot do

- **Sign as a user.** An account's key chain starts with the key the user presented when the account was made, which the user signs the creation with. A later key is added only by a statement signed by the current key, which names the chain's tip and commits by compare-and-set on it, so rotations form one line and an old key cannot add a branch. Replicas merge the chain by union, so no write can take a rotation back out, and an administrator, who writes the account entry but not the key chain, can neither add a key nor roll one back. A user who lost their key gets a new one only by a recovery that k of n owners sign, which is recorded in that user's audit log.
- **Install into a user's deployment.** Only the user's key, or a machine account of theirs for the entries delegated to it, signs its epochs.
- **Grant themselves the role, or keep it.** The roles entry is the owners'.
- **Change who is trusted.** The trust set, its publishers among them, is the owners', so an administrator can install only shared services and NoXerve releases that trusted publishers signed. That requirement is what stands in place of consent for code that runs over other accounts' state, which is the platform, the service manager and the shared services. A user who installs their own service needs nothing more, even though it keeps state for its callers.
- **Erase an account, or stop its user erasing it** ([below](#erasure)).
- **Act unseen.** An administrator's change takes effect only once its audit record is stored.

What administrators can do is listed in the [threat model](security.md#threat-model). They can suspend an account, set its budget to nothing, stop its services and take nodes away. Each of these is signed by the administrator who did it and recorded.

### Erasure

Erasing an account's data cannot be undone, so it needs k of n owners or the user's own signature, never an administrator's. An account entry keeps its suspension apart from its other fields, with an epoch of its own, and a user may suspend their own account. An erasure names the account and the suspension epoch, and takes effect by compare-and-set on that epoch alone. It fails if the account was reinstated since, and no other change of the entry, such as an administrator's, can stop it. A suspension the user made is lifted only by that user or k of n owners, so an administrator cannot stop an erasure by reinstating the account either. The records of an erasure and of a consent withdrawn that the user causes are charged to the cluster, never refused for `quota`. Its revocation of the account's credentials is the suspension's, which came first, so the erasure cannot race it. The account's audit log is kept, and the owners can read it.

**How it reaches everything.** The erased status of the account entry is the event. Every worker that keeps anything in the account's compartment, or state kept for the account as a caller in another installation, watches that entry while it keeps it, and removes what it keeps when the entry says erased; workers in each installation do so for their own part, so an erasure across many installations runs in each at once. A worker of a node that was offline or rejoins reads the entry of each compartment it finds on its disk before it serves any of it. Blobs and caches are kept per compartment, so they go with it, and store ids, effect records and checked credentials of the compartment are dropped. The erased account's credential floor stays, raised by its suspension, so no credential of it works again. NoXerve keeps no backups in its core; copies taken outside it, such as disk snapshots, are beyond an erasure, and an erasure cannot be undone from them by NoXerve ([security.md](security.md#known-limits)).

## Audit

- **What is recorded.** Every change of the cluster record, signed by the administrator who made it; every approval, consent, withdrawal, erasure and recovery, with the owners' or the user's signature; every access made under an approval or a consent, signed by the hosting worker's peer key; and every change of the roles entry.
- **Where it lives.** Each account has an **audit log**, a `log` in its own compartment, kept by the service manager. Only the worker that hosts an object read under an approval or a consent, which appends with its own handle that may only append ([handles.md](handles.md#handles-in-front-of-handles)), and the service manager, for everything else, get such a handle. Changes and accesses that concern one account go to that account's log. Changes that concern no account, of nodes, shared services, the platform and roles, go to the **cluster audit log**, in the `cluster` compartment.
- **Who owns it, and who pays.** An account's audit log belongs to that account. A record that the user causes, such as a consent they sign or withdraw or an access made under it, is charged to that account; a record that administrators or owners cause, their withdrawals among them, is charged to the cluster, so a budget set to nothing never stops a record of what was done to that account. One user can therefore make the cluster store only the records of what others do to them, which grow with the administrators' and owners' actions, never with that user's own. The cluster audit log belongs to the cluster.
- **How it grows.** One entry for each recorded act, of a fixed small size, naming accounts, objects, operations, ids and signatures, never data. A log is never compacted, so it grows with the acts on its account for as long as the account exists, and an erased account's log is kept.
- **Usage.** Administrators see each account's use of each resource, its budget, credits and fair shares, though never its contents.
- **Who reads it.** An account reads its own audit log in full, at any time. Administrators and owners read the cluster audit log, and every account reads its entries that name no account. Anyone else reads an account's audit log only as they read any of its data, with an approval or that account's consent.
- **Why it cannot be cut quietly.** Each entry names the hash of the entry before it and is signed by whoever made it, so a log that loses or changes an entry no longer chains. Audit logs are declared `byzantine` (planned, [foundations.md, section 15](foundations.md#15-faults)), so their replicas are on distinct nodes and fewer than a third of them that lie cannot drop an acknowledged entry, since every read quorum holds an honest replica that has it. On three nodes that is f = 0, so no lying replica is outvoted there, and the signatures below are what catch it. Each replica signs its acknowledgement of an append, and the appender stores the quorum of acknowledgements beside the entry, on every replica, as the entry's certificate, so any reader can check it. A replica that later serves a log without an entry it acknowledged has signed a contradiction, a proof that evicts it. A user's client keeps the count and hash of the newest entry it has read, and refuses a later read that does not extend it. No access under an approval happens, and no change of the cluster record takes effect, before its entry is stored, so there is no window in which something is done and not yet written. **The limit.** A log can be cut with no proof left only if every replica that acknowledged the cut entries lies and no reader kept a hash past them, so entries that nobody has read yet can be lost when all their replicas lie together.

## What whoever runs a node can read

Whoever runs a node's hardware can read that node and act as what runs on it, and a node with a worker of the identity service or of a shared service reaches beyond itself. That is one rule, stated with its reach and its planned mitigations as a [known limit](security.md#known-limits). For a user, nodes reserved to them keep their own installations off other operators' nodes. The service manager's records of them, the identity service and what shared services keep for them still go wherever placement puts them, so an administrator who runs nodes can read those.

## What a service author sees

Nothing of this document reaches a service's code. Its author writes functions, calls, state, objects and the caller, and NoXerve does the rest.

- **What a function may keep.** The packer works out, for each function, the most it may keep for one caller. It is zero for a function that returns no session, callable or handle and keeps no state keyed by the caller, which is most functions. For the others it follows from the declared sizes of what they keep. The caller's NoXerve reads it from the callee's interface description and attaches that much credit to each call by itself.
- **Credit along a chain.** NoXerve passes credit down a call tree by itself, out of what each call brought while the calling account stays the same, and out of the installation's allotment where it changes.
- **State for a caller.** State that a service keys by the caller is the caller's; there is nothing to declare, and no switch that depends on how the package is installed.
- **Refusals.** The refusals this document adds are definite failures, since a call refused by them never ran ([sdk-next.md](sdk-next.md#errors)). `Denied` stays for authority, a call not allowed whatever happens. `quota` and `insufficient-credit` are limits, so they arrive as `Refused`, never recorded, and the same call may succeed once the account frees credit or carries more. `busy`, from a full queue or a full room for kept resources, arrives as `Busy`, one new definite case, never as `Unavailable`, which says an outcome is unknown; a call that got `Busy` may always be sent again.

## The decision checklist

1. **Tier.** Credits are a runtime primitive, [R15](foundations.md#r15-credits-planned). Accounts, compartments, carried credit, the fair order and admission are mechanisms of NoXerve inside each worker, built from runtime primitives. Deployments, the cluster record, consent registers and audit logs are state of the service manager, a service.
2. **Rung.** Charging, freeing, carrying credit, the fair order, admission and every isolation check are local (rung 1). Membership, roles entries and key chains merge (rung 2). A commit of one deployment or one cluster record entry, a reservation, a mint or burn, a close of a dead start's row, a key rotation and the use of an approval are compare-and-sets on one key's replicas (rung 3), each needed because two of them must not both win, and a reservation happens once per step, not per charge. Nothing uses rung 4, and nothing coordinates across accounts.
3. **Logical time.** Budgets count stocks, never rates. Fair order counts fuel. Credits move on charges, frees, asks, offers, departures, verdicts and the end of each kept resource. Grants come as room frees, and only roots wait for them. Records move by epochs, roles by the roles epoch, credentials by floors. Nothing expires and nothing waits on a clock; an ask ends with its call's deadline, which the caller chose.
4. **One owner.** Accounts' credentials and clients' credit are the identity service's; deployments, the cluster record, consent registers and audit logs the service manager's; credits, carried credit, fair order, admission, compartments and the checks NoXerve's; budgets the administrators'; allotments each user's.
5. **Laws and tests.** [Below](#laws-and-tests).
6. **Declare what.** A user declares installations, grants and allotments; an administrator declares budgets, weights and reserved nodes. Neither names a worker, and only a node entry names a node. A service's author declares nothing new.
7. **Depth and span.** A charge is one local step on the path the use already takes; a fair choice is one local comparison. A call's envelope gains the calling and originating accounts and the carried credit, and a reply's envelope the credit it gives back; checking carried credit against what a function may keep is one comparison at entry. A reservation adds a quorum write once per step, ahead of use, and an ask only when a worker runs short.

## Laws and tests

All planned.

- **One owner.** Every object has one owning account, or belongs to the cluster, and one owning service, tested by `every_object_has_one_owning_account`.
- **Names never collide.** Names are pairs of a compartment and a name, the coproduct of each compartment's names, tested by `names_of_two_compartments_never_collide`, `a_name_in_another_compartment_resolves_as_absent`.
- **Domain separation.** The compartment encoding is injective and keeps reserved compartments apart from users', tested by `a_user_named_like_a_reserved_compartment_gets_nothing`, `two_users_storing_the_same_bytes_share_no_store_id`, `an_effect_key_of_one_account_tells_another_nothing`.
- **Credits.** The laws of [R15](foundations.md#r15-credits-planned), tested by `credits_are_conserved`, `a_worker_never_spends_credits_it_does_not_hold`, `a_change_of_allotment_is_minted_or_burned_once`, `a_dead_starts_credits_are_claimed_once`, `a_repeated_gift_answer_gives_nothing`, and in the seeded simulation, `a_death_only_loses_credit`, `a_crash_in_place_loses_at_most_a_finer_step`, `every_free_returns_to_the_ledger_that_paid`, `a_retried_write_is_charged_once` and `every_discarded_byte_is_freed_once`.
- **Calls.** `the_calling_account_matches_the_handle`, with a planted bug that takes the account from an argument, and `a_backend_call_acts_for_the_installation_and_is_not_refused`, and `the_originating_account_is_the_checked_calling_account_where_it_changes`.
- **The caller pays.** `a_call_with_too_little_credit_is_refused_at_once`, `a_kept_resource_returns_its_credit_when_it_ends`, `a_worker_passes_on_no_more_credit_than_it_received`, `credit_changes_ledger_only_where_the_calling_account_changes`, `a_shared_service_pays_nothing_for_what_it_keeps_for_a_caller`, with a planted bug that charges the serving worker's own allotment, and `a_full_worker_keeps_each_account_to_its_share`.
- **Deployments.** `a_commit_of_one_deployment_waits_for_no_other`, `a_deployment_is_bounded_by_its_account_entry`, `a_worker_refuses_an_installation_its_account_did_not_sign`, and homeostasis per record, `each_deployment_is_reconciled_on_its_own`.
- **Fair shares and admission.** In `noxerve-sim`, each held to the bound of its law, `an_account_gets_its_weighted_share_of_a_busy_worker`, `machine_accounts_share_their_parents_weight`, `a_worker_queues_at_most_its_room_and_its_bound_of_grants`, `a_waiting_root_is_granted_when_room_frees`, `a_root_waits_on_the_hop_that_refused_it`, `an_account_at_its_share_of_the_queue_is_refused`, `services_calling_in_a_cycle_never_deadlock`, `busy_is_a_definite_failure`, and `admission_state_grows_with_waiting_accounts_only`, at 3,000 nodes.
- **Administrators and owners.** `an_administrator_cannot_sign_for_a_user`, `a_rotation_cannot_be_rolled_back`, `a_read_of_a_users_data_needs_an_approval_or_a_consent`, `an_approval_is_used_once_whatever_repeats`, `a_withdrawn_consent_is_refused`, `no_access_before_its_audit_record_is_stored`, `an_erasure_needs_the_owners_or_the_user`, `an_administrator_cannot_stop_a_users_erasure`, which tries both changing the entry and lifting the user's suspension, `erasure_reaches_a_rejoining_node`, `an_administrator_cannot_roll_back_past_the_platform_floor`, `narrowing_a_users_nodes_needs_their_signature`, `a_repeated_read_reads_the_versions_of_its_first_use`, `a_cut_audit_log_is_detected`.
- **Processes.** `a_process_never_holds_workers_of_two_compartments`.

## What NoXerve does not build

These are listed with their reasons in [decisions.md](decisions.md#what-noxerve-does-not-build).

- no root account and no superuser, and no role that reads users' data, erases it alone or acts without an audit record;
- no single queue of deployment epochs, and no deployment shared by all users;
- no cluster-wide or per-node counter, and no process on a node that counts quotas;
- no cache or dedup of private data across compartments;
- no priority a caller can set on a call, and no exception for kernel mode;
- no defence against whoever runs a node's hardware.

## Decisions to confirm

Each item below is a default this design proposes. Each is **proposed, the owner confirms**.

1. **Credits between installations.** None. An allotment stays with its installation; installations that declare none share what is left equally, and a user moves allotment between installations by a new epoch of their deployment.
2. **Budgets per node.** No cluster-wide or per-node counter is kept. Placement is salted by the account id, so one account's data spreads over the nodes. Each replica already knows what it stores for each account, so while its disk is full it refuses, from that local state alone, a new write of an account past its weighted share of that disk, the share taken over the accounts that store data on it. Repairs and regeneration, which restore replicas the account was already charged for, are never refused.
3. **Links shared by account.** Deferred. Each worker has its own links, and the transport shares a link's bandwidth by connection, so an account with more workers on a node gets more of its links; this stays a known limit ([security.md](security.md#known-limits)).
4. **Keys users hold themselves.** Later, as encryption in the client or the SDK, so that data stored under keys no node holds is safe from node operators.
5. **A directory of accounts.** None in the core.
6. **Erasure.** It needs k of n owners or the user's own signature. A user may suspend their own account and erase it, and the erasure is a compare-and-set on the suspension epoch alone. A suspension the user made is lifted only by that user or k of n owners, and the records the user causes by erasing or withdrawing a consent are charged to the cluster, so no administrator can stop it, as [above](#erasure).
7. **Credit for clients.** A client allotment in the account entry, held by the identity service's part for that account and lent per connection, as [above](#the-caller-pays-for-what-it-makes-a-service-keep).
8. **Costs.** The cost of a charge, a reservation, a fair choice, admission, the envelope's new fields, frees routed back to the paying ledger, contention on the mint register, weight lookups and the size of credential floors in the trust set is measured in the costs harness before the formats are fixed.
9. **Four bands,** protocol, replication, call and bulk, in that order, with a fixed minimum share for bulk and no priority callers set.
10. **The steps.** A row's step is a fixed fraction of its writer's even share, and the finer step kept in a worker's folder a fixed fraction of the row's, so a crash in place loses little and a lost node at most a step per start.
11. **Admission.** The fixed allowance of a link is one call, queued only while its account holds less than its weighted share of the queue. A worker grants at most four waiting roots at once beyond its room, and notes waiting roots up to a fixed bound for each account, past which a root gets a definite `busy`.
12. **Who a call acts for.** The calling account decides authority, payment and keying. The originating account is set from the checked calling account at each hop where the calling account changes, and only splits that account's fair share. The fair order nests by calling user, then calling account, then originating user, then originating account, and the cluster's weight as a calling account is one user's default weight.
13. **Machine accounts** are delegated sub-accounts in their parent's compartment and inside their parent's weight.
14. **Audit.** Records are charged to the user who causes them, or to the cluster for administrators' and owners' acts; audit logs are declared `byzantine`, which on three nodes means f = 0, with signed acknowledgements and the client's check of the chain.
15. **Key rotation** commits by compare-and-set on the chain's tip, with union only as the replicas' merge, so no old key can add a branch or freeze the account.
16. **The platform entry and shared services,** NoXerve's release, the service manager's installation and every shared service, are changed by an administrator, within the packages trusted publishers signed, which stands in place of consent for code that runs over other accounts' state.
17. **The SDK's errors.** One meaning per case. `Denied` is for authority only. `quota` and `insufficient-credit` arrive as `Refused`, a definite failure that may succeed after the account frees credit or carries more, and `busy`, from a full queue or a full room for kept resources, as `Busy`, a new definite failure that may always be sent again. Neither is ever recorded.
18. **Node entries.** A node entry that lets a node hold other accounts' data is changed by k of n owners, since whoever runs the node can read it. Reserving a node to an account, or narrowing the nodes an account may use, needs that account's signature or k of n owners.
19. **The platform floor.** The oldest release of NoXerve and of the service manager that may be installed is set by k of n owners, so an administrator cannot roll back past a security fix.
