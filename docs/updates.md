# Availability and updates without downtime

Terms, boundaries, versions and owners are defined in [model.md](model.md).

Status: partly built. Health in membership and the checks of `cargo noxerve pack --previous` are built; majority cutover, the serving epoch, the lifecycle exports `health` and `drain`, supervision handoff and updates of NoXerve itself are planned. This is the design that the platform, the SDK and any service manager implement.

## The goal

**No planned downtime, ever.** Installing, updating, restarting and scaling a service never stops it from serving, and neither does updating the service manager or NoXerve itself. Unplanned failures are survived automatically up to the limits below.

No distributed system can promise availability in every situation. A network partition leaves the minority side unable to reach a majority, and losing more workers than a service was sized for loses service. NoXerve's promise is precise:

- **Planned operations** (updates, restarts, scaling, the service manager's own updates, updates of NoXerve) never interrupt a service that follows the rules below.
- **Unplanned failures:** a service with `n` workers keeps serving with up to `f` of them lost, where its state kinds decide `f`. Coordination-free state (maps, and later counters and sets) needs one live worker. Quorum state (registers, holds, and later queues) needs a majority, so `f = ⌊(n − 1) / 2⌋`.
- **Recovery is automatic:** crashed workers restart, the work of dead nodes moves by placement, and no operator action is needed.

## Majority cutover

A service moves from version A to version B in waves, and at every moment either A or B, never both, holds a majority.

```mermaid
sequenceDiagram
    participant S as Service manager workers
    participant A as A workers (old)
    participant B as B workers (new)
    S->>A: drain and stop a minority of A, chosen by placement
    S->>B: start B in their place
    B->>B: sync state, warm up, report healthy (not serving yet)
    Note over A: the A majority keeps serving every call
    S->>B: grow B to a majority (surge workers if capacity is short)
    S->>S: fenced quorum write: the serving epoch moves from A to B
    Note over B: new calls go to B
    A->>A: finish in-flight calls; hand off or close sessions
    S->>B: replace the remaining A workers with B
```

1. **Replace a minority.** Fewer than half of A's workers are drained and replaced by B workers. Which ones is computed with placement, so every worker of the service manager agrees without a coordinator. B workers start, sync the declared state and warm up, but take no calls yet. A's majority serves everything.
2. **Health gate.** B workers report healthy through the `health` export. Until enough of them do, the update waits.
3. **Grow B to a majority.** If capacity would drop below what the service needs, surge workers are started first.
4. **Flip.** A fenced quorum write moves the service's **serving epoch** from A to B. Routing sends new calls to B. Because only one version can hold a majority, A and B can never both be the authority over replicated state.
5. **Drain A.** A finishes in-flight calls. Sessions are handed off to B where the service supports it; otherwise they close and the client library reconnects the client to a B worker.
6. **Finish.** The remaining A workers are replaced with B.
7. **Roll back by itself.** If B's health drops at any step, every worker of the service manager sees it in the replicated state and applies the previous epoch's content under a new epoch. Nobody has to decide.

The service manager's waves replace workers that hold quorums for holds and registers last, one at a time, and never while only a bare majority answers, because losing one more voter mid-update would stop the quorum.

## The service manager updates itself

A service manager is never in the data path: workers call each other directly. While it is restarting on a node, the workers there keep serving; only control actions on that node (start, stop, apply) wait.

- **On one node:** version B of the service manager's daemon starts next to A and takes over supervision of the node's running workers, so nothing restarts. Then A exits. NoXerve provides only that workers outlive the daemon that started them (supervision handoff, planned); how a service manager installs and starts its daemon is that service's own design. Today each worker is a process of its own, which can outlive the daemon; how workers that run in the host a daemon embeds outlive that daemon is an open item of [the move](roadmap.md#the-move-to-the-webassembly-library).
- **Across nodes:** the same majority cutover, node by node in placement order. The deployments and the cluster record live in the service manager's own quorums, so B takes over each of them only once B holds a majority of its replicas ([users.md](users.md#deployments-one-per-user)). If B misbehaves, A's majority still holds the previous epoch.

## Updating NoXerve itself

NoXerve, the WebAssembly library that every service on a node links, updates itself through its own signed packages ([packages.md](packages.md#noxerve-itself-as-a-package)), without planned downtime. All of this is planned, as steps 10 to 12 of the [roadmap](roadmap.md#the-move-to-the-webassembly-library); the design is:

- **Staging.** The host checks the package's digest, signature, revocation, signing role, the host interfaces it needs and its WebAssembly features over the raw bytes, before anything unpacks it (rules H3 and S1). It stores the package once in the node's package store, by its digest, compiles it to machine code ahead of time, and recompiles services' components if the virtual machine changed, so that activation never waits for the compiler. The store keeps `current` and `previous` pointers to NoXerve's versions, replaced atomically, and the staged version waits beside them with a count of tries; at boot the host loads `current`, a start that fails uses a try, and at zero the host starts `previous` again.
- **Activation by a rolling restart of workers** (step 10). In each of its processes, the host stops its workers, each closing its own links, and links the new version in their place from durable state at a later incarnation. Peers see the node's workers as starts that were superseded, register replicas and hold voters recover from the data directory, and services keep their stores; a handle fails once with `unavailable`. A node restarts a worker only when, in its own view, no other member of its replica or hold-voter sets is restarting or not serving.
- **Activation by live swap** (step 11, later). Each worker's old NoXerve is quieted until it waits on nothing, exports its state, and the new release, already compiled, imports it; sockets, QUIC connections, services' stores and compiled code do not move. If the import fails, the old release resumes. It needs the finished core, where everything NoXerve owns is its machines' state (rule M1).
- **Waves and rollback.** Nodes take the new version in waves computed by placement over the staged nodes, a canary first, then a majority, then the rest. A node is good once its own checks pass and peers have counted fresh heartbeats from it at the new version in their own rounds; every wait ends on an event, never on a timeout. A rollback is a new epoch of the cluster record's platform entry, where NoXerve's release is installed, with the previous version, applied the same way, and never past the platform floor that k of n owners set ([users.md](users.md#the-cluster-record)).
- **The host's own track.** The host changes rarely, through the channel of the program that embeds it, such as a signed package of NoxSystem's node program or an app's own store. A restart of the host restarts every worker on its node at later incarnations.
- **Version skew.** Each of the five version numbers in [model.md](model.md#five-version-numbers-each-with-one-owner) has its own rule. Services and NoXerve are matched by API level: level L is `noxerve:platform@1.L.0`, a service runs where NoXerve serves its `[service] min-level`, and the level follows the group, not the node, rising by a fenced write once every node that hosts the group serves the new one ([roadmap.md](roadmap.md#versions-and-levels)); a change of a stored or replicated format is one-way, so a group that has used it does not go back below its level, and NoXerve rolls back only to a version that serves the level each group runs at; NoXerve and the host by versions of the host interface, each release running on the two before it; NoXerve and NoXerve by the envelope range that each hello carries, negotiated per link, release N speaking N−1; state snapshots and durable files by expand, then contract.

## The rules every service follows

The service rules are S1 to S10 of [contract.md](contract.md#the-contract); what nothing enforces yet is in the [hardening list](security.md#services-and-their-rules). Majority cutover leans on two of them in particular. S7 (compatible with the previous version) lets A and B run side by side; a change comes in two steps, expand then contract, and `cargo noxerve pack --previous` checks it ([packages.md](packages.md#evolution)). S5 (start and stop fast) matters because waves wait for workers. Cutover also needs every service to export `health` and `drain` (planned), so that cutover knows when B is ready and when A is done.

Chaos tests (planned) will run a service's tests while killing, restarting and upgrading its workers, on the deterministic network simulator, so that a broken rule shows up before release.

## What this needs from the platform

- the package version of each worker in membership;
- a per-service serving epoch, written by fenced quorum;
- `health` and `drain` in the lifecycle exports;
- session handoff, or automatic reconnect in the SDK;
- `noxerve:platform/process` for a kernel-mode service manager, and supervision handoff: workers outlive the daemon that started them;
- NoXerve itself as a signed package, with the version of each node's NoXerve in membership and updates of it in waves;
- the service management interface `manage` (built), so shells and tools work with any service manager;
- surge capacity: `[workers] surge` in the manifest.
