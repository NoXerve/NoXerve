# Zero center

NoXerve has zero center: no node, process or group of them that the rest depends on. The rule binds the protocol and the runtime library, and every service built on them inherits it. This document states the rule, the tools that make it possible, and the limits that physics and theory put on it.

## The rule

- **No node, process or committee is special**, by configuration or by code. Every worker of a group runs the same protocol with the same rules. Each worker is its own process, so a crash takes down one worker only.
- **One worker may do a job, but nothing depends on that worker.** If it is lost, another takes over, and three things hold: the next one is **deterministic**, because every worker computes the same order from the view it already has; the handover is **cheap**, because it asks only the job's few voters, however large the group is; and it is **correct**, because the state is on a majority and the epoch refuses what the former holder still sends ([replication.md](replication.md#hold-leaderless-quorum)).
- **No single failure, and no failure of a minority of a key's replicas, may block that key.** There is no failure bound for the root cluster as a whole: a failure stops only the keys whose replica sets it puts over their bound ([foundations.md, section 15](foundations.md#15-faults)).
- **A leader may appear only as an optional speed-up**, never as a requirement for correctness. If it disappears, any other replica can carry on.

## Distributed protocol, local edges

The protocol is fully distributed: nothing in it is tied to one node. Some things cannot be distributed: a GPU, a disk, a device, a node's processes, a system that runs as a single instance. Each is wrapped in a service that is deliberately not distributed (a per-node service), and other services use it through its interface like any other service. If that node is down, the thing it wraps is unavailable, which is a fact about the hardware, not a center in the design. The edge may be local; the protocol never is. See [architecture.md](architecture.md#distributed-protocol-local-edges).

## The coordination ladder

Different state needs different amounts of agreement. NoXerve always uses the **weakest form that is correct** for the job, because every step up costs messages, latency and availability. Which form is correct follows from the laws of the operations involved: an operation needs coordination only when the operations that may run concurrently with it are not invariant-confluent (see [foundations.md](foundations.md#when-coordination-is-needed)).

| Rung | Form | Messages | Works on the minority side of a partition | Used for |
|---|---|---|---|---|
| 1 | **Computed** | none | yes | placement, replica sets, which worker handles a key |
| 2 | **Coordination-free** (CRDTs) | gossip, in the background | yes | state kinds `map` (last writer wins per key) and `log` (one log per writer); later `counter`, `set` |
| 3 | **Leaderless quorum** | one or two round trips to a majority | no | keyed state with `linearizable` (`register` today) and holds (the kind `hold`); the epoch counter that fences each key |
| 4 | **Leaderless consensus** | a consensus round on a majority | no | state kind `queue` (planned) |

```mermaid
flowchart TD
    q1{"Can every worker compute<br/>the answer from shared inputs?"}
    q2{"Can concurrent updates<br/>be merged afterwards?"}
    q3{"Is it read and write of a value,<br/>or one holder per epoch?"}
    l1["Rung 1: computed<br/>(rendezvous placement)"]
    l2["Rung 2: coordination-free<br/>(CRDT: keyed state with merge, counter, set)"]
    l3["Rung 3: leaderless quorum<br/>(linearizable keyed state, hold)"]
    l4["Rung 4: leaderless consensus<br/>(queue)"]
    q1 -- yes --> l1
    q1 -- no --> q2
    q2 -- yes --> l2
    q2 -- no --> q3
    q3 -- yes --> l3
    q3 -- "no: one agreed order" --> l4
```

**Rung 1: computed.** When every worker can work out the answer from inputs it already has (the group's salt, the membership view, the node profiles), it does not ask anyone. Rendezvous placement is the main example. See [placement.md](placement.md).

**Rung 2: coordination-free.** A CRDT (conflict-free replicated data type) accepts writes on any replica and merges replicas in any order to the same result. A `map` entry carries a tag of (counter, writer id, incarnation), where the counter is the writer's Lamport counter; on merge, the higher tag wins. A write made from a `register` value also names that value's tag as its premise, which ranks before the tag, so the map keeps the register's order ([foundations.md](foundations.md#mixing-rungs)). No wall clock enters either (see [platform.md](platform.md)).

**Rung 3: leaderless quorum.** A `register` gives linearizable reads and writes without a leader, as in the ABD algorithm (Attiya, Bar-Noy and Dolev, 1995). A write asks a majority for the highest tag, then stores the value with a higher tag on a majority; a tag is a (epoch, sequence) stamp and the writer. A read collects a majority, takes the highest tag, and writes it back to a majority before it returns, so a later read cannot see an older value. The epoch that fences a key's operations comes from an epoch counter on the same replicas, run the same way, so every worker shares it. A hold is such an epoch counter whose increments name their holder: at most one holder per epoch.

**Rung 4: leaderless consensus.** A queue needs every replica to agree on one order of operations. This needs consensus. NoXerve will use a leaderless protocol (EPaxos and CASPaxos are candidates), so that any replica can propose. This is planned, not built.

See [replication.md](replication.md) for the state kinds and the checks the code already enforces.

## What physics allows

Some limits are not design choices ([facts.md](facts.md#part-a-proven-results) states them by id: L1, L3 and L18):

- **Strong agreement needs a reachable majority.** Holds, compare-and-set, linearizable keyed state and queues (rungs 3 and 4) need a majority of their replicas, so they tolerate fewer than half of them failing ([foundations.md, section 15](foundations.md#15-faults)). This follows from FLP (Fischer, Lynch and Paterson, 1985) and CAP (Brewer 2000; Gilbert and Lynch 2002). During a partition, the minority side cannot take a hold. It can still use rungs 1 and 2: compute placement and read and write keyed state with `merge`, which merges when the partition heals.
- **Strong agreement needs at least three voters.** With two voters, neither can tell a dead peer from a broken link, so neither can safely decide alone. A service that wants holds or linearizable keyed state should have three or more workers that hold replicated state, on different nodes.
- **Consensus cannot guarantee progress in every schedule** (FLP). NoXerve keeps safety always and uses timeouts and randomized retries for progress, as every practical protocol does.

## Membership without a coordinator

Membership is **gossip with probes and suspicions**, counted in rounds and heartbeats, never in time. The sans-IO state machine is built in `noxerve-membership`, and the runtime library runs it over the links between workers:

- Each worker probes one peer per round of its own loop. If the peer does not answer, it asks a few others to probe it indirectly.
- A peer that stays silent while those others answer becomes **suspected**. Suspicion and confirmation are piggybacked on ordinary gossip messages, and a verdict waits for the progress of other workers, not for a clock. A suspected worker that is alive refutes the suspicion with a higher incarnation number.
- A worker **joins through any reachable peer**, presenting an admission credential (see [security.md](security.md)). No peer is a designated entry point.
- **Views carry epochs and digests.** Messages that depend on placement carry the sender's view epoch and digest, so two workers can tell when they disagree, and gossip brings the older one up to date.

Gossip means two workers may briefly hold different views. Rendezvous placement tolerates that: only keys whose top-ranked workers include a disputed worker can be placed differently. Every other key gets the same answer on both workers. See [placement.md](placement.md).

## Rules that follow

**Static stability.** A node that is cut off keeps working on what it has. Its workers keep running, keep serving local and `map` state, and keep answering from their last views. Only operations that need a majority wait or fail with `unavailable`. Nothing shuts down because a peer is gone.

**The log carries the fact; a call only wakes the reader.** No state that must not be lost travels only inside a call. To hand work to another worker, write it into declared state (a `map` entry, later a `queue`), then call the worker to tell it to look. If the call is lost, the reader still finds the work the next time it reads.

**An epoch on every hold.** Every hold carries an epoch that only grows from holder to holder. A replica or resource refuses a request with an older epoch than one it has already taken. A holder that was paused or cut off and still believes it holds is stopped this way, with no clock ([foundations.md, section 10](foundations.md#10-holds-and-fences)). Today's `hold` fences with a `Stamp`, an epoch and a sequence number (see [replication.md](replication.md)).

## What "center" does not mean

The node's own operating system kernel handles interrupts, schedules threads and owns the network card. That is fine: it is local to one node, not a center of the root cluster. The same holds for a service manager's daemon on a node, which starts and stops worker processes there: no other node depends on state only it holds, and workers that are already running keep running if it fails. Zero center is about the root cluster. No node in it is needed by the others.

## Status

| Piece | State |
|---|---|
| Computed placement, with node profiles, needs, weights and clusters | built: [`noxerve-placement`](../crates/noxerve-placement/src/lib.rs) |
| Quorum checks (`2w > n`, `r + w > n`) and stamp fencing | built: [`noxerve-replication`](../crates/noxerve-replication/src/lib.rs) |
| State kinds declared in the manifest | built: parsed and checked by [`noxerve-pkg`](../crates/noxerve-pkg/src/lib.rs) |
| Gossip membership | built and run by the runtime library over links: [`noxerve-membership`](../crates/noxerve-membership/src/lib.rs), simulated at 1,000 workers |
| `map` (CRDT), `register` (ABD), epoch counters and `hold` (fenced quorum) replication | built and run by the runtime library between workers: [`noxerve-replication`](../crates/noxerve-replication/src/lib.rs), [`noxerve-runtime`](../crates/noxerve-runtime/src/hold.rs) |
| `log` (coordination-free) replication | built as a state machine, not yet run by the runtime library: [`noxerve-replication`](../crates/noxerve-replication/src/lib.rs) |
| `counter`, `set`, `queue`, holds | planned (later) |

References: SWIM (2002), CRDTs (Shapiro et al., 2011), ABD (1995), EPaxos (2013), CASPaxos (2018), fencing as described by Kleppmann (2016), static stability as described in the AWS Builders' Library.
