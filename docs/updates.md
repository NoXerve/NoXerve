# Availability and updates without downtime

Status: partly built. Health in membership and the checks of `cargo noxerve pack --previous` are built; majority cutover, the serving epoch, the lifecycle exports `health` and `drain`, and supervision handoff are planned. This is the design that the platform, the SDK and any service manager implement.

## The goal

**No planned downtime, ever.** Installing, updating, restarting and scaling a service never stops it from serving, and neither does updating the service manager itself. Unplanned failures are survived automatically up to the limits below.

No distributed system can promise availability in every situation. A network partition leaves the minority side unable to reach a majority, and losing more workers than a service was sized for loses service. NoXerve's promise is precise:

- **Planned operations** (updates, restarts, scaling, the service manager's own updates) never interrupt a service that follows the rules below.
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

- **On one node:** version B of the service manager's daemon starts next to A and takes over supervision of the running worker processes. They are not children that exit with A, so nothing restarts. Then A exits. NoXerve provides only that worker processes outlive the daemon that started them (supervision handoff, planned); how a service manager installs and starts its daemon is that service's own design.
- **Across nodes:** the same majority cutover, node by node in placement order. The deployment state lives in the service manager's own quorum, so B takes over the deployment only once B holds a majority. If B misbehaves, A's majority still holds the previous epoch.

## The rules every service follows

The service rules are S1 to S10 of [contract.md](contract.md#the-contract); what nothing enforces yet is in the [hardening list](security.md#services-and-their-rules). Majority cutover leans on two of them in particular. S7 (compatible with the previous version) lets A and B run side by side; a change comes in two steps, expand then contract, and `cargo noxerve pack --previous` checks it ([packages.md](packages.md#evolution)). S5 (start and stop fast) matters because waves wait for workers. Cutover also needs every service to export `health` and `drain` (planned), so that cutover knows when B is ready and when A is done.

Chaos tests (planned) will run a service's tests while killing, restarting and upgrading its workers, on the deterministic network simulator, so that a broken rule shows up before release.

## What this needs from the platform

- the package version of each worker in membership;
- a per-service serving epoch, written by fenced quorum;
- `health` and `drain` in the lifecycle exports;
- session handoff, or automatic reconnect in the SDK;
- `noxerve:platform/process` for a kernel-mode service manager, and supervision handoff: worker processes outlive the daemon that started them;
- the service management interface `manage` (built), so shells and tools work with any service manager;
- surge capacity: `[workers] surge` in the manifest.
