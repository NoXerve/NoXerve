# Metrics and benchmarks

What NoXerve measures, how, and what must hold. The first table of each section is the list of metrics; a metric that nothing measures yet says so. The laws behind the numbers are in [foundations.md](foundations.md#cost-laws), and the results that each mechanism is designed by are next to it, in [placement.md](placement.md) and [platform.md](platform.md).

- [Rules of measuring](#rules-of-measuring)
- [Metrics](#metrics): [speed](#speed), [cost on a node](#cost-on-a-node), [communication](#communication), [coordination](#coordination), [parallelism and scale](#parallelism-and-scale), [balance](#balance), [resilience](#resilience), [correctness under test](#correctness-under-test), [updates and compatibility](#updates-and-compatibility)
- [Growth](#growth)
- [Balance as a curve](#balance-as-a-curve)
- [Trade-offs](#trade-offs)
- [What is not measured yet](#what-is-not-measured-yet)

## Rules of measuring

| | Rule | Why | Kept by |
|---|---|---|---|
| 1 | **Count before timing.** CI compares instructions, messages, bytes, hops and rounds. | CI machines are shared, so the same code takes a different time on each run. A count does not depend on the machine's load, so a small change in it means a change in the code. | `noxerve-bench` counts instructions; `noxerve-sim` reports no second of the machine it runs on |
| 2 | **A clock only where nothing else will do:** the latency and throughput of real links and disks, and cold start. | Counts leave out caches, the kernel, the network and the disk. | Such benchmarks run by hand, and their results name the machine |
| 3 | **NoXerve decides nothing by time**, so a wait is stated in rounds, ticks or messages first. Its length in seconds is that count times the pace. | A count holds on a slow node and on a fast one. | The [time lint](decisions.md#the-time-lint) |
| 4 | **The same seed gives the same result.** | A result beyond its limit can be repeated and examined. | `the_same_seed_gives_the_same_report` |
| 5 | **Several sizes, never one:** 3, 30, 300 and 3,000 workers where the metric depends on the size. | A cost can be small at 3 workers and too large at 3,000. | Partly: see [growth](#growth) |
| 6 | **One worker's cost and the whole group's are separate numbers.** | A cost that is constant for each worker is linear for the group. | Review |
| 7 | **The mean goes with the busiest worker**, as a ratio and as an amount. | The busiest worker is the one that fails first, and a good ratio can hide an amount that is too large. | Review |
| 8 | **Latency is a distribution**, p50, p99 and p99.9, counted from the moment a call was due and not from when it was sent. The load is open: calls keep arriving while earlier ones wait. | A load that waits for each answer sends less exactly when the system is slow, and so leaves out the worst latencies. | Review. The link benchmark sends one frame at a time, so its figures are round-trip times of an idle link, not latency under load |
| 9 | **A limit comes from a law or a stated bound** where one exists. A result without a limit is reported as a baseline. | A limit copied from the last result only says that nothing changed. | The limits in `noxerve-sim` |
| 10 | **A fast wrong answer does not count.** A benchmark checks the answers that it times. | Speed bought with correctness is a fault. | [Correctness under test](#correctness-under-test) |

## Metrics

| Status | Meaning |
|---|---|
| **Each change** | a CI job measures it on every change to the code, and fails beyond the limit if there is one |
| **Nightly** | a scheduled CI job measures it; some also run at a smaller size on each change |
| **By hand** | measured on a named machine, not in CI |
| **Not measured yet** | nothing measures it |

The commands:

```sh
# Instruction counts (Linux, Valgrind), then the comparison with the baseline
cargo bench -p noxerve-bench --features instructions --bench instructions -- --save-summary=json
cargo run -p noxerve-bench --bin bench-compare

# Counts of rounds, messages, hops and keys, for any size from 10 workers
cargo run --release -p noxerve-sim -- --only membership --members 300

# Latency and throughput of the link drivers
cargo bench -p noxerve-net --bench links

# Models and seeded simulations
cargo test -p noxerve-check
```

In CI they are the jobs "Scale checks" and "Benchmarks (instruction counts)" of [`ci.yml`](../.github/workflows/ci.yml), and [`protocol.yml`](../.github/workflows/protocol.yml).

### Speed

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Call latency, any worker and by key | time from when a call is due until its answer, p50, p99, p99.9; µs | what a user waits for | needs a load generator between processes; 3, 30 | none | Not measured yet |
| Call latency in service times | the same in a simulated group at half its capacity, p50, p99; mean service times | whether load balancing keeps the tail short | `noxerve-sim --only routing`; 16 workers | p99 with load balancing at most half of that without where one worker is overloaded, 1.25 times where none is | Each change |
| Link round trip | one frame there and back on an idle link, p50, p99; µs | the floor of every call between processes | `noxerve-net`, bench `links`; 64 B, 4 KiB, 256 KiB | none | [By hand](platform.md#shared-memory) |
| Link throughput | bytes a second in one direction over one link; MiB/s | large arguments and blobs | the same | none | [By hand](platform.md#shared-memory) |
| `register` read, write | time until the result, p50, p99, p99.9; µs | the price of linearizable state | 3 and 5 replicas | none | Not measured yet |
| `map` write until visible | rounds and time until every copy has the write | how old a local read can be | 3 to 3,000 workers | none | Not measured yet |
| Hold acquire, handover | rounds and messages from the request to the grant, and from release to the next holder | how long work stands still when a holder changes | 1, 3, 5 voters; 1 to 30 contenders | none | Not measured yet |
| Throughput | completed operations a second at the highest load whose p99 stays within a stated limit | how much one group serves | 3 to 300 workers | none | Not measured yet |
| Cold start of a worker | time and round trips from process start to the first answered call | how fast a group grows or recovers | alone, and joining 3, 300 | none | Not measured yet |
| Cold start of a component | compile time, then instantiation time from a compiled component; ms | the first call after an installation | the example component | none | Not measured yet |

### Cost on a node

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Instructions for each operation | instructions of one operation without its setup | CPU and energy for each call | `noxerve-bench`; placement and routing at 3 to 10,000 workers, frames, values, `map`, `register` | 5% above [`baseline.json`](../crates/noxerve-bench/baseline.json) | Nightly |
| Idle CPU | instructions, or ms of CPU a second, of a worker without calls | battery, heat and cost of nodes that mostly wait | 3 to 3,000 workers | none | Not measured yet |
| Memory for each worker, link, member, key | live heap bytes divided by the count of each | how many workers fit on a small computer | 3 to 3,000 workers | none | Not measured yet |
| Allocations for each operation | heap allocations and bytes of one operation | a cost that instruction counts understate | the workloads of `noxerve-bench` | none | Not measured yet |
| Write amplification | bytes written to the disk ÷ bytes of the value | wear and throughput of the disk | values of 64 B, 4 KiB, 1 MiB | none | Not measured yet |
| Syncs for each write | sync calls for each acknowledged write, at each replica | usually most of a durable write's latency | `register`, hold, blob | none | Not measured yet |
| Space amplification | bytes on the disk ÷ bytes of live data | disk to buy, for each copy | after many overwrites | none | Not measured yet |
| Size of the program | bytes of a stripped release build that embeds the runtime library | download and start on small nodes | one build for each platform | none | Not measured yet |

### Communication

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Membership messages | messages one worker sends in a round | the fixed price of belonging to a group | `noxerve-sim --only membership`; 1,000, nightly 5,000 | 3, and 5 at 10% loss | Each change |
| Membership bytes | bytes one worker sends in a round, right after the joins | the same on slow and metered links | the same. The simulated workers carry almost no metadata, so real records cost more | none | Each change |
| Idle traffic | frames and bytes one worker sends in a round with nothing to do, all mechanisms together | the same for a whole worker | 3 to 3,000 | none | Not measured yet |
| Messages, round trips and bytes for each operation | frames sent by everybody on behalf of one operation; its longest chain of request and reply | latency between distant nodes is mostly round trips | call, `register`, `map`, hold, blob | none | Not measured yet |
| Delivery ratio | bytes sent ÷ (bytes changed × copies that lacked them). 1 is the least possible without compression | the waste of replication | one change among 100 to 100,000 keys | none | Not measured yet |
| Broadcast copies | copies of the payload sent for each worker reached | traffic of one message to all | `noxerve-sim --only fanout`; 1,000, nightly 5,000 | 1.5 at 5% loss and 5% crashed; exactly one without faults | Each change. The runtime library still [sends directly](primitives.md#gather) |
| Cost of a join, a leave, a repair | bytes and messages of the whole group for one event | growing and shrinking should not disturb the service | 3 to 3,000 | none | Not measured yet |
| Traffic between clusters | share of membership messages that cross clusters | distant links are slow and paid for | `noxerve-sim --only heterogeneous`; 1,000, nightly 2,000 | 0.3 | Each change |

### Coordination

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Rung of each operation | the rung of the [coordination ladder](zero-center.md) it runs on | work on rungs 1 and 2 goes on without agreement | stated for each state kind | the least rung its laws allow | Stated, not measured |
| Round trips for each agreement | round trips to a majority for one `register` operation or grant, without contention | the latency of agreement | by design [one or two](zero-center.md) | none | Not measured yet |
| Operations for each round or sync | acknowledged operations ÷ agreement rounds, and ÷ syncs | sharing is what makes agreement cheap under load | 1 to 100 operations at once | none | Not measured yet |
| Waste under contention | rounds started ÷ operations completed, and rounds until the last of them completes | many workers that want one key | 1, 2, 3, 6, 12, 24 at once | none | Not measured yet. The simulation bus prints the most rounds one epoch counter operation started |

### Parallelism and scale

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Speed-up and efficiency | throughput on n workers ÷ on one, and that ÷ n | whether another worker is worth it | 1, 3, 10, 30, with work that is independent, and work on shared keys | none | Not measured yet |
| σ and κ | contention and coherency of the [cost law](foundations.md#cost-laws), fitted to that curve | they give the size beyond which more workers slow the service down | at least six sizes | none | Not measured yet |
| Growth of each cost | how a cost changes with n, k, r and s | the limit of a group's size | [growth](#growth) | the declared growth | By hand, from the nightly baseline |
| Workers needed to beat one process | the least number of workers that outperform a good program in one process on the same task (COST) | what distribution costs where it isn't needed | one computing task, one keyed state task | none | Not measured yet |

### Balance

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Keyed calls | busiest worker ÷ mean, under skewed keys | one hot key should not overload one worker | `noxerve-sim --only balance`; 1,000, nightly 5,000 | 1.25 | Each change |
| Calls without a key | the busiest worker's calls above the mean | the same for ordinary calls | the same | ln ln n ÷ ln 2 + 2 calls | Each change |
| Keys | replicas on the busiest node ÷ mean | disk and memory fill evenly | `noxerve-sim --only placement`; 1,000 nodes, nightly 10,000 | from the spread of random placement: 1.29 at 300 keys a node, 1.91 at 30 | Each change |
| Keys moved | share of replicas that move when nodes join, leave or are replaced | every moved key is copied | the same | 0.21 when a tenth of the nodes is replaced | Each change |
| Forwarding | copies forwarded by the busiest worker ÷ mean | no worker becomes the hub of broadcasts | `noxerve-sim --only fanout` | 1.2 | Each change |
| Traffic and links | bytes, frames and open links of the busiest worker ÷ mean, whole workers, with a contested hold | the holder, a relay or a replica of a hot key | 3 to 3,000 | none | Not measured yet |

### Resilience

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Time until a crash is noticed | rounds from the crash until every worker has dropped the worker | calls and holds wait for the verdict | `noxerve-sim --only crashes`, `membership`; 3, 5, 30, 300, 1,000, nightly 3,000 and 5,000 | [4 + 4 × max(1, log₁₀ n) + 4 × ⌈log₁₀ n⌉](placement.md#gossip-membership), and 8 more in `crashes` | Each change |
| Many crashes at once | the same when a tenth or almost half of the group crashes | a rack or a power line fails as one | `noxerve-sim --only crashes`; same sizes | 399 rounds | Each change |
| Wrong verdicts | running workers declared dead | a healthy worker is thrown out | the same, also with slow workers and loss | 0 | Each change |
| Wrong suspicions | suspicions of running workers, for each worker and round | the early sign of wrong verdicts | `noxerve-sim --only membership`, 10% loss | none; 0.003 for healthy workers in `heterogeneous` | Each change |
| Behaviour while split | messages for each worker, and wrong verdicts within each side | a partition should cost nothing extra | `noxerve-sim --only partition`; 1,000, nightly 2,000 | 3 messages, 0 verdicts | Each change |
| Healing | rounds from the end of a partition to one view | how long two halves go on apart | the same | 10 + 20 × max(1, log₁₀ n) | Each change |
| Operations that fail or wait | share of operations that fail, and the rounds the rest wait, after 1 and after f crashes | what users notice | the simulated world's tests of calls; 3, 5 and 30 workers under load | for calls: the [target](#no-call-may-fail) below | Calls: each change. Other operations: not measured yet |
| Time until full redundancy | rounds until every key has all its replicas again, and the bytes sent for it | a second crash before then can stop keys | 3 to 300 | none | Not measured yet |
| Acknowledged writes lost | writes acknowledged and then not readable while a majority of the key's replicas keeps its state | must be zero | seeds and models, below | 0 | Each change for `register`, hold and effect keys |

#### No call may fail

The target is that no call fails that another worker could answer. Precisely, a call is answered if

- it came to a worker of the group that stays up, from a program, a component or a client;
- its function may run more than once: `read-only`, `idempotent`, or `once` with an effect key. Any other `once` call is answered if no link to its worker opened, for it has not run then, and else fails with the outcome not known;
- the workers that are lost are lost within one round, however many they are and in whatever way, before the call or while it is under way; and
- its last attempt goes to a worker that stays up. For a call of a program or a client that is the receiver itself. A call of a component has to run on another worker, and goes to one that its worker heard in the last two rounds: that one may be among the lost only if the call needs its last attempt within these two rounds.

A call that meets losses in later rounds as well may fail: it is sent to three workers at most, so that a call that brings its worker down cannot go through the group, and the last of the three may be lost after it was heard ([protocol.md](protocol.md) §9.3).

How long a call waits that its worker was lost with, in rounds of membership (1 s each), from the simulated world:

| Workers | Lost | Longest wait | Limit in CI |
|---|---|---|---|
| 2, 3, 30 | one or two processes end, and their links close | below 1 | 6 |
| 2 | one machine loses its power, and no link says so | below 3 | 6 |
| 3, 30 | the same | below 5 | 6 |
| 30 | two machines, the second up to 5 s later | below 5 | 9 |
| 3 | two machines, the second up to 5 s later | below 8 | 9 |
| 30 | five machines at once, those that come first for the key | below 6 | 6 |

The limits follow from the probe that finds a lost worker: a call waits for at least one whole round before its worker is probed, the probe takes a round, and its helpers answer after two. If the second worker is lost meanwhile and was the only helper, the probe starts again. The size of the group is in none of them: a member that waits suspects a lost one after 4.4 rounds at most among 3,000. A call that waits a long time for a worker that is well may find its loss up to three rounds later, or a quarter of the rounds it has waited, if that is more.

What a loss and a wait cost, at 30 workers:

| Case | Cost |
|---|---|
| A loss by power, for each call that waited for the lost worker | up to two new attempts, made at once; the first answer counts |
| 290 calls from 29 workers, one worker lost | 317 to 318 runs; the busiest of the others ran 18, 1.7 times the mean (limit: twice) |
| 290 calls of two rounds from one worker, as a front makes them, five others lost | 45 to 47 calls waited for the lost ones; each ran once more on the front, the surest worker, so it ran as many; the busiest other got 9 |
| 30 workers that each wait 30 rounds for a worker that is well | 626 frames and 533 KB at that worker, of which the group takes 168 and 227 KB without the calls, and the calls and their answers 60; with a probe in every round it was 1,912 frames and 974 KB |

That the last attempts gather on the worker that holds the calls is meant: it is the one that surely lives as long as the calls themselves matter. Bounded loads keep their number down, since no caller leaves more than 1.25 times the mean of its calls with a key at one worker.

**Known gap.** A client outside the group is connected to one worker. If that worker is lost, its calls fail, even those that another worker could answer.

### Correctness under test

These are conditions, not scores: a benchmark result is valid only for code that passes them.

| Metric | Definition, unit | Why it matters | Measured by | Limit | Status |
|---|---|---|---|---|---|
| States checked | distinct states explored by each model, with its budget of faults | how much of the protocol was searched | `noxerve-check`, models of the hold, the epoch counter and `register` | no counterexample | Each change; [larger nightly](foundations.md#how-the-laws-are-tested) |
| Seeds run | runs of the simulation bus and the calls bus | rare orders of events | 64 and 200 on each change, 200,000 and 20,000 nightly | every seed passes | Each change |
| Planted faults found | faults put in on purpose that the checks find ÷ all planted | a check that finds nothing may be blind | the `finds_a_bug` tests and their like | all | Each change |
| Time both holders believed | the longest real time in which two holders of one hold overlapped, and the effects the fence refused | shows that the fence does the work | the simulation bus | none: the [fence](replication.md) decides | Each change |
| Inputs fuzzed | runs of each fuzz target | hostile bytes must not crash a worker | [`fuzz.yml`](../.github/workflows/fuzz.yml) | no crash | Nightly |
| Line coverage | lines run by the tests ÷ all | finds code that nothing tests | CI job "Coverage" | none | Each change on `master` |

### Updates and compatibility

| Metric | Definition, unit | Why it matters | Measured by | Limit | Status |
|---|---|---|---|---|---|
| Errors during an update | operations that fail because of a [rolling update](updates.md) (planned) | the promise of no planned downtime | needs the cutover | 0: [planned operations never interrupt a service](updates.md#the-goal) | Not measured yet |
| Latency added during an update | p99 during ÷ p99 before | an update nobody notices | the same | none | Not measured yet |
| Versions that work together | pairs of protocol builds that form one group and pass the checks | an update mixes builds | one pair for each release | none | Not measured yet |
| Test vectors passed | vectors of `spec/vectors` that each implementation reproduces | a second implementation stays compatible | the Rust crates and the Python client library | all | Each change |

## Growth

Every cost has a **declared growth** in each size that it depends on: n workers, k keys, r replicas, s bytes, g services on a node. A limit at one size misses a cost that is fine at 3 workers and wrong at 3,000.

The **local exponent** between two sizes a < b with costs c(a) and c(b) is ln(c(b) / c(a)) / ln(b / a). It is 0 for a constant and 1 for a linear cost. From 300 to 3,000 it is 0.15 for log n and 1.15 for n log n, so logarithms show only between sizes that are far apart.

### Declared growths

The instruction counts are those of [`baseline.json`](../crates/noxerve-bench/baseline.json). The others are from `noxerve-sim` with seed 1: 3 to 1,000 workers in [run 50420053022](https://github.com/NoXerve/NoXerve/actions/runs/50420053022), and 5,000 in [run 50269955937](https://github.com/NoXerve/NoXerve/actions/runs/50269955937) or, for broadcasts and balance, [run 50027170275](https://github.com/NoXerve/NoXerve/actions/runs/50027170275). The runs at 5,000 are of earlier commits, so exponents between 1,000 and 5,000 are indicative.

| Cost | Declared, one worker | Whole group | Measured | Local exponent |
|---|---|---|---|---|
| Choosing a worker for a call without a key | constant | one caller's cost | 4,870, 5,132, 5,296, 5,356 instructions at 3, 100, 1,000, 3,000 | 0.01 from 1,000 to 3,000 |
| Choosing a worker for a call with a key, its ranking not kept | n | one caller's cost | 3,687, 74,197, 698,406, 2,086,910 instructions at the same sizes | 1.00 from 1,000 to 3,000 |
| `place` of 3 replicas | n | one caller's cost | 2,708, 67,413, 659,433, 1,973,532, 6,572,672 instructions at 3, 100, 1,000, 3,000, 10,000 | 1.00 from 1,000 to 10,000 |
| Membership messages in a round | constant | n | 2.05 and 2.01 at 1,000 and 5,000 | −0.01 |
| Rounds until one crash is noticed by all | log n | – | median 9, 11, 16, 21 at 3, 30, 300, 1,000 | 0.23 from 300 to 1,000 |
| Rounds until all know that a worker left | log n | – | 5.6 and 6.9 at 1,000 and 5,000 | 0.13 |
| Rounds until views agree after the last join | log n | – | 23 and 29.5 at 1,000 and 5,000 | 0.15 |
| Depth of a broadcast tree | log n, in steps | – | 4 and 5 hops at 1,000 and 5,000 | 0.14 |
| Payload copies for each worker, in a broadcast tree | constant | n | 1.05 and 1.10 at 1,000 and 5,000 | 0.03 |
| Broadcast of the runtime library today, at the sender | n | n | n − 1 calls, by its definition | – |

Three costs have no declared growth yet, though CI reports them at several sizes:

| Cost | Measured | Local exponent |
|---|---|---|
| Rounds until a tenth of the group, crashed at once, is dropped | median 12, 21, 30 at 30, 300, 1,000 | 0.30 from 300 to 1,000 |
| Rounds until almost half of the group, crashed at once, is dropped | median 20, 52, 85 at 30, 300, 1,000 | 0.41 from 300 to 1,000 |
| Rounds until each half of a split group drops the other | 82.5 and 121 at 1,000 and 2,000 | 0.55 |

### How CI decides (planned)

A declared growth f is written next to the workload that measures it, with the size it is in and whether it is for one worker or for the group. CI measures the cost at each size and checks two things, with the tolerance that the metric states:

1. **Steps.** Between neighbouring sizes a < b, c(b) / c(a) is at most f(b) / f(a). A constant part of the cost only lowers the left side, so it never causes a false alarm.
2. **Differences.** Over three sizes, (c(3rd) − c(2nd)) / (c(2nd) − c(1st)) is at most the same expression in f. The constant part cancels, so it cannot hide a growth either.

Both hold for keyed calls and `place` in today's baseline. For `place` from 1,000 to 3,000 to 10,000 workers the second gives 3.500 against 3.500 for a linear cost.

CI does not choose the curve by fitting: several curves fit a few points about equally well, and the question is only whether the cost stays below the declared one.

### Graphs (planned)

For each declared growth, CI draws the measured cost against the size as an SVG file, on two logarithmic axes, from the same files that it compares: `baseline.json` and the JSON reports of `noxerve-sim`. A power of n is a straight line there, and its slope is the exponent. The measured cost is a line with its points in yellow (`#f8c02c`), the declared growth a dashed grey line (`#8c959f`) through the first point, and a step above the declared growth is orange (`#fc9c18`), as in the palette of [style.md](style.md#diagrams). No graph is drawn by hand. Today the reports are tables in the summary of each CI run, and JSON files kept for 90 days.

## Balance as a curve

The ratio of the busiest worker to the mean has a declared growth too, and the busiest worker's amount is listed next to it. From the same runs:

| What | Declared | Busiest ÷ mean | Busiest worker's amount |
|---|---|---|---|
| Keyed calls under skewed keys, with bounded loads | constant, at most 1.25 | 1.25 and 1.25 at 1,000 and 5,000 workers | 5 calls at 4 for each worker |
| The same without bounded loads, for comparison | – | 116 and 454 | 462 and 1,815 calls |
| Calls without a key, two choices | ln ln n | 1.25 and 1.38 | 10 and 11 calls at 8 for each worker |
| Copies forwarded in broadcast trees | constant, at most 1.2 | 1.08 and 1.10 | – |
| Replicas on a node | falls as keys for each node grow | 1.21 at 300 for each node, 1.70 at 30 | 363 and 51 replicas |
| Traffic, links and work of whole workers | – | not measured yet | not measured yet |

Replicas spread by chance, so their ratio depends on how many there are for each node and hardly on how many nodes there are. A group with few keys is always uneven.

## Trade-offs

Some things are **never traded**: no acknowledged write is lost while a majority of its replicas keeps its state, each epoch has one holder, and every link proves who its peer is. They are conditions that every setting meets.

For the rest, improving one cost can worsen another. These are the pairs, the setting that moves each, and where it stands.

| Better | Against | Setting today | Where it stands |
|---|---|---|---|
| A crash is noticed sooner | wrong verdicts, probe traffic | 1 probe in a round, 3 helpers, 3 confirmations, a wait of 4 × max(1, log₁₀ n) rounds | 21 rounds at 1,000 workers; no wrong verdict at 10% loss; 2.05 messages in a round |
| News reaches everybody sooner | bytes | each worker passes an update on at most 4 × ⌈log₁₀(n + 1)⌉ times, 16 updates in a message, full lists every 30 rounds or more | a leaving worker is known after 5.6 rounds at 1,000 |
| A distant cluster's failure is noticed sooner | traffic between clusters | a quarter of the probes crosses clusters | 21% of messages cross instead of 67%; a failed cluster is dropped after 59 rounds instead of 47.5 |
| More copies survive more failures | bytes, syncs and disk for each write | `replicas`, 3 by default | one lost worker of three is survived; cost for each write not measured yet |
| Calls for a key stay on one worker | even load | at most 1.25 times the mean load | 65% of calls leave their key's first worker in the skewed load above, 6.2% with even keys |
| Fewer keys move | even load | none: placement by rendezvous hashing | 16.7% of replicas move when a tenth of the nodes is replaced; the least possible is 10% |
| A broadcast arrives sooner | copies each worker sends | 8 children in a tree | tree: 99% have it after 2.7 rounds and the sender sends 8 copies; direct: 5.3 rounds and 999 copies |
| A copied `map` is up to date sooner | idle traffic | digests with one random worker every 2 seconds | not measured yet |
| First call without a wait | memory and keep-alives of open links | links stay open once used | not measured yet |
| One sync for many writes | latency of the first of them | writes are not batched | not measured yet |
| A cut-off holder stops sooner | messages | a confirm every 5 rounds of the hold, a stop after 20 without one | not measured yet |

**The method.** Sweep one setting, measure both costs at each size, and keep only the values that no other value beats on both: the Pareto front. A setting is chosen on that front. A design that is beaten on both sides is waste to remove, not a trade-off; direct broadcast to 1,000 workers is an example. There is no total score, because it would hide what was given up.

**Who chooses.** The runtime library does, from what it knows, such as the size of the group, so the code of a service stays the same at every size. A service declares only what matters to it: the kind of its state, how many replicas it keeps, and the deadline of each call. It never names a setting of the runtime library.

## What is not measured yet

In the order in which they tell most about a running service:

1. **Messages, bytes and syncs for each operation**, and idle traffic, of whole workers in the simulated world, whose links and disks are the test's own and can count.
2. **Growth as a check**, with declared growths next to the workloads and graphs made by CI. Placement and routing have their counts at several sizes; nothing compares the sizes with each other.
3. **Operations other than calls that fail or wait after a crash**, and the rounds and bytes until full redundancy is back.
4. **Balance of traffic and links** across whole workers, with a contested hold.
5. **Waste under contention** on one key, in rounds.
6. **Memory for each worker, link, member and key**, and allocations for each operation.
7. **Latency and throughput under an open load**, cold start, and speed-up from 1 to 30 workers, on machines of their own with a clock.
8. **`noxerve-sim` below 10 workers** for every scenario. Today only the scenarios `crashes` and `joins` run 3 and 5.

The three `register` workloads exceed their baseline: the nightly run above counts 8,973 instructions for a read, 15,118 for a write and 16,557 for a compare-and-set, against 4,153, 7,633 and 8,311. The benchmark job fails until either the code or the baseline is corrected.

## References

- B. F. Cooper, A. Silberstein, E. Tam, R. Ramakrishnan, R. Sears. [Benchmarking cloud serving systems with YCSB](https://courses.cs.duke.edu/fall13/cps296.4/838-CloudPapers/ycsb.pdf). SoCC 2010.
- J. Dean, L. A. Barroso. [The tail at scale](https://www.barroso.org/publications/TheTailAtScale.pdf). CACM 56(2), 2013.
- F. McSherry, M. Isard, D. G. Murray. [Scalability! But at what COST?](https://files.usenix.org/s3fs-public/cdn/hotos15-paper-mcsherry.pdf) HotOS 2015.
- N. J. Gunther. [A general theory of computational scalability based on rational functions](https://arxiv.org/abs/0808.1431). 2008.
- S. F. Goldsmith, A. S. Aiken, D. S. Wilkerson. [Measuring empirical computational complexity](https://doi.org/10.1145/1287624.1287681). ESEC/FSE 2007.
- A. Das, I. Gupta, A. Motivala. [SWIM: scalable weakly-consistent infection-style process group membership protocol](https://www.cs.cornell.edu/projects/Quicksilver/public_pdfs/SWIM.pdf). DSN 2002.
- M. Athanassoulis, M. S. Kester, L. M. Maas, R. Stoica, S. Idreos, A. Ailamaki, M. Callaghan. [Designing access methods: the RUM conjecture](https://openproceedings.org/2016/conf/edbt/paper-12.pdf). EDBT 2016.
