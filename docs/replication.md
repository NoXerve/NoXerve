# Replication

A service keeps shared data in **state objects** declared in its manifest. Each object's **kind** picks the weakest coordination that is correct for it, following the coordination ladder in [zero-center.md](zero-center.md). There is no owner or leader per object.

Code: [`crates/noxerve-replication`](../crates/noxerve-replication/src/lib.rs) (the replicas and operations of each kind), [`crates/noxerve-pkg`](../crates/noxerve-pkg/src/lib.rs) (the declarations). The `map` and `register` kinds are built as sans-IO state machines: each replica takes messages and returns messages, and opens no socket, starts no task and reads no clock. Carrying those messages between workers is the runtime's job and is not wired yet; see [roadmap.md](roadmap.md).

## Declaring state

```toml
[state.visitors]
kind = "map"
key = "room-id"     # optional: entries with the same key land on the same workers

[state.config]
kind = "register"
```

In code, a worker opens the object by name (`store.open("visitors")` in the `state` interface of [the WIT](../wit/noxerve.wit)) and uses `get`, `put` and `remove`. Values are NoxDataType payloads, so they may contain callables. Replication treats keys and values as opaque bytes.

## State kinds

| Kind | Ladder rung | Consistency | Tolerates, of `n` replicas | Status |
|---|---|---|---|---|
| `map` | 2: coordination-free | each entry converges; last writer wins per key | `n − 1` (one live replica is enough) | built (replica state machine) |
| `register` | 3: leaderless quorum | linearizable reads and writes | `⌊(n − 1) / 2⌋` | built (replica and operation state machines) |
| `counter` | 2: coordination-free | converges; increments never lost | `n − 1` | planned |
| `set` | 2: coordination-free | converges (add and remove both kept correctly) | `n − 1` | planned |
| `lock` | 4: leaderless consensus | mutual exclusion with fencing tokens | `⌊(n − 1) / 2⌋` | planned |
| `queue` | 4: leaderless consensus | one agreed FIFO order | `⌊(n − 1) / 2⌋` | planned |

All six kinds are accepted by the manifest parser today. The WIT has one `store` resource, used by `map` and `register`; counters, sets, locks and queues will get resources of their own.

The table is also in code, in the `ladder` module:

```rust
pub enum Rung { Computed = 1, CoordinationFree = 2, LeaderlessQuorum = 3, LeaderlessConsensus = 4 }
pub enum StateKind { Map, Register, Counter, Set, Lock, Queue }

StateKind::from_name("register")?.rung();          // Rung::LeaderlessQuorum
Rung::LeaderlessQuorum.needs_majority();           // true
Rung::LeaderlessQuorum.tolerated_failures(5);      // 2
StateKind::Lock.is_built();                        // false
```

### Where replicas live

Each object's entries are kept on a **replica set** of `n` workers (`[workers].replicas`, default 3), chosen by [placement](placement.md) on the entry's key. Every worker computes the same replica set, so finding the replicas takes no messages (rung 1 of the ladder).

## `map`: coordination-free

Code: [`map`](../crates/noxerve-replication/src/map.rs), [`hlc`](../crates/noxerve-replication/src/hlc.rs).

A `map` is a delta-state CRDT (conflict-free replicated data type). Any replica accepts a write at once and never waits for another.

**Tags.** Every entry carries a tag: the writer's hybrid logical clock (HLC) timestamp, then the writer's `WorkerId`. An HLC timestamp is a pair (physical, logical): the largest physical time the worker has seen, and a counter for events with the same physical time. It never goes backwards, stays close to physical time, and every timestamp a worker issues after merging an entry is larger than that entry's. So a write made after seeing a value always replaces it, even if the writer's physical clock is behind. The caller passes the physical time into each write; convergence never depends on it being accurate, it only decides which of two concurrent writes looks newer.

**Merge.** For each key, the entry with the larger tag wins. Two entries with the same tag come from the same write and are equal; should they ever differ, the larger value wins, so merge stays a total, deterministic rule. Merge is commutative, associative and idempotent, so replicas that have received the same writes hold the same map, whatever the order, duplication or batching of delivery.

**Deltas.** A local `put` or `remove` returns a **delta**: a small map with only the changed entry, which the runtime sends to the other replicas of the set. A delta that is lost is repaired by anti-entropy.

**Anti-entropy.** A replica's keys are split into 64 buckets by a hash of the key. A replica's **digest** holds one 128-bit value per bucket: the XOR of the BLAKE3 hashes of the bucket's entries (key, tag and value), kept up to date on every change. Two replicas exchange digests and send each other the entries of the buckets that differ:

```mermaid
sequenceDiagram
    participant A as Replica A
    participant B as Replica B
    A->>B: Digest(A's digest)
    Note over B: compares bucket by bucket
    B-->>A: Repair(B's entries in differing buckets, B's digest)
    Note over A: merges them
    A->>B: Delta(A's entries in buckets that differ from B's digest)
    Note over B: merges them: A and B now hold the same map
```

If the digests are equal, B does not answer. A digest needs nothing remembered about peers and works whatever was lost, duplicated or merged before, so any replica can sync with any other at any time. Which peer to sync with, and how often, is the runtime's choice.

**Removals and tombstones.** `remove` writes a **tombstone**: an entry with a tag and no value. It wins over older writes to the key that arrive later, exactly as a value would. Tombstones are kept for good. Dropping one is safe only once no replica can still deliver an older write for that key, and knowing that needs every replica of the set to confirm it has merged the tombstone. That is agreement among all replicas, which a coordination-free map neither has nor may wait for. A tombstone costs its key and its tag; it holds no value.

**Failures.** A `map` keeps working with one live replica, and on every side of a partition: `f = n − 1`. Replicas merge when they can reach each other again. The price is that of two concurrent writes to the same key, only one is kept. Use it for data where that is acceptable: presence, caches, settings, indexes that can be rebuilt.

## `register`: leaderless quorum

Code: [`register`](../crates/noxerve-replication/src/register.rs).

A `register` is a multi-writer atomic register following the ABD algorithm. There is no leader; any worker can read or write.

**Tags.** A register value carries a tag (epoch, sequence, writer): a `Stamp` and the writer's `WorkerId`, which breaks ties between writers that chose the same stamp. Tags are ordered in that order. A replica keeps the value with the largest tag.

**Write.** Ask a read quorum for their tags, then store the value on a write quorum with a tag larger than all of them.

```mermaid
sequenceDiagram
    participant W as Writer
    participant R1 as Replica 1
    participant R2 as Replica 2
    participant R3 as Replica 3
    W->>R1: Query
    W->>R2: Query
    W->>R3: Query
    R1-->>W: tag (1, 5, w2)
    R2-->>W: tag (1, 4, w1)
    Note over W: quorum answered; new tag is (1, 6, W)
    W->>R1: Store v with (1, 6, W)
    W->>R2: Store v with (1, 6, W)
    W->>R3: Store v with (1, 6, W)
    R1-->>W: Stored
    R2-->>W: Stored
    Note over W: write quorum stored: the write is done
```

**Read.** Ask a read quorum for their values, take the one with the largest tag, and store it back on a write quorum before returning it. The write-back is what makes reads linearizable: no later read can return an older value. It is skipped when a write quorum already reported that tag.

**Quorums.** Sizes come from `Quorum`: majorities by default, or any sizes with `2w > n` and `r + w > n`. A `Config` holds the replica set and its quorum, and refuses a quorum sized for a different `n`.

**Epochs and fencing.** Every request carries the client's epoch: the epoch of the membership view it used to find the replica set. A replica remembers the largest epoch it has seen and answers a request with an older one with `Fenced`. The client adopts the newer epoch and repeats the current phase in it. A query phase starts over. A store phase keeps its tag, because some replicas may already hold the value, and storing it under a second tag could make it reappear after a newer write. A tag carries the epoch in which it was made, so a tag made in a later epoch is larger than every tag made in an earlier one.

**Lost messages.** An operation never gives up on its own. When replies are overdue, the runtime calls `resend`, which sends the current phase again to the replicas that have not answered. Replicas handle repeated requests the same way every time. A call's deadline, and failing it with `unavailable`, belong to the runtime.

**Failures.** An operation completes as long as a quorum is up and messages eventually get through. With majority quorums that is `f = ⌊(n − 1) / 2⌋` failed replicas: one of three, two of five. With fewer replicas up, operations wait; they never return a wrong value.

## Messages (provisional)

These are the messages the state machines exchange today. They are provisional: the wire format and its versioning will be fixed by the protocol specification.

`map` (`MapMessage`), between any two replicas:

| Message | Carries | Answer |
|---|---|---|
| `Delta` | entries to merge | none |
| `Digest` | the sender's digest | `Repair`, or none if the digests are equal |
| `Repair` | the entries in differing buckets, and the answerer's digest | `Delta` with what the answerer lacks, or none |

`register`, from a client operation to a replica (`Request`) and back (`Reply`):

| Request | Carries | Reply |
|---|---|---|
| `Query` | request id, client epoch | `Query` with the replica's tag and value, or `Fenced` |
| `Store` | request id, client epoch, tag, value | `Stored` (the replica now holds that tag or a newer one), or `Fenced` |

`Fenced` carries the replica's epoch. A request id is the client's operation number and attempt; replies to other requests, to an earlier phase or from replicas outside the set are ignored.

## Building blocks

### `Stamp`: ordering and fencing

```rust
pub struct Stamp { pub epoch: u64, pub sequence: u64 }
```

A `Stamp` orders writes, first by `epoch`, then by `sequence`. It is the ordering part of a register tag. `Replica` is the rule for a single writer per epoch: it refuses a write whose stamp is not newer than the one it holds.

```rust
replica.apply(writer, Stamp { epoch: 2, sequence: 0 }, value)?;   // accepted
replica.apply(other, Stamp { epoch: 1, sequence: 50 }, v)?;       // Err(Stale): fenced
```

For locks and leases, the epoch is the fencing token. `freshest` picks the value with the highest stamp from a set of replies.

### `Quorum`: sizes that overlap

```rust
Quorum::new(5, 3, 3)?;   // ok
Quorum::new(5, 3, 2)?;   // Err(NoOverlap): a read could miss the latest write
Quorum::new(4, 2, 3)?;   // Err(NoMajority): two writes could both commit
Quorum::majority(n);     // the usual choice
```

Two rules are enforced: writes need a majority (`2w > n`), and reads overlap writes (`r + w > n`).

## How it is tested

- **`map`:** property tests (proptest) check that merge is commutative, associative and idempotent; that the incremental digest equals one computed from scratch; that the delta for a peer's digest brings that peer up to the merged state; and that replicas converge after any mix of lost, duplicated and reordered deltas followed by anti-entropy.
- **`register`:** a deterministic simulated network runs 3 or 5 replicas and 3 to 5 concurrent clients, with random delays, 15% message loss, duplicated messages, `⌊(n − 1) / 2⌋` replicas crashing at random times, and clients moving to newer epochs. Every run must complete every operation, and every history must pass a linearizability checker for registers (a Wing and Gong search). With a majority down, no operation completes.

## Planned

- **Wiring into the runtime:** carrying `map` and `register` messages between workers, timers for `resend`, deadlines, and anti-entropy scheduling over the replica set.
- **Rung 4, leaderless consensus,** for `lock` and `queue`. A leaderless protocol (EPaxos or CASPaxos are candidates) lets any replica propose. A replica that recently succeeded may skip a round as a speed-up, but no replica is required. Every lock grant carries a fencing token: an epoch that increases with each grant. A resource refuses a request whose token is older than one it has already seen, so a holder that was paused and lost its lock cannot act on it.
- **`counter` and `set`,** coordination-free like `map`.
- **Moving a register to a new replica set** when the view changes, with its value carried over; today a register's replica set is fixed and the epoch only fences clients.
- **Finer digests for large maps:** a tree of buckets, so a sync sends only the entries that differ.
- **The protocol specification,** which fixes the messages above.

References: Gifford's weighted voting (1979), ABD (Attiya, Bar-Noy and Dolev, 1995), linearizability checking (Wing and Gong, 1993; Lowe, 2017), CRDTs (Shapiro et al., 2011), delta-state CRDTs (Almeida, Shoker and Baquero, 2018), hybrid logical clocks (Kulkarni et al., 2014), Dynamo anti-entropy (2007), EPaxos (2013), CASPaxos (2018), fencing tokens (Kleppmann, 2016).
