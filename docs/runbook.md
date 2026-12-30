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
    a2["Restart with the key and the same directory,<br/>or an empty one: what it lost recovers<br/>from the others before it answers"]
    a3["Start a new worker with a new key:<br/>the old worker id stays in every set<br/>it was pinned to, as a lost replica"]
    q1 -- yes --> q2
    q1 -- no --> a3
    q2 -- yes --> a1
    q2 -- "no, or not all of it" --> a2
```

**What a failure looks like.**

| The program sees | Meaning |
|---|---|
| `Left { how: Gone::Failed }`, then `ViewChanged` | A worker was declared dead |
| a `register` operation fails with `timeout`: "1 of the 2 replicas of `[state.<name>]` answered, and 2 make a majority of its set [...]" | The key's set has lost its majority, or this worker cannot reach it. The message names the set the key is pinned to and how many of it answered |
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

- **`register` and epoch counter replicas** answer `Recovering` until each has read enough other replicas of its key's set that every quorum includes one of them: with majorities, every other replica of a set of three. The value with the largest tag it read is held as **adopted**, and does not count toward a write quorum until it is written again. The worker first asks every other worker for the sets of every key, until each has answered with a complete list, and then recovers each key on its own, whether or not it is used ([replication.md](replication.md#register-leaderless-quorum)).
- **Hold voters** that lost their state answer `recovering`, learn their voter set as the worker catches up, and read enough other voters of it that every majority includes one of them; then they vote again ([replication.md](replication.md#hold-leaderless-quorum)). While too few of them answer, or only voters that a move of the hold has not reached yet, the voter goes on waiting, however long that takes; the others elect without it as long as they are a majority. A voter in a set of one has no other to read, and stays `recovering`. A worker that has no data directory at all never votes, since it would forget every epoch it granted.
- **`map` and `log` copies** fill in by anti-entropy; **`blob`s** are pulled again from the replicas that pin them on the worker.

**The rule: one worker at a time, and wait until it is restored.** With three replicas, a key survives the loss of one of them, and of another once the first has recovered. `restored()` returns, and `Event::Restored` is sent, when that is so on this worker: it has caught up, no register key and no hold of it is **unresolved**, and no worker is **unheard**. Let no other worker lose its data before.

- `unresolved()` counts the keys and holds whose replica or voter on this worker does not know yet what it held. Each counts as down. They recover by themselves; a number that stays above 0 says that too few members of some set answer. Start those that are down. With every worker up, it says that nobody can tell the first set of a key or a hold: no write to the key ever completed on it. Such a key may answer all the same, as with one replica down; if it does not, use another.
- `unheard()` names the workers that it has not heard since it lost its state. One of them may be the only other that knows some set. Until it is heard, this worker takes part in no key or hold used for the first time, if those unheard could make a quorum with it. Start them, with their data.

**While a group grows,** the same holds for the old set and the new one, each: with a key on one worker alone, that worker must not lose its data before the key has grown. A key grows when it is next used after workers joined, so use every key once, with every worker up.

**A worker that is gone for good, with its data.** Start its replacement with the **same peer key** and an empty data directory, once the old process has ended and cannot start again. It takes the old worker's place in every set and recovers what that one held. A replacement with a new key is a newcomer: the old worker id stays in its sets, as a replica that is down, and each of those sets has one less to lose. If the key is gone too, there is no other way.

**If a majority of a set lost its data,** what that set held is gone. A key that no worker with its data knew of then reads as one never written. With `replicas = 1` that is every key first used on the lost worker after the last one joined. Every other key says so: it never answers again, and the workers that lost their data stay with `unresolved()` above 0: no number of restarts changes that, and the runtime does not guess. Bring back the data of one of them, or drop the object ([below](#growing-the-group), "How to recover"). A worker unheard that never comes back keeps its name in `unheard()` for good on those that lost their data while it was away: start its replacement with its peer key, which is heard.

**What a failure looks like.** Operations on keys whose set includes the worker take longer, since its replies count only once it has recovered; a key whose set has a majority of replicas recovering at once fails with `timeout` until enough of them have read the others.

## Too large for a frame

Every message between workers goes out in one frame, of at most 1 MiB (1,048,576 bytes). One that is larger is not sent. Whoever waits for it gets an error, and the program of the worker that could not send it gets a `Fault` otherwise. Both name what was too large, its size and the limit: `too large: the entries of [state.notes], 1619597 bytes; a frame holds 1048576; worker 7 does not get it`.

A fault comes once for each cause, however often the worker tries again and however many workers do not get the message. The cause ends when the message fits or is no longer needed, or when the last worker that did not get it has left the view; if it comes back after that, so does the fault.

| The program sees | Meaning | What to do |
|---|---|---|
| `Fault`: `the entries of [state.<name>]` | The other worker lacks more of this `map` than a frame holds: it is new, or was cut off for long. Its copy stays incomplete, and reads of it there may find nothing for a key that exists. Writes still reach it one by one | Keep the map small, or split it into several; put large values in a `blob` and their ids in the map. Removed keys still take their key and a tag |
| `Fault`: `the list of members`, and `JoinError::Refused` with `denied` at a newcomer | The records of all members take more than a frame holds. Nobody can join, and members no longer exchange full lists, so a view that gossip left incomplete is not repaired | Announce less: shorten the detail that workers give. At 470 bytes a record, the list is full at about 2,200 members, fewer when many holds are pinned; the limit is in the [hardening list](security.md#links-and-the-wire) |
| `Fault`: `the list of workers seen` | A worker that catches up asks whom the others have seen, and the list is too large. Until it has it, it does not count in quorums | At up to 56 bytes a worker, the list is full once the group has seen about 18,000 workers, each of which lost its state. Start workers again with their peer keys, so that each stays the worker it was; a list that is full never shrinks, so then found the group anew |
| `Fault`: `the entries for a watch of [state.<name>]` | A watcher does not get what it lacks of the map at once. It waits, or goes on with what it has | Watch a longer prefix, or keep the map smaller |
| `Fault`: `the records of calls with an effect key` | The outcomes kept together in one slot are too large. The last one waits until older ones are collected, and copies of its call wait with it | Return less from functions with an effect key |
| `Fault` naming anything else | A name, an address, a credential or a detail that the program gave is very long | Shorten it |
| a write, a read or a watch fails with `invalid`: `[state.<name>]: the entry with its key` | The key and the value take too much together: no frame could carry them to the other replicas. The most is 1,044,480 bytes, and 1,038,848 for a `register`. Nothing was changed | Store the value as a `blob` |
| a call fails with `failed`: `the call of <function>` or `the answer` | The arguments or the result take more than a frame. With `the answer`, the function ran. `members` fails so in a very large group | Pass a blob id, or a callable that gives the result in parts |

In a group of three workers with short records, only the maps and the values a program writes come near the limit. The list of members grows with the group.

## Growing the group

**Adding workers.** A newcomer takes the keys it now ranks first for, a full copy of every `map`, and the `blob`s whose replica sets now include it. Calls by key and by load start reaching it at once.

**`register` keys and holds grow their sets.** A key's replica set and a hold's voter set are pinned when first used, among every worker seen, and do not follow later views. A set smaller than the declared count, because few workers had been seen, grows as workers join, in one agreed step, while the key and the hold stay in use ([replication.md](replication.md#register-leaderless-quorum)). A version of the service that declares more replicas, up to 64, grows its keys the same way, each as it is next used; one that declares fewer changes no set. A set of the full size stays as it is: a newcomer holds replicas only of keys first used after it joined or whose sets grew to it. Shedding a member, through a step that a majority of the old set accepts, is planned ([roadmap](roadmap.md#m4-no-planned-downtime-updatesmd), "Logical time, replica sets"; [M5](roadmap.md#m5-data-and-executables), "Moving a hold's voter set safely").

**Add a worker only while every other one is up, restored and in the view of all the others, and stop none of them until it is restored. This holds for a group of any size.** Before starting the next worker, or starting again a newcomer that went down before it was restored, check on every worker of the group, except that newcomer:

1. Every one of them runs, and `peers()` lists it. Neither is enough alone: a worker that started again counts only once the others list it, and one that went down is listed until the group has declared it dead.
2. `restored()` has returned, or `Event::Restored` was sent: `is_catching_up()` is `false`, `unresolved()` is 0 and `unheard()` is empty.

Then start it, and stop none of them until it is restored too.

The rule is for an operator's steps. A crash meanwhile, of the newcomer or of any other worker, is a fault the group bears: the newcomer waits for every worker it asked and has not heard from, loses nothing and pins no second set, and goes on by itself once that worker is back, with its data or without (*A newcomer that does not catch up*, below). If the member that admitted it crashes before it sent the list of members, the newcomer enters through its next join address as soon as a link to that member does not open; given one address only, it waits for that member to come back.

A key or a hold first used by a single worker is pinned to that worker alone until its set grows. If that worker is down, or not back in the view of the worker that admits the newcomer, nobody can tell the newcomer of the set, and it can pin a second one ([protocol.md, section 13](protocol.md#13-open-questions), item 26). Larger groups need the rule too: while two of three workers are cut off from the third, one that joins through the third hears of neither, and each side can pin a set of its own. For the same reason, start every worker of a group with the address of one that runs, never two groups to merge later.

**A worker that is gone for good** can never pass these checks, and need not: leave it out of them once both of these hold.

1. No other worker lists it any more: the group has declared it dead, or it left.
2. Its state never comes back. Its process is stopped, not only out of reach, and nobody starts it again with its data directory: delete that, or keep the disk out of use. A replacement with its key and an empty directory takes its place ([above](#amnesia-recovery)).

Going on gives up only what no other worker knows: a key or a hold that the lost worker used alone starts again empty, or from epoch 1. If the worker comes back after all, it still has its sets. Every key and hold that only it knew, and that was used again since, then has two sets. And if it was cut off rather than stopped, and others with it, they may have used keys and holds together meanwhile: any key or hold first used on both sides can have two sets. What to do then is below.

**A newcomer that does not catch up.** If `is_catching_up()` stays `true`, a worker that the newcomer asked went down before it answered. That worker may be the only one that knows the set of some key or hold, so the newcomer's `register` keys are unavailable until it answers: their operations fail with `unavailable` and the text `unavailable until workers [...] answer this worker's catch-up`, which names those workers. Bring such a worker back, with its key and its data directory. If its data is gone for good, start a worker with its peer key and an empty data directory in its place: it catches up from the others, and the newcomer goes on by itself; nothing needs to be done on the newcomer. If `is_view_complete()` is `false` too, the newcomer was given one join address, and the member behind it went down before it sent the list of members: it enters once that member is back or replaced. Give every worker several join addresses, so that this does not happen.

**An object with two sets.** A group that grew against the rule above can hold two sets for one `register` key or one hold, while everything else works. It does not heal by itself, and no restart heals it.

How to recognise it, once every worker is up and `peers()` lists all of them on each:

- **A key** fails on every worker, at once and not at the deadline, with `unavailable` and `the replicas of [state.<name>] name different replica sets for the key`, however often it is tried. It can also show no error: if one set is a single worker, that worker reads and writes values the others never see.
- **A hold** has no holder however long it is asked for, or `holder()` names two workers. `voters()` on every worker shows it: a hold with one set gives the same voters everywhere, once no growth is under way. A worker that meets the other set also reports a fault, `hold <name>: voters pinned to different sets: <ids> and <ids>`.
- **A worker that lost its data** stays with `unresolved()` above 0, with every worker up: it found both sets, and does not choose.
- **The stored state** settles a doubt. Each worker keeps a key's replica in `registers/<object in hex>/<key in hex>` of its data directory, and a hold's voter in `holds/<name in hex>`. Both are CBOR: the set is the field `set` of the first and `voters` of the second. A growth under way also leaves two sets for a while, the smaller one within the larger, but with every worker up the next operation on the key ends it. So if operations still fail and the files name different sets, there are two, even if one lies within the other.

**How to recover.** Nothing joins two sets, so the object's state has to be dropped on every worker at once. There is no other way but to stop using the key or the hold, and use one of another name.

1. Stop every worker of the group. Dropping the files on a part of the workers only, or while one runs, can make a third set, or bring an old one back.
2. Copy the files named above to a safe place, from every worker.
3. Remove them on every worker: for a key the one file; for a hold `holds/<name in hex>` and `holds/<name in hex>.voted`. Leave every other file.
4. Start the workers again, with their keys and data directories. The first use pins one set.

**What is lost.** A key starts again empty: its value, and every completed write on either side, is gone from the group. The copies still hold it, in the field `value` next to its `tag`; if the two sides took different writes, a person has to decide which counts, and the service writes it again. A hold starts again from epoch 1, so epochs it granted are granted a second time: before its holder acts outside the group, reset every sink that checks the hold's epochs, since one that took a newer epoch refuses the new holder. While a hold has two sets, it can have two holders, so check also what both did. Other keys and holds lose nothing.

**Retiring workers.** Sets do not shed members yet: a worker that leaves for good stays in every set it was pinned to, and counts there as a replica that is down, until one with its peer key takes its place. A key whose set has lost a majority for good waits until those workers come back.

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
