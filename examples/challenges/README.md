# Distributed-systems challenges

Classic problems of distributed systems, each solved with NoXerve's mechanisms alone, and each tested under the faults that make it hard: workers that crash, restart with or without their data, are cut off by a partition, or lose their links.

Every challenge is one module in [`src/`](src), which states the problem, the property the solution keeps, and the solution; its tests are in [`tests/`](tests). The workers of a test run in one process, on NoXerve's Rust code as it is built today: a test program registers Rust functions with `noxerve-runtime` directly, and the workers talk over Unix sockets. This is how the mechanisms are tested today, not a way to write a service; services are WebAssembly components that link NoXerve, and these challenges are to move to components under a test host ([roadmap](../../docs/roadmap.md#the-move-to-the-webassembly-library)).

## The challenges

| # | Challenge | What the tests show | Built from | Code | Tests |
|---|---|---|---|---|---|
| 1 | Leader election | one leader per epoch through a crash, a restart and a partition, and the fenced sink takes effects in epoch order; a voter that lost its state recovers before it votes; a group without data directories has no voters | `hold`, `SinkFence` | [`election.rs`](src/election.rs) | [`election.rs`](tests/election.rs) |
| 2 | Replicated key-value store | histories of reads, writes and compare-and-sets are linearizable while a worker crashes and restarts and links drop | `register`, function laws, `call_any` | [`kv.rs`](src/kv.rs) | [`kv.rs`](tests/kv.rs) |
| 3 | Counters | a merge counter loses no increment and counts on both sides of a partition; a compare-and-set counter counts each increment that succeeded, once | `map` and watch; `register` compare-and-set | [`counter.rs`](src/counter.rs) | [`counter.rs`](tests/counter.rs) |
| 4 | Unique ids | no id twice across crashes and restarts, with and without data: ids without coordination, and dense ids from blocks | worker id; `register` compare-and-set | [`ids.rs`](src/ids.rs) | [`ids.rs`](tests/ids.rs) |
| 5 | Work distribution | every job done, its effect taken once, through a crash, a restart without data and a partition | `map`, watch, placement, view changes, an idempotent sink | [`jobs.rs`](src/jobs.rs) | [`jobs.rs`](tests/jobs.rs) |
| 6 | Publish and subscribe | every message received once when the serving worker crashes, and exactly the new ones after resuming from a cursor on another worker | `map` watch and cursor | [`feed.rs`](src/feed.rs) | [`feed.rs`](tests/feed.rs) |
| 7 | Sharded cache | every worker routes a key to the same worker; a join or a crash moves only the keys of the worker that came or went | `call_key`, placement | [`cache.rs`](src/cache.rs) | [`cache.rs`](tests/cache.rs) |
| 8 | Scatter-gather | answers are exact or name the missing part; parts that overlap while views disagree count once | `broadcast`, a commutative and idempotent combiner | [`aggregate.rs`](src/aggregate.rs) | [`aggregate.rs`](tests/aggregate.rs) |
| 9 | Hold with fencing (the classic distributed lock) | a worker that has the hold, pauses until the others declare it dead, and then writes under its old epoch is refused by fenced storage, outside the group and in a register; unfenced storage takes the stale write | `hold`, `SinkFence`, `register` compare-and-set | [`lock.rs`](src/lock.rs) | [`lock.rs`](tests/lock.rs) |
| 10 | Membership | a worker whose traffic is slowed is not declared failed, and stays in every view; a worker cut off alone knows it is degraded and accuses nobody, and after the partition heals the views merge into one | membership events and views, `is_degraded` | | [`membership.rs`](tests/membership.rs) |
| 11 | Barrier | nobody passes before all arrived; a crash before arriving holds everyone back; an arrival survives a restart without data | `map` watch | [`barrier.rs`](src/barrier.rs) | [`barrier.rs`](tests/barrier.rs) |
| 12 | Configuration | every worker applies the newest version, versions only grow, reads after a write see it, two concurrent changes are both kept | `register` compare-and-set, `map` watch | [`config.rs`](src/config.rs) | [`config.rs`](tests/config.rs) |
| 13 | Payment and saga | orders across two services end confirmed or compensated, through a crash mid-order; repeated charges are taken once | `register` steps, `map`, placement, a client of another service | [`saga.rs`](src/saga.rs) | [`saga.rs`](tests/saga.rs) |
| 14 | Sessions | every call of a session runs on one worker; when it dies the calls fail, and a reopened session continues from its saved state | callables, `call_key`, `map` | [`sessions.rs`](src/sessions.rs) | [`sessions.rs`](tests/sessions.rs) |
| 15 | Rate limiting | the workers never admit more than the limit through a crash; a split by view admits too much in a partition | `register` compare-and-set | [`ratelimit.rs`](src/ratelimit.rs) | [`ratelimit.rs`](tests/ratelimit.rs) |

## The faults

[`src/net.rs`](src/net.rs) puts a proxy in front of every worker: each worker listens on a Unix socket of its own and advertises its proxy's, so every link to it passes through the proxy. The connecting side of a Unix link sends its public key first, so the proxy knows which worker opened each connection. A test can then partition the workers into sides, sever every open connection, and slow a worker's traffic down.

[`src/cluster.rs`](src/cluster.rs) runs the workers of one service on that net. A crash cuts the worker off before it stops, so no other worker hears it leave and the group must find out by itself. A restart starts it again with the same peer key, so the same worker id, with its data directory or without one. The new start replaces the earlier one at once, and joins through any worker that admits it, so a test starts and restarts workers without retrying.

The tests check what the workers decide: which effects a sink took, which values reads returned, which keys moved, never how long anything took. Histories of register operations are checked for linearizability by [`src/history.rs`](src/history.rs), a Wing and Gong search over an order of events read from a counter shared by the test's tasks. Waits are bounded only so that a broken test fails instead of hanging.

## Running them

The tests use Unix sockets, so they run on Linux and macOS.

```sh
cargo test -p noxerve-example-challenges                 # every challenge
cargo test -p noxerve-example-challenges --test lock     # one of them
```
