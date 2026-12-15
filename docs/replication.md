# Replication

Groups keep shared objects (variables, locks, queues) available while some members fail. Code: [`crates/noxerve-replication`](../crates/noxerve-replication/src/lib.rs).

## Records, owners and stamps

Every replicated record has:

- a **replica set** of `n` workers, chosen by [placement](placement.md) in the domain `"replica"`;
- an **owner**: the replica that orders writes;
- a **stamp** on every write: `(epoch, sequence)`.

The owner increments `sequence` on each write. When ownership changes, the new owner starts a new **epoch**. Replicas accept a write only if its stamp is newer than what they hold:

```rust
replica.apply(owner, Stamp { epoch: 2, sequence: 0 }, value)?;   // accepted
replica.apply(old_owner, Stamp { epoch: 1, sequence: 50 }, v)?; // Err(Stale): fenced
```

Readers ask a read quorum and keep the value with the highest stamp.

## Quorums

```rust
Quorum::new(5, 3, 3)?;   // ok
Quorum::new(5, 3, 2)?;   // Err(NoOverlap): a read could miss the latest write
Quorum::new(4, 2, 3)?;   // Err(NoMajority): two owners could both commit
Quorum::majority(n);     // the usual choice
```

Two rules are enforced: writes need a majority (`2w > n`), and reads overlap writes (`r + w > n`).

## Changing owner

When the owner stops answering, a replica that notices proposes itself as owner of epoch `e + 1`. If a majority of replicas accept, and none of them has promised a higher epoch, the change takes effect. The new owner first reads a quorum to learn the latest value, then accepts writes. This is the view change of Viewstamped Replication and the election of Raft. The runtime is expected to embed an existing Raft implementation per group rather than reinvent it.

## Migrating ownership (variables)

The prototype's group `Variable` moved ownership to whichever member wrote last, so a worker that writes repeatedly does so locally. That is the dynamic distributed manager of Ivy shared memory (Li & Hudak, 1989). The rewrite keeps it, with three fixes from the same literature:

- **Ownership moves through the epoch mechanism above**, so a migration cannot race with a stale owner.
- **Hysteresis.** Ownership moves only after a writer has written several times in a row, which prevents ping-pong between two alternating writers.
- **Home node.** Each variable has a deterministic home (its first placement), which always knows the current owner. Readers ask the home instead of following a chain of forwarding hints.

## What the prototype had, and why it changed

The prototype's **Absence Tolerance Record** (ATR) had the right ingredients: an on-duty owner per record, iteration numbers, writes to a majority subset, an "absence challenge" to replace a missing owner, and corrections for stale writers. It had two design gaps:

1. **No epoch on ownership.** A worker wrongly judged absent could keep writing next to its replacement (split brain). Stamps fix this.
2. **Read percentage = 100% − write percentage.** That makes `r + w = n`, which does not guarantee overlap. It must be strictly greater.

The code also had bugs that kept it from running: reused message codes, a call to an undefined function, a reference to a missing error code, and an empty `syncRecord`. See [history.md](history.md).

Prior art: Gifford's weighted voting (1979), Viewstamped Replication (1988), Raft (2014), probabilistic quorums (1997), Dynamo read repair (2007).
