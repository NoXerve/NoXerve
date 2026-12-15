# Placement and membership

NoXerve answers "who does this?" by computation, not by asking a scheduler. This document covers the three pieces: the **view** (who exists), **placement** (who is responsible for a key), and the **master group** (who agrees on the next view).

Code: [`crates/noxerve-placement`](../crates/noxerve-placement/src/lib.rs).

## 1. Views: agreeing on who exists

Deterministic placement only works if everyone feeds it the same member list. A **view** is that list plus an **epoch** number that increases with every change:

```rust
let view = View::new(7, [3, 4, 8, 6, 9]);   // epoch 7, five members
```

Every message that depends on placement carries the sender's epoch. A runtime that receives a newer epoch knows it is behind and fetches the new view; one that receives an older epoch tells the sender to catch up. Two runtimes never silently disagree.

The prototype had no explicit view. Each worker kept its own list of peers, so "every worker computes the same answer" held only while those lists happened to match. Making the view explicit is the main correction this rewrite makes to the original idea.

## 2. Placement: who is responsible for a key

```rust
let owners = place(&salt, &view, b"task", b"13100", 4);   // e.g. [4, 3, 8, 6]
```

`place` uses **rendezvous hashing** (highest random weight, Thaler & Ravishankar 1998). Each member gets a score `blake3_keyed(salt, domain ‖ key ‖ worker_id)`; the `k` highest scores win.

- **Same inputs, same answer.** Every runtime with the same salt and view gets the same list, without messages.
- **No duplicates.** The `k` workers are always distinct.
- **Minimal movement.** When a worker joins or leaves, only the keys it wins or loses move. Everything else stays put. This is tested in `removing_a_worker_only_moves_its_keys`.
- **Domains.** `domain` separates unrelated uses (task placement, replica sets, variable homes, master groups) so they do not all land on the same workers.
- **Salt.** The deployment seed is turned into a 32-byte salt. It replaces the prototype's 4096-byte "static global random seed". Different deployments place differently; the salt is not a secret worth protecting.

### Why not the prototype's Global Deterministic Random?

GDR seeded the ACORN generator with the task id and drew `k` numbers from `1..N`:

```text
random(seed=13100, begin=1, end=10, length=4) = [4, 3, 8, 6]
```

The idea, placement computed locally from a shared seed, was sound and is kept. The draw had three problems:

1. Changing `N` remapped almost every task, which is what consistent hashing was invented to avoid (1997).
2. It could return the same worker twice.
3. It addressed workers by index in `1..N`, so ids had to be dense.

Rendezvous hashing has none of these problems. Published relatives of GDR: RUSH (2004), CRUSH (Ceph, 2006), jump consistent hash (2014), which literally seeds a generator with the key.

### Failure handling

If the first owner of a key does not answer, a caller tries the next one in the list. In the 2020 example, if worker 6 fails, the others ask 4, 3 and 8 and report 6 as absent. Absence reports feed the next view change; they do not change placement directly, because a slow worker is not necessarily a dead one.

### Planned: failure domains

Independent random replica sets are very likely to lose data when several machines fail together (Copysets, 2013). Runtimes will declare a failure domain (host, rack, power feed) in their settings, and replica placement will spread across domains, as CRUSH does.

## 3. The master group: who agrees on the next view

Someone still has to agree on view changes. Instead of a configured controller, a small **master group** does it, and the group rotates.

```rust
let schedule = MasterSchedule::new(4);              // 4 masters per generation
let masters = schedule.masters(&salt, &view, 12);   // masters of generation 12
```

This is the design the prototype called the **Random Dynamic Master Group (RDMG)**, sketched in the original notes as:

```text
settings: MGMC = 4 (masters per group)
generation 1: MGGSeed1 → master group {1,2,3,4} handles master-group operations (MGO)
when MGO count reaches MGOTTL:
  MGGSeed2 = PRSGen(MGGSeed1)
  new master group = MGGen(MGGSeed2, worker peers)
  slot i of the old group hands its small state (MMData) to slot i of the new group
if a master fails, the generation is "defected" and replaced early
```

The rewrite keeps the shape and fixes what the notes left open:

| Prototype note | Rewrite |
|---|---|
| Seed chain `PRSGen(MGGSeed)` | Masters of generation `g` are `place(salt, view, "master-group", epoch‖g, size)`. No chain to walk; any generation can be computed directly. |
| Members from "worker peers" | Members from the agreed **view** |
| Rotate after MGOTTL operations | Rotate after MGOTTL entries **in the group's own replicated log**, so all masters agree on the boundary |
| Hand MMData slot to slot | MMData is a replicated record (see [replication.md](replication.md)), so it survives the crash of the outgoing master |
| "Defected" when a master fails | A view change, agreed by a majority of the current masters, bumps the epoch |

**Threat model.** The schedule is predictable by anyone who knows the salt. That is fine when machines may crash but are not malicious. Blockchains that rotate committees (DFINITY, Algorand, Ethereum) use verifiable randomness precisely because their participants may be adversaries. NoXerve does not claim that setting.

Prior art for this design: rotating coordinators (Chandra–Toueg 1996, Mencius 2008) and seed-chained committees (DFINITY 2018, Algorand 2017). See [prior-art.md](prior-art.md).
