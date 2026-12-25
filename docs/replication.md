# Replication

A service keeps shared data in **state objects** declared in its manifest. Each object's **kind** picks the weakest coordination that is correct for it, following the coordination ladder in [zero-center.md](zero-center.md). There is no owner or leader per object.

Code: [`crates/noxerve-replication`](../crates/noxerve-replication/src/lib.rs) (the replicas and operations of each kind), [`crates/noxerve-pkg`](../crates/noxerve-pkg/src/lib.rs) (the declarations). The `map`, `log`, `blob`, `register` and `hold` kinds are built as sans-IO state machines: each replica takes messages and returns messages, and opens no socket, starts no task and reads no clock. Where something must happen again (a `hold` candidate's attempts and confirm rounds), the caller ticks the state machine at its own pace, and every wait is a count of ticks. The runtime library carries `map`, `register`, `hold` and `blob` messages between the workers of a group ([protocol.md, section 9.5](protocol.md#95-replicated-state)), and stores each hold voter's and register replica's durable state and each worker's blobs; carrying `log` messages is planned.

## Declaring state

```toml
[state.visitors]
kind = "map"
key = "room-id"     # optional: entries with the same key land on the same workers

[state.config]
kind = "register"

[state.files]
kind = "blob"
replicas = 3        # optional, for a blob only: workers that keep each blob; default [workers].replicas
```

In code, a worker opens the object by name (`store.open("visitors")` in the `state` interface of [the WIT](../wit/noxerve.wit)) and uses `get`, `put` and `remove`. Values are NoxDataType payloads, so they may contain callables. Replication treats keys and values as opaque bytes.

## State kinds

| Kind | Ladder rung | Consistency | Tolerates, of `n` replicas | Status |
|---|---|---|---|---|
| `map` | 2: coordination-free | each entry converges; per key, the write made from the newer register value wins, then the last writer | `n − 1` (one live replica is enough) | built (replica state machine) |
| `log` | 2: coordination-free | each writer's log converges; every replica folds the logs in the same order | `n − 1` | built (replica state machine) |
| `blob` | 2: coordination-free | immutable and addressed by content, so replicas only differ in what they hold | `n − 1` (one replica that holds it) | built (store state machine), run by the runtime library |
| `register` | 3: leaderless quorum (compare-and-set: 4) | linearizable reads, writes and compare-and-sets | `⌊(n − 1) / 2⌋` | built (replica and operation state machines) |
| `hold` | 3: leaderless quorum | at most one holder per epoch; epochs grow, and fenced sinks take them in order | `⌊(n − 1) / 2⌋` voters | built (voter, candidate and sink-fence state machines), run by the runtime library |
| epoch counter | 3: leaderless quorum (compare-and-set: 4) | a monotone counter; increments unique and ordered in real time | `⌊(n − 1) / 2⌋` | built (replica, operation and recovery state machines); a runtime primitive, used by the runtime library for each `register` key |
| `counter` | 2: coordination-free | converges; increments never lost | `n − 1` | planned |
| `set` | 2: coordination-free | converges (add and remove both kept correctly) | `n − 1` | planned |
| `queue` | 4: leaderless consensus | one agreed FIFO order | `⌊(n − 1) / 2⌋` | planned |

The manifest parser accepts `map`, `register`, `blob`, `counter`, `set`, `lock` and `queue` today, where `lock` is planned to be refused, since exclusive access is a hold; `log` is not yet accepted there. Holds are declared in tables of their own, `[holds.<name>]`, since a hold is not keyed state. The WIT has one `store` resource, used by `map` and `register`; the other kinds will get resources of their own.

The table is also in code, in the `ladder` module:

```rust
pub enum Rung { Computed = 1, CoordinationFree = 2, LeaderlessQuorum = 3, LeaderlessConsensus = 4 }
pub enum StateKind { Map, Register, Hold, Log, Blob, Counter, Set, Lock, Queue }

StateKind::from_name("register")?.rung();          // Rung::LeaderlessQuorum
Rung::LeaderlessQuorum.needs_majority();           // true
Rung::LeaderlessQuorum.tolerated_failures(5);      // 2
StateKind::from_name("hold")?.rung();             // Rung::LeaderlessQuorum
StateKind::Lock.is_built();                        // false
```

### Where replicas live

Each object's entries are kept on a **replica set** of `n` workers (`[workers].replicas`, default 3), chosen by [placement](placement.md) on the entry's key. Every worker computes the same replica set, so finding the replicas takes no messages (rung 1 of the ladder).

## `map`: coordination-free

Code: [`map`](../crates/noxerve-replication/src/map.rs), [`lamport`](../crates/noxerve-replication/src/lamport.rs).

A `map` is a delta-state CRDT (conflict-free replicated data type). Any replica accepts a write at once and never waits for another.

**Tags.** Every entry carries a tag (counter, writer, incarnation): the writer's Lamport counter, its `WorkerId`, and its incarnation, which names the start of its process ([protocol.md, section 2.5](protocol.md#25-incarnation)). The counter rises by one at each write and takes in the counter of every entry the replica merges, so it never goes backwards, and every tag a worker issues after merging an entry is larger than that entry's: a write made after seeing a value always replaces it. Of two writes that did not see each other, the one with the larger counter wins, then the larger writer; no wall clock is read, so no clock skew can make an older write win over one that saw it. The incarnation keeps the tags of a writer that restarted with nothing apart from the tags of its earlier starts.

**Premises.** An entry also carries a **premise**: the tag of the [`register`](#register-leaderless-quorum) value the write was made from, or the zero tag, that of a register never written, when it was made from none. A register's tags follow the order in which it took its values, so premises order a key's writes as the register ordered the values they were made from.

**Merge.** For each key, the entry with the larger premise wins, then the one with the larger tag. Two entries with the same tag come from the same write and are equal; should they ever differ, the larger value wins, so merge stays a total, deterministic rule. Per key the entries form a chain, ordered by premise, tag and value in turn, so the map is still a product of chains and merge is its join.

**Writes made from a register value.** The counter orders a key's writes by what each writer had merged of the map, and the map cannot see a register read. A worker that read the newest value from a register, but merged none of the writes made from the values before it, writes with a smaller counter than theirs. So a write whose value comes from a register read names the tag of the value read (or stored, by a compare-and-set) as its premise, with `put_after` and `remove_after`:

- If the replica holds an entry for the key under a larger premise, the write was made from an older register value than that entry. It is **superseded**: it changes nothing, sends nothing, and its caller is told the premise held.
- Otherwise the write takes the premise it names and a tag above every tag the replica issued or merged, and wins over the entry held. On every other replica it wins over every entry whose premise is smaller, whatever their counters.

`put` and `remove` name no premise: they depend only on what the replica merged, so they take the premise of the entry it holds for the key, and win over it. So a write either takes effect above everything its writer knew of the key, or its writer learns that it was superseded; it is never dropped in silence because its writer had merged less. A write can still lose on merge to a write it did not see: one with a larger premise, or one with the same premise and a larger tag, as of any two concurrent writes. The premises named for one key are tags of one register: tags of two registers are not ordered by anything they share. This is the mixing rule M3 ([foundations.md](foundations.md#mixing-rungs)).

```mermaid
sequenceDiagram
    participant W0 as Worker 0
    participant R as register "config"
    participant W1 as Worker 1
    participant M as map "news", other replicas
    W0->>R: compare-and-set 5 to 6, stored with tag t6
    W0->>M: put_after("version", 6, t6) with counter 40
    Note over W1: cut off from the map since version 1
    W1->>R: compare-and-set 6 to 7, stored with tag t7
    W1->>M: put_after("version", 7, t7) with counter 3
    Note over M: premise t7 is above t6: version 7 wins, though 3 is below 40
    Note over W1: anti-entropy brings version 6: it loses to version 7
```

The runtime library does not name premises yet: its register calls do not return the tag of the value, its map calls take none, and its `map` frames carry none ([protocol.md, section 9.5](protocol.md#95-replicated-state)). Until they do, a service that writes the news of each register value under one key may lose news this way, and writes the news of each value under a key of its own. Merge is commutative, associative and idempotent, so replicas that have received the same writes hold the same map, whatever the order, duplication or batching of delivery.

**Deltas.** A local `put` or `remove` returns a **delta**: a small map with only the changed entry, which the runtime library sends to the other replicas of the set. A delta that is lost is repaired by anti-entropy.

**Optimal deltas.** A map is the join of its entries, and a single entry is the join of nothing smaller, so entries are the units a delta is made of. The optimal delta Δ(a, b) is the set of entries of `a` that `b` lacks or holds with a smaller tag: merged into `b` it gives `a ⊔ b`, and every delta that does so holds at least those entries. Merging a delta returns exactly the entries that changed the replica, so a delta delivered twice returns nothing the second time, and only real changes are passed on to [watches](#watching-state). Entries are independent, so a map delta can be merged into any state, before or after anything else.

**When a write is done.** A `put` or `remove` is done once the worker that took it holds it, in memory. It waits for no other worker: the delta goes out after it, and anti-entropy repairs a lost one within a few seconds. So a worker that crashes may take its newest writes with it. A write that must outlive its worker from the moment it is told done belongs in a [`register`](#register-leaderless-quorum), which waits for a majority.

**What a proper leave keeps.** A worker that leaves with `shutdown` or `drain` first stops taking writes, and then stays until one worker that stays has shown, by its digest, that it holds every entry the leaver holds ([protocol.md, section 9.5](protocol.md#95-replicated-state)). So every write told done survives a proper leave: the call returns `Handover::Complete`. It returns `Handover::Incomplete`, with an `Event::Fault`, if no worker could show it: the worker was alone, every other one left as well, or none could be reached after a count of attempts. Then the entries that only this worker held are gone. Two workers that leave at once do not count on each other, so a whole group that stops at once ends with at least one `Incomplete`: a `map` lives in memory, and nothing of it is left.

A start that a later start of the same worker passed ([protocol.md, section 2.5](protocol.md#25-incarnation)) is for its maps like one that crashed: from the moment it learns of the later one it takes no write, and it hands nothing over, since no other worker takes its links any more. Its `shutdown` waits for nobody, also one that was under way, and returns `Incomplete` if its maps held entries.

**Writes after a leave.** From the moment a worker starts to leave, every write through a handle that the program kept fails with the same `unavailable` failure, "the worker stopped": `put` and `remove` of a map, every register operation, reads included, since each asks a majority, `put`, `pin` and `unpin` of a blob, and every call, the keyed ones and those with `any` included, since a call may write. Asking for a hold fails with `HoldError::Stopped`. A hosted component's `lifecycle.stop` runs after the leave, so its writes fail the same way: what a component must store, it stores before. What still works on such a handle reads what the worker itself holds: `get` and the listing of a map, `has`, `ids` and `get` of a blob whose chunks are there, and `peers` and `view`, as they were.

**Anti-entropy.** A replica's keys are split into 64 buckets by a hash of the key. A replica's **digest** holds one 128-bit value per bucket: the XOR of the BLAKE3 hashes of the bucket's entries (key, tag, value and premise), kept up to date on every change. Two replicas exchange digests and send each other the entries of the buckets that differ:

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

If the digests are equal, B does not answer. A digest needs nothing remembered about peers and works whatever was lost, duplicated or merged before, so any replica can sync with any other at any time. Which peer to sync with, and how often, is the runtime library's choice.

**Removals and tombstones.** `remove` writes a **tombstone**: an entry with a tag and no value. It wins over older writes to the key that arrive later, exactly as a value would. Tombstones are kept for good. Dropping one is safe only once no replica can still deliver an older write for that key, and knowing that needs every replica of the set to confirm it has merged the tombstone. That is agreement among all replicas, which a coordination-free map neither has nor may wait for. A tombstone costs its key, its tag and its premise; it holds no value.

**Listing keys.** A map lists its present keys that start with a prefix, in ascending byte order, a page at a time: the caller gives a page size and, for every page after the first, the last key of the page before, and learns whether more keys follow. Tombstones are not listed. In the runtime library every worker keeps a copy of each declared map, which anti-entropy brings to every key, so a worker lists from its own copy without asking anyone: a key it wrote is listed at once, a key written elsewhere once anti-entropy brings it, within a few seconds. A listing is a snapshot of that copy for each page, not of the whole map: keys written between two pages appear in a later page if they sort after the cursor.

**Failures.** A `map` keeps working with one live replica, and on every side of a partition: `f = n − 1`. Replicas merge when they can reach each other again. The price is that of two concurrent writes to the same key, only one is kept. Use it for data where that is acceptable: presence, caches, settings, indexes that can be rebuilt.

## `log`: coordination-free

Code: [`log`](../crates/noxerve-replication/src/log.rs).

A `log` is one append-only log per writer. A worker appends only to its own log, so writers never contend and an append never waits for anyone. Each entry carries its writer, a sequence number (1, 2, 3 and so on, per writer), the writer's Lamport counter and opaque payload bytes.

**Deltas.** An append returns a delta holding the new entry, which the runtime library sends to the other replicas. A replica that receives an entry past a gap in a writer's log asks the sender for the missing entries with a `Pull`.

**Anti-entropy.** A replica's **high-water mark** for a writer is the largest sequence number up to which it holds every entry of that writer. Its digest is the list of its marks, one per writer. Two replicas exchange digests and send each other the entries above the other's marks, as `map` replicas do with buckets.

**The fold.** A reader takes each writer's entries up to its high-water mark and merges them by (time, writer, sequence). The order depends only on which entries are held, never on the order they arrived in, so every replica with the same digest folds the same sequence. A writer's times grow with its sequence numbers, so the fold keeps each writer's own order. An entry appended after its writer received another entry has a larger time, so the fold also keeps that order. Entries beyond a gap are kept but not folded until the gap is filled, so a reader never sees a writer's entry without the ones before it.

**Optimal deltas.** Entries, one per (writer, sequence number), are the units a log delta is made of. The optimal delta Δ(a, b) is the set of entries of `a` that `b` lacks, and merging entries returns exactly those that changed the replica. Unlike a map delta, a log delta has a base: an entry is folded only once every earlier entry of its writer is held, so entries that arrive before the state they follow wait past the gap.

**Writers.** A writer must not reuse a sequence number: its own log must survive a restart, or the writer must come back under a new id.

**Failures.** Like a `map`, a `log` keeps working with one live replica and on every side of a partition: `f = n − 1`. Nothing is ever lost to a conflict, because no two writers write the same entry.

### Compaction

Code: `Compactor`, `Cut` and `Snapshot` in [`log`](../crates/noxerve-replication/src/log.rs).

A log's entries are folded into a **snapshot** below a **cut**, then dropped. The cut is a position in the fold order, a key (time, writer, sequence): the snapshot holds exactly the entries whose key is at most the cut's. The snapshot's state is an opaque byte string made by a fold function that the service supplies: starting from the empty string, it takes each entry in fold order. A snapshot is that state plus the cut. A replica's state is its snapshot followed by its entries above the cut, and it equals the fold of the whole log as if nothing had been dropped, because no entry can ever join the log at or below the cut.

**Who chooses the cut.** The holder of the log's hold (a `hold` object), under its epoch. Compaction is the one operation on a log that needs every replica of the set to answer. Appends never wait for it; while a replica is unreachable, the log is not compacted and keeps growing.

**A safe cut.** The holder asks every replica for an **ack**: its high-water marks, the last sequence number it appended itself, and its clock's latest time, its **floor**. Every entry the replica appends later has a time above its floor. With an ack from every replica, the holder takes, per writer, `A`: the smallest of the acked marks. Every replica holds that writer's entries `1..=A`. Each writer then bounds the cut:

- a replica whose own appends were all within `A` when it acked: by its floor;
- any other writer: by the time of its entry `A`, since its entries above `A` have larger times. While `A` is 0, there is no cut.

The cut is the smallest bound. Every entry at or below it, whether appended already or later, is held by every replica: an entry appended after its writer's ack lies above that writer's floor, and an entry above `A` lies above entry `A`. Marks from a majority would not be enough: a writer outside the majority may already have appended an entry below the cut that nobody else has seen.

**Applying the cut.** The holder compacts its own log and sends the cut, with the per-writer marks of the snapshot and the BLAKE3 hash of its state, to the other replicas. Each folds the same entries, checks the hash, and drops them. A replica that lacks some of those entries, or gets another hash, asks for the snapshot instead (`Fetch`) and receives it with the entries after it (`Install`). A replica ignores a query or a cut under a token older than the newest it has seen, so a former holder cannot move the cut once its successor has acted. Cuts only move forward.

**Writers refuse to append below the cut.** A replica refuses every entry at or below its cut that the snapshot does not hold. When a replica learns a cut, its clock takes in the cut's time, so its next append lands above the cut; an append that would still land at or below it is refused with `BelowCut`. A writer's clock must survive a restart along with its log.

**Catching up.** A replica behind the cut (one that lacks entries the snapshot holds, such as a new replica) catches up with the snapshot plus the entries after it: a replica answers a digest that is behind its cut with `Install` instead of `Repair`. A digest names the sender's cut, and a `Repair` carries the answerer's cut when the asker's is older, so a replica that missed the holder's `Cut` compacts during anti-entropy.

```mermaid
sequenceDiagram
    participant H as Hold holder (a replica)
    participant R2 as Replica 2
    participant R3 as Replica 3
    H->>R2: Query(token)
    H->>R3: Query(token)
    R2-->>H: Ack(marks, appended, floor)
    R3-->>H: Ack(marks, appended, floor)
    Note over H: with its own ack: the cut is the smallest bound
    Note over H: folds the entries at or below the cut
    H->>R2: Cut(token, key, marks, hash)
    H->>R3: Cut(token, key, marks, hash)
    Note over R2: folds the same entries, checks the hash, drops them
    R3-->>H: Fetch(digest), if it lacks entries
    H-->>R3: Install(snapshot, entries after it)
```

Compaction messages (`LogMessage`), from the holder to the replicas and back, or between any two replicas:

| Message | Carries | Answer |
|---|---|---|
| `Query` | the holder's token | `Ack`, unless a newer token was seen |
| `Ack` | token, marks, last own sequence number, floor | none |
| `Cut` | token, key, per-writer marks, snapshot hash | `Fetch` if the replica cannot compact, else none |
| `Fetch` | the asker's digest | `Install` |
| `Install` | the snapshot, and the entries above the asker's marks | none |

**How compaction is tested.** Unit tests cover each rule above: a cut held back by an entry not yet everywhere, a cut bounded by a writer whose entries are not yet everywhere, a writer with a slow clock appending above the cut, catching up from a snapshot, a corrupt snapshot, a replica whose fold disagrees, and fencing by token. A property test (proptest, 256 cases) runs 2 to 4 replicas, and one replica outside the set that never appends and only syncs, through up to 200 random steps: appends; deliveries reordered, lost and duplicated; anti-entropy; compaction rounds over that lossy network by changing holders under growing tokens; and rounds whose queries and acks get through at once. After every step, every replica's state must equal the fold of the full, never compacted log up to that replica's marks. At the end, after anti-entropy, every replica, including the one outside the set, which catches up from a snapshot, must hold the fold of every entry appended. An integration test drives compaction from a real `hold` that moves from one holder to another.

## `blob`: coordination-free

Code: [`blob`](../crates/noxerve-replication/src/blob.rs).

A `blob` holds large immutable objects: files, images, archives. A blob never changes, so replicas never disagree about its contents; they only differ in which parts of it they hold.

**Addressing.** A blob is cut into chunks of 1 MiB; a writer may choose a smaller size, and the last chunk may be shorter. Its **chunk list** lists the blob's size, the chunk size and the BLAKE3 hash of every chunk. The blob's id is the BLAKE3 hash of the chunk list, derived with the context `noxerve 2026 blob manifest`. A replica checks a chunk list against the id, and every chunk against the chunk list, before it stores them, so it never stores a byte it has not checked. Fixed-size chunks keep this simple: a chunk's offset follows from its index, and the chunk list costs 32 bytes per MiB.

**Replicas.** Placement picks the blob's replica set on its id, and the set is passed to the store as the blob's **sources**. Each replica runs a `BlobStore` over a `Storage`, which keeps chunk lists and chunks by hash (`MemoryStorage` keeps them in memory). For every item it knows whether it has it, wants it or is fetching it. It also keeps which blobs use an item, so an item that arrives, is lost or is asked for costs a few lookups, however large its blob. Only two things walk over the chunks of a blob: the **scan** of a chunk list that became known, which records what the blob uses and lacks, and the **removal** of a collected blob. Each looks at no more than 1,024 chunks in one call (`BlobConfig::step`) and goes on in the next, and requests for the chunks already scanned go out meanwhile. An item is removed only once every blob kept is scanned.

**Pulling.** A replica asks for each missing item (`Get`) from one source at a time, with a limit on requests in flight, in all and per source. It prefers sources it has not yet asked for that item, then those with the fewest failures in a row, then the least busy. A request is **overdue** when its source has answered 4 requests sent after it, when the link to the source fails, when membership suspects the source, or, as a last resort, after 20 ticks of the store with no piece of the answer. An overdue request counts as a failure and goes to another source; a source that failed `f` times in a row is skipped for `2^f` ticks, up to 256. A source that answers `Missing`, or sends bytes that do not match the hash, is not asked for that item again until 16 other items arrived, the view changed, or, as a last resort, 50 ticks passed. The store reads no clock: the runtime library ticks it every 100 ms, and every wait is a count of ticks, answers or fetches. A corrupt item is dropped and reported. Every replica serves the items it holds, so replicas that finished early relieve the writer.

```mermaid
sequenceDiagram
    participant W as Writer
    participant R as Replica
    participant S as Other replica
    Note over W: put: cuts the blob, stores and pins it
    W->>R: Pin(id, pinner, sources)
    R-->>W: Pinned
    R->>W: Get(id)
    W-->>R: Item(chunk list)
    Note over R: checks the chunk list against the id
    R->>W: Get(chunk 0)
    R->>S: Get(chunk 1)
    W-->>R: Item(chunk 0)
    S-->>R: Missing(chunk 1)
    R->>W: Get(chunk 1)
    W-->>R: Item(chunk 1)
    Note over R: checks each chunk against the chunk list
```

**Pins and garbage collection.** A replica keeps a blob while a **pinner** pins it. A pinner is whatever references the blob, named by opaque bytes. It pins the blob on every replica of the set (`Pin`, confirmed with `Pinned`) and unpins it there when it drops the reference (`Unpin`, confirmed with `Unpinned`), resending until each replica confirms; both are idempotent. Every pin has a number, and every message about it carries that number, so an answer or an `Unpin` that comes late, over another link, touches no later pin of the same pinner. Once no pinner pins a blob, the replica removes it after a grace period, counted in ticks of the store, with every chunk that no remaining blob uses: blobs with equal chunks share them. A pinned blob, and every chunk it uses, is never removed, and pinning a blob again within the grace period keeps it.

**Failures.** A blob stays readable while one replica that holds it is reachable: `f = n − 1`. Writing needs only the writer's own store; the other replicas pull in the background.

Messages (`BlobMessage`):

| Message | Carries | Answer |
|---|---|---|
| `Pin` | blob id, chunk list if known, pinner, number, sources | `Pinned`, or `Unpinned` if that pin ended already |
| `Unpin` | blob id, pinner, number | `Unpinned`, or `Pinned` if a later pin stays |
| `Get` | a hash: a blob id for its chunk list, or a chunk's hash | `Item`, or `Missing` |
| `Item` | hash, bytes | none |
| `Missing` | hash | none |

### Running blobs between workers

Code: [`blob`](../crates/noxerve-runtime/src/blob.rs) in the runtime library, and its state machine, [`machines/blobs.rs`](../crates/noxerve-runtime/src/machines/blobs.rs).

A program declares a `blob` object with `Worker::builder(..).blob(name)`, or `blob_with(name, options)` to set the number of replicas, the chunk size, the grace period, the request timeout and how long a read waits; a hosted component's manifest declares it under `[state.<name>]`. The program opens it with `worker.blob(name)`. Every worker of the service declares it with the same options.

```rust
let worker = Worker::builder("org.example.files")
    .key_file("files.key")
    .admit(admit)                       // the program's admission decision
    .data_dir("files-data")             // where the chunks and pins live
    .blob_with("files", BlobOptions::new().replicas(3))
    .start()
    .await?;
let files = worker.blob("files")?;
let id = files.put_reader(tokio::fs::File::open("checkpoint.bin").await?).await?;
let mut reader = files.get(id).await?;  // an AsyncRead, or one chunk at a time
let mut bytes = Vec::new();
reader.read_to_end(&mut bytes).await?;
files.unpin(id)?;                       // removed everywhere after the grace period
```

| The program calls | Does |
|---|---|
| `put(bytes)`, `put_reader(reader)` | cuts the bytes into chunks as they come, one chunk in memory at a time, stores them here, pins the blob for this worker here and on its replica set, and returns its `BlobId`. A write that fails takes back its own pin and no other: the blob stays pinned for this worker if another write of it, or `pin`, pinned it before or meanwhile |
| `get(id)` | waits for the chunk list, then returns a reader of the chunks in order: from this worker's storage, or fetched from the replica set as they arrive; fails with `not-found` if nobody answers within the wait |
| `has(id)` | whether every chunk is stored on this worker |
| `manifest(id)` | the chunk list, if this worker knows it |
| `pin(id)`, `unpin(id)` | pins or unpins the blob for this worker, here and on the replica set |
| `pin_as(id, holder)`, `unpin_as(id, holder)` | the same, for a pinner the program names, such as the record that references the blob. Names are the worker's own: the same name on two workers is two pinners |
| `ids()` | the blobs this worker keeps: pinned here, read here, or within their grace period |
| `replicas(id)` | the blob's replica set in the current view |
| `corrupt()` | how many items arrived, or were found in storage, that did not match their hash |

A `BlobId` prints as 64 hexadecimal digits and parses back from them.

**Replica set.** The replica set of a blob is the `k` workers placement ranks first for its id, in the domain `<service>/state/<name>`, with `k` from the options, the package manifest's `replicas`, or `[workers].replicas`. Every worker computes the same set without messages.

**Writes.** A write needs only the writer: `put` returns once every chunk and the chunk list are stored on the writer, and an item that was stored there before is read and compared first. If one of its chunks is found damaged, and dropped, before the write ends, the write fails, and leaves no pin behind that was not there before it. The writer then pins the blob on every worker of the replica set (`Pin`, with the chunk list when it is at most 256 KiB), and they pull the chunks from the writer and from each other. The writer keeps its copy as long as it pins the blob.

**Pinners.** The worker that pins a blob, for itself or for a named pinner, keeps the pin on the blob's current replica set: every 10 ticks of the store, and whenever the view changes, it sends `Pin` to the workers of the set that have not confirmed it in the current view. So a worker that joins the set later is pinned and pulls the blob. When the worker unpins, it sends `Unpin` to every worker it pinned the blob on, and resends until each one confirms. A pin keeps its number until it is unpinned; the next pin of the same pinner has a larger one, and only an answer with the pin's own number counts. A worker that says it keeps a pin that ended gets the `Unpin` again. Each worker also adds the workers of the current replica set to the sources of every blob it keeps, so that a replica pulls what it lacks from whoever holds it now.

**Reads.** `get` pins the blob on the reading worker for the length of the read, under a pinner of its own, with the replica set and the next two workers in the ranking as sources: they held the blob before the view changed. The store fetches the chunks it lacks roughly in order, so the reader can start with the first ones. After the read, what it fetched stays for the grace period, as a cache. A chunk is checked against its hash when it arrives and again when it is read from storage; one that fails is dropped and fetched again. A copy that nobody reads is not checked: damage to it is found by the next read of it, by a program or by a replica that pulls it.

**Large items on a link.** An item is sent as pieces of at most 64 KiB, on the link's bulk queue. The link sends a piece only when no other frame waits, so a call waits for at most one piece. A request's counts start again with every piece that arrives, so a large item on a slow link is not taken for a lost one. A worker answers `missing` rather than queue more than 32 MiB of items on one link. On a relayed link, pieces also wait while the direct link to the first relay has more than 256 KiB queued, so that the relay link's other traffic does not wait behind them.

**Garbage collection.** Once no pinner pins a blob on a worker, the worker removes it after the grace period (10 minutes by default, 6000 ticks of the store), with every chunk no remaining blob uses. A collection never runs while a write is storing chunks it has not pinned yet, and a write waits for the end of one under way. The scan and the removal of a large blob go step by step in a task of their own, and calls, membership and the other objects of the worker come between. The removal starts by dropping the blob's pins from the data directory, so a worker that crashes within it removes the rest when it starts.

**Storage.** With a data directory, the chunks and chunk lists of the object `name` are files in `blobs/<name in hex>/items/<first byte of the hash in hex>/<hash in hex>`, and each blob's pins are in `blobs/<name in hex>/pins/<blob id in hex>`: the pinners that pin it here with the numbers of their pins, its sources, and the pins this worker made with the workers they went to. Every file is written to a temporary file, synced and renamed, and a pin is stored before it is sent or confirmed: while a blob's pins cannot be written, no message about them goes out, and they are written again at the next repair. A worker that starts again reads its pins back, gives the blobs that were within their grace period a new one, pulls what its pinned blobs lack, and removes the items no blob it keeps uses, such as the chunks of a write that did not finish and copies kept for reads. Without a data directory, everything lives in memory.

```mermaid
sequenceDiagram
    participant W as Writer
    participant R as Replica
    participant C as Reader
    Note over W: put: stores the chunks, then the chunk list, and pins the blob
    W->>R: Pin(id, chunk list, pinner, sources)
    R-->>W: Pinned
    R->>W: Get(chunk 0), Get(chunk 1)
    W-->>R: Item pieces, on the bulk queue
    C->>R: Get(chunk list)
    R-->>C: Item pieces
    C->>R: Get(chunk 0)
    C->>W: Get(chunk 1)
    Note over C: checks every chunk, hands them over in order
```

**How `blob` is tested.** Unit tests cover chunk lists (round trip, malformed ones, a chunk list that does not match the id), 1 MiB chunks, corrupt chunks, missing and silent sources, requests overtaken by later answers, unreachable sources, lacking sources asked again after other fetches or a view change, and the grace period. They also cover pins and unpins of one pinner that overtake each other. A property test (proptest, 256 cases) runs random puts, pins, unpins, ticks and collections over six blobs that share chunks, against a model: a pinned blob is never collected and stays readable, a blob nobody has pinned for the grace period is collected, and nothing stays stored that no kept blob uses. A deterministic simulation (40 seeded runs, 3 or 5 replicas, 8 blobs of up to 12 chunks of 4 KiB, every second one sharing the chunks of the one before) writes blobs and pins them on every replica, half of the pins without the chunk list. For 20 s it loses 15% of messages, duplicates 3%, delays them 1 to 20 ms or, for 3% of them, up to 400 ms, cuts replicas off for 0.2 to 3 s, and one replica corrupts 30% of the chunks it serves. After the partitions heal, every replica must hold every blob byte for byte. Then pinners unpin half the blobs; after the grace period exactly those are gone, and the chunks they shared with the others are not. Garbage is collected throughout, and every collection is checked to remove nothing a pinned blob uses.

Between workers, in one process (`crates/noxerve-runtime/tests/blob.rs`): three workers with data directories, one writes a 5 MiB blob, another reads it, the writer stops, and the third reads it from the replica set; a worker that joins after the write is pinned and pulls the blob without reading it; a chunk damaged on a replica's disk is found by its hash when it is read, fetched again from the writer and stored again; a blob pinned by a second pinner stays when the writer unpins it, an unpinned blob is removed everywhere after the grace period, and a chunk it shares with a kept blob stays; a worker restarted with its data directory still holds its pinned blobs and gives an unpinned one a new grace period. A unit test sends a blob through a relay, and another checks that a frame waits behind at most a few pieces of a large item.

## Watching state

Code: [`watch`](../crates/noxerve-replication/src/watch.rs) (what a replica serves and how a watcher applies it), [`crates/noxerve-runtime/src/watch.rs`](../crates/noxerve-runtime/src/watch.rs) (watches of a `map` between workers).

A **watch** is a stream of the changes to part of a state object. It is a read-only replica of a **projection** of the state: for a `map`, the entries whose keys start with a prefix (all of them, with an empty prefix). The watcher keeps its own copy of the projection and a **cursor**, asks a replica of the state to serve it, and merges what the replica sends into its copy. A service declares what it watches and from which cursor; the runtime library picks the replica that serves it.

**What travels is a lattice delta.** A replica sends a watcher entries of the state itself, never counts or operations, so repeating, losing, batching or reordering them cannot corrupt the watcher's copy. The watcher reports a change only when an entry strictly changes its copy: an entry it already holds, or one that loses to what it holds, is absorbed and reported as nothing. This is the same rule replicas use among themselves: **merge reports exactly what inflated the state** (runtime primitive [R1](foundations.md#r1-merge)). The watch itself is a service primitive ([primitives.md](primitives.md#state)).

**Delivery is at least once, applied idempotently.** A replica answers the watcher's cursor with what the watcher lacks above it, marked **synced**: once it is applied, the watcher holds everything the replica held of the projection when it answered. Synced never means every replica's writes, which no replica can know without asking every other. After that, the replica passes on every entry that strictly changes its own copy, as it changes. The watcher sends its cursor again once per round of its own loop (every second by default), which keeps the watch served and repairs anything lost.

**The cursor names writes, never a replica's offsets**, so any replica can serve it: one rebuilt from anti-entropy, or another one after the serving replica stopped. The cursor never goes back; the values it reports may be overwritten or removed.

**Coalescing.** A watcher sees the latest value of each key at each batch, not every value the key ever held. A key written and removed between two batches may yield nothing. A service that needs every version watches a `log`, where nothing coalesces.

```mermaid
sequenceDiagram
    participant W as Watcher (its copy, its cursor)
    participant R as Serving replica
    participant O as Another replica
    W->>R: Open(cursor)
    R-->>W: Batch(what the cursor lacks, synced)
    Note over R: a write or a merge changes R's copy
    R-->>W: Batch(the entries that changed it)
    Note over W: merges; reports only what changed its copy
    Note over R: R stops
    W->>O: Open(cursor)
    O-->>W: Batch(what the cursor lacks, synced)
```

| Kind | Projection | Cursor | Changes reported | Removals | Below a compaction cut | Status |
|---|---|---|---|---|---|---|
| `map` | the keys under a prefix | the watcher's copy of the projection, sent as its digest | `Put(key, value)` for a new or newer value | `Removed(key)`, always, because tombstones are kept | no cut: tombstones are kept for good | run by the runtime library |
| `log` | the whole log | per writer, the high-water mark of what the watcher has seen, and the cut of its last reset | `Appended(entry)`, each writer's entries in sequence, never past a gap | none: a log only grows | `Reset(snapshot)`, then every entry above the cut | built as a state machine |
| `register` | one key | the register's tag | the new value | as a value | none | planned |
| `hold` | the hold | the epoch | `Held`, `Lost`, `Holder` | none | none | `watch()` on a hold |

**`map`.** The cursor is the watcher's copy of the projection, removals included. To resume, the watcher sends the digest of its copy ([`map`](#map-coordination-free)), and the replica answers with the entries of the buckets where its projection differs. That needs nothing remembered about the watcher and works whatever was lost before, so any replica can serve it at any time. A removal reaches the watcher as a tombstone and is reported as `Removed` if the watcher held a value for the key: deletes are events, never silence. A new watch starts from the empty copy, so its first batch reports every key present.

**`log`.** The cursor is a log digest: per writer, the largest sequence number up to which the watcher has seen every entry. A replica answers with the entries above it. The watcher reports each writer's entries in sequence and keeps an entry that arrives past a gap until the gap is filled, as a replica does. A cursor below the replica's compaction cut gets a **reset**: the snapshot, which replaces everything the watcher has seen, then every entry above the cut, so the watcher's state stays the fold of the whole log. A replica that is behind the watcher for some writer and past its cursor's cut declines to serve it, because its reset would move the cursor back; the watcher asks another replica. Each answer also carries the marks of the replica's cut as **stable**: every replica of the set held the entries up to them when the cut was chosen.

**Which replica serves a `map` watch.** The runtime library places the prefix like a key of the map. The watcher's own worker serves it if it is in that replica set, and otherwise the first live worker of the set does. A watcher moves to the next worker when membership suspects its serving worker, when that worker leaves the view or the link to it fails, or when it leaves 3 resyncs in a row unanswered. A worker it left for silence is avoided until that worker's heartbeat has advanced by 30, or the view changed. A replica drops a watch when its watcher leaves the view or is suspected, or when the watcher has not refreshed it for 10 of the replica's own membership rounds. No wait is a duration: each counts resyncs, rounds or heartbeats. Every worker keeps a copy of each declared map, so the serving worker's copy holds every key, and a key written on another replica set reaches it by delta or by anti-entropy.

**How watches are tested.** Law tests check the optimal deltas and the inflation filter ([foundations.md](foundations.md#r1-merge)). Unit tests check that a watcher reports puts, overwrites and removals once, absorbs a repeated batch, and holds log entries past a gap, and that the choice of serving replica stays with one that answers, moves at once from one that is suspected, gone or unreachable, leaves one silent for 3 resyncs, and avoids it until its heartbeat advances or the view changes. Property tests (proptest, 256 cases each) run 2 or 3 replicas through random writes, deliveries reordered, lost and duplicated, anti-entropy, and a watcher that moves between replicas while its batches are lost, repeated and reordered; for the `log` also compaction rounds. After the network heals, the watcher's copy must equal every replica's projection, and the changes it reported must add up to it: for a `map`, its puts and removals give exactly the present keys; for a `log`, each writer's entries arrive in sequence and fold to the replicas' state. A deterministic run checks that compaction happened and that resets were sent; unit tests check that a watcher below the cut gets the snapshot and the entries above it, and that a replica behind the watcher declines. In the runtime library, three workers run a watch on one worker served by another, see puts and removals made on the other two, keep every key's final value when the serving worker stops, and resume from a stored cursor on another worker with only what came after it.

## Queries and derived state

Code: [`query`](../crates/noxerve-replication/src/query.rs) (operators, labels, composition, derived state), [`zset`](../crates/noxerve-replication/src/zset.rs) (changes and the edge), [`lattice`](../crates/noxerve-replication/src/lattice.rs) (the carriers of monotone results), [`partition`](../crates/noxerve-replication/src/partition.rs) (blocks and contributions). Built as pure code; the runtime library does not run derived state yet.

A **query** computes a result from state and keeps it up to date from the state's changes: **derived state**. Its result lives in a lattice or in a group, and that is its **label** ([R13](foundations.md#r13-query)):

- **Monotone.** The result is a lattice and grows by joins. A change of it is a lattice delta, so it can travel like a `map` delta: at least once, in any order, from any replica, with no coordination. Filters, images and folds over sets of rows, and filters, rekeys, revalues and groups by key over a `map`, are monotone.
- **Linear.** The result is a sum of signed changes, Z-sets ([R12](foundations.md#r12-change-group)): counts, sums, and the rows of a `map` themselves, which go down when a key is overwritten or removed. A change of it is taken exactly once, inside the worker that derived it, and never sent to another worker.

Each kind gives its input in one form:

| Kind | Monotone input | Rows (for linear queries) | What changes the input |
|---|---|---|---|
| `map` | the map itself, merged by tag | the present keys with their values; a tombstone holds none | the entries a merge returns |
| `log` | the set of its entries | its entries | the entries a merge returns |

**Monotone queries on a `map` keep tags.** A `map`'s order is per key by tag, so an operator on it must keep each entry's tag for the newer write to win in the result too. A filter therefore turns an entry whose row fails into a tombstone with the entry's tag, rather than dropping it: a stale value that arrives later loses to the tombstone. Grouping a `map` by a function of its values is not monotone, since an overwrite can move a key to another group; it is linear, computed on rows.

**From monotone to linear: the edge.** A linear query on replicated state starts at the edge: it holds the state its monotone stages produce, joins each incoming delta into it, and passes on the change of the rows, rows(after) − rows(before). A delta that arrives twice raises nothing and yields no change, so the at-least-once delivery of lattice deltas becomes exactly-once changes at the edge. A linear stage never comes before a monotone one: a Z-set has no join.

```mermaid
flowchart LR
  R["Replica: merge returns the entries that raised the state"] -->|"lattice delta, at least once"| M["Monotone stages: filter, rekey, revalue, group by key"]
  M -->|"lattice delta"| E["Edge: holds the state, joins each delta"]
  E -->|"Z-set: rows after − rows before"| L["Linear stages: filter, image, weigh, join"]
  L -->|"signed change, taken once"| D["Derived state"]
```

**Partitioned derived state.** A query's input can be split into blocks, by key or by the group of each row, each block keeping the query's result over its part of the input. A block takes its part of every change, from any replica. The blocks combine to the result of the whole: their monotone results join, and their linear results add. That holds for every query that **splits**, which each query states and composition carries: every operator splits, the edge splits because blocks hold disjoint rows, and a join splits when the blocks are by its join key ([R13](foundations.md#r13-query)). Splitting a `map` by group, with a filter per block, places a count or a sum by its output group: a key whose value moves to another group leaves its old block, because the filter's tombstone there outranks the old value.

**What crosses between workers.** A monotone block sends lattice deltas of its result. A linear block sends a **contribution**: its whole partial result, stamped with the epoch of the hold under which it evaluates the block and the number of changes it has taken. The receiver keeps, per block, the partial with the largest stamp, and the total is the sum of those partials. Contributions are a lattice, so they too may arrive any number of times and in any order. A block that moves to another worker is computed there from the block's whole input under a newer epoch, and its first contribution replaces the old worker's, however many changes that one had taken and whatever it still sends.

**How queries are tested.** `tests/query_laws.rs` holds one property test per law ([R12](foundations.md#r12-change-group), [R13](foundations.md#r13-query)): the carriers are lattices with optimal deltas; Z-sets are a group; the edge is the change of the rows, absorbs duplicates and adds up to the rows; monotone operators commute with joins and linear ones distribute over sums; the join is a bimorphism and bilinear; derived state equals the query recomputed on the whole input after every change, also when changes arrive twice; partitioned derived state equals the whole, by key, by output group and by join key; and contributions total the whole while a block moves to a newer epoch and the old one goes on sending. A set's size declared an operator and squared weights declared linear are each caught, and an edge after an image, which states that it does not split, is shown not to.

## `register`: leaderless quorum

Code: [`register`](../crates/noxerve-replication/src/register.rs).

A `register` is a multi-writer atomic register following the ABD algorithm. There is no leader; any worker can read or write.

**Tags.** A register value carries a tag (epoch, sequence, writer, incarnation, op): a `Stamp`, the writer's `WorkerId`, the writer's incarnation and the number of the operation that made the tag. The incarnation names one start of the writer's process ([protocol.md, section 2.5](protocol.md#25-incarnation)), and the writer numbers its operations within it, so a tag names one write. A writer that restarts with no memory of the tags it used, and asks a quorum that missed its last store, may pick the same stamp again, but never the same tag; nor do two operations of one writer that run at the same time. No data directory is needed for this. Request ids carry the same incarnation and operation number, so a reply that answers a writer's earlier lifetime never counts for an operation of this one. Tags are ordered in that order: the writer, incarnation and operation only break ties between equal stamps. A replica keeps the value with the largest tag. A store of the tag it already holds changes nothing, since that tag names the write it holds and so carries the same value. The diagrams below show a tag as its stamp and its writer.

**Lineage.** A value also carries its lineage: the tag under which it was first stored (its origin), then, if a compare-and-set made it (below), the lineage of the value that compare-and-set found, at most `LINEAGE` = 8 tags in all, newest first. A write's value descends from nothing: its lineage is its own tag. A value stored again under another tag, as a read's write-back does, keeps its lineage. An operation reads the lineage to learn whether its own earlier store took effect (below).

**Replica set.** A key's replica set is pinned when the key is first used, and changes only by growth (below), never by a view. Each worker keeps its **universe**: every worker it has seen in a view or in a replica set. The universe only grows; a worker with a data directory stores it whenever it grows, and accepts no first set and answers no newcomer while it cannot. A key first used is placed on the `k` workers that placement ranks first for it among the universe, `k = min([workers] replicas, size of the universe)`. Every request names the set it is sent for, and a replica keeps the set it is pinned to, with its state:

- a replica pinned to a set answers a request for another set with `Pinned` and its own set, and changes nothing;
- a replica that holds no pin adds the request's set to its universe and computes the key's first set itself; it accepts the request's set only if it computes the same, and otherwise answers `Pinned` with the set it computed. A member of a set that grows does the same before it promises or seals the growth;
- a worker that starts without state learns every key's pin from every worker of its universe before its replicas answer anything (below), so "holds no pin" means that no worker it knows had used the key.

An operation counts the replicas that refuse its set. It ends, and names a set to go to, once those that have not refused can no longer form its quorum; then it goes on there as the same operation, so a value it stored stays its own. If a round passes without the quorum, one replica that names another set is enough, once for each set: the worker's own replica may be on a stray set, of which no quorum ever answers. So every quorum of a key is a majority of one set that the key's replicas agree on, and a set only grows into a set that holds it. A worker whose view has shrunk, or a side of a partition, completes an operation on a key only if it reaches a majority of that key's set, whatever its view says; a key whose set has a majority on the other side waits.

**Growth.** A key first used while few workers were known has a set smaller than the declared count: one worker alone pins it to itself. A set that holds fewer than `min([workers] replicas, workers in view)` workers grows before an operation runs on it, to the old set and the workers in view that placement ranks first for the key. A growth from the set `S` to `T ⊋ S` is one agreed step on `S`, a round of Paxos whose ballot is a tag. Before it the growth **looks** whether `T` can hold the key: it asks the replicas of `S`, and the newcomers in `T`, and goes on once a read quorum of `S` answered and the members of `T` that can take an install are a write quorum of it. A look changes nothing. So while a newcomer still catches up or is down, `S` serves reads and writes as before, and a growth given up there leaves nothing behind. Then:

1. **Freeze.** A read quorum of `S` promises the ballot and reports its value. A replica that promised a growth answers every prepare and store of an ordinary operation with `Moving` and the new set, so nothing completes on `S` once the growth has a quorum.
2. **Seal.** A write quorum of `S` seals the value with the largest tag found, under its own tag, with `T`. A replica that seals keeps it as a record, as an acceptor of Paxos keeps the value it accepted, and is still a replica of `S`: it names `S`, and answers nothing on it any more but growths and recoveries. A later growth of `S` that a read quorum promises adopts the record with the largest ballot, as a Paxos round adopts the value accepted under the largest ballot, and completes that growth instead of choosing another.
3. **Install.** Once a write quorum of `S` sealed, the value goes to a write quorum of `T`. A replica pinned to `S`, or to no set, or awaiting an install, takes it and is pinned to `T`; a replica pinned to `T` or to a set it grew into keeps what it holds.

**Only an install moves a replica to another set, and it clears everything that belongs to the old one**: the seal, the freeze and the promise. A hold's move keeps the same rule ([below](#running-a-hold-between-workers)). What it excludes:

- **A seal moves nothing.** One sealed replica may be all that is left of a growth that was never decided. If it named `T`, workers that join could form a quorum of `T` while the replicas of `S` move the key to another set.
- **A message of `S` that comes late changes nothing** on a replica of `T`. A seal that did would put the value of the move back over writes of `T`. The replica answers with `T`, marked as reached by a growth, which also tells a growth of `S` that the move is done: an operation that hears it goes to `T` at once.
- **A freeze and a promise of `S` mean nothing on `T`.** A recovery on `T` takes neither from a replica still pinned to `S`.

The growth is complete once the install reached a write quorum of `T`. A value stored on `S` after the freeze completes nowhere, and the sealed value is at least every value a quorum of `S` held, so the new set starts with every completed write. A tag stored on a minority of `S` and not sealed was never complete, and the install overrides it. A replica of `T` that missed the install, pinned to `S` or awaiting, answers ordinary operations with `Pinned` and its set, or with `Awaiting`. It has answered nothing on `T`, so it counts in no quorum of `T` yet and may start from any state of it: an operation that heard one installed replica installs what that one holds on it, as adopted, and asks it again. An operation that hears no installed replica goes back to `S`, which the others name, and its growth completes the install from the seal records. An operation that meets a growth under way (`Moving`) runs a growth of the same set itself, which adopts and completes that one, and then goes on on `T`.

**A growth ends.** A growth is **decided** once a write quorum of `S` sealed it under one ballot: every later round of `S` would find it and could choose nothing else. One sealed replica is not enough: the round that sealed it may have reached a minority only, and another round may still choose another set. Four rules keep operations that run a growth at the same time from outbidding each other for ever, also when each store takes long:

- **A sealed replica always shows its record**, whatever the ballot that asks, and acknowledges again the seal it stored. So a growth that hears the same ballot from a write quorum knows that the move is decided, and goes straight to the install: a decided growth needs no ballot.
- **A growth looks before it bids again.** A growth that meets a seal of a round that passed its own, or waits for a proposer that goes first, asks with a freeze of the zero ballot. It only reads: a replica that sealed nothing answers it as a query, a sealed one with its record. The growth bids only on the answers of a read quorum that show no decision, and at once if they show that the round it would wait for has stored its value.
- **Workers go in rank order,** as for a compare-and-set: the first-ranked proposer never waits, and any other waits for its round. For a growth, only looks in which no replica's promise or seal differs from that replica's answer before count towards the patience: a replica answers a look after the store it is busy with, so a round whose stores are slow moves on from look to look and is not outbid.
- **A worker runs one growth of a key at a time.** Its other operations on the key wait for the set it gives, and go on there.

**When the owner of a growth dies,** nobody is told, and nobody needs to be: the wait ends by itself. What extends it is a promise or a seal that a look finds new. A dead owner sends nothing more, and the messages it left on their way can change each replica of `S` twice at most, once for its freeze and once for its seal. After that, looks find nothing new, and the third such look ends the wait: the waiting growth bids above everything it saw, and either adopts what the dead owner sealed or moves the key itself. The count is of the waiting worker's own looks, each answered by a read quorum of `S`; no clock and no verdict of membership takes part. What no rule can replace is that quorum: while too many workers of `S` are down for one, a growth cannot go on, and an operation that needs it fails at its deadline, until they are back.

The argument: among the workers that run a growth of one set, the first-ranked is rejected only by a round that began before the others saw its ballot, and each of those then waits while it makes progress; so it seals on a write quorum once a majority of `S` answers it, and the growth is decided. From then on every other one learns the decision from a write quorum, or, if one of its members is gone, completes the same move by the same rules. With `S` of one or two workers, where a quorum is all of `S`, it bids at most once more: with a ballot it chose on answers from before the decision.

```mermaid
sequenceDiagram
    participant C as Client
    participant A as Worker A (S = {A})
    participant B as Worker B
    participant D as Worker D
    Note over A: the key was used on A alone
    Note over B,D: B and D joined: they hold the pin {A}
    C->>B: Query for {A, B, D}
    B-->>C: Pinned {A}
    C->>A: Look: a growth to {A, B, D}
    C->>B: Look
    C->>D: Look
    A-->>C: value v, no seal
    B-->>C: pinned {A}
    Note over C: A and B can hold it: a write quorum of {A, B, D}
    C->>A: Freeze, ballot b, to {A, B, D}
    A-->>C: Promise: value v
    C->>A: Seal v, ballot b, to {A, B, D}
    A-->>C: Stored (decided; A is still pinned to {A})
    C->>A: Install v for {A, B, D}
    C->>B: Install v for {A, B, D}
    A-->>C: Stored (A is pinned to {A, B, D})
    B-->>C: Stored
    Note over C: write quorum of {A, B, D}: grown
    C->>B: Query for {A, B, D}
    B-->>C: v
```

**Workers that start without state.** A worker that joins a group, or one that lost its state, learns every key's pin before its register replicas answer anything; until then they answer `Recovering`. This **catch-up** asks the members its join answer listed, then every worker that enters its view, and every worker in the view of one that answered. Each is asked once for all objects: which keys of each register it holds a pin for, to which set, and whether a growth reached that set (its replica was installed in it, or learned it so as it caught up), and which voter set it uses for each hold. A worker that does not declare one of the objects, as one with another version of the package may not, answers with what its data directory still holds of it. The question is repeated on the pacer's ticks, and the catch-up ends once every worker asked has answered in full: no deadline ends it.

**What a join costs.** In a group of `n` workers, `n` questions and `n` answers, each over the link to that worker, whatever the number of objects. The question names the objects by a digest, and an answer whom the worker knows by three; each digest has 16 bytes. What is behind a digest goes over the wire once, if the other side lacks it: the names of the objects to a worker that declares others, and a list of workers, 9 bytes each, from one of those that gave its digest. The pins come in parts of about 256 KiB, so a register may have any number of keys. A key's pin is named by its replicas, and a hold's by its voters: a worker outside the set leaves it out if the newcomer asks a worker of every quorum of it anyway. So a key costs a join as many entries as it has replicas, whatever `n` is.

Both ways together, for three replicas and voters, keys of 10 bytes and a group at rest:

| Workers | Frames | 1 register key and 1 hold | 1,000 register keys and 10 holds |
|---|---|---|---|
| 3 | 6 | 0.9 kB | 148 kB |
| 30 | 60 | 5.0 kB | 161 kB |
| 300 | 600 | 46 kB | 230 kB |
| 3,000 | 6,000 | 453 kB | 642 kB |

That is about 150 bytes per worker, and 145 to 190 per key. While many workers join at once, every one may know different others: then each names its lists once, up to 54 kB at 3,000 workers.

**What grows with the group.** An operation, a growth and a recovery send to the replicas of their key, and a growth to as many workers again at most, whatever the size of the group. Beside the join, a worker keeps lists of all workers: those it has seen, those it has not heard since a loss of its state, the losses it knows of. At 3,000 workers they take 27 kB, up to 27 kB and up to 54 kB. And it keeps the pin of every key, also of those it holds no replica of, as a file of its own: a newcomer writes as many files as the group has keys.

A worker that is asked does three things in this order: it adds the asker to its universe; it waits until every first pin it checked before that is stored; it reads its pins and answers. So a first set it accepted without the asker in its universe is named, and every later one is placed with the asker in it. The answer also tells the worker's universe, which the asker adds to its own, and its view. It is complete only once every **newcomer**, another worker that asked and is not in the view yet, has entered the view or is gone, its links closed; a worker that lost its state answers in full only once it has caught up itself. A link that closes takes back the answer that came over it: its worker is asked again, unless the first view is complete without it. So does a loss of state: the worker's next start has forgotten who asked, and may take a set placed without the asker. A worker that both asked was asked by one of them first. If that was the newcomer, the worker names it to the new start; if it was the new start, the worker names the loss to the newcomer, which then asks the new start again.

**Workers that caught up place one first set,** also when any of them crashes meanwhile. Every joiner asked the member that admitted it, that member's own admitter, and so on to the worker that started the group, so any two joiners asked a common worker, D. Of the two, D was asked by B first and by C later; D names B to C, by its view or by not answering in full before B is in it, and C asks B. So of any two workers that caught up, one asked the other. If B had pinned a first set by then, it named it to C, which uses it; if not, B has C in its universe for every first set it accepts later, as C has B in its own. Then both place the same workers of either, and placement gives both one set. A crash changes none of this. B chooses a set only once its first view is complete, so D has B in its view by then, and keeps it there until the group declares B dead; C asks D again until D answers in full, so over a link that holds an answer names B, and C waits for B's answer while B is down. A worker that crashes before its first view is complete has chosen nothing. Only a worker that the group declared dead before C asked anyone is not waited for, which the rule for operators below excludes.

That says nothing of a **stray** set: one that fewer than a quorum pinned before the first requests ended, since the worker that made them crashed or reached nobody. Workers that join later drop it, and place the key over more workers. Nothing makes it void, though, and a worker that pinned it names it for as long as it knows no better. It cannot come back by a growth: a member that did not pin it checks it against placement before it promises or seals one, as before any first request. Nor by a loss of state: a member that lost its state takes no set that only its own vote would complete, unless placement still gives that set (below, first sets). No write is lost, then, but the key may wait:

- **A member that lost its state may wait.** It cannot tell a stray set from one that a quorum pinned with its own vote and that no write completed on. It answers `Recovering` until a quorum of the others is on one set.
- **It may cost the key its replicas.** A replica pinned to a stray set does not count in the key's quorum. It goes over to the key's set once a request names that set to it and a quorum belongs to it without this replica, or once an operation of its own worker completed on that set, if it holds no value and no seal of the stray one. A worker one of whose operations completed on a set grants no other first set of the key, and names that set to whoever asks. Until then, one worker down can stop the key; and two stray sets of one key can stop it for good, with every worker up.


More than one set can be named for a key all the same: a member pins the set it grants itself, then learns that the key's set is another. The joiner takes the one the key is pinned to:

- a set a growth reached, the widest if there are several: the widest is the newest, its growth was decided, and every replica installed in it knows that a growth reached it;
- else a set that a majority of its own members named as their pin;
- else a set that a majority of its members may be pinned to, counting members that could not be asked, and this worker if it lost its state: it may be in use. One without this worker comes first, since a worker that is wrong about such a set counts in no quorum of it.

A set that only the joiner's own vote could bring to a majority is in use nowhere, and it takes none: it could complete a set placed without some of the workers, while they complete another. It accepts a first set later by placement, as any worker does. A worker that lost its state recovers each key whose set holds it (below, under replicas that lose their state). For every other key:

- if the set does not hold the worker, its replica is pinned to that set and holds nothing: an operation that placed the key over a newer universe is told that set, and grows it. If the worker lost its state, the replica also remembers that (below);
- if it holds the worker and a growth reached it, the growth added the worker while it caught up, and its install did not arrive: the replica **awaits** it. It answers every request but an install and a recovery with `Awaiting`, which an operation counts as a replica that missed the install;
- if it holds the worker and no growth reached it, it is the key's first set, placed with the worker in the universe while the worker answered only `Recovering`: every quorum of it so far was formed without the worker. The replica is pinned to it and holds nothing, as a replica that missed every request. Awaiting here would wait for an install that no growth sends, and a set of two, or one where the workers catching up are half, would answer nothing.

Two cases stay open, for register keys and holds alike ([protocol.md, section 13](protocol.md#13-open-questions), item 26). A worker that is down is not asked: if a first set is pinned only by workers that are down or cut off, as a set of one is when its one member is down, or started again and not yet back in the view of the worker that admits another, and another worker joins meanwhile or had not finished its catch-up, that worker can pin a second set. And two groups that formed apart and then merged can each have pinned a set. The size of the group does not matter: if two of three workers are cut off from the third and out of its view, one that joins through the third is told of neither, and each side can pin a set with a majority of its own. So add a worker only while every other one is up, caught up and in the view of all the others, and stop none of them until it has caught up ([runbook](runbook.md#growing-the-group)). That rule is for an operator's steps: a crash meanwhile only makes the newcomer wait (below).

A worker that left every view before another joined is not waited for, so it keeps nobody from joining. One that the joiner asked, and that goes down before it answered, is: it may be the only one that knows a set. The joiner's replicas then answer `Recovering`, and its voters with them, until that worker answers: back with its data, or replaced by a worker with its peer key and an empty data directory, which catches up from the others. Meanwhile the joiner's own operations fail with `unavailable`, naming the workers it waits for. A joiner whose admitter goes down before it sent the list of members enters through its next join address; only its catch-up waits. A worker that left for good stays in the universe, and placement counts it, until general reconfiguration removes it ([below](#planned)).

**The stem set (designed, not built yet).** The catch-up above asks every worker, so a join costs `n` questions and answers, and a group of `n` forms with about `n²` of them. The stem set replaces it ([foundations.md, section 8](foundations.md#8-replica-sets-and-quorum-systems)): a first set is computed from an agreed set of workers, not learned from all of them.

- **What it is.** A chain of sets of lifetimes `T_0, T_1, …`, one per epoch of one epoch counter, with `T_0` the founder's lifetime. Its **keepers** are the first `t` lifetimes of `T_e` by placement under the domain `stem`, spread over the hierarchy as a replica set is, with `t` the largest odd number at most `min(5, |T_e|)`. Each epoch has two decrees, each one round of Paxos with a signed certificate: `T_e+1`, agreed by the keepers of `T_e`, and the completion of that change, agreed by the keepers of `T_e+1`.
- **First sets.** A key first used at epoch `e` is placed on `place(T_e, k, min(n, |T_e|))`, and a hold's first voters on `place(T_e, hold, v)`, with `v` the largest odd number at most `min(5, |T_e|)`. Both are spread over the hierarchy, so a write quorum of a first set sits in one cluster only where the set leaves no other choice. Every worker that knows `T_e` computes the same set without asking anyone.
- **Joins.** A newcomer takes the stem with its admission, and trusts it as it trusts the member list it comes with: `T_e` as a mark on each member of that list, and the few earlier stems that are kept (below). It asks nobody for pins: it holds no first set until a change takes it in, and that change's pushes bring what it needs. A worker learns a later epoch from any member's metadata, or from a request that names it, and asks that member for the changes since its own.
- **When the set changes.** A keeper proposes a change on either of these events in its view:
  - a lifetime of `T_e` died, started again, leaves, or announces that it is degraded (a worker that cannot store must): at once;
  - members of the view that are whole and that `T_e` does not hold number at least half of `T_e`, or at least one while `T_e` holds fewer than 10 lifetimes.

  Changes do not wait for each other's completion; only what is derived from a completion does. A later lifetime replaces the earlier one, with the same rank, so nothing moves. Leaving and degraded lifetimes go in batches of fewer than half of `T_e`. Dead ones go in any number, but each keeper of the accepting quorum must have them declared dead by its own membership.

  The first-ranked keeper in the proposer's view proposes; one ranked below it does so once all those above it have left its view. A proposer that is refused waits for the one ranked above it to decide or leave the view. No timer is involved.
- **The decree.** A stem change moves no used set: a key keeps the set it was first used on, and changes only by its own growth, which only grows. What a change alters is the first set that a key not used yet would get. So each object has one **decree**, a single-decree Paxos whose value is its first set, run as Vertical Paxos (Lamport, Malkhi and Zhou, 2009): every ballot has a configuration of its own, the object's first set at the ballot's epoch, and the keepers are the master.
  - Ballots are ordered by epoch. Within an epoch, the **first ballot** comes first: the first uses at that epoch vote in it, and so does the transfer from the epoch before. The rounds come after it.
  - Acceptors are lifetimes. A worker that lost its state is a new acceptor.
- **Carrying.** Each member of `T_e` that learns of `T_e+1` votes for no first use at `e` from then on, starting in the same step. Once the change to `e` is complete, it promises the first ballot of `e+1` for every object. That is phase 1 of that ballot for every object at once, over `e` and every earlier epoch not yet settled for some object. For each object it holds anything of, it pushes its reply to the rest of the object's set at `e+1`: the decision if it knows it, or else its vote at each of those epochs. Of an object it holds nothing of, its reply is that it voted nothing, without a message. A lifetime of an earlier stem of that region that runs with its state reports too.

  Once every push was taken, it reports that it is done. A push to a lifetime that is over counts as taken without an answer only once a change dropped it or its worker lost its state, and the report names that lifetime.

  The change is **complete** once every lifetime of `T_e` reported, was dropped, or lost its state, and the keepers agree on the ones that reported, and on the lifetimes that the reports name, `U_e`. A worker started again with its state is waited for while it is in view.
- **The transfer.** At each epoch read, the members of the object's set there that reported are the **read set**, fixed by the decree. After the completion, a member of the set at `e+1` that `U_e` does not name holds every reply, and runs Vertical Paxos's VFindSafe on them, from `e` down to the latest epoch whose first ballot is **settled**:
  - a decision, or at the first epoch from the top with a vote, the highest vote gives the value, which it votes at `e+1` in the step in which it learns the decree;
  - no vote down to that settled epoch means that every value is safe: a first use at `e+1` may take its set there;
  - a read set on the way that is no read quorum leaves it to a round.

  Every such member reads the same replies, so they all vote one value. The first ballot of `e+1` is settled once every read set on the way is a read quorum and the reached members are a write quorum of the set at `e+1`. That is a function of the decrees and placement alone, so every worker computes it for every object, also one that nobody holds.
- **Rounds.** Any other object takes one round of Paxos: strays, objects not settled, and first uses before the completion. A round reads a read quorum of the object's set at its own epoch, then at each epoch before, down to the first decision or vote it finds, or to an epoch whose first ballot is settled. It then settles that value, or its own set if none, on a write quorum of its set. A worker that needs many objects reads once per lifetime of each earlier set for all of them, and a lifetime that holds nothing of an object answers for it implicitly. A client that completed a first use tells its set, so a used key's decision travels decided.
- **What is kept.** Per object, a lifetime keeps its promise and one vote per epoch, or the decision. Per group, every worker keeps the stems and decrees of the epochs whose first ballot is not settled for some object, its **retained region**. The region ends in one of two ways:
  - the lifetimes come back with their state: the next change reads them, and one that comes back makes the keepers propose a change. Settling follows once each set read and the set at the new epoch have a write quorum up;
  - an audited action, run by a component in kernel mode through the service manager, declares the epoch's first ballot settled for every object.

  So a round reads back only over epochs whose sets lost a write quorum since the object's latest settled first ballot, bounded by the faults since then, not by the number of changes. A key waits only where one of those sets has fewer than a write quorum up with its state. That is a loss of a majority of its set, as for any register; for a set of two, one is enough. With sets spread over the hierarchy, it takes more than one cluster. The audited action gives up what such a set may still hold.
- **Workers that lose their state** take the stem from the keepers and ask forward to the latest epoch. Their earlier lifetime counts out, and a change takes the new lifetime in as a newcomer. A group with one keeper whose state is lost needs an audited re-seed, unless its workers keep no state at all.
- **Groups that formed apart** have two chains from two founders, and each may have placed a first set of one key. The stem set does not merge them; that case stays open ([protocol.md, section 13](protocol.md#13-open-questions), item 26).

**What it costs.** These counts are frames of the stem set alone, with no key used yet, so no pins are pushed. Joins come one at a time, each change is certified before the next newcomer arrives, and each change carries its completion decree:

| Workers | Stem changes to form, one join at a time | Frames, one at a time | Frames per worker | Frames, all joining at once |
|---|---|---|---|---|
| 3 | 2 | 15 | 5.0 | 12 |
| 30 | 12 | 605 | 20.2 | 74 |
| 300 | 18 | 3,533 | 11.8 | 614 |
| 1,000 | 21 | 10,795 | 10.8 | 2,014 |

For a change with `N` newcomers into a stem set of `m`:

| Step | Frames |
|---|---|
| Agree on it | `4(t − 1)` |
| Tell the members | `m + N − 1` |
| Reports | `m − 1` |
| Agree on its completion | `4(t′ − 1)` |
| Say it is complete | `m + N − 1` |
| Total | about `3m + 2N + 8t` |

The proposer's sends go over the fan-out tree, so no worker sends more than its share. Batches at least half again as large keep the sum over a group's formation at about `11n` in the worst case, joins one at a time, and `2n` when the workers join at once.

A worker that leaves or dies costs a change of its own, about `3m + 8t` frames. Several in one view make one change. Membership already spends `O(m)` frames to spread a death.

A join costs no frame of its own. The stem rides with the member list as one bit per listed member, set if `T_e` holds that member's listed lifetime, followed by the lifetimes of `T_e` that the list does not hold. That is 125 bytes at 1,000 workers, plus a few hundred bytes per kept epoch, which are rare.

A change takes about two rounds once its keepers are up, one to agree and one to complete, and changes follow one another without waiting.

**With keys in use**, a change also pushes, batched into one frame per pair of workers:
- each first use stored during epoch `e`, from each member that stored it to the rest of the key's set at `e+1`: at most `n(n − 1)` entries per key used during the epoch;
- for each key used before, from the members of its set at `e` to the members of its set at `e+1` that are new to it.

When a used group of `m` grows by half, a key's set at `e+1` holds about `n/3` newcomers, so `K` used keys cost about `n²K/3` entries: `3K` for three replicas. Each old worker sends at most one frame to each newcomer, so frames are at most `min(3K, m²/2)`. Bytes grow with `K`, as the catch-up's do today, where a key costs a join as many entries as it has replicas. These are pins, not values: a used key's values stay on its set.

Steady joins come in batches of `m/2`, so each newcomer costs `O(1)` frames of the change plus its share of the pins, about `nK/m` entries.

A client's `used` notice rides on its next request, or costs `n` frames alone. A first use that cannot know its outcome from the completion costs one round on a read quorum and then a write quorum of the key's set at `e`: eight frames for three replicas. A first use after a completion costs nothing more.

The costs harness is to check:
- `a group forms: frames` as `n`;
- `a group forms: stem changes` as `log n`;
- `a stem change: frames` as `n`;
- `a stem change: rounds` as constant;
- `a join: frames of the stem` as constant;
- `first use after a stem change: frames` as constant;
- `a stem change with keys in use: entries` as the keys whose sets it moves.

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

**Epochs and fencing.** Every request carries the client's epoch for the key: a number of the key's [epoch counter](#epoch-counter-leaderless-quorum), which every worker shares. A client whose last operation on the key completed on a set that neither holds the set it now runs on nor lies in it increments the counter on the new set first, and replicas raise their epoch to their counter's; otherwise it carries the largest number it knows for the key. A growth is no such change: the grown set holds the old one, and the value with it. A replica remembers the largest epoch it has seen and answers a request with an older one with `Fenced`. The client adopts the newer epoch and repeats the current phase in it. A query phase starts over. A store phase keeps its tag, because some replicas may already hold the value, and storing it under a second tag could make it reappear after a newer write. A tag carries the epoch in which it was made, so a tag made in a later epoch is larger than every tag made in an earlier one.

**Lost messages.** An operation never gives up on its own. Once per round of its loop, the runtime library calls `tick`, which sends the current phase again to the replicas that have not answered. Replicas handle repeated requests the same way every time; a replica promises a ballot it already promised again, so a resent prepare gets the same answer. A call's deadline, and failing it with `unavailable`, belong to the runtime library.

**Failures.** An operation completes as long as a quorum is up and messages eventually get through. With majority quorums that is `f = ⌊(n − 1) / 2⌋` failed replicas: one of three, two of five. With fewer replicas up, operations wait; they never return a wrong value.

**Compare-and-set.** `compare_and_set(key, expected, new)` stores `new` only if the register holds `expected`, and otherwise returns the value it holds. Two of them from the same value must not both succeed, which takes agreement: ABD's reads and writes do not give it. So a compare-and-set runs as a round of single-value Paxos over the same replicas, as in CASPaxos, with tags as ballots:

1. **Prepare.** Ask a read quorum to promise a ballot: a tag above every tag and promise seen. A replica promises only a ballot above what it holds and promised, and from then on refuses every store with a smaller tag, except the tag it holds.
2. **Store.** Take the value with the largest tag among the promises. If it is the expected one, store the new value under the ballot on a write quorum; if not, store the value found again under the ballot (skipped when a write quorum already holds it), so that the mismatch reported stays true, and change nothing else.

```mermaid
sequenceDiagram
    participant C as Compare-and-set
    participant R1 as Replica 1
    participant R2 as Replica 2
    participant W as A write at the same time
    C->>R1: Prepare ballot (1, 7, C)
    C->>R2: Prepare ballot (1, 7, C)
    R1-->>C: Promise: (1, 6, w2) "a"
    R2-->>C: Promise: (1, 5, w1) "z"
    W->>R2: Store "x" with (1, 6, W)
    R2-->>W: Rejected: promised (1, 7, C)
    Note over C: "a" is expected: store the new value
    C->>R1: Store "b" with (1, 7, C)
    C->>R2: Store "b" with (1, 7, C)
    R1-->>C: Stored
    R2-->>C: Stored
```

A promise keeps any write that the compare-and-set did not see from completing under it. ABD writes pick their tags above the promises their query reported, so only a compare-and-set that runs at the same time refuses them. Without compare-and-sets on a register, no replica promises anything and reads and writes are plain ABD.

**Contention.** An operation that a replica refuses goes on as a round of Paxos with a larger ballot. Two operations that refuse each other's rounds could outbid each other for ever, so proposers are ranked: by the order placement gives the key's replica set, then by worker id, incarnation and operation. An operation refused for the ballot of a proposer ranked above it waits for that round instead of bidding again: once per tick it queries a read quorum, and goes on as soon as the round's value is stored or a newer ballot appears, or after `PATIENCE` = 3 ticks that showed the round unresolved, so a proposer that stopped holds nobody up for good. The proposer ranked highest never waits, so one of any set of contenders completes. No clock decides anything: a tick is one round of the caller's loop.

**Outcomes under contention.** An operation whose store was refused may already have taken effect: a replica may hold its value, and another round may have found it. When it prepares again it decides from the value found and its lineage, in this order:

1. The value found is older than every value the operation stored, or its lineage reaches a tag older than all of them before meeting one: none of them took effect. Paxos makes this sound: once a value is chosen, every value stored later under a ballot descends from it, and a lineage strictly decreases. The operation stores the value found again under its ballot (or its own value, if it decides to store one), so that its earlier values can never surface, and decides afresh: a write stores its value, a compare-and-set compares.
2. The lineage starts with one of its own values: the value found is its own, and it stores it again under its ballot.
3. The lineage meets one of its own values further on: it took effect, and other operations built on it. It stores the value found again under its ballot, so that it is chosen, and reports that it took effect: `Swapped`, or `Written`.
4. Otherwise the lineage ends above the operation's first store: at a value a write made, or after `LINEAGE` tags. A write, or more than `LINEAGE − 1` compare-and-sets that made new values, came in between, and the operation cannot tell whether one of them built on its value. It ends with `failed`, "may or may not have taken effect", and is not repeated, since repeating it could make it take effect twice.

Each round decides afresh: a value an operation stored again on a minority may be overtaken by a round that never saw it. A compare-and-set that finds another value reports the mismatch only once that value is on a write quorum, and stores it again first if the operation stored anything before.

**Durable replicas.** A worker with a data directory stores each register replica's state (epoch, promise, tag, value, lineage, pinned set, recorded recoveries, the set a growth it promised moves to, its record of a growth it sealed, whether it awaits an install, whether a growth reached its set, and whether it lost its state and may have answered on a set it does not know) and its key's epoch counter replica there before it sends a reply that follows from a change: a temporary file, synced, renamed over the old one, then the directory synced, as a hold voter does. One decision at a time per key: the replica decides on a copy of its state, the copy is written on a blocking thread while no lock that other keys need is held, and only then does the copy replace the state and the reply leave. If the write fails, the replica keeps its old state, promises included, and sends no reply, as a replica that is down. A worker that restarts with the same peer key and data directory reads its replicas back, so a register keeps its value when every worker of the group restarts.

**Replicas that lose their state.** A worker that the group knew before this start, but that has no data directory or one that holds no state of an earlier start, has lost its state; so has one whose directory holds the state of a start that a later one passed, such as a restored backup. The member that admits it says whether the group knew it, from every start and every worker that member has heard of, not from its view: a worker that left or was declared dead before it lost its state is known all the same. It learns the keys' pins as any worker that starts without state does ([above](#register-leaderless-quorum)), and tells others that ask it that its answer is not complete until it has caught up itself.

Each key named gets a replica that recovers, whether the set named holds the worker or not: it may have belonged to a set that nobody told it of. It answers `Recovering` until it knows two things again: which set it belongs to, and what it held there. It asks others for the key's **record**, all that counts of what a replica holds of the key, and names no set. A replica that sealed a growth shows the value it sealed and not the one it held before, with which it answers nothing any more; so a record holds one value, and fits in a frame like any other answer. Each replica asked records the recovery first, and every reply of it from then on names the recoveries it recorded, so an operation drops an answer from an incarnation older than a recovery it learns of. The replica reads so many others that every quorum that counted it includes one of them: with majorities, both others of a set of three.

- **Where it belongs.** The sets of a key are a chain, since only a decided growth moves a replica: by an install, or by a recovery that read it. The recovery starts at the widest set it was told of and follows the sets that the records name. A set that only a seal names may never have been decided, so the replica stays where it was and keeps a copy of the seal.
- **What it held.** It takes the value with the largest tag among the replicas installed in its set. If it read none, the growth that made the set was decided all the same, and a member of the old set takes the value that the seal with the largest ballot there carries; a worker that the growth added awaits its install.
- **Copies are no votes.** The value it took is **adopted**: an operation does not count an adopted copy toward a write quorum that holds a tag, because before it lost its state the replica may have promised a ballot whose round stores another value. So is a seal it took. A growth that was decided is found through the copy, even if the replica it was copied from goes down next, and a later growth completes it with the same value; a copy of one that was never decided holds up nobody, since the next growth adopts it, as Paxos lets any round adopt a value that was proposed.
- **First sets.** Nothing decides a key's first set: it is the one that a quorum pinned. A replica that missed the first requests can be pinned to another one alone, if a worker joined since. So a recovery counts who is pinned to each first set it hears of. It takes one that a quorum of the others is pinned to, or one that a replica holds a value or a seal of, since both are stored only after a quorum answered. If a set is possible only with its own vote, and nothing proves that it had that vote, it takes the set only if placement still gives it: it would accept it from any first request. Otherwise it waits. Once a quorum is on another set, the first one was never the key's:

  1. Two first sets of one key differ only if a worker joined between them, and that worker belongs to the later one.
  2. Before it accepted any first set, it asked everyone who may have pinned the earlier one. Each named it, or had the newcomer in its universe from then on and pins no set placed without it. One that was not heard, or that lost its state, counted as pinned.
  3. It dropped the earlier set only if no quorum of it was possible by that count. So a quorum on the later set shows that none was ever on the earlier one, whatever states were lost since.

So a value stored on a quorum stays on a quorum as long as fewer than a quorum of the key's replicas lose their state at once, and replicas that lose their state one after another, each recovering in between, lose nothing. While a key grows from `S` to `T`, the bound holds for each of the two, from the first answer of a newcomer until a write quorum of `T` is installed, and for `T` alone after that. A set of one has no other replica to read: a worker that keeps a key alone must not lose its state. If it does, its value is gone, and who is told depends on who knew the set. Workers that joined after the key's first use learned it: the key then answers nobody, and every operation on it fails. But with `replicas = 1`, a key first used after the last worker joined is known to its one replica alone. Nobody can tell then that it was ever written, and **it reads as a key never written**. Give a key that must outlive a disk three replicas. A first value stored proves that a quorum belonged to the set: no operation stores before a quorum of the set answered its first phase, and a growth or a recovery copies only what one stored. The module `sets` of `noxerve-replication` states the proof.

**Keys are found again without a request.** A worker that caught up recovers every key named at once, sixteen at a time. Until then each is **unresolved**, and one more loss in its set could stop it. If a replica cannot tell its set, its worker reads the key as a client, which pins the key to one set if enough workers agree on it, and looks again. After that it looks again whenever a request for the key comes in, the view changes, or a worker heard since names another set. A worker that lost its state also keeps the workers that it knows of and has not **heard** since: it takes part in no first set whose other quorum members are among them, and takes the pins they name when they come back. `Worker::unresolved()` and `Worker::unheard()` give both, and the event `Restored` says that nothing of either is left.

## Epoch counter: leaderless quorum

Code: [`epoch`](../crates/noxerve-replication/src/epoch.rs). An epoch counter is a runtime primitive ([foundations.md, R10](foundations.md#r10-epoch-counter)); services do not declare one.

An epoch counter is a monotone counter whose values are epochs `(number, maker, incarnation, op)`: the maker is the worker that made the epoch, the incarnation names the maker's start, and `op` its operation. Epochs grow, but not always by one: a sink compares them, and never counts on the next number. It runs the register's machinery with epochs as ballots: every change of value is a round of single-value Paxos, as in a register's compare-and-set, and a new value is the round's own ballot. A replica keeps the epoch it accepted last, the ballot it accepted it under, and its promise; the counter's value is the epoch accepted under the largest ballot.

- **`read`** asks a read quorum what it accepted, and stores the value again under its ballot on a write quorum unless a write quorum already reported that ballot.
- **`increment`** asks a read quorum for its ballots and promises, then prepares the ballot `(n + 1, me, my incarnation, my operation)`, where `n` is the largest number reported, and stores it as the new value. It needs the prepare: a store under a ballot that no quorum promised could pass a compare-and-set of a smaller ballot that runs at the same time, and both would take effect.
- **`advance_if(expected)`** is a compare-and-set: a round that moves the counter to its ballot if the counter holds `expected`, and otherwise reports the epoch it found.

An epoch names the one operation that may make it, or use it as a ballot, so an epoch is never made twice and no two rounds share a ballot. This rests on every start of a worker having an incarnation of its own. A worker may run several operations of a counter at once. Increments that complete one after another return growing epochs, and a read sees every increment that completed before it started. Only a side of a partition with a quorum completes anything.

**Contention.** Rounds that reject each other could do so for ever, and an operation of a slow worker could be passed for ever. So the operation that contends for longer goes first:

- An operation remembers the largest number it saw when it began. From its second round on it **claims** the counter: its prepares carry that number and the count of its rounds, and a replica names the claim of the round it promised last in its answers.
- An operation that finds a claim older than its own waits until a write quorum accepted the claim's ballot or a larger one. A poll is one `query` that a read quorum answered, sent once per tick of the waiting operation's own loop (every 300 ms in the runtime library), so it is the waiting worker that counts, and how slowly others poll does not matter. An operation gives a claim up after 3 polls, and one poll more for each further round of the claimant: a slow worker gets its turn, and one that stopped costs each operation at most one such wait, however many rounds that operation makes.
- An operation that finds several older claims waits for each in turn, the oldest first. A round is two messages long, and passing the `k`-th round of the operation that goes first takes `k + 1` ticks of another worker. So if a message takes at most `d` ticks, that operation completes in `2d` rounds at most, or in its first if nobody contends.
- The `k`-th round of an operation takes a ballot `k²` above the largest number seen, so that a slow worker still gets above the rounds that start meanwhile.

Numbers only grow, so only finitely many operations go before any one, and each completes while a quorum answers. Claims decide when an operation starts a round and never what a replica accepts, so every other law holds without them. The counter relies on its proposers keeping these rules, for ballots and claims alike. A claim whose round count does not fit its ballot (its `k` rounds must have leapt at least `k²`) is false, and everyone ignores it. No clock decides anything, and an operation that nobody contends with sends no message more.

What contention costs, in a simulation with 3 replicas where 3 % of the messages take up to 400 ms and the others up to 5 ms, and every worker starts its next increment at most 50 ms after the last (`measured_contention` in [`tests/epoch_contention.rs`](../crates/noxerve-replication/tests/epoch_contention.rs)):

| Contending workers | Messages per increment | Most increments that passed one | Most rounds of one |
|---|---|---|---|
| 1 | 18 | 0 | 1 |
| 3 | 24 | 8 | 3 |
| 30 | 81 | 50 | 12 |
| 300 | 515 | 381 | 96 |

A pass is an increment that started after another one and completed before it. If the worker whose claim goes first stops for good, the others pay nothing that can be measured: 80 messages per increment with 30 workers, and 537 with 300.

```mermaid
sequenceDiagram
    participant C as client 10
    participant R1 as replica 1
    participant R2 as replica 2
    participant R3 as replica 3
    C->>R1: query
    C->>R2: query
    R1-->>C: accepted (4, 20, 1, 6)
    R2-->>C: accepted (3, 30, 2, 9)
    Note over C: ballot (5, 10, 7, 3)
    C->>R1: prepare (5, 10, 7, 3)
    C->>R3: prepare (5, 10, 7, 3)
    R1-->>C: promise
    R3-->>C: promise
    C->>R1: store (5, 10, 7, 3)
    C->>R3: store (5, 10, 7, 3)
    R1-->>C: stored
    R3-->>C: stored
    Note over C: increment returns (5, 10, 7, 3)
```

**Replicas that lose their state.** A replica stores its epoch, ballot and promise and the recoveries it recorded before the reply that follows from a change. One that restarts with them goes on at once. One that lost them answers `recovering` until it has read enough other replicas that every quorum includes one of them (with majorities, a majority of the whole set), and takes the epoch accepted under the largest ballot and the largest promise among them. It marks that epoch as adopted, and says so in its answers until it accepts an epoch itself: before it lost its state, it may have promised a larger ballot that it had accepted nothing, so an operation does not count an adopted epoch among the answers that show a write quorum holds it. Each replica it reads records the incarnation it recovered in, and every reply names the replica's incarnation and the recoveries it recorded. An operation drops an answer from an incarnation older than a recovery it learns of: that answer may have counted for a store the recovery did not see. So an epoch stored on a quorum stays on a quorum as long as fewer than a quorum of replicas lose their state at once. In the runtime library, a worker with a data directory never loses its counters; a worker without one recovers each counter replica before it answers for it if the group knew it before this start, and otherwise starts at zero.

## `hold`: leaderless quorum

Code: [`hold`](../crates/noxerve-replication/src/hold.rs), [`hold::signed`](../crates/noxerve-replication/src/hold/signed.rs).

A `hold` grants **epochs**, each to at most one worker, its **holder**, which acts for the group under that epoch. A majority of a fixed set of **voters** grants it; the workers that may have it are **candidates**. There is no leader among the voters, and a candidate needs no other candidate's help. No clock decides anything: a worker's only notion of time is its own **round**, which paces its own loop and is never sent or compared.

**Authority is the epoch.** A grant names a new epoch, carried as the `Stamp` `(epoch, 0)`, which the runtime library's API calls a `Token`. A voter grants only an epoch newer than every epoch it has granted, and stores it before it answers, so the voters keep an epoch counter, and since two majorities share a voter:

- epochs are unique and grow from holder to holder;
- each epoch has at most one holder;
- each fenced sink takes effects in epoch order, and never takes an older epoch after a newer one.

These hold under any pace, pause, loss or clock step. Nothing here claims that two workers never act at the same instant: a holder that pauses may act once more after a newer holder began, and only the sink's fence stops that effect. A hold without fenced sinks orders its holders; it does not exclude them in real time.

**Succession.** Candidates are ordered by placement (`succession`, a rendezvous ranking of the view). A candidate of rank `r` waits `r × step` of its own rounds before each attempt, so the preferred live candidate usually asks first and wins without a race. When an earlier candidate comes back while a later one has the hold, the voters' refusals name the holder; the earlier candidate tells the holder it is back (`Back`), and the holder hands the hold over to it. If the earlier candidate had asked for an epoch, it keeps that epoch rather than releasing it at once: the handover's epoch, the one after the holder's, is as a rule that same epoch, and releasing it would void the handover. It releases the kept epoch if its next attempt fails too, or once it no longer wants the hold.

**Grant.** An attempt starts with a pre-vote: the candidate asks every voter whether it would grant now. A pre-vote changes nothing on a voter, so a candidate that cannot win disturbs nobody. With a majority of yes answers, the candidate asks for the grant under the next epoch: `(e + 1, 0)` for the newest epoch `e` in the answers. A voter that knows a newer state version than the candidate's ends the attempt at once. A voter grants if:

- the epoch is newer than every epoch it has granted;
- the candidate's state version is not behind its own;
- the holder it last granted to has released, or its **lifetime** is over: the voter's membership declared that worker dead, or the voter has heard from a newer start of it (a newer incarnation). A worker that is only suspected is still alive;
- the same holds for the lifetime of every **open tenure** it keeps (below).

A voter that grants stores the new epoch, the holder and its incarnation before the reply leaves.

**Open tenures.** A voter that takes in a moved set, or that lost its state and recovers, learns the newest epoch from others, and grants only above it. But some worker may hold that epoch, or one a little older, and the voter has no vote of its own that says so. A holder that lives and is not suspected must keep its hold, whoever of its voters did not vote for it. So the voter keeps each epoch that may still be held, with the lifetime it was granted to, as an open tenure: one that those it heard name and that could have reached a majority with the votes of those it did not hear, unless one of them knows it released. There may be two of them: voters of one race name different epochs, and the voter cannot tell which of them won. It keeps one at most for each voter it heard, the newest first, so the list never grows beyond the voter set.

- While the lifetime of an open tenure is not over, the voter refuses every other candidate with `Held` and names that worker. The candidate tells it (`Back`): a worker that has the hold hands it over or keeps it, and one that does not lets go of the epoch at every voter. The voter names the next one then. So a candidate gets past every epoch that nobody holds.
- The voter confirms an open tenure only to a holder that shows the certificate (`Unproven` asks for it), which proves that a majority granted the epoch. That ends every other tenure up to that epoch.
- It signs a vote for it only if its stored state shows that it never voted for anyone else in that epoch. Otherwise it says yes without a vote (`Confirmed`). So no honest voter ever signs two votes for one epoch, which would convict it.

**Signed votes and certificates.** Every answer of a voter is signed with its peer key (Ed25519, under the strict rules of protocol.md, section 2.1). A grant is a **vote**, "epoch `e` of this instance to this lifetime", which names no round, so the votes of one grant can be gathered; every other answer is signed over its round and the candidate it goes to. A candidate counts an answer only if it verifies under the key of the link it came on, from a voter of its set. The votes of a majority for its epoch and lifetime are its **certificate** (`Certificate`): anyone who knows the voters' keys checks it from them alone. The holder announces its epoch with the certificate, and sends both with its effects.

**Proofs and eviction.** A voter that keeps its rules never votes for two holders in one epoch. Two votes by one key for one epoch and two holders are a **proof** (`Proof`) that the key's owner lied; two certificates for one epoch with different holders hold one against every voter in both, since two majorities meet. A worker that finds a proof, by its own certificates, by an announcement, or from a sink, stops counting that voter's answers, keeps the proof in its data directory (`evidence/`), and sends it to the other workers of the hold's scope, which check it and do the same. The fault model is crash-tolerant majorities with signed statements: a lying voter can give one epoch to two holders only by signing the proof against itself.

**Holding.** The holder keeps the hold until it releases it or hands it over, or a newer epoch supersedes it, which a majority grants only once the holder's lifetime is over for them. No grant runs out. The holder learns that it is behind, and stops:

- a **confirm** round, which asks the voters whether its epoch is still their newest and its own, gets refusals from a majority (`Superseded`), or a voter knows a newer state version (`Behind`);
- it learns of a newer epoch from elsewhere (`observe`): the new holder's announcement, or a sink's refusal that names the newest epoch it took;
- it learns that its own lifetime was suspected: it stops, and holds again only under a new grant, with a newer epoch.

The holder runs a confirm round every `confirm_every` of its rounds, and replaces a round that has neither succeeded nor failed after an attempt's rounds with a new one to every voter, since a voter that refused may answer otherwise now. It also stops after `stop_after` of its rounds without a successful confirm. That rule is local and serves liveness only: a holder cut off from the voters stops acting on its own. A program that is about to act on a sink that cannot check epochs can ask for a confirm round at once: it narrows the time in which a newer holder may exist unknown to this one, and cannot close it.

A voter that missed the grant, which a majority gave without it, takes a confirm with a newer epoch as that grant, under the same checks. If only an open tenure stands in the way, it asks for the certificate, and grants with it.

**Planned handover.** The holder stops acting, then asks the voters to release its epoch and grant the next one to a named successor, a lifetime. Each voter whose epoch of record is the holder's votes for the next epoch and the successor, and stores it, before it answers. With the votes of a majority, the former holder sends the successor the next epoch with their certificate (`TakeOver`), and the successor holds it at once: no epoch passes between the two, they never hold at once, and the successor's epoch is larger. Once too few voters can still vote for it, the handover becomes a plain release, and the successor is told to ask. The release and the `TakeOver` carry the former holder's state version: a voter that knows a newer one refuses the handover (`Behind`), which then becomes a plain release too, and a successor behind it, or one that knows an epoch newer than the one handed over, does not hold it and releases it. A former holder never releases the epoch it handed over: at a voter that missed the handover, that would stand in the successor's way. Releasing without a successor works the same way: the next contender is granted the next epoch at once. A release has no deadline: the holder asks the voters that have not taken it again, until a majority has; a voter that already moved past the epoch has taken it. It ends unfinished only when membership has declared so many voters dead or departed that those left, with those that took it, are no majority.

**Fencing at the sink.** Effects outside the group carry the holder's epoch, its certificate and an id derived from the request they answer. A sink that can check signatures keeps a `Fence`: it pins the voters' keys and the instance, takes an epoch only with a valid certificate from a majority of them, takes each id at most once, and refuses epochs older than the newest it has seen. A process that invents an epoch cannot fence the holder out of such a sink, and a second certificate for an epoch it took, naming another holder, gives it the proofs against the voters in both. A sink that cannot check signatures keeps a `SinkFence`, which fences by the epoch alone and trusts whoever can reach it. A new holder first raises the fence of every sink it will read or write (`raise`), then reads: whatever it reads then comes after every effect of an older epoch the sink will ever take. A new holder redoes what the old one left unanswered, and nothing happens twice. A refusal names the newest epoch, which the former holder passes to `observe`.

```mermaid
sequenceDiagram
    participant A as Candidate A (rank 0)
    participant V as Voters (a majority)
    participant B as Candidate B (rank 1)
    A->>V: PreVote
    V-->>A: would grant; newest epoch (4, 0)
    A->>V: Grant (5, 0)
    V-->>A: Granted
    Note over A: holds epoch 5
    A->>V: Confirm (5, 0)
    V-->>A: Granted
    Note over A: stops acting
    A->>V: Release (5, 0), successor B
    V-->>A: Granted (6, 0) to B, signed by each voter
    A->>B: TakeOver (6, 0) with the certificate
    Note over B: holds epoch 6 at once
```

When the holder fails instead, the voters' membership declares it dead, and the next candidate is granted the next epoch:

```mermaid
sequenceDiagram
    participant A as Holder A
    participant V as Voters (a majority)
    participant B as Candidate B
    participant S as Sink
    Note over A: holds epoch 5, then pauses
    B->>V: Grant (6, 0)
    V-->>B: Refused: held by A
    Note over V: membership declares A dead
    B->>V: Grant (6, 0)
    V-->>B: Granted
    B->>S: raise (6, 0), then effects under (6, 0)
    Note over A: resumes
    A->>S: effect under (5, 0)
    S-->>A: Stale: newest (6, 0)
    Note over A: observes epoch 6, stops
```

**Failures.** A hold can be granted and confirmed while a majority of voters is up and reachable: `f = ⌊(n − 1) / 2⌋`. Without a majority, nobody is granted the hold, and a holder that cannot confirm stops after `stop_after` of its rounds. A holder that crashes loses the hold once the voters' membership declares it dead, or once it restarts: a new start is a new incarnation, and the voters that hear from it know the old lifetime is over.

### Running a hold between workers

Code: [`hold`](../crates/noxerve-runtime/src/hold.rs) in the runtime library.

A program declares a hold with `Worker::builder(..).hold(name)`, or `hold_with(name, options)` to set the pace of the worker's rounds, the counts of rounds (`step`, `confirm_every`, `stop_after`), the number of voters, its scope and who assigns it, and opens it with `worker.hold(name)`. A hosted component declares it in its manifest instead (`[holds.<name>]`, with `scope`, `assign`, `voters` and `lend`), and reaches it through the platform's `hold` interface. The options pace this worker only: workers may run with different paces and counts. Each worker runs a voter, and a candidate while it contends. The runtime library carries their messages as `hold` frames ([protocol.md, section 9.5](protocol.md#95-replicated-state)), ticks the candidate once a round, and feeds the voter membership's verdicts: a worker that joined or recovered is alive, a suspected one is alive, one that died or left is dead, and a worker that membership does not know once the worker has settled is dead. A voter learns a worker's lifetime from the incarnation in its `hello`.

```rust
let worker = Worker::builder("org.example.jobs")
    .key_file("jobs.key")
    .admit(admit)                   // the program's admission decision
    .data_dir("jobs-data")          // where the voter keeps its durable state
    .hold("scheduler")             // or .hold_with("scheduler", HoldOptions::new().voters(5))
    .start()
    .await?;
let hold = worker.hold("scheduler")?;
let epoch = hold.acquire().await?;
while let Some(epoch) = hold.held() {
    run_one_job(epoch).await;       // every effect carries the epoch
}
```

| The program calls | Does |
|---|---|
| `acquire()` | contends until this worker has the hold and returns its epoch; a holder that ranks after this worker gives way to it. The worker stays a contender, and asks again if it loses the hold, until it releases or hands it over |
| `try_acquire()` | gets the hold if it is free, or fails: one attempt at once, which returns the epoch, or the voters' most telling refusal. No holder gives way to it: to take the hold over from a worker that ranks later, use `acquire()` |
| `held()` | the epoch while this worker has the hold, as far as it knows |
| `confirm()` | asks a majority of the voters now whether the epoch is still theirs; the epoch once they answer yes |
| `observe(epoch)` | takes in an epoch learned elsewhere, such as the newest one a sink names when it refuses an effect; a newer one makes this worker stop |
| `ended()` | the last epoch that this worker had and has no more, and why it ended |
| `watch()` | a stream of `Held(epoch)`, `Confirmed(epoch)`, `Lost(epoch, reason)` and `Holder(worker, epoch)` |
| `holder()` | the holder this worker knows of: itself, or the worker that last announced the newest epoch, until it announces that it stopped |
| `release()` | stops contending, gives up an attempt under way, stops acting and releases the hold; the next contender is granted the next epoch at once |
| `handover(worker)` | stops acting and has the voters grant the next epoch to `worker`'s current lifetime, which holds it at once and contends from then on |
| `certificate()` | the certificate of the epoch this worker holds: send it with every effect |
| `voter_set()` | the voters' keys and the instance, once this worker knows every voter's key: what a sink pins |
| `observe_certified(certificate)` | takes in a certificate learned elsewhere: a newer epoch makes this worker stop, and a second holder of one epoch convicts the voters in both |

**One worker, many tasks.** A hold excludes other workers, not other tasks of the same worker. A grant serves every call that waits for the hold at that moment, and they all get the same epoch; a task that releases the hold ends it for all. A call succeeds only if the worker has the hold at that moment. If the epoch ended before the task that waits got to run, the call hears of it too late: when the program itself released the hold or handed it over, both calls fail with `Ended(epoch, reason)`, and the program decides whether to ask again, as that would claim the hold back; when the worker lost it otherwise, `acquire()` goes on waiting and `try_acquire()` fails the same way.

`Lost` and `ended()` say why: `Superseded` (a newer epoch), `Behind` (a newer state version), `Suspected` (this worker's lifetime was suspected; it asks again), `Unconfirmed` (no confirm for `stop_after` rounds), `Released`, `HandedOver`, or `Stopped` (the worker stops). `watch()` also gives `Evicted(worker)` when a proof convicts a voter. `Fence` and `SinkFence` are exported next to them, for the programs that receive a holder's effects. The holder announces its epoch with its certificate to every other worker in scope in a `holder` frame; a receiver that holds an older epoch stops.

**Scope.** A hold has one instance for the group (`Scope::Group`, the default) or one per node (`Scope::Machine`): the workers on the node vote on it and are its candidates, so it lives and dies with the node and needs no other. Only a machine hold is lent to the clients on the node ([protocol.md, section 9.5.1](protocol.md#951-holds-lent-to-local-clients-version-0-provisional)); a lent token comes with its certificate, and a client asks for the voters' keys with the `voters` operation.

**Contended and assigned holds.** A hold is contended (`Assign::Contend`, the default): workers ask for it in code. An assigned hold (`Assign::Runtime`) is kept by the runtime library on the first live candidate of the succession order, with no worker asking; a worker that leaves hands it to the next candidate under the next epoch, and it is neither released nor handed over by hand. A hosted component hears of it through its `holds` export (`held`, `lost`).

**Ranks.** A candidate's rank is its position in `succession` over the live view, keyed by the hold's name. When the view changes, every candidate takes its new rank, the holder included: a worker that took the hold while it ranked first in a smaller view hands it to a better-ranked candidate's `Back`.

**The voter set is pinned.** A hold's voters are pinned by the rule that pins a register key's replicas, which one state machine of the worker keeps (`pins`, in `crates/noxerve-runtime/src/machines/pins.rs`): the set is placed over the universe, never over the view, it is chosen only on events, and a voter with no pin votes only for the set placement gives it. Views are local and shrink: two workers that see different views, for example the two sides of a partition, would compute voter sets whose majorities need not overlap, and each side could grant the hold.

- The voters are the first `k` workers of the hold's succession order over the universe (the workers of the hold's scope among them), with `k` from the options or, by default, `min(5, n)` made odd for a universe of `n` workers. With fewer than `k` workers in the universe, no set is chosen.
- A worker chooses a set only once it is **settled**: its first view is complete, and it caught up if it started without state (above). Neither is a count of rounds. A worker that is told a set, by a voter, an advertisement or its catch-up, uses it instead.
- A set this worker chose that no voter named yet follows the universe as it grows, between attempts.
- Every request carries the candidate's voter set. A voter pinned to a set answers a request that names another with its own, and the candidate uses that one. A voter not pinned yet votes only on a request that names the set placement over its own universe and the set's members gives; it does not answer another. It pins the set of the first grant it accepts and stores it with its durable state.
- A worker that caught up pins its voter to the set it learned, by the rule a register key's replica follows (above), before it answers, even when it is not in that set: it refuses every other set from then on. An answer says whether the sender's voter is pinned to the set it names or its candidate only uses it, since only a pinned voter counts in a majority.
- While its worker catches up, a voter not pinned yet answers `recovering`. A voter pinned by a grant it stored or a move it installed votes from the state it stored, catching up or not: the catch-up learns pins, and its pin is one.
- Every worker advertises the set it is pinned to in its membership metadata (`hold.<name>`), with the set that it grew from.
- **A set that a move made is never known without its moves.** Workers name sets to each other by their members. Of a moved set the name is not enough: the epochs granted before the move may be held still, its voters vote only above them, and a sink takes a certificate of the set only with the moves. So every name says which set this one grew from. A worker that knows no more **awaits** the moves: its voter answers `recovering` and its candidate asks for nothing, also after a restart. It asks the voters of both sets and the workers that named the set, until one answers with the moves (module `hold::awaits`). Any worker that learns the moves keeps them with its voter's state, in the set or not, so a candidate that starts again has them. A mover may have stopped before its move reached a majority: then a voter of the set before answers that it knows of none, and the candidate goes on with that set and completes the move.

Why this holds once a set has granted the hold: a set placed later, over a larger universe, holds workers that came since, which learned the pinned set as they caught up and refuse any other, and workers of the first universe that placement ranks first. With a declared `k`, those are all in the pinned set; with the default `k`, made odd, at most one is not, and then the later set has at least two voters more. A majority of the pinned set voted for it and refuses any other, so the voters of the later set that would vote for it are fewer than its majority. Two sets are pinned only where a register key has two (above). A voter that fails or leaves still counts: the hold stays available while a majority of the pinned voters is up. A set smaller than placement gives grows by a move (below): a hold first chosen while one worker is alone moves to `k` voters once `k` workers have been seen, with its holder holding it across the move.

**Moves of the voter set.** A move from the set `V` to `T ⊋ V` is one agreed step on `V`, a round of Paxos whose ballot is a round number and the mover's id, as a register key grows ([above](#register-leaderless-quorum)). As there, the mover first **looks**: it asks the voters of `T`, and goes on once a majority of them answered that they know their state. Until then `V` grants and confirms as before, and a move given up leaves nothing behind. Then:

1. **Freeze.** The mover asks every voter of `V` to promise its ballot. A voter that promised a larger one refuses; otherwise it promises, stores the promise, and reports the move it sealed, if any, and the moves that brought the hold to `V`. A voter that promised a move refuses every grant, confirm, release and pre-vote on `V` with `Moving`: a confirm during the freeze is refused, never granted on `V`.
2. **Seal.** With the promises of a majority of `V`, the mover adopts the set of the sealed move with the largest ballot, as a Paxos round adopts the value accepted under the largest ballot, or keeps its own `T` if none was sealed. Each voter of `V` that has not promised a larger ballot signs a **seal**: the hold's instance, `V`, `T`, the ballot, its newest epoch, the lifetime it granted it to, whether that one released it, and its open tenures. The seals of a majority of `V` with one ballot and one `T` are the move's **certificate**. Its **floor** is the largest epoch in it.
3. **Install.** The mover sends the moves, from the hold's first set to `T`, to every voter of `V` and `T`. A voter checks that each certificate holds the seals of a majority of the set before it. It is pinned to `T` from then on, and a voter of `T` grants only above the floor, and keeps as open tenures the epochs that may be held by what the seals say (above). The move is complete once a majority of `T` installed it. As for a register key, only an install moves a voter to another set, and it clears everything that belongs to the old one: the seal, the freeze and the promise. A voter that sealed and was not installed is still a voter of `V`.

Every epoch certified on `V` was voted by a majority of `V`, which shares a voter with the move's majority, and that voter froze after it voted: the floor is at least every such epoch. A voter of `T` grants only above its newest epoch, so a new epoch on `T` is above every epoch of `V`: no epoch is held twice across the move. A holder of `V` keeps its epoch: it is an open tenure of every voter of `T` that did not vote for it, whichever of `V`'s voters sealed. A set moves once: a later freeze of `V` finds the seal or the moves.

- **Who moves.** A worker that holds the hold on fewer voters than placement over its universe gives moves the set to `V` and the workers that rank first in the hold's succession order over the universe among the rest, up to `k`. A worker refused with `Moving` completes the move under way with a ballot of its own above the largest it has seen, adopting what was sealed. A refused mover waits a number of its rounds set by its rank before it moves again. A worker that places no larger set leaves a frozen set to a worker that does: its universe is behind the mover's, and grows.
- **After the move.** A candidate that learns the moves, from its mover or from a voter, uses `T` and sends its round there again under a new round id. A voter of `V` pinned to `T` answers a request for `V` with the moves; a candidate that knows moves ending at its set installs them on a voter of that set that is pinned to an older set or to none. The holder keeps its epoch and shows its certificate of `V` to the voters of `T` that ask for it; once a majority of `T` voted for the epoch, in one confirm round or in several, those votes are its certificate. Its certificates carry the moves from the move on.
- **Fences.** A certificate carries the moves from the hold's first set to the set whose voters signed it. A fence pinned to an earlier set takes the moves from its set first, each checked against the set before it, and from then on takes certificates of the set they end at. It takes one of the set before only for an epoch up to the floor: the holder may have no other yet, and nobody was granted a newer epoch there. The moves raise no epoch, since the floor may be an epoch that nobody holds. A certificate of `T` without the moves is refused, and taken once the moves have arrived.

**Durable state.** With a data directory (`Worker::builder(..).data_dir(path)`), a voter keeps its `VoterDurable` (the newest epoch it granted, its holder, the holder's incarnation, whether it was released, the state version and the open tenures) and its pinned set, or the set whose moves it awaits, in `holds/<name in hex>`. A voter decides without changing anything, writes the new state to a temporary file, syncs it, renames it over the old file and syncs the directory, and only then takes the new state in memory and sends its reply. A write that fails changes nothing and sends nothing. The write runs off the worker's async threads and holds no lock that other work waits on; a voter's decisions on one hold are taken one at a time, so the next waits for the write before it. A worker that starts with stored state votes at once: it promised nothing for a time. A stored state that does not say whether its holder released is read as released, and its newest epoch may carry a sequence; the next grant takes the next epoch either way. A data directory that keeps the state under `leases/` has it moved to `holds/` when the worker starts. The state belongs to the worker id, so the data directory goes with the worker's peer key.

A worker without a data directory does not vote: it answers every request with `recovering`. It would have forgotten the newest epoch it granted, and after such restarts a majority could grant an epoch granted before, to a second holder. Epochs must be unique, so a voter needs its stored state.

**Voters that lose their state.** A voter that lost its state may have voted for an epoch in a round that has not ended: the candidate counts that vote, and the voter remembers none of it. From nothing, it could vote for that epoch again, for another candidate, and two quorums would certify one epoch. So it **recovers** before it votes: until then it answers every request with `recovering`, and takes no part in moves.

1. It knows that it lost its state in two ways. Its worker's whole data directory is gone, and the worker that admits it knows an earlier start of it, also after membership declared it dead. Or only the voter's own file is gone: a voter writes a marker beside it before its first state, and a start that finds the marker alone has lost the state. Either loss is stored before the worker's catch-up ends, so a later start recovers too.
2. Its worker catches up (above), and so learns the voter set.
3. The voter asks the other voters of the set, until `n − q + 1` of them answered: enough that every quorum holds one of them besides itself. Each voter asked first **records** the recovery, the worker and the incarnation it recovers in, on stable storage, and then answers with its state, its moves and the recoveries it recorded.
4. It takes the newest epoch it read, with the open tenures (above) by what the voters it read say while the others, itself among them, say nothing; the newest state version; and every recovery recorded; and, from the voters of the set it recovers on, the largest ballot promised, the move sealed under the largest ballot, and the longest chain of moves. A voter still pinned to another set, because it missed the install, says nothing of this one: its promise and its seal are not taken, and the recovery waits until one that was installed answers, since only that one knows the floor. Then it stores all this, and votes. If an answer shows that the hold moved to a set that holds the voter, it recovers on that set: so does a voter outside the hold's set, which may have been installed in the new set before it lost its state.

Every reply of a voter names the recoveries it recorded, and a candidate or a mover drops an answer of a voter from an incarnation older than a recovery it has heard of. Take a quorum that counts a vote from before the loss. Every other voter of it voted either before it answered the recovery, and then the recovering voter read that epoch and never votes for it again; or after, and then its reply names the recovery, and the old vote is dropped. The argument needs the new start's incarnation to be larger than the old one's. The data directory counts it, and for a worker that lost the directory the group does: every worker keeps the newest start it heard of, of each other one, and the newcomer starts after those ([protocol.md, section 2.5](protocol.md#25-incarnation)).

A set of one has no other voter to read: a hold whose only voter lost its state stays `recovering`.

## Messages (provisional)

These are the messages the state machines exchange today. They are provisional: the wire format and its versioning will be fixed by the protocol specification. The fields and rules of the `log` and `hold` messages are in [protocol.md, sections 7.5 and 7.6](protocol.md#75-holds-version-0-provisional).

`map` (`MapMessage`), between any two replicas:

| Message | Carries | Answer |
|---|---|---|
| `Delta` | entries to merge | none |
| `Digest` | the sender's digest | `Repair`, or none if the digests are equal |
| `Repair` | the entries in differing buckets, and the answerer's digest | `Delta` with what the answerer lacks, or none |
| `HandOver` | nothing: the sender leaves | `Held`, or `Leaving` from a worker that leaves too |
| `Held` | the digest of the answerer's copy | `Delta` with what it lacks and `HandOver` again, or none |

`map` watches, between a watcher and the replica that serves it ([protocol.md, section 9.5](protocol.md#95-replicated-state)):

| Message | Carries | Answer |
|---|---|---|
| `WatchOpen` | the watch's id, the prefix, the digest of the watcher's copy | `WatchBatch`, synced |
| `WatchBatch` | the watch's id, entries, whether it answers a `WatchOpen` | none |
| `WatchClose` | the watch's id | none |

`register`, from a client operation to a replica (`Request`) and back (`Reply`):

| Request | Carries | Reply |
|---|---|---|
| `Query` | request id, client epoch | `Query` with the replica's tag and value, or `Fenced` |
| `Store` | request id, client epoch, tag, value | `Stored` (the replica now holds that tag or a newer one), or `Fenced` |
| `Freeze` | request id, client epoch, ballot (zero for a look, which only reads), the set the key grows to | `Promise`, `Sealed` with a seal record and the ballot promised, `Query` with the state for a look, `Rejected`, or `Fenced` |
| `Seal` | request id, client epoch, ballot, the new set, tag, value, lineage | `Stored`, `Sealed`, `Rejected`, or `Fenced` |
| `Install` | request id, client epoch, tag, value, lineage | `Stored`, or `Pinned` |

Every reply says whether a growth reached the replica's set. Any request can also get `Pinned` with the replica's set, `Moving` with the set a growth it promised moves to, `Awaiting` from a replica that awaits an install, or `Recovering`. `Fenced` carries the replica's epoch. A request id is the client's operation number and attempt; replies to other requests, to an earlier phase or from replicas outside the set are ignored.

Epoch counter (`EpochRequest`, `EpochReply`), from an operation or a recovering replica to a replica and back; every reply also carries the replica's incarnation and the recoveries it recorded ([protocol.md, section 7.8](protocol.md#78-epochs-version-0-provisional)):

| Request | Carries | Answer |
|---|---|---|
| `Query` | request id | `Query` with the epoch accepted last, its ballot, whether it was adopted in a recovery, the promise and its claim, or `Recovering` |
| `Recover` | request id, with the recovering replica's incarnation | the same, after recording the recovery |
| `Prepare` | request id, ballot | `Promise` with the epoch accepted last, its ballot and whether it was adopted, `Rejected`, or `Recovering` |
| `Store` | request id, epoch, ballot | `Stored`, `Rejected`, or `Recovering` |

`log` (`LogMessage`), between any two replicas:

| Message | Carries | Answer |
|---|---|---|
| `Delta` | entries to merge | `Pull` if they leave a gap, else none |
| `Pull` | ranges of sequence numbers, per writer | `Delta` with the entries held in them, or none |
| `Digest` | the sender's high-water marks | `Repair`, or none if there is nothing to exchange |
| `Repair` | the entries above the asker's marks, and the answerer's marks | `Delta` with what the answerer lacks, or none |

`hold`, from a candidate to a voter (`HoldRequest`) and back (`HoldReply`), and between candidates (`PeerMessage`):

| Request | Carries | Reply |
|---|---|---|
| `PreVote` | round, state version | `PreVote`: would grant, or why not; the newest epoch granted |
| `Grant` | round, new epoch, state version | `Granted`, or `Refused` with a reason and the newest epoch |
| `Confirm` | round, epoch, state version, the certificate if a voter asked for it | `Granted`; `Confirmed`, yes without a vote; or `Refused` |
| `Release` | round, epoch, successor if any, state version | `Released`; for a handover, `Granted` for the next epoch and the successor; or `Refused` |

Moves of the voter set (`MoveRequest`, `MoveReply`), from a mover to a voter, and a lost voter's recovery (`Recover`, `Recovery`), between voters of one set:

| Request | Carries | Reply |
|---|---|---|
| `Freeze` | ballot, the old set | `Promised` with the move sealed and the moves into the old set; `Refused` with the ballot promised; or `Moved` |
| `Seal` | ballot, the old set, the new set | `Sealed` with the voter's seal, `Refused`, or `Moved` |
| `Install` | the moves from the first set to the new one; none, to ask which the voter knows | `Installed`, or `Moved` with the moves it knows |
| `Recover` | the voter set it recovers on | `Recovery` with the voter's state, its moves, its pinned set and the recoveries it recorded |

Every reply to a candidate or a mover also names the recoveries the voter recorded.

| Peer message | Carries | Effect |
|---|---|---|
| `Back` | rank, state version | the holder hands the hold over if the sender ranks earlier in the holder's view and is not behind |
| `TakeOver` | the next epoch, the certificate of its votes if a majority voted, the former holder's state version | with a valid certificate, the successor holds the next epoch at once if it is not behind and knows no newer epoch, and releases it otherwise; without one, it asks for the hold at once; one that has held that epoch or a newer one since is told of an earlier handover, and does not ask again |

A round is the candidate's incarnation and a counter that candidates of one start number on, so replies to an earlier process lifetime are never taken for current ones. Refusal reasons are `Recovering`, `Behind`, `Held`, `Stale`, `Superseded` and `Moving`.

## Building blocks

### `Stamp`: ordering and fencing

```rust
pub struct Stamp { pub epoch: u64, pub sequence: u64 }
```

A `Stamp` orders writes, first by `epoch`, then by `sequence`. It is the ordering part of a register tag. `Replica` is the rule for a single writer per epoch: it refuses a write whose stamp is not newer than the one it holds, except the write it holds, repeated, which it accepts again without change, so a retry gets the answer its first attempt got.

```rust
replica.apply(writer, Stamp { epoch: 2, sequence: 0 }, value)?;   // accepted
replica.apply(other, Stamp { epoch: 1, sequence: 50 }, v)?;       // Err(Stale): fenced
```

For a hold, the stamp carries the epoch: `(epoch, 0)`, with a newer epoch for every grant. `freshest` picks the value with the highest stamp from a set of replies; between equal stamps the larger writer wins, so the choice never depends on the order the replies came in.

### `Quorum`: sizes that overlap

```rust
Quorum::new(5, 3, 3)?;   // ok
Quorum::new(5, 3, 2)?;   // Err(NoOverlap): a read could miss the latest write
Quorum::new(4, 2, 3)?;   // Err(NoMajority): two writes could both commit
Quorum::new(3, 5, 5)?;   // Err(Unattainable): five replies from three replicas
Quorum::majority(n)?;    // the usual choice; Err(NoReplicas) for n = 0
```

Three rules are enforced: writes need a majority (`2w > n`), reads overlap writes (`r + w > n`), and both quorums can be gathered (`w <= n`, `r <= n`).

## How it is tested

- **`map`:** property tests (proptest) check that merge is commutative, associative and idempotent, over entries with and without premises; that the incremental digest equals one computed from scratch; that the delta for a peer's digest brings that peer up to the merged state; and that replicas converge after any mix of writes that name premises and writes that name none, with lost, duplicated and reordered deltas followed by anti-entropy. Unit tests check that the news of a newer register value wins though its writer merged less, that the same news written without its premise loses, that a write made from an older value is superseded and changes nothing, and that a write that names no premise takes the premise held. `tests/mixing.rs` runs the configuration change of `examples/challenges` against real register replicas: a worker cut off from the map while five changes were made writes the next version's news with a counter far below theirs, and every replica ends with it, after the news is delivered and after anti-entropy; a worker whose read is older than the news it holds is told its write was superseded; and two changes whose news cross converge on the later version in either order of delivery. `spec/vectors/map.json` fixes entry hashes with premises, the order of entries and the outcomes of writes.
- **`log`:** unit tests for appends, gaps and pulls, and anti-entropy; a property test (proptest) runs 2 to 4 replicas through random appends and random deliveries, with messages reordered, lost and duplicated, then anti-entropy, and checks that every replica holds every entry and folds the same sorted sequence, keeping each writer's order. Replicas with the same digest must fold the same sequence at any point, not only at the end.
- **Epoch counter:** unit tests for every rule above; a property test for each law, with lost, reordered and duplicated messages, restarts and recoveries, and for the last one a network that heals; and a simulation of contention without end, with 2 to 20 workers on 3 or 5 replicas, slow messages, a worker whose messages always take 50 to 300 ms, and one that stops for good while its claim goes first: every other worker completes one operation after the other, and none is passed more often than a bound. The counter is also model checked and runs on the seeded simulation bus (see [foundations.md](foundations.md#how-the-laws-are-tested)). `spec/vectors/epoch.json` fixes a replica's answers.
- **`hold`:** unit tests for every rule above, driven by rounds alone: a candidate waits its rank in rounds, a vote counts however late it comes, an attempt ends once too few voters can be reached, a holder keeps the hold until it lets go or is declared dead, a holder cut off from the voters stops after its rounds, a voter grants another candidate only after a release, a death or a new lifetime, a vote changes nothing until it is stored, any stored token, whatever its sequence, yields the next epoch, a voter that missed the grant takes the confirm as the grant, and a holder ignores a refusal of its own older confirm. A property test sends a voter random pre-votes, grants, confirms, releases and verdicts, with restarts in between, and checks that it never grants one token twice, never lowers its token or version, changes nothing on a pre-vote or before it stores, and grants over a holder that has not let go only once that holder's lifetime is over, or to the successor its holder named. Signed statements have unit tests with real Ed25519 keys: votes and answers verify under their key alone, strict verification refuses keys of small order, a certificate needs a majority of distinct valid voters, two certificates for one epoch prove the voters in both, and the fence takes only certified epochs and catches equivocation. Whole workers in one thread, on a virtual clock, check that a hold handed over stays where the program put it, also when an earlier handover's message arrives late, and that it returns to the worker that wants it when the program of the one it goes to gave up meanwhile. They also check that an attempt waits for voters whose disks take many times longer than a round, with 3, 5 and 30 workers and as many voters down as a majority can spare; that it reaches voters through another worker; that it ends when no majority can be reached; that it goes on when it is told other voters; and that a contender whose links fail for a while goes on by itself and keeps its place. Not covered: a worker that keeps its link open and does not answer, for which an attempt waits. The hold is also model checked, with a voter that signs anything and a forger that makes certificates up, and runs with `register` on a seeded simulation bus with adversarial pacing that requires progress once a majority heals, with planned handovers, a lying server and forged certificates (see [foundations.md](foundations.md#how-the-laws-are-tested)). `spec/vectors/hold.json` fixes the signed bytes, certificates, proofs and a fence's answers. Moves of the voter set have unit tests: a hold used alone moves to three voters while its holder holds it, a confirm during the freeze is refused with `Moving` and never granted on the old set, the holder confirms its epoch on the new set with a certificate that carries the move, a fence pinned to the old voter refuses that certificate without the move and takes it with it, and the next epoch is newer; two movers with different new sets and competing ballots move the set to the one a quorum sealed; a voter that missed the install takes it from the moves another voter names; and an install without a quorum of the old set changes nothing. The hold model also runs voters that lose their state and recover, and checks that every epoch keeps one holder and that such a voter votes again; it finds the planted bugs of a voter that votes again from nothing and of candidates that ignore recoveries: a candidate holds an epoch another candidate holds.
- **Hold voters' stored state:** a voter whose write fails keeps its old state and answers `recovering`; a slow write holds its answer and the voter's next decision, but no async thread; a voter without storage answers `recovering`; a stored state that does not say whether its holder released is read as released.
- **`hold` between workers:** in one process, groups of 3 and 5 workers contend while a recorder polls every worker's `held()` in turn and checks that the epochs it sees never go down and that each token belongs to one worker; the first-ranked worker ends with the hold; an attempt the voters refuse while the holder keeps the hold is granted the next epoch as soon as the holder releases it; a handover gives the hold to the named worker, which was not contending; a holder whose worker stops is replaced once membership declares it gone; a holder that observes a newer epoch stops; a voter that signs votes for two holders of one epoch is convicted by every worker, which keeps the proof on disk; an assigned hold with three voters declared stays on the first candidate and moves to the next under the next epoch when it leaves; a worker that starts alone holds an assigned hold with itself as voter, and two workers that join it at once, with rounds of 1 ms, use that set and never choose one of their own, five times over (with a choice after a count of rounds, as before, they did); unit tests of the voter's desk check that it answers `recovering` while its worker catches up, votes, without a pin, only for the set placement gives it, and names the set its worker learned as it caught up, and that it knows a lost state by its marker and stores a recovery before it answers one; a machine hold has one instance per node, whose certificate another node's fence refuses; every certificate a test sees passes a `Fence` over the voters' keys. Workers restarted with their data directories keep their pinned set and grant at once, a newer epoch than any before; workers without one answer `recovering`. A worker that holds a hold it first used alone keeps its epoch while two workers join and the hold moves to the three of them: every worker uses the new voters, the holder confirms its epoch there, a fence pinned to the first voter's key takes its certificate after the move, and the next epoch is newer. In the challenges, a voter that lost its hold's file, or its whole data directory, counts as lost, and recovers before it votes: with one voter down it is needed for a majority, and the hold is granted again; the election waits for the first-ranked worker to lead, since a worker that ranks later may lead first and hand the hold over at its ask. No test bounds how long anything takes. `examples/hold` runs three processes, kills the holder, and checks from what they print that a new holder appears under a newer epoch, that each epoch has one holder, and that each process holds ever newer epochs.
- **Queries:** `tests/query_laws.rs`; see [how queries are tested](#queries-and-derived-state).
- **Laws:** `tests/laws/` holds one property test per law of the runtime primitives in this crate, named after the law: `map`, `log` and `blob` merges are associative, commutative and idempotent, with the empty state as identity, merge as the least upper bound, inflationary updates, and deltas bounded by the full state; for `map` and `log`, the optimal delta brings its base up to the join, is minimal, and is empty between equal states, merge returns exactly the entries that inflated the state so that a duplicate delivery returns nothing, a `map` delta needs no base, and a `log` entry is folded only on its base; the map's digest is a homomorphism to XOR; stamps and tags are a strict total order consistent with epochs, Lamport counters grow strictly, `map` tags are unique per writer and incarnation, causally later writes win after the register order, a write made from a newer register value wins whatever its writer merged, and a write is written in order or superseded, never lost in silence, and `freshest` is invariant under permutation; the epoch counter's six laws hold over seeded runs with loss, duplication, restarts that keep or lose state, and partitions; every two quorums intersect (exhaustively up to 9 replicas), and accepted quorums can be gathered; the sink fence takes each effect id at most once, refuses stale epochs and is idempotent under duplicate delivery, and so are repeated stamped writes and register stores. Placement and fan-out laws are in `noxerve-placement`'s `tests/laws.rs`.
- **`register`:** a deterministic simulated network runs 3 or 5 replicas and 3 to 5 concurrent clients doing reads, writes and compare-and-sets, with random delays, 15% message loss, duplicated messages, `⌊(n − 1) / 2⌋` replicas crashing at random times, and clients moving to newer epochs. Every run must complete every operation, and every history must pass a linearizability checker for registers with compare-and-set (a Wing and Gong search), where an operation that failed may or may not have taken effect. A second sweep runs compare-and-sets alone, contending for one key, and requires that at most one in fifty ends in `failed`. With a majority down, no operation completes. A growth sweep (300 seeds each, more with `NOXERVE_SIM_SEEDS`) starts a key on one worker or two, with three clients, then lets workers join one by one up to three or five, with lists of pins that arrive late, so that clients often grow the set to a worker before it has caught up; every operation must complete, every run must reach the declared replica count, every history must be linearizable, and one sweep crashes a joined worker. Another gives every replica stores of 100 to 500 ms, with growths that two or three clients run at once and, in half the runs, the client of one killed during it: every other operation completes, and no growth takes as long as an operation's deadline, 5 seconds. The same simulation with joiners that answer before they learn the pins finds reads that miss completed writes. Unit tests cover a repeated prepare, a mismatch after a partial store, operations overtaken by one or two rounds, contenders that would outbid each other for ever, a pinned replica that refuses another set, replicas that lose their state, a key used alone that grows before its joiners answer, joiners that await an install and answer no read, an install that marks the set grown, a first set that is not, and a seal left halfway that the next growth completes; and, for growths that meet late messages and losses: a late seal and a growth that missed the install, which change no installed replica, a set that one replica sealed, which is named to nobody and completes no write, a recovery that takes no freeze of another set, an install that makes a replica recover that lost its state, copies of decided and undecided seals, and a growth from a set to itself, which never starts. Other unit tests take replicas that lose their state one after another around a growth, each back before the next is lost: the value that only the old set holds outlives two losses, a recovery counts only replicas that know their state, a record it reads holds one value, and a growth that was outbid is shown the decided one. Where a rule exists for one exact order, the test runs that order with the rule broken too, and shows what is lost.
- **`register`, the model:** a Stateright model in `noxerve-check` runs three replicas and two or three clients through every order of small runs, and longer ones by random walks, with lost and duplicated messages, restarts, replicas that lose their state and recover, and stores that fail, and a key that one replica used alone while the other two joined, which clients grow; it finds the planted bugs: a client that forms a quorum of a smaller set of its own, joiners that answer before they learn the key's pin, a replica that answers from nothing after losing its state, a replica that forgets its promise when a store fails, a write run twice, and a wait that every look extends. A key that two replicas used grows there too, with one growth's owner killed at every step it can be at: the others then always end. Random walks grow a key from three replicas to five, with lost messages, a killed owner, a client that missed the growth and runs one of its own later, and replicas that lose their state, one or two after another. The walks let messages come late: each way between two members is fast or slow for a while, so that a request of an old set meets what happened since. They check that a set moves once, with one value, that only a decided growth moves a replica, that no replica's tag goes down, and that a replica keeps no freeze and no seal of a set it left, and find the planted bugs: a replica that a seal moves, a late seal taken over newer writes, a growth that installs before a write quorum sealed, a growth that freezes the old set before the new one is ready, a recovery that skips the set, the seal or the record of it, and one that takes what belongs to another set. Five replicas with two losses are walked too.
- **`register`, between workers:** in one process, a key used by one worker alone is written by a second that joined and read by the first and a third, five times over; a program goes on using a worker's start that has left, over the only link one reader has, while the next start of that worker increments a counter with the other member: the reader never reads less than the increments that succeeded; and a worker places a key's first set over itself and a worker still catching up, and the operations of both complete, five times over. The simulation bus runs compare-and-sets, servers that lose their register state and recover, failing stores, and a server cut off for a whole run while every operation must still complete. A whole group in the simulated world grows from one worker to three or five and loses the state of one worker after another, through up to nine losses a run, while clients add to keys and a hold changes hands: no addition is lost, no epoch is held twice, and every key is usable at the end. `spec/vectors/register.json` fixes a replica's answers.
- **Pins and joins:** the `pins` state machine, which keeps the universe and the catch-up for registers and holds alike, is checked against the laws of every state machine over 200 seeded runs of random views, answers, completions and writes, and by unit tests: a worker with state settles when its first view completes, one that catches up settles only once every worker answered and it stored what it learned, an answer from a worker that lost its state or to another question counts for nothing, an answer that names a digest the asker does not know waits for the list, and a catch-up asks again on the pacer's ticks. Each rule of the exchange has an order that fails without it. A count of frames and bytes checks that the bytes for one object do not grow with the members. A seeded bus runs it inside the core of every worker, behind the `view` machine that feeds it: a group grows from one worker to two, three and five, with joiners that start at times the seed picks, often together, through any member, over lost, duplicated and delayed messages. Every worker uses one object for the first time at a time of its own, before another joins, just after it was answered, or long after, as a candidate or a client does: it asks a majority of the set it places, and goes to the set a member names instead. Every worker must use it on one set, also when any worker crashes at any time and comes back soon or much later, with the rule of [the runbook](runbook.md#growing-the-group) for operators kept; where one never comes back, every worker that has not used it waits for that one, for a reason its program is told; runs that break the rule find two sets. Beside the seeds, a search visits every order of three workers that join and first use one object, over the same machine (about 260,000 states for each placement): it checks that no two use it on two sets, and that from every state all three can still use it. Both find the planted bugs: joiners that do not catch up, a worker that answers without adding the asker to its universe, and joiners that do not hear of each other. The search also shows what stays open: if a worker may go down for good, one that joins then can pin a second set; a nightly search shows that it cannot if none joins while one is down, while workers go down at any step, also while another catches up. Random walks let a fourth worker join a group of three whose links are cut into two halves, and mended, at any step: with every worker in the view of all the others as it joins, none finds two sets, and without that one order does. Others take four workers, of whom the only one with the pin goes down: every worker that caught up knows the pin all the same, and a worker that leaves out a pin nobody else names is found. A further model puts one register key through a join, a growth and a loss of state at once, with operations that go over from one set to another at any step, over the same machine and the same search for a set: no operation misses a write that completed before it began, and no two first sets get a quorum. The worker that lost its state starts again through any other, which may not have heard of the newcomer yet, and another worker may be down meanwhile. It finds a worker that lost its state and takes a set that only its own vote completes, and a newcomer that counts what a worker answered before it lost its state.
- **Effect records:** property tests run attempts of keyed calls against one compare-and-set cell, with lost replies, stopped runs, rising marks, callers that restart and late copies at workers that have not heard, and check that a key runs once while its record is kept, that no root runs a key twice, and that collection drops exactly what it may; vectors fix the hashes and the slot's bytes; a seeded bus in `noxerve-check` runs them over real `register` replicas with crashes and broken links ([foundations.md, R8](foundations.md#r8-effect-keys)).
- **Epoch counter:** a Stateright model in `noxerve-check` runs three replicas and two or three clients, exploring every order of the requests of small runs and longer ones by random walks, with lost requests and replies, duplicates, restarts, and a replica that loses its state and recovers, and checks the counter's laws on every history; it finds the planted bugs: an answer lost in a recovery that still counts, a replica that answers from nothing, and an epoch adopted in a recovery that counts as held. The simulation bus runs counters next to holds and registers. `spec/vectors/epoch.json` fixes a replica's answers.

## Planned

- **Running `log` in the runtime library:** carrying its messages between workers, compaction rounds, and storing each writer's log and clock.
- **`blob` in the WIT:** a resource with streams for writes and reads, for hosted components.
- **Pins of a worker that lost its state:** a worker that starts without its data directory no longer knows which blobs it pinned, so its pins stay on their replicas, with the blobs, until it pins and unpins them under the same names.
- **Finding damage nobody reads:** a chunk damaged on disk is found when it is read, sent or looked up for a write. Until then the replica counts as whole, and a blob whose other replicas are lost meanwhile cannot be restored from it. A worker is to read its items back from time to time, in bounded steps.
- **Moving a blob whose pinners' workers are all gone:** such a blob stays on the replicas that pinned it, and reads find it there and on the next workers in the ranking; nothing pins it on workers that join its replica set later.
- **Watches, next steps:** per-writer dots `(writer, sequence)` on every `map` write and a causal context (a version vector plus the dots past its gaps) carried in deltas and anti-entropy, so that a `map` cursor becomes a version vector and a resume sends exactly the entries the cursor lacks; `Stable` for a `map`, over a replica set agreed in a quorum register, which also allows dropping tombstones once every replica holds them, with a reset for a watcher below that horizon; `log` and `register` watches between workers; a retention mark that a `log` watcher holds on its serving replica with a hold-bounded lifetime, taken by the compaction holder as one more lower bound for the cut; watches of derived state, for a feed over the whole of a large map; handlers that receive net changes (a value replaced comes as the old value out and the new one in), and watches in the WIT and the SDK.
- **Derived state run by the runtime library:** a `[state.<name>]` declaration of derived state with its inputs, its query and its split; blocks placed by rendezvous on their key, each evaluated under a hold whose epoch stamps its contributions; lattice deltas and contributions carried between workers, with their frames and vectors in the protocol; queries in the SDK and the WIT, with a coordination point for a decision on a linear result that can go down.
- **`log` and `hold` in the manifest and the WIT:** accepting the kinds in `[state.<name>]`, and a resource for each.
- **Compaction without every replica:** today a compaction round waits for every replica of the log, so one unreachable replica pauses compaction (never appends).
- **Content-defined chunks for `blob`,** so an edited file shares most chunks with its previous version.
- **Bounded memory in the `SinkFence`:** today it keeps every effect id it has taken.
- **Rung 4, leaderless consensus,** for `queue`. A leaderless protocol (EPaxos or CASPaxos are candidates) lets any replica propose. A replica that recently succeeded may skip a round as a speed-up, but no replica is required. Every item taken carries an epoch, and a resource refuses a request whose epoch is older than one it has already taken.
- **Premises in the runtime library:** register calls that return the tag of the value they read or stored, `map` writes that name it and report a supersession to their caller, in the WIT and the SDK; the `premise` field of `map` entries in frames, with its vectors in `state.json`; and a check that the premises named for one key come from one register.
- **`counter` and `set`,** coordination-free like `map`.
- **General reconfiguration of a register or a hold:** a register's set and a hold's voter set grow by an agreed step on the old set, but never shed a member. Replacing workers gone for good, in a key's set, among a hold's voters and in the universe, through a step that a majority of the old set accepts, is the next step; until then a key whose set keeps a majority of workers gone for good waits until they come back. The set of the workers that placement counts becomes such an agreed object too, which starts as the worker that founded the group and grows by certified moves, so that a worker joining while another is down cannot pin a second set.
- **Maps of any size:** [reconciliation](foundations.md#r14-reconciliation) in place of the 64 buckets, so that a sync sends only the entries that differ, in messages of at most 64 KiB, and a worker that joins takes the map from several others. The object and its exchange are built, without I/O; the runtime library does not use them yet.
- **The protocol specification,** which fixes the messages above.

References: Gifford's weighted voting (1979), leases (Gray and Cheriton, 1989), pre-vote (Ongaro, 2014), ABD (Attiya, Bar-Noy and Dolev, 1995), linearizability checking (Wing and Gong, 1993; Lowe, 2017), CRDTs (Shapiro et al., 2011), delta-state CRDTs (Almeida, Shoker and Baquero, 2018), Dynamo anti-entropy (2007), EPaxos (2013), CASPaxos (2018), fencing (Kleppmann, 2016).
