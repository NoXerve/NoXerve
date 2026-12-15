# Replication

A service keeps shared data in **state objects** declared in its manifest. Each object's **kind** picks the weakest coordination that is correct for it, following the coordination ladder in [zero-center.md](zero-center.md). There is no owner or leader per object.

Code: [`crates/noxerve-replication`](../crates/noxerve-replication/src/lib.rs) (the rules every replica applies), [`crates/noxerve-pkg`](../crates/noxerve-pkg/src/lib.rs) (the declarations). The replication protocols themselves are not built yet; see [roadmap.md](roadmap.md).

## Declaring state

```toml
[state.visitors]
kind = "map"
key = "room-id"     # optional: entries with the same key land on the same workers

[state.config]
kind = "register"
```

In code, a worker opens the object by name (`store.open("visitors")` in the `state` interface of [the WIT](../wit/noxerve.wit)) and uses `get`, `put` and `remove`. Values are NoxDataType payloads, so they may contain callables.

## State kinds

| Kind | Ladder level | Consistency | Needs a majority? | Status |
|---|---|---|---|---|
| `map` | 2: coordination-free | each entry converges; last writer wins per key | no | planned (milestone 2) |
| `register` | 3: leaderless quorum | linearizable reads and writes | yes | planned (milestone 2) |
| `counter` | 2: coordination-free | converges; increments never lost | no | later |
| `set` | 2: coordination-free | converges (add and remove both kept correctly) | no | later |
| `lock` | 4: leaderless consensus | mutual exclusion with fencing tokens | yes | later |
| `queue` | 4: leaderless consensus | one agreed FIFO order | yes | later |

All six kinds are accepted by the manifest parser today. The WIT has one `store` resource, used by `map` and `register`; counters, sets, locks and queues will get resources of their own.

### Where replicas live

Each object's entries are kept on a **replica set** of `n` workers (`[workers].replicas`, default 3), chosen by [placement](placement.md) on the entry's key. Every worker computes the same replica set, so finding the replicas takes no messages (level 1 of the ladder).

### `map`: coordination-free

Any replica accepts a write at once. Each entry carries a tag (logical timestamp, writer id). Replicas exchange entries in the background, and on merge the higher tag wins. All replicas that have seen the same writes hold the same map, in any order of delivery. The timestamp is a logical clock, not a wall clock.

A `map` keeps working on any side of a partition. The price is that two concurrent writes to the same key keep only one of them. Use it for data where that is acceptable: presence, caches, settings, indexes that can be rebuilt.

### `register`: leaderless quorum

A `register` follows the ABD algorithm. There is no leader; any worker can read or write.

```mermaid
sequenceDiagram
    participant W as Writer
    participant R1 as Replica 1
    participant R2 as Replica 2
    participant R3 as Replica 3
    W->>R1: what is your tag?
    W->>R2: what is your tag?
    R1-->>W: (5, w2)
    R2-->>W: (4, w1)
    Note over W: majority answered; next tag is (6, W)
    W->>R1: store v with (6, W)
    W->>R2: store v with (6, W)
    R1-->>W: ok
    R2-->>W: ok
    Note over W: majority stored: the write is done
```

A read asks a majority, takes the value with the highest tag, and writes it back to a majority before returning. That write-back is what makes reads linearizable. Both operations need a reachable majority of the replica set; without one they fail with `unavailable`.

### `lock` and `queue`: leaderless consensus (later)

Mutual exclusion and a single queue order need consensus. A leaderless protocol (EPaxos or CASPaxos are candidates) will let any replica propose. A replica that recently succeeded may skip a round as a speed-up, but no replica is required.

Every lock grant carries a **fencing token**: an epoch that increases with each grant. A resource refuses a request whose token is older than one it has already seen, so a holder that was paused and lost its lock cannot act on it.

## What the code checks today

The crate holds two building blocks. They do not depend on any particular protocol.

### `Stamp`: ordering and fencing

```rust
pub struct Stamp { pub epoch: u64, pub sequence: u64 }
```

A `Stamp` orders writes, first by `epoch`, then by `sequence`. A replica refuses a write whose stamp is not newer than the one it holds:

```rust
replica.apply(writer, Stamp { epoch: 2, sequence: 0 }, value)?;   // accepted
replica.apply(other, Stamp { epoch: 1, sequence: 50 }, v)?;       // Err(Stale): fenced
```

- For **locks and leases**, the epoch is the fencing token.
- For **registers**, the stamp is the ordering part of the tag. Breaking ties between writers with the same stamp by writer id is not in the crate yet; today an equal stamp is refused.

`freshest` picks the value with the highest stamp from a set of replies, which is the read step of a register. `Replica` still names the writer field `owner`, a leftover of the prototype-era owner model described below.

### `Quorum`: sizes that overlap

```rust
Quorum::new(5, 3, 3)?;   // ok
Quorum::new(5, 3, 2)?;   // Err(NoOverlap): a read could miss the latest write
Quorum::new(4, 2, 3)?;   // Err(NoMajority): two writes could both commit
Quorum::majority(n);     // the usual choice
```

Two rules are enforced: writes need a majority (`2w > n`), and reads overlap writes (`r + w > n`). Registers and locks use this check. With `n = 3`, one replica may be down; with `n = 5`, two.

## History: what the prototype had, and why it changed

The prototype's **Absence Tolerance Record** (ATR) had an "on-duty" owner per record, iteration numbers, writes to a majority subset, an "absence challenge" to replace a missing owner, and corrections for stale writers. Its group `Variable` moved ownership to whichever member wrote last, an idea from Ivy shared memory (Li and Hudak, 1989). An earlier draft of this rewrite kept that model: an owner per record, ownership changed by a Raft-style election, a "home node" per variable that always knew the owner, and ownership that migrated to frequent writers.

That model is dropped. An owner is a single process that every write must reach, so its failure blocks writes until a replacement is chosen, which breaks the zero-center rule. The coordination ladder gives the same guarantees without it: coordination-free merging where that is enough, and leaderless quorums or consensus where it is not.

Two lessons from ATR stay:

1. **Every write needs an epoch.** ATR had none, so a worker wrongly judged absent could keep writing next to its replacement. `Stamp` fixes this.
2. **Read and write quorums must overlap.** ATR set read percentage = 100% − write percentage, which makes `r + w = n` and does not guarantee overlap. `Quorum` requires `r + w > n`.

ATR's code also had bugs that kept it from running: reused message codes, a call to an undefined function, a reference to a missing error code, and an empty `syncRecord`. See [history.md](history.md).

Prior art: Gifford's weighted voting (1979), ABD (1995), CRDTs (Shapiro et al., 2011), EPaxos (2013), CASPaxos (2018), Dynamo read repair (2007), fencing tokens (Kleppmann, 2016).
