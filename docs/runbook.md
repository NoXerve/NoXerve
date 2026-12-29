# Runbook: operating a group

Terms, boundaries, versions and owners are defined in [model.md](model.md).

Status: partly built. Parts marked (planned) are not built; the gaps that bear on safety are in the [hardening list](security.md#hardening-list).

This document is for operators: whoever runs the programs that embed NoXerve's host, usually a service manager such as NoxSystem. NoXerve runs nothing by itself, so an operator acts on a group only by starting, stopping and configuring its workers through those programs. For each situation, this runbook says what the protocol and NoXerve do by themselves, what the program can observe, and what is left to the operator. Tools of a service manager may name nodes; service code never does.

Every count below is in rounds of a worker's own membership loop, one per 100 ticks of its pacer, about one second ([placement.md, section 3](placement.md#gossip-membership)). No rule depends on that pace.

## What to observe

| Observation | Where | What it means |
|---|---|---|
| `Joined`, `Updated`, `Left { how }`, `ViewChanged`, `ViewComplete`, `Fault` | `Worker::events()` or `on_event` | A worker entered the view, announced new addresses or detail, left (`Gone::Left`) or was declared failed (`Gone::Failed`); the view changed; the first view is complete; the worker could not do something, such as run a call that trapped or send a message that is [too large](#too-large-for-a-frame), and goes on |
| `Superseded { incarnation }` | `Worker::events()` or `on_event` | Another start of this worker id has a later incarnation ([protocol.md, section 2.5](protocol.md#25-incarnation)), and this start has stopped. Make sure that one process runs each peer key. If no other does, the worker lost its data directory and first met workers that had not heard of its earlier starts: start it again |
| `view_complete()` | `Worker` | Waits until the join answered, every worker it listed is seen or known gone, and the view stayed the same for one full round. Decide from the view only after it |
| `view()`, `peers()`, `peer(worker)` | `Worker` | This worker's view, with its epoch, and what it knows of each worker: addresses, detail, node and announced health |
| `is_degraded()` | `Worker` | This worker is the one cut off (below) |
| `health()`, `set_health(health)` | `Worker` | What this worker announces: serving, degraded or draining. Keyed calls prefer healthier workers. It is the program's statement, not `is_degraded()` |
| `held()`, `holder()`, `observe()` | a hold | Whether this worker has the hold, under which epoch; who holds it |
| `members` | a reserved call any client may make ([protocol.md, section 9.3](protocol.md#93-calls-and-their-routing)) | The receiver's view, with each worker's node and health |
| a call's failure | its `Failure` kind | `not-found`, `unavailable`, `denied`, `invalid`, `timeout`, `failed` or `refused`. `unavailable` and `timeout` say that the call may or may not have run; `refused` that a worker, at its limit or leaving, did not start it, so nothing of it ran ([protocol.md, section 9.1](protocol.md#91-the-envelope)) |

## Before a group starts

- **Three or more workers hold quorum state, on different nodes.** Holds and `register` state need a majority of their replicas; with two, neither can tell a dead peer from a broken link ([zero-center.md](zero-center.md#what-physics-allows)).
- **Each worker keeps its peer key file across restarts.** The key is what makes it the same worker: its worker id, its place in placement, and its place in every replica set and voter set it was pinned to.
- **Each worker that holds `register` state or votes for a hold has a data directory**, which it keeps across restarts. A hold voter without one never votes.
- **Each worker gets several join addresses.** It joins through any of them, in random order; no worker is an entry point.
- **Every worker of a group runs the same admission decision, the same replica count (`WorkerBuilder::replicas`) and the same hold parameters.** Nothing checks this yet ([protocol.md, section 13](protocol.md#13-open-questions), items 18 and 28).
- **Holds name their number of voters** (`HoldOptions::voters`), so that the voter set is chosen only once the group has formed.

## Joining

**What happens.** The newcomer listens, then asks its join addresses, several at once and in random order. A worker that answers runs its program's admission decision and admits the newcomer with its worker id, its view and the group's seed, or refuses it with a reason. An admitted newcomer joins gossip membership, and every worker recomputes placement locally: only the keys that the newcomer now ranks first for move to it. It receives a full copy of every `map` by anti-entropy, and is pinned to the `blob`s whose replica sets now include it. `register` keys and holds keep the sets they were pinned to (see [Growing the group](#growing-the-group)).

**Starting a group.** The first worker starts with no join addresses. Workers that start at the same time are all given each other's addresses, and one of them is set to `Founding::Found` by its program; the others, set to `Founding::Wait`, join it. Set only one worker so, give it every address, and give every other worker an address that leads to it. Otherwise two groups can start ([security.md](security.md#known-limits); the rules are in [protocol.md, section 9.7](protocol.md#97-admission-and-joining)). If a founding waits (`Event::FoundingWaits`, `Founder::waits`), start the worker it waits on again, or, if that worker is gone for good and started no group, force the founding with `Founder::force`. More than 256 workers that start at once and all wait for each other found nothing: start some of them first. Starting together gives one group, and no more: which workers first hold a key or vote on a hold is chosen from the workers that its first user sees ([protocol.md, section 13](protocol.md#13-open-questions), item 26). So wait until every worker sees all the others before any of them uses a key for the first time or asks for a hold.

**What a failure looks like.**

| The program sees | Meaning | What to do |
|---|---|---|
| `JoinError::Refused` with reason `denied` | The admission decision refused the newcomer, it runs another service, package or envelope version, or the group has no room for it. The newcomer tries no other address, and starts no group of its own | Check its credential, its detail, its service id, its package digest and the version of NoXerve it is built with against the group's. If the message says `too large: the list of members`, see [below](#too-large-for-a-frame) |
| `JoinError::Refused` with `not-announced` or `unknown`, last of all | Every address refused for a reason of its own: a worker that has left, or another reason | Give addresses of workers that are in the group |
| `JoinError::Unreachable`, listing each address and its error | No address answered, or those that did are joining themselves and none of them starts a group | Set one worker of the group to `Founding::Found`; check the addresses, the advertised address of the workers dialed, and the links between them |
| `start` does not return | A worker set to `Founding::Wait`, or one that waits for a worker that a member may still admit, has not been admitted yet | Check that its addresses lead to a running member, or to the worker that starts the group |
| `Event::Superseded { incarnation }` | A later start of this worker runs or ran elsewhere: two processes with one peer key, or one whose directory was copied. This one has stopped | Find the other process. Keep one of the two; if it is this one, start it again: it goes on without the state it had, and recovers it from the others |
| no `ViewComplete` for long after joining | A worker listed in the join answer is neither seen nor known gone yet | Wait: gossip, or a full-list exchange, completes it |

## A worker lost

**What happens.** Workers probe each other in rounds. A worker that misses a probe is suspected; its observers probe it out of turn; a suspicion becomes a dead verdict after rounds in which the worker that holds it heard fresh heartbeats from at least three other workers. Every worker drops a crashed worker within `4 + 4 × max(1, log10 n) + 4 × ⌈log10 n⌉` rounds, 19 at 50 workers and 28 at 1,000 ([benchmarks.md](benchmarks.md#declared-growths) has the measured rounds). Programs see `Left { how: Gone::Failed }`. Then:

- **Calls.** Placement recomputes from the new view: keys move to the next worker in their ranking. A call whose function is `read-only` or `idempotent` goes to other workers as soon as membership suspects the first, which takes a few rounds, and does not wait until the group has declared it dead; a `once` function is sent again only with an effect key ([contract.md](contract.md#the-contract), G3 and G12).
- **Holds.** The voters grant the next epoch once the holder released or membership declared its lifetime over. The new holder's epoch makes a fenced sink refuse the old holder's effects.
- **`register` state.** A key stays available while a majority of its pinned replica set is up.
- **`map` and `log` state.** Nothing waits; the other copies serve.
- **`blob` state.** Reads find the blob on the other replicas.

**Slow is not lost.** A worker that is paused, overloaded or slowed, up to eight times slower than the others in simulation, is not declared dead: its probes end inconclusive, so it accuses nobody, and it refutes a suspicion of itself with a higher incarnation. A worker that is wrongly declared dead refutes the verdict when it next hears it, and comes back into every view.

**What to do.** Restart the worker with the same peer key file and the same data directory, on the same node or another. Use the directory as the last start left it, not an older copy such as a restored backup: what the worker promised since is not in it. If the group knows a later start than the directory does, the worker moves the old state to `passed/` there and starts as a worker that lost its state, which recovers from the others; delete `passed/` once you have no use for it. If only workers that are down know the later start, nobody can tell that the copy is old. It joins under a higher incarnation, the worker it joins through closes the links of its earlier start at once, and it takes back its worker id, its place in placement, its place in every pinned set, its votes and its replicas.

```mermaid
flowchart TD
    q1{"Is the peer key file<br/>still there?"}
    q2{"Is the data directory<br/>still there, with its state?"}
    a1["Restart with the key and the data directory:<br/>it goes on at once"]
    a2["Restart with the key and no data directory:<br/>its replicas recover from a quorum,<br/>its hold voters answer recovering"]
    a3["Start a new worker with a new key:<br/>the old worker id stays in every set<br/>it was pinned to, as a lost replica"]
    q1 -- yes --> q2
    q1 -- no --> a3
    q2 -- yes --> a1
    q2 -- no --> a2
```

**What a failure looks like.**

| The program sees | Meaning |
|---|---|
| `Left { how: Gone::Failed }`, then `ViewChanged` | A worker was declared dead |
| a `register` operation fails with `timeout`: "no majority of the replicas of `[state.<name>]` answered" | The key's set has lost its majority, or this worker cannot reach it |
| `acquire()` of a hold does not return | No majority of the pinned voters answers, or the holder has not released and has not been declared dead |
| `held()` returns `None` | This worker learned of a newer epoch: another worker has the hold |

## A partition healed

**During the partition.** On every side, computed answers and coordination-free state keep working: placement, `map` and `log` writes, `blob` reads of copies on that side (rungs 1 and 2 of the [coordination ladder](zero-center.md#the-coordination-ladder)). Operations on `register` keys and holds complete only on a side that holds a majority of the key's set or the hold's voters; on the other sides they fail with `timeout`. A holder on a side without a majority keeps its epoch in its own eyes until it learns of a newer one; fenced sinks refuse its effects once they have taken a newer epoch. Each side that holds a majority of the group, or at least four workers of a group of eight or more, declares the workers of the others dead; a smaller side keeps them in its view, suspected ([who decides](placement.md#gossip-membership)). How many rounds that takes is measured in [benchmarks.md](benchmarks.md#declared-growths).

**A worker cut off alone** is **degraded**: one of its own probes went unanswered, by the target and by every helper, while others are in its view (with no helper to ask, as in a group of two, three direct probes in a row). That takes about 5 rounds, and the others need longer to declare it dead, so it knows first. It accuses nobody and keeps its view, while the others may declare it dead. `is_degraded()` returns `true`. It is a fact this worker knows about itself and nobody else sees; it is not the health it announces. Do not let new workers join through it: with enough of them it forms a group of its own (two of them in a group of three, three in a larger one), until the links work again.

**Reading `is_degraded()`.** Placement still computes over a degraded worker's old view, so the worker may believe it is responsible for keys that the other side has given to other workers. Work that must not run on both sides of a partition takes a hold or uses `register` state ([rule S4](contract.md#the-contract)), which a cut-off worker cannot complete, and a fenced sink refuses the effects of a holder on the side without a majority. `is_degraded()` is never such a guard: it can still be `false` while the worker is already cut off. It is a hint, for instance to announce `Health::Degraded`, so that callers that still reach the worker prefer other workers. `is_degraded()` returns `false` again as soon as fresh heartbeats arrive.

**When the partition heals.** Each worker keeps the workers it saw declared dead as **lost** for 3,600 of its own rounds. About five workers of each view try each lost worker every 10 rounds; a lost worker that is alive refutes the verdict, and a full-list exchange merges the two sides' memberships. One view is formed again within `10 + 20 × max(1, log10 n)` rounds of the heal ([placement.md](placement.md#gossip-membership) has the measured rounds). Then `map` and `log` copies merge, holders that learn of a newer epoch stop, and placement is the same on every worker again. Nothing is left to the operator.

**A partition longer than 3,600 rounds** heals only through workers that remember the other side longer, or a restart: restart the workers of one side, each with its peer key, its data directory and join addresses of workers on the other side ([hardening list](security.md#faults-and-quorums)).

## Amnesia recovery

A worker that restarts with its peer key but without its durable state (no data directory, or one that holds no state of an earlier start) has **amnesia**. It counts as faulty until it has recovered from a quorum ([foundations.md, section 15](foundations.md#15-faults)).

**What happens.**

- **`register` and epoch counter replicas** answer `Recovering` until each has read enough other replicas of its key's set that every quorum includes one of them: with majorities, every other replica of a set of three. The value with the largest tag it read is held as **adopted**, and does not count toward a write quorum until it is written again. The worker catches up by asking every other worker which keys they keep with it, until each has answered with a complete list ([replication.md](replication.md#register-leaderless-quorum)).
- **Hold voters** without a data directory answer `recovering` to every request and never vote, since a voter that forgot the newest epoch it granted could help grant it again.
- **`map` and `log` copies** fill in by anti-entropy; **`blob`s** are pulled again from the replicas that pin them on the worker.

**The rule.** A value stored on a quorum survives as long as fewer than a quorum of its replicas lose their state at once. Replicas that lose their state one after another, each catching up in between, lose nothing. So restart workers that lost their data one at a time.

**What is not built yet.**

- A program cannot see when a worker with amnesia has caught up on every key (planned), so an operator cannot yet tell when the next worker may lose its data safely. Until then, never have more than one worker without its data at a time, with the default of three replicas.
- A hold voter whose data directory is present but has lost its hold's file starts from nothing and votes (planned: it recovers first, as a `register` replica does). Until then, a worker whose data directory was lost restarts with its peer key and **no** data directory, never an empty one, so that its hold voters answer `recovering`; or it starts as a new worker, with a new key.

**What a failure looks like.** Operations on keys whose set includes the worker take longer, since its replies count only once it has recovered; a key whose set has a majority of replicas recovering at once fails with `timeout` until enough of them have read the others.

## Too large for a frame

Every message between workers goes out in one frame, of at most 1 MiB (1,048,576 bytes). One that is larger is not sent. Whoever waits for it gets an error, and the program of the worker that could not send it gets a `Fault` otherwise. Both name what was too large, its size and the limit: `too large: the entries of [state.notes], 1619597 bytes; a frame holds 1048576; worker 7 does not get it`.

A fault comes once for each cause, however often the worker tries again and however many workers do not get the message. The cause ends when the message fits or is no longer needed, or when the last worker that did not get it has left the view; if it comes back after that, so does the fault.

| The program sees | Meaning | What to do |
|---|---|---|
| `Fault`: `the entries of [state.<name>]` | The other worker lacks more of this `map` than a frame holds: it is new, or was cut off for long. Its copy stays incomplete, and reads of it there may find nothing for a key that exists. Writes still reach it one by one | Keep the map small, or split it into several; put large values in a `blob` and their ids in the map. Removed keys still take their key and a tag |
| `Fault`: `the list of members`, and `JoinError::Refused` with `denied` at a newcomer | The records of all members take more than a frame holds. Nobody can join, and members no longer exchange full lists, so a view that gossip left incomplete is not repaired | Announce less: shorten the detail that workers give. At 470 bytes a record, the list is full at about 2,200 members, fewer when many holds are pinned; the limit is in the [hardening list](security.md#links-and-the-wire) |
| `Fault`: `the list of keys of [state.<name>]` | A worker that lost its state asks which keys of this `register` to recover, and the list is too large. Until it has it, it does not count in quorums of those keys | Do not let another worker lose its state meanwhile; use fewer or shorter keys |
| `Fault`: `the entries for a watch of [state.<name>]` | A watcher does not get what it lacks of the map at once. It waits, or goes on with what it has | Watch a longer prefix, or keep the map smaller |
| `Fault`: `the records of calls with an effect key` | The outcomes kept together in one slot are too large. The last one waits until older ones are collected, and copies of its call wait with it | Return less from functions with an effect key |
| `Fault` naming anything else | A name, an address, a credential or a detail that the program gave is very long | Shorten it |
| a write, a read or a watch fails with `invalid`: `[state.<name>]: the entry with its key` | The key and the value take too much together: no frame could carry them to the other replicas. The most is 1,044,480 bytes, and for a `register` 40 less for each replica of the key. Nothing was changed | Store the value as a `blob` |
| a call fails with `failed`: `the call of <function>` or `the answer` | The arguments or the result take more than a frame. With `the answer`, the function ran. `members` fails so in a very large group | Pass a blob id, or a callable that gives the result in parts |

In a group of three workers with short records, only the maps and the values a program writes come near the limit. The list of members grows with the group.

## Growing the group

**Adding workers.** A newcomer takes the keys it now ranks first for, a full copy of every `map`, and the `blob`s whose replica sets now include it. Calls by key and by load start reaching it at once.

**`register` keys and holds keep their sets** (planned: moving them). A key's replica set is pinned when the key is first used, among every worker its replicas have seen, and does not follow later views; a hold's voter set is pinned when the hold is first used. A newcomer therefore holds replicas only of keys first used after it joined, and votes for no hold that exists already. Moving a `register` key or a hold to a new set, through a step that a majority of the old set accepts at the key's epoch counter, is planned ([roadmap](roadmap.md#m4-no-planned-downtime-updatesmd), "Logical time, replica sets"; [M5](roadmap.md#m5-data-and-executables), "Moving a hold's voter set safely").

**Retiring workers.** Until sets move, a worker that leaves for good stays in every set it was pinned to, and counts there as a replica that is down. A key whose set has lost a majority for good waits until those workers come back.

- To move a worker to another node, stop it and start it there with the same peer key file and data directory: it keeps its worker id and every place it holds.
- Retire, for good, fewer workers than half of `[workers] replicas` (one, with the default of three) over the life of the group, since any key's set may include each of them. Each further retirement can stop keys whose sets it meets.

**What grows without bound** ([hardening list](security.md#faults-and-quorums)). A worker's universe, the workers it has seen, only grows, and so do the starts it knows of. Every worker keeps a full copy of every `map`, with a tombstone for every key ever removed, so a map's size is bounded by one worker's memory, and by what a frame holds if a newcomer is to get it ([above](#too-large-for-a-frame)) ([protocol.md, section 13](protocol.md#13-open-questions), item 21). A `SinkFence` keeps every effect id it has taken (planned: bounded). An effect record's slot keeps a floor for every worker whose calls used it, also after that worker has left for good (item 36). Records of dead and left workers are bounded: tombstones are kept for 240 fresh heartbeats, lost workers for 3,600 rounds.

## The node's file tree (planned)

NoXerve is to keep one tree on each node, in five classes, laid out in [model.md](model.md#the-nodes-file-tree-design); none of it is built yet. For operators it comes down to three rules: back up `config` and `state`, and `state` only whole, never in part; delete `cache` and `logs` whenever space is short, since what is lost is compiled or fetched again; and to roll NoXerve back by hand, point `current` at the generation that `previous` names.

## Updating (planned)

Updates are to replace workers in waves that keep a majority of every quorum answering: quorum holders last, one at a time, and never while only a bare majority answers. See [updates.md](updates.md).

### Updating NoXerve (planned)

NoXerve updates through its own signed package, by steps 10 to 12 of the [roadmap](roadmap.md#the-move-to-the-webassembly-library); none of this is built yet ([updates.md](updates.md#updating-noxerve-itself)).

1. **Stage it.** Give the nodes the new package. Each host checks and compiles it, and publishes in its member record that it is staged. A node that cannot stage it publishes why, and the waves skip it: read the reason, fix it, and stage again.
2. **Let the waves run.** A canary first, then a majority, then the rest. A node restarts its workers only when no other member of its replica or hold-voter sets is restarting or not serving, so a quorum keeps answering; its workers come back at later incarnations and take their state from the `state` class of the node's tree and from their replicas. The node moves its `current` pointer to the new version and keeps the old one as `previous`. Watch each node's version, level and health in the member records.
3. **Wait for good.** A node is good when its own checks pass and its peers have counted fresh heartbeats from it at the new version. A trap, a failed start or a peer's verdict marks it bad.

Live swap, which moves the running workers' state into the new release with no restart, comes later; the procedure stays the same.

### Rolling NoXerve back (planned)

- **On one node.** Each failed start uses one of the staged version's tries; at zero the host starts `previous` again by itself.
- **On the whole group.** Write a new epoch of the cluster record's platform entry, where NoXerve's release is installed, with the previous version, which may be no older than the platform floor that k of n owners set ([users.md](users.md#the-cluster-record)). Every node in the waves goes back the same way it came, by a rolling restart of workers, because each release reads the state its predecessor wrote.
- **A bad release.** Revoke its package in the signed revocation list as well, so that no node stages it again.
