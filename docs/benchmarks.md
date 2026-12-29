# Metrics and benchmarks

Terms, boundaries, versions and owners are defined in [model.md](model.md).

What NoXerve measures, how, and what must hold. The first table of each section is the list of metrics; a metric that nothing measures yet says so. The laws behind the numbers are in [foundations.md](foundations.md#cost-laws), and the results that each mechanism is designed by are next to it, in [placement.md](placement.md) and [platform.md](platform.md).

- [Rules of measuring](#rules-of-measuring)
- [Metrics](#metrics): [speed](#speed), [cost on a node](#cost-on-a-node), [communication](#communication), [coordination](#coordination), [parallelism and scale](#parallelism-and-scale), [balance](#balance), [resilience](#resilience), [correctness under test](#correctness-under-test), [updates and compatibility](#updates-and-compatibility)
- [What an operation costs](#what-an-operation-costs) and [what an idle worker costs](#what-an-idle-worker-costs)
- [Growth](#growth), [limits](#limits) and [what breaks its promise today](#what-breaks-its-promise-today)
- [Balance as a curve](#balance-as-a-curve)
- [Trade-offs](#trade-offs)
- [What is not measured yet](#what-is-not-measured-yet)

## Rules of measuring

| | Rule | Why | Kept by |
|---|---|---|---|
| 1 | **Count before timing.** CI compares instructions, messages, bytes, hops and rounds. | CI machines are shared, so the same code takes a different time on each run. A count does not depend on the machine's load, so a small change in it means a change in the code. | `noxerve-bench` counts instructions; the simulated world counts frames, bytes and syncs; `noxerve-sim` reports no second of the machine it runs on |
| 2 | **A clock only where nothing else will do:** the latency and throughput of real links and disks, and cold start. | Counts leave out caches, the kernel, the network and the disk. | Such benchmarks run by hand, and their results name the machine |
| 3 | **NoXerve decides nothing by time**, so a wait is stated in rounds, ticks or messages first. Its length in seconds is that count times the pace. | A count holds on a slow node and on a fast one. | The [time lint](decisions.md#the-time-lint) |
| 4 | **The same seed gives the same result.** | A result beyond its limit can be repeated and examined. | `the_same_seed_gives_the_same_report` |
| 5 | **Several sizes, never one:** 3, 30, 300 and 3,000 workers where the metric depends on the size. | A cost can be small at 3 workers and too large at 3,000. | The [growth check](#growth), from 30 workers up |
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

# Wake-ups of one idle worker by thread (Linux), in a group of 30 processes
cargo run --release -p noxerve-bench --bin idle-wakes -- --workers 30

# Frames, bytes and syncs of whole workers in the simulated world
NOXERVE_COUNT_MEMBERS=3,30 NOXERVE_COUNT_SEEDS=1,2,3,4,5,6,7,8,9,10 NOXERVE_COUNT_TO=runs.json \
  cargo test --release -p noxerve-runtime --lib count_costs -- --ignored

# Every growth and limit, then the tables and graphs of this page
cargo run -p noxerve-bench --bin bench-costs -- --runs runs.json
cargo run -p noxerve-bench --bin bench-costs -- --runs runs.json --write

# The same counts on CI, for a branch: what moved is listed in the run's summary
gh workflow run costs.yml --ref <branch>

# Only the scale checks on CI, for a branch, at another size (the inputs of ci.yml)
gh workflow run ci.yml --ref <branch> -f only=scale -f members=3000

# Latency and throughput of the link drivers
cargo bench -p noxerve-net --bench links

# Models and seeded simulations
cargo test -p noxerve-check
```

In CI they are the jobs "Scale checks" and "Benchmarks (instruction counts)" of [`ci.yml`](../.github/workflows/ci.yml), [`costs.yml`](../.github/workflows/costs.yml), and [`protocol.yml`](../.github/workflows/protocol.yml).

### Speed

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Call latency, any worker and by key | time from when a call is due until its answer, p50, p99, p99.9; µs | what a user waits for | needs a load generator between processes; 3, 30 | none | Not measured yet |
| Call latency in service times | the same in a simulated group at half its capacity, p50, p99; mean service times | whether load balancing keeps the tail short | `noxerve-sim --only routing`; 16 workers | p99 with load balancing at most half of that without where one worker is overloaded, 1.25 times where none is | Each change |
| Link round trip | one frame there and back on an idle link, p50, p99; µs | the floor of every call between processes | `noxerve-net`, bench `links`; 64 B, 4 KiB, 256 KiB | none | [By hand](platform.md#shared-memory) |
| Link throughput | bytes a second in one direction over one link; MiB/s | large arguments and blobs | the same | none | [By hand](platform.md#shared-memory) |
| `register` read, write | time until the result, p50, p99, p99.9; µs | the price of linearizable state | 3 and 5 replicas | none | Not measured yet |
| `map` write until visible | rounds until every worker has the write | how old a local read can be | `count_costs`; 3, 30, 300, and 1,000 when counted again ([how CI decides](#how-ci-decides)) | grows with log n at most | Each change |
| Hold acquire, handover | rounds from the request to the grant, and from release to the next holder | how long work stands still when a holder changes | `count_costs`; 3, 30, 300, and 1,000 when counted again ([how CI decides](#how-ci-decides)) | none | [Each change](#what-an-operation-costs), with one worker that asks. Not measured yet with several |
| Throughput | completed operations a second at the highest load whose p99 stays within a stated limit | how much one group serves | 3 to 300 workers | none | Not measured yet |
| Cold start of a worker | time and round trips from process start to the first answered call | how fast a group grows or recovers | alone, and joining 3, 300 | none | Not measured yet |
| Cold start of a component | compile time, then instantiation time from a compiled component; ms | the first call after an installation | the example component | none | Not measured yet |

### Cost on a node

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Instructions for each operation | instructions of one operation without its setup | CPU and energy for each call | `noxerve-bench`; placement and routing at 3 to 10,000 workers, frames, values, `map`, `register` | 5% above [`baseline.json`](../crates/noxerve-bench/baseline.json) | Nightly |
| Wake-ups of an idle worker | times a second that a thread of a worker without calls is woken, by source | a processor that is woken cannot rest, and an event-driven worker is woken only by events | `idle-wakes`; 1, 3, 30 workers, each a process | none | [Nightly](#wake-ups) |
| Idle CPU | instructions, or ms of CPU a second, of a worker without calls | battery, heat and cost of nodes that mostly wait | 3 to 3,000 workers | none | Not measured yet |
| Memory for each worker, link, member, key | live heap bytes divided by the count of each | how many workers fit on a small computer | 3 to 3,000 workers | none | Not measured yet |
| Allocations for each operation | heap allocations and bytes of one operation | a cost that instruction counts understate | the workloads of `noxerve-bench` | none | Not measured yet |
| Write amplification | bytes written to the disk ÷ bytes of the value | wear and throughput of the disk | values of 64 B, 4 KiB, 1 MiB | none | Not measured yet |
| Syncs for each write | sync calls for one batch of writes, at each replica | usually most of a durable write's latency | `count_costs`; one `register` write, one hold grant | [1](#limits) | Each change. [Not kept yet](#what-breaks-its-promise-today) |
| Space amplification | bytes on the disk ÷ bytes of live data | disk to buy, for each copy | after many overwrites | none | Not measured yet |
| Size of the program | bytes of a stripped release build of a program that embeds the host, and of NoXerve's WebAssembly library and its compiled machine code | download and start on small nodes | one build of the host for each platform; one build of NoXerve for all | none | Not measured yet |
| Crossings | crossings, and the instructions and copies of each, between a service's component and NoXerve for one call by key, and between NoXerve and the host for one batch of events and actions | what a thin service pays for the logic living once, in NoXerve; rule C1 batches every crossing to the host ([decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)) | `crossings` in the costs harness, once NoXerve is WebAssembly ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library), step 4) | one crossing to the host per batch, never one per frame or per member | Not measured yet |
| Hardware primitives | time of each crypto primitive inside WebAssembly and as machine code in the host, with and without 128-bit SIMD: signing and verifying, X25519, BLAKE3 at 64 B, 4 KiB and 1 MiB, and the AEAD of links at 1,200 B; and a timing test for any operation on secrets proposed to move into WebAssembly | the measured need that alone lets a primitive stay outside WebAssembly (rule H4 in [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)) | `crypto-placement` in the costs harness ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library), step 4) | an operation leaves WebAssembly only if it works on secrets or its cost exceeds a stated share of a call's budget | Not measured yet |
| The link outside or inside WebAssembly | goodput and CPU for each GiB of the host's QUIC link against the same link built as WebAssembly, frames of 64 B, 1,200 B and 64 KiB; handshakes a second; CPU for each idle connection each round | the review condition of QUIC's place in the host, where the owner decided it lives ([roadmap.md](roadmap.md#decisions-pending)) | `link-placement` in the costs harness, on loopback and between two hosts | none | Not measured yet |
| Size of the host | lines of the host's own code, without the virtual machine and the QUIC library | rule U1: the host stays small and changes rarely | a budget in CI, once the host is its own crate | a budget, to be set | Not measured yet |
| An idle node with 10 services | frames, bytes and open links each round of a node that runs the workers of 10 services, each worker's own NoXerve keeping its group's membership | no more than today's idle worker for each worker, while the workers share only files | the costs harness's idle rows, with many services in one host program ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library), step 2) | none | Not measured yet |
| Memory for each node | live bytes of a node's NoXerve and host, at 3 to 3,000 nodes | how many nodes and services fit on a small computer | the same | none | Not measured yet |
| Service code that is SDK and encoding | share of a service component's code that is the SDK and the encoding of values, for each example | thin services: what moves into NoXerve | the examples' components | none | Not measured yet |

### Communication

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Membership messages | messages one worker sends in a round | the fixed price of belonging to a group | `noxerve-sim --only membership`; 1,000, nightly 5,000 | 3, and 5 at 10% loss | Each change |
| Membership bytes | bytes one worker sends in a round, right after the joins | the same on slow and metered links | the same. The simulated workers carry almost no metadata, so real records cost more | none | Each change |
| Idle traffic | frames and bytes one worker sends in a round with nothing to do, all mechanisms together, with full member records | the same for a whole worker | `count_costs`; 3, 30, 300, and 1,000 when counted again ([how CI decides](#how-ci-decides)) | [frames constant, bytes with log n at most](#growth) | Each change. [Not kept yet](#what-breaks-its-promise-today) |
| Messages, round trips and bytes for each operation | frames sent by everybody on behalf of one operation; its longest chain of messages that wait for one another | latency between distant nodes is mostly round trips | `count_costs`; call, `register`, `map`, hold, blob at 3, 30, 300, and 1,000 when counted again ([how CI decides](#how-ci-decides)) | [each its declared growth](#growth) | Each change |
| Delivery ratio | bytes sent ÷ (bytes changed × copies that lacked them). 1 is the least possible without compression | the waste of replication and repair | `count_costs`; one value of 1 KiB in a `map` of 200 | [2](#limits) | Each change. [Not kept yet](#what-breaks-its-promise-today) |
| Broadcast copies | copies of the payload sent for each worker reached | traffic of one message to all | `noxerve-sim --only fanout`; 1,000, nightly 5,000 | 1.5 at 5% loss and 5% crashed; exactly one without faults | Each change. NoXerve still [sends directly](primitives.md#gather) |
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
| Growth of each cost | how a cost changes with n | the limit of a group's size | [growth](#growth) | the declared growth | Each change for counts, nightly for instructions. Growth in k, r and s is not measured yet |
| Throughput by cores | calls per second on one node at 1, 2, 4, 8 and 16 cores, with workers spread over processes and threads as the program chooses | nothing shared on a node may serialize its traffic ([architecture.md](architecture.md#parallelism-on-a-node)) | 1, 2, 4, 8, 16 cores; calls by key with independent work | throughput grows with cores | Not measured yet; a requirement of the move ([roadmap.md](roadmap.md#parallelism-on-a-node)) |
| Workers needed to beat one process | the least number of workers that outperform a good program in one process on the same task (COST) | what distribution costs where it isn't needed | one computing task, one keyed state task | none: published as it is | Not measured yet |

### Balance

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Keyed calls | busiest worker ÷ mean, under skewed keys | one hot key should not overload one worker | `noxerve-sim --only balance`; 1,000, nightly 5,000 | 1.25 | Each change |
| Calls without a key | the busiest worker's calls above the mean | the same for ordinary calls | the same | ln ln n ÷ ln 2 + 2 calls | Each change |
| Keys | replicas on the busiest node ÷ mean | disk and memory fill evenly | `noxerve-sim --only placement`; 1,000 nodes, nightly 10,000 | from the spread of random placement: 1.29 at 300 keys a node, 1.91 at 30 | Each change |
| Keys moved | share of replicas that move when nodes join, leave or are replaced | every moved key is copied | the same | 0.21 when a tenth of the nodes is replaced | Each change |
| Forwarding | copies forwarded by the busiest worker ÷ mean | no worker becomes the hub of broadcasts | `noxerve-sim --only fanout` | 1.2 | Each change |
| A lone busy writer | bytes that the busiest worker sends ÷ mean, while one worker writes 100 B or 1 KiB writes and the others pass them on along [rotated trees](placement.md#broadcast-trees) | the writer does not carry its own writes alone | [`spread_costs`](../crates/noxerve-replication/tests/spread_costs.rs); 3, 5, 10, 30, 100, and 300, 3,000 in the protocol checks | 2 | Each change: 1.48, 1.21, 1.25, 1.13, 1.34 at 3, 5, 10, 30, 100 for 100 B writes, and 1.50, 1.25, 1.22, 1.26, 1.43 for 1 KiB |
| A slow link under a busy writer | bytes that the busiest worker sends ÷ mean, while one worker takes no frames for 3,000 writes of 1 KiB, in frames of one write, and then takes them again; what waited for it is dropped and the workers below it catch up along the trees | catching up a subtree costs no worker more than passing the writes on would | [`spread_costs`](../crates/noxerve-replication/tests/spread_costs.rs); 5, 10, 30, 100, and 300, 3,000 in the protocol checks | 2 | Each change: 1.37, 1.23, 1.24, 1.27 at 5, 10, 30, 100; 1.42, 1.40 at 300, 3,000 |
| Traffic | bytes and frames that the busiest worker sends ÷ mean, whole workers, with a contested hold | the holder, a relay or a replica of a hot key | `count_costs`; 3, 30, 300, and 1,000 when counted again ([how CI decides](#how-ci-decides)) | [at most 2](#limits) | Each change. [Not kept yet](#what-breaks-its-promise-today) |
| Links | open links of the busiest worker, and the mean | memory and keep-alives | the same | [with log n at most](#growth) | Each change. [Not kept yet](#what-breaks-its-promise-today) |

### Resilience

| Metric | Definition, unit | Why it matters | Measured by, sizes | Limit | Status |
|---|---|---|---|---|---|
| Time until a crash is noticed | rounds from the crash until every worker has dropped the worker | calls and holds wait for the verdict | `noxerve-sim --only crashes`, `membership`; 3, 5, 30, 300, 1,000, nightly 3,000 and 5,000; the growth of `crashes` judged on the median of seeds 1 to 5 | [4 + 4 × max(1, log₁₀ n) + 4 × ⌈log₁₀ n⌉](placement.md#gossip-membership), and 8 more in `crashes` | Each change |
| Replacing a lost holder | frames, bytes and syncs of a hold from the loss of its holder until the next one holds, the rounds that this takes, and whether the next one is the next in order | a job that one worker does must go on cheaply without that worker | `count_costs`; a crash, a power loss and a planned handover at 3, 30, 300, and 1,000 when counted again ([how CI decides](#how-ci-decides)) | [frames constant but for the announcement](#replacing-a-lost-holder), always the next in order | Each change |
| Many crashes at once | the same when a tenth or almost half of the group crashes | a rack or a power line fails as one | `noxerve-sim --only crashes`; same sizes | [with log n at most](#growth) | Each change. [Not kept yet](#what-breaks-its-promise-today) |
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
- its last attempt goes to a worker that stays up. For a call of a program or a client that is the receiver itself. A call of a component has to run on another worker, and goes to one heard after that attempt became due, by a heartbeat in a later round or an answer to another call: it waits for such news rather than go to a worker that may be lost as well.

A call that meets losses in later rounds as well may fail: it is sent to three workers at most, so that a call that brings its worker down cannot go through the group, and the last of the three may be lost after it was heard ([protocol.md](protocol.md) §9.3).

How long a call waits that its worker was lost with, in rounds of membership (1 s each), from the simulated world; and, for the calls that needed a last attempt, the rounds from when that attempt became due until it went out, as it waits for news of a worker that lives (seed 0):

| Workers | Lost | Longest wait | Limit in CI | Last attempt, due to sent |
|---|---|---|---|---|
| 2, 3, 30 | one or two processes end, and their links close | below 1 | 6 | 0 |
| 2 | one machine loses its power, and no link says so | below 3 | 6 | no last attempt |
| 3, 30 | the same | below 5 | 6 | 0 |
| 30 | two machines, the second up to 5 s later | below 5 | 9 | 0 |
| 3 | two machines, the second up to 5 s later | below 8 | 9 | no last attempt |
| 30 | five machines at once, those that come first for the key | below 7 | 8 | 0 for 45 calls, 1 for 8, 2 for 5 |

The limits follow from the probe that finds a lost worker: a call waits for at least one whole round before its worker is probed, the probe takes a round, and its helpers answer after two. If the second worker is lost meanwhile and was the only helper, the probe starts again. When the next workers in order are lost as well, the last attempt then waits for news of a worker that lives: an answer to another call, or a heartbeat in a later round than the one in which that attempt became due, which is told when the round after it begins. A worker heard in the next round makes that wait two rounds at most, but nothing bounds it if no such worker is heard; the two rounds in the table are what seed 0 gave at 30 workers. The size of the group is in none of them: a member that waits suspects a lost one after 4.4 rounds at most among 3,000. A call that waits a long time for a worker that is well may find its loss up to three rounds later, or a quarter of the rounds it has waited, if that is more.

What a loss and a wait cost, at 30 workers:

| Case | Cost |
|---|---|
| A loss by power, for each call that waited for the lost worker | up to two new attempts: the next at once, the last once a worker is heard since it became due; the first answer counts |
| News of a worker that lives, an answer or a round | nothing while no last attempt waits; for each that waits, a look at the workers heard since it became due, at 1,000 as at 3,000 workers (the unit test of the `calls` machine) |
| A change of the view or of the doubts | a look at each call with an attempt at a worker that left or came into doubt, and at each in doubt with attempts left; none at the others, of 100 calls under way at 1,000 as at 3,000 workers (the unit test of the `calls` machine) |
| 290 calls from 29 workers, one worker lost | 317 to 318 runs; the busiest of the others ran 18, 1.7 times the mean (limit: twice) |
| 290 calls of two rounds from one worker, as a front makes them, five others lost | 45 to 47 calls waited for the lost ones; each ran once more on the front, the surest worker, so it ran as many; the busiest other got 9 |
| 30 workers that each wait 30 rounds for a worker that is well | 626 frames and 533 KB at that worker, of which the group takes 168 and 227 KB without the calls, and the calls and their answers 60; with a probe in every round it was 1,912 frames and 974 KB |

That the last attempts gather on the worker that holds the calls is meant: it is the one that surely lives as long as the calls themselves matter. Bounded loads keep their number down, since no caller leaves more than 1.25 times the mean of its calls with a key at one worker.

**Known gap.** A client outside the group is connected to one worker. If that worker is lost, its calls fail, even those that another worker could answer ([hardening list](security.md#faults-and-quorums)).

### Correctness under test

These are conditions, not scores: a benchmark result is valid only for code that passes them.

| Metric | Definition, unit | Why it matters | Measured by | Limit | Status |
|---|---|---|---|---|---|
| States checked | distinct states explored by each model, with its budget of faults | how much of the protocol was searched | `noxerve-check`, models of the hold, the epoch counter and `register` | no counterexample | Each change; [larger nightly](foundations.md#how-the-laws-are-tested) |
| Seeds run | runs of the simulation bus and the calls bus | rare orders of events | 64 and 200 on each change, 200,000 and 20,000 nightly | every seed passes | Each change |
| Planted faults found | faults put in on purpose that the checks find ÷ all planted | a check that finds nothing may be blind | the `finds_a_bug` tests and their like | all | Each change |
| Time both holders believed | the longest real time in which two holders of one hold overlapped, and the effects the fence refused; and, in rounds, how long a holder cut off from every other worker went on after the next one held | shows that the fence does the work, and that a cut-off holder stops on its own | the simulation bus; the cut in [what it costs to replace a holder](#replacing-a-lost-holder) at 3, 30 and 300 workers; 1,000: not counted yet | 0 rounds from 30 workers; the fence decides. In a group of three a cut-off worker learns that it is degraded later than the two others convict it | Each change |
| Inputs fuzzed | runs of each fuzz target | hostile bytes must not crash a worker | [`fuzz.yml`](../.github/workflows/fuzz.yml) | no crash | Nightly |
| Line coverage | lines run by the tests ÷ all | finds code that nothing tests | CI job "Coverage" | none | Each change on `master` |

### Updates and compatibility

| Metric | Definition, unit | Why it matters | Measured by | Limit | Status |
|---|---|---|---|---|---|
| Errors during an update | operations that fail because of a [rolling update](updates.md) (planned) | the promise of no planned downtime | needs the cutover | 0: [planned operations never interrupt a service](updates.md#the-goal) | Not measured yet |
| Latency added during an update | p99 during ÷ p99 before | an update nobody notices | the same | none | Not measured yet |
| Versions that work together | pairs of protocol builds that form one group and pass the checks | an update mixes builds | one pair for each release | none | Not measured yet |
| Test vectors passed | vectors of `spec/vectors` that each implementation reproduces | a second implementation stays compatible | the Rust crates and the Python client library | all | Each change |
| Rounds for each wave of an update of NoXerve | membership rounds from the start of one wave of a rollout of NoXerve's package to its end | how long a node-by-node update takes | the seeded simulator, once NoXerve updates through its own package ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)) | none | Not measured yet |
| Swap of NoXerve | time and bytes to replace a running NoXerve with a new version, its state carried across | an update that stops nothing | `swap` in the costs harness ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)) | none | Not measured yet |

## What an operation costs

Counted on whole workers in the simulated world, by its own links and disks: the frames and bytes that all workers together send for one operation, until it returns and after that; the longest chain of messages that wait for one another until it returns, which is its [span](foundations.md#depth-and-span) in messages, as the mean of the runs; the rounds that this takes, where a frame travels for up to 10 ms and a round is one second; and the syncs of all workers together. A request with its reply is a chain of 2, which is one round trip. Values are at 3, 30 and 300 workers, or one number where they are equal.

Each part of the count runs in a world of its own, built from the same seed, and on CI in a job of its own (`NOXERVE_COUNT_PARTS`): the group forms and then uses its hold; the idle group; the contested hold; the calls and state operations; the writes to a map; and the losses of a holder. Every world forms the same group, and all but the first use the hold once and wait until the group is quiet before they count. So what every world shares is the forming of the group and the hold's first use: a change to either moves every part, and a change to any other mechanism moves only the counts of the parts that use it.

<!-- counted: operations -->

| Operation | Frames until it returns | Frames after it | Least possible | Bytes until it returns | Bytes after it | Chain | Shortest possible | Rounds | Syncs |
|---|---|---|---|---|---|---|---|---|---|
| blob, put of 1 MiB | 9.5, 14.3, 10.7 | 30.2, 47.3, 51.7 | 32, 46.4, 47.8 | 176 k, 352 k, 1,588 | 1.93 M, 2.8 M, 3.15 M | 2, 2.33, 2 | – | 0.02 | 22, 31.3, 40 |
| blob, put of 4 KiB | 6.88, 10.8, 10.8 | 3.27, 6.82, 6.79 | 2, 2.9, 2.99 | 2,017, 2,919, 3,068 | 7,532, 11.2 k, 11.4 k | 2.19, 2.42, 2.4 | – | 0.02 | 23.3, 33.6, 43.7 |
| call, any worker | 2 | 0 | 2 | 187, 186, 186 | 0 | 2 | 2 | 0.01 | 0 |
| call, by key | 2 | 0 | 2 | 187, 186, 186 | 0 | 2 | 2 | 0.01 | 0 |
| call, with an effect key | 25.8, 38.6, 40.4 | 3.61, 5.75, 5.92 | 6, 9.6, 9.96 | 7,994, 11.9 k, 12.5 k | 1,408, 2,384, 2,392 | 13.4, 14.1, 14.2 | 6 | 0.07, 0.08, 0.08 | 29.7, 30.4, 32 |
| effect key, kept, each round | – | 0.39, 0.58, 0.6 | – | – | 163, 242, 249 | – | – | – | – |
| hold, acquire | 9.79, 37, 179 | 1.71, 14.5, 143 | 8, 19.3, 19.9 | 2,137, 14.1 k, 105 k | 608, 8,927, 90.9 k | 4 | 4 | 0.08, 0.07, 0.07 | 6, 10, 10 |
| hold, confirm | 3.62, 9.38, 9.79 | 0.38, 0.29, 0.21 | 4, 9.67, 9.97 | 798, 2,189, 2,298 | 112, 92.7, 62.3 | 2 | 2 | 0.01 | 0 |
| hold, first use until every worker knows the voters | 14, 295, 2,995 | 0 | – | 3,078, 65.7 k, 665 k | 0 | 3, 2, 2 | – | 0.11, 2.53, 4.57 | 0 |
| hold, handover | 6.27, 38.9, 309 | 2.73, 29.8, 300 | 5, 10.7, 11 | 1,325, 4,719, 23.1 k | 1,269, 18.9 k, 191 k | 2 | 2 | 0.01 | 6, 10, 10 |
| map, write until every worker has it | 2, 3, 3 | 0, 34.7, 404 | 2, 29, 299 | 2,316, 3,474, 3,474 | 0, 170 k, 2.01 M | – | – | 0.02, 4.6, 8.75 | – |
| register, compare-and-set | 14.5, 20.1, 20.6 | 0.36, 0.14, 0.15 | 4, 7.6, 7.96 | 3,419, 4,720, 4,832 | 49.2, 17.9, 19.7 | 5.42, 6.77, 6.92 | 4 | 0.03, 0.04, 0.04 | 12 |
| register, compare-and-set that finds another value | 10.3, 14.3, 14.5 | 2.38, 3.02, 3.17 | 4, 6.7, 6.97 | 2,616, 3,622, 3,644 | 546, 656, 693 | 3.35, 4.73, 4.88 | 2 | 0.02 | 6 |
| register, first write of a key | 7.65, 11.4, 11.8 | 0.35, 0.19, 0.23 | 4, 7.6, 7.96 | 1,502, 2,223, 2,289 | 48.1, 25.4, 18.6 | 4 | 4 | 0.02, 0.03, 0.03 | 12, 12.6, 14.5 |
| register, read | 3.66, 5.67, 5.88 | 0.34, 0.19, 0.12 | 2, 3.8, 3.98 | 773, 1,214, 1,268 | 98.8, 54.6, 29.5 | 2 | 2 | 0.01 | 0 |
| register, write | 7.7, 11.6, 11.9 | 0.3, 0.16, 0.15 | 4, 7.6, 7.96 | 1,705, 2,514, 2,582 | 41.1, 24.1, 16.9 | 4 | 4 | 0.02 | 6 |

<!-- end -->

**The least possible** follows from the laws of each operation, or from its design where that gives more:

- a call is a request and its reply;
- a `register` read is one round trip to a majority of three replicas; a write or a compare-and-set takes two, one to learn the newest value and one to store;
- a call with an effect key is the call, and a majority once for the claim, before the function runs, and once for the outcome, while no rival claims the key. A claim that races a rival is a compare-and-set among rivals, which takes two round trips, as a `register` compare-and-set does ([L21](facts.md#layer-4-state)); the limit of 6 below holds only without one;
- a `map` write is one copy for each other worker, since every worker keeps a copy of every map today, and the writer waits for none; with copies only on the key's replica set it would be one for each other replica ([hardening list](security.md#faults-and-quorums));
- a hold asks each of its voters twice for a grant and once for a confirm or a handover; a group has five voters, or three if it has three workers;
- a blob is one copy for each other replica, in pieces of 64 KiB.

The caller is drawn from the seed. One that is a replica or a voter itself asks itself without a frame, so a small group needs fewer, and the least possible is that of the mean caller. Every frame above it is either a choice, such as asking all three replicas so that a slow one is not waited for, or waste.

A worker asks for a hold at once, whatever its place in the order of succession, so the rounds of an acquire stay the same at every size.

Calls that the caller serves itself send nothing. The table has the cost of those that travel, and this one how many do not:

<!-- counted: stayed -->

| Call | Served by the caller itself, % |
|---|---|
| call, any worker | 37.5, 47.9, 91.7 |
| call, by key | 33.3, 5.21, 0 |
| call, with an effect key | 0 |

<!-- end -->

What the bytes are, at 300 workers:

<!-- counted: operation-kinds -->

| Operation | Kinds of message, by their share of the bytes |
|---|---|
| blob, put of 1 MiB | blob.item 100% |
| blob, put of 4 KiB | blob.item 86%, blob.pin 5% |
| call, any worker | call.request 77%, call.reply 23% |
| call, by key | call.request 77%, call.reply 23% |
| call, with an effect key | effects.register.reply 55%, effects.register.request 44% |
| effect key, kept, each round | effects.register.reply 79%, effects.register.request 21% |
| hold, acquire | hold.holder 98% |
| hold, confirm | hold.vote 63%, hold.confirm 37% |
| hold, first use until every worker knows the voters | hold.vote 65%, hold.ask 35% |
| hold, handover | hold.holder 98% |
| map, write until every worker has it | map.repair 76%, map.delta 24% |
| register, compare-and-set | register.request 53%, register.reply 47% |
| register, compare-and-set that finds another value | register.reply 51%, register.request 49% |
| register, first write of a key | register.request 58%, register.reply 42% |
| register, read | register.reply 66%, register.request 34% |
| register, write | register.request 52%, register.reply 48% |

<!-- end -->

What opens a link or keeps the group together is not in these numbers but in the next ones.

### Replacing a lost holder

[One worker may do a job, but nothing depends on that worker](zero-center.md): if it is lost, the next one is deterministic, cheap to find, and correct. Here every worker of the group waits for one hold, and the worker that has it is lost: its process crashes, so that its links close; its machine loses power, so that they say nothing; or every link between it and the others breaks, and it goes on running. A holder that is cut off stops once membership tells it that too few voters are in reach, and the last row says how long it still believed that it held after the next one did. For comparison, the holder hands the hold over by plan. Each number is the median of its seeds, 10 at 3 and 30 workers, 3 at 300 and 5 at 1,000. Up to 300 workers a seed's value is the mean of four draws of each loss; at 1,000 workers it is one draw, so a seed there can stand far from the others.

<!-- counted: replaced -->

| From the loss until the next worker holds | after a crash | after a cut | after a power loss | by plan |
|---|---|---|---|---|
| rounds until it is known to be lost | 8.07, 9.45, 14.5 | 8.35, 9.45, 13.9 | 8.25, 9.55, 14.1 | – |
| rounds from then until the next one holds | 0.01, 0.02, 0.02 | 0.01 | 0.01, 0.02, 0.02 | 0.02, 0.03, 0.02 |
| frames of the hold until it is known | 2, 4.5, 5.5 | 1.75, 6.38, 7.25 | 2.38, 6.12, 4.75 | – |
| frames of the hold after that | 1, 4.62, 3.75 | 1.12, 3.38, 2.25 | 1, 4.5, 5.25 | 22.5, 40.8, 40.5 |
| bytes of the hold until it is known | 446, 1,038, 1,152 | 379, 1,413, 1,637 | 486, 1,298, 1,046 | – |
| bytes of the hold after that | 263, 1,056, 990 | 301, 796, 460 | 282, 1,048, 1,142 | 5,024, 9,492, 9,427 |
| frames to announce the new holder | 1, 28, 298 | 1, 28, 298 | 1, 28.2, 298 | 4, 58, 598 |
| bytes to announce the new holder | 477, 17.9 k, 190 k | 478, 17.9 k, 190 k | 477, 18 k, 190 k | 1,094, 20.5 k, 212 k |
| syncs of all workers | 4, 6, 6 | 6, 8, 8 | 4, 6, 6 | 6, 10, 10 |
| rounds from the loss until the lost holder stops | – | 4.54, 4.7, 5.03 | – | – |
| rounds in which both believed that they held | – | 0 | – | – |
| runs where the next one is the next in order, % | 100 | 100 | 100 | 100 |

<!-- end -->

Frames that no link takes are counted apart, in the counts of each draw. In draws traced frame by frame at 30 workers, after a power loss and a cut, nearly all of them were pre-votes to the lost holder, one of the voters. Each worker that waited for the hold sent that voter the pre-vote of its round under way, mostly twice, and no pre-vote of a later round. As observed there, they come of one event, the loss of that voter, at a few frames for each waiting worker, however long the others take to know; no check bounds them yet.

At 1,000 workers each seed is one draw, so the table above stops at 300 workers, and the median of seeds 1 to 5 stands here with the least and the most of them. A cut-off holder is not counted at 1,000 workers.

<!-- counted: replaced-1000 -->

| At 1,000 workers, the median of the seeds (the least to the most) | after a crash | after a power loss | by plan |
|---|---|---|---|
| rounds until it is known to be lost | 17 (14.9 to 26.5) (stale) | 15.9 (15.4 to 17.2) (stale) | – |
| rounds from then until the next one holds | 0.02 (0.01 to 0.03) (stale) | 0.02 (0.01 to 0.02) (stale) | 0.02 (0.02 to 0.03) (stale) |
| frames of the hold until it is known | 5 (2 to 14) (stale) | 7 (3 to 8) (stale) | – |
| frames of the hold after that | 4 (3 to 8) (stale) | 3 (2 to 7) (stale) | 42 (40 to 71) (stale) |
| bytes of the hold until it is known | 982 (472 to 2,884) (stale) | 1,428 (640 to 1,694) (stale) | – |
| bytes of the hold after that | 891 (834 to 1,637) (stale) | 613 (347 to 1,401) (stale) | 9,111 (8,973 to 14.8 k) (stale) |
| frames to announce the new holder | 998 on every seed (stale) | 998 on every seed (stale) | 1,998 on every seed (stale) |
| bytes to announce the new holder | 521 k on every seed (stale) | 521 k on every seed (stale) | 588 k on every seed (stale) |
| syncs of all workers | 6 on every seed (stale) | 6 on every seed (stale) | 10 on every seed (stale) |
| runs where the next one is the next in order, % | 100 (stale) | 100 (stale) | 100 (stale) |

<!-- end -->

Three seeds stand far from the others. Seed 4 asks 14 frames of the hold before a crash is known, against a median of 5, and 17 in all, against 10, as the asked frames of each seed in the log of the costs check show. Seed 3 knows a crash only after 26.5 rounds, against a median of 17. Seed 2 asks 71 frames in the planned handover, against a median of 42. The costs check prints the value of each seed at 1,000 workers in its log.

How many frames the hold costs once the loss is known depends on the draws of the seed, after a crash and after a power loss alike: in some runs the hold passes through several holders before it settles, while the waiting workers ask the voters again and again. After a power loss, each run asks:

| Frames of the hold after the loss is known, after a power loss | single runs | median | mean |
|---|---|---|---|
| 30 workers, seeds 1 to 5 | 15, 15, 17, 47, 44 | 17 | 27.6 |
| 300 workers, seeds 1 to 3 | 20, 40, 32 | 32 | 30.7 |

Those runs are of 2026-12-21, before a replacement's pre-vote waited at the voters. Now a power loss asks a median of 4.5 frames once the loss is known at 30 workers over ten seeds and 5.5 at 300 over three, and from 2 to 7 at 1,000 workers on each of seeds 1 to 6, within the promise of 17, so no row of a hold replaced is held as a known excess.

The loss is known once a majority of the hold's voters has dropped the holder from its view, since only then may they grant the hold to another worker. The frames of the hold are those of its voters and of the workers that wait for it. The announcement tells every worker who holds now, so it grows with the group and stands apart. Membership's own messages are not in the table but in what an idle worker sends. Each voter's seal carries its incarnation, which the vote signs ([protocol.md, section 7.5](protocol.md)), and that costs about 21 bytes a seal. So a vote is 21 bytes larger than before votes signed it (278 bytes against 257 at 300 workers), an announcement, which shows a certificate of three seals, 63 bytes larger (585 against 522), and a take-over 48 bytes larger. At 300 workers the bytes of the hold rose by about 11% in every column for that, most of it in the announcement, which goes to every worker.

### Instructions

What one operation executes on one core, without its setup, with Rust 1.100.1 on x86-64 Linux. `n` is the number of workers; a number after another word is its size. These are the counts of [`baseline.json`](../crates/noxerve-bench/baseline.json), which a new count may exceed by at most 5%.

A `register` operation counts the lineage that each value carries and the answer of each replica that it keeps, so that it can tell whether its own value took effect and drop the answers of a replica that lost its state: that doubled its count when registers became safe under contention and recovery.

<!-- counted: instructions -->

| Workload | Instructions |
|---|---|
| `any_call` | 4,870 (n = 3); 5,017 (n = 30); 5,173 (n = 300); 5,356 (n = 3000) |
| `bounded_loads` | 18,554 (n = 1000) |
| `datatype_decode` | 255,159 (record) |
| `datatype_encode` | 88,088 (record) |
| `fanout_tree` | 751,419 (n = 1000) |
| `frame_decode` | 10,499 (reply); 274,090 (call) |
| `frame_encode` | 3,725 (reply); 87,098 (call) |
| `keyed_call` | 3,662 (n = 3); 24,278 (n = 30); 213,689 (n = 300); 2,085,985 (n = 3000) |
| `map_delta` | 19,514,184 (entries 10000) |
| `map_delta_since` | 34,520,003 (entries 10000) |
| `map_merge` | 25,836,660 (entries 10000) |
| `place_3` | 2,708 (n = 3); 20,935 (n = 30); 199,289 (n = 300); 1,973,532 (n = 3000); 6,572,672 (n = 10000) |
| `place_on_3` | 2,677,956 (n = 1000) |
| `rank_all` | 1,128,561 (n = 1000) |
| `reconcile_cut` | 87,852 (entries 1000); 141,760 (entries 100000) |
| `reconcile_digest` | 2,462 (entries 1000); 4,268 (entries 100000) |
| `reconcile_write` | 3,135 (entries 1000); 3,711 (entries 100000) |
| `register_compare_and_set` | 17,090 (three replicas) |
| `register_read` | 9,293 (three replicas) |
| `register_write` | 15,598 (three replicas) |

<!-- end -->

## What an idle worker costs

A round is one second. Every worker has a full member record: a package digest, a node name, the voters of a hold and the workers that link to it. The count begins once the group is quiet: at least 60 rounds after the last operation, and then as soon as no worker has news of a member left to pass on. With the hold contested, every worker waits for one hold and one has it.

<!-- counted: idle -->

| One worker in a round | Mean | Busiest | Mean, hold contested | Busiest, hold contested |
|---|---|---|---|---|
| frames sent | 2.57, 2.57, 2.52 | 2.58, 2.68, 2.74 | 2.57, 2.57, 2.52 | 2.58, 2.69, 2.71 |
| bytes sent | 755, 1,417, 2,454 | 776, 1,981, 6,015 | 755, 1,417, 2,455 | 776, 1,889, 6,012 |
| open links | 2, 29, 299 | 2, 29.5, 302 | 2, 29, 299 | 2, 29.5, 302 |

<!-- end -->

By kind of message, for the mean worker:

<!-- counted: idle-kinds -->

| Kind of message | Frames | Bytes | Frames, hold contested | Bytes, hold contested |
|---|---|---|---|---|
| map.digest | 0.5 | 533 | 0.5 | 533 |
| membership.ack | 1 | 60, 60, 61.5 | 1 | 60, 60, 62 |
| membership.full list | 0.07, 0.07, 0.02 | 84.9, 747, 1,781 | 0.07, 0.07, 0.02 | 84.9, 747, 1,781 |
| membership.ping | 1 | 77, 77, 78.6 | 1 | 77, 77, 79 |

<!-- end -->

### A group that forms

Workers start 50 ms apart, each through up to three that started before it. The count runs from the start of the first until the group is quiet, that is until no worker has news of a member left to pass on. A worker announces a new record of itself when it joins and whenever what the record says changes; the other workers pass each record on. A group that is not quiet within twice as many rounds as it has workers, and two minutes more, fails the count. Values are at 3, 30 and 300 workers.

<!-- counted: forms -->

| Until the group is quiet | At 3, 30 and 300 workers |
|---|---|
| new records that a worker announced of itself | 2.33, 4.23, 5.76 |
| frames sent by a worker | 25.7, 253, 4,914 |
| bytes sent by a worker | 11.7 k, 174 k, 2.78 M |
| bytes sent by the busiest worker | 13.4 k, 275 k, 12.9 M |
| rounds until every worker sees every other | 2.21, 9.32, 41.8 |
| rounds from then until the group is quiet | 2, 8.5, 119 |
| catch-up questions a worker sends as it joins | 1, 27.4, 297 |
| catch-up questions of all joins | 3, 821, 89.1 k |
| bytes of the catch-up questions of all joins | 153, 41.9 k, 4.55 M |
| catch-up questions of all joins that no link took | 6, 487, 67.8 k |

<!-- end -->

The rounds from the moment every worker sees every other until the group is quiet (the last row above, and the measure "a group forms: rounds after whole" below) depend on the draws of the seed. Over 25 seeds at 30 workers they run from 20 to 31, median 28; over 10 seeds at 300 workers, from 247 to 280, median 265. A shift of a few rounds in the count of the seeds above is not a change in cost.

### Wake-ups

A processor that is woken cannot rest, so this number shows how far a worker acts only on events. Each worker here is a process with one object of each kind of state and a hold that nobody asks for, and nobody calls it. Linux counts how often each of its threads goes from asleep to awake.

| Group | Times a second that one worker is woken |
|---|---|
| 1 worker | 115 |
| 1 worker, with the WebAssembly engine | 115, and 99 in the engine's own thread |
| 3 workers | 119 |
| 30 workers | 126 |

Counted by [CI](https://github.com/NoXerve/NoXerve/actions/runs/50478372078) in one minute of each, after 40 seconds in which the joins settle. The sources, from the code:

| Source | Times a second | Could it rest while there is nothing to do? |
|---|---|---|
| The pacer, whose ticks of 10 ms every round and wait is counted in | 100, and probably the 15 that are left for one worker alone: the timer underneath also wakes once every 64 ms to sort a wait that is longer | Yes. Without calls, at most 12 ticks in a second have work: a round of membership, an exchange of digests every other second, and 10 rounds of each hold and each `blob` object, which have nothing to do either while nobody wants the hold and no blob is under way. The pacer could sleep until the next round that has work |
| The engine's clock, by which a component that runs yields to others | 100 | Yes, while no component runs |
| Messages of membership and of state | about 5: in a round, a worker sends [2.6 frames](#what-an-idle-worker-costs) and receives as many | Partly. A worker that has gone silent sends no event, so one probe in a round stays. A digest is needed only after a change or a loss |
| Keep-alives of QUIC, every 10 seconds on a link that has carried nothing since | 0.2 for each link, once the group is so large that a probe reaches a link less often than every 10 rounds: 6 with 30 workers | Yes, by closing links that nobody uses. A worker keeps a link to every other today, so this source grows with the group |

With both timers at rest, an idle worker of a small group would be woken about 6 times a second instead of 120 to 220.

## Growth

Every cost has a **declared growth** in each size that it depends on: n workers, k keys, r replicas, s bytes, g services on a node. A limit at one size misses a cost that is fine at 3 workers and wrong at 3,000.

The **local exponent** between two sizes a < b with costs c(a) and c(b) is ln(c(b) / c(a)) / ln(b / a). It is 0 for a constant and 1 for a linear cost. From 300 to 3,000 it is 0.15 for log n and 1.15 for n log n, so logarithms show only between sizes that are far apart.

A growth, or a limit, is a **promise**: it is written next to the workload that measures it, with the reason why the cost can keep it. It says what the cost should be, not what it is.

### How CI decides

CI measures each cost at several sizes and checks two things:

1. **Step.** Between neighbouring sizes a < b, the cost c(b) is at most c(a) × f(b) / f(a) for the declared growth f. A constant part of the cost only makes this generous.
2. **Difference.** Over three sizes a < b < d, c(d) is at most c(b) + (c(b) − c(a)) × (f(d) − f(b)) / (f(b) − f(a)), which is what the first two sizes predict. The constant part cancels, so it cannot hide a growth either.

Both allow 5% for instructions and 10% for seeded counts, and one item of what the cost counts on each cost that a rule starts from, such as one frame, round or list, since counts are whole and one draw moves a median by about one. One item of bytes is the bytes of one item of the count that their promise names, at the size judged, such as the bytes of a call over its frames, or the list bytes over the lists. A count of none measures no bytes, so that their item is none there. So a count of none at 30 workers allows one item, grown, at 300, while a growth faster than declared still shows by more once the sizes are ten times apart. Every growth of bytes names its count, and the check fails on one that does not. Counts of frames may move one frame from their committed count where 10% is less, since frames are whole and a median of a few seeds moves in steps of a frame or a part of one, and 10% of a cost near 9 frames is less than one such step. Each value is the median of the seeds. That is 10 seeds at 3 and 30 workers, so that no one seed's draws decide whether a promise holds, 3 at 300, and at 1,000 workers 5 for the losses of a holder, whose draws vary most, and 1 for every other part. The rounds until a group drops crashed workers, which the membership simulation counts, are the median of 5 seeds at every size. A seed of the losses is the mean of four draws up to 300 workers and a single draw at 1,000, so the median of five there is of five draws, against forty at 3 and 30 workers. Every count names how many seeds it is the median of, and the check fails when a size is counted over another number. Above 300 workers a median of several seeds also keeps the least and the most of them, and the check holds those to the same tolerance. A promise that breaks is reported with the value of each seed. Growth is judged from 30 workers up. Below that some mechanisms are not needed, so 3 workers say nothing about growth, and their cost is a number of its own. Limits hold at every size, without a tolerance.

For now no run counts at 1,000 workers. While a group forms all at once, the lists that the catch-ups fetch grow with n² for each worker ([E42](facts.md#links-membership-and-joining)), and every part of the count forms its group first, so a count at 1,000 workers takes hours. The counts at 1,000 workers in the tables and graphs of this page are from before those fetches, and stay stale until the list bytes that a worker sends stop growing with n², which brings the nightly count at 1,000 workers back. Fetching each distinct view once would not do it, as nearly every fetch is of a view that no other answer named. How the growth ends is open. One planned way, once the stem set is built, is that an answer names its view only if it left a pin out.

CI does not choose the curve by fitting: several curves fit a few points about equally well, and the question is only whether the cost stays below the declared one. The local exponent in the table is for readers.

A promise that is known to be broken is listed with [what has to change](#what-breaks-its-promise-today). CI expects it to be broken, and fails once it is kept, so that the list only names what is true. A cost that moves by more than its tolerance from the committed count, up or down, fails too. So a known excess cannot get worse unseen, and the tables and graphs of this page, which a command writes from the committed counts, stay true.

A committed value that the last runs did not measure is **stale**. It is kept, and the tables and graphs show it marked so, but no promise is judged on it, so a size that is not counted for a while neither breaks a promise nor keeps one. The graphs draw only the sizes judged.

### Declared growths

<!-- counted: growths -->

| Cost | Declared | Why | Measured, at workers | Local exponent | Holds |
|---|---|---|---|---|---|
| choosing a worker for a call without a key: instructions | constant | two workers are drawn and compared, whatever the size | 4,870; 5,017; 5,173; 5,356 at 3; 30; 300; 3,000 | 0.02 | yes |
| choosing a worker for a call by key, its ranking not kept: instructions | n | one hash for each member | 3,662; 24.3 k; 214 k; 2.09 M at 3; 30; 300; 3,000 | 0.99 | yes |
| `place` of 3 replicas: instructions | n | one hash for each member | 2,708; 20.9 k; 199 k; 1.97 M; 6.57 M at 3; 30; 300; 3,000; 10 k | 1.00 | yes |
| call, by key: frames | constant | one request and one reply | 2; 2; 2; 2 (stale) at 3; 30; 300; 1,000 | 0.00 | yes |
| call, by key: bytes | constant | the same | 187; 186; 186; 186 (stale) at 3; 30; 300; 1,000 | 0.00 | yes |
| call, with an effect key: frames | constant | its record has three replicas | 29.4; 44.3; 46.3; 43.9 (stale) at 3; 30; 300; 1,000 | 0.02 | yes |
| call, with an effect key: bytes | constant | the same | 9,402; 14.3 k; 14.9 k; 15.2 k (stale) at 3; 30; 300; 1,000 | 0.02 | yes |
| register, read: frames | constant | a key has three replicas | 4; 5.85; 6; 6 (stale) at 3; 30; 300; 1,000 | 0.01 | yes |
| register, read: bytes | constant | the same | 872; 1,269; 1,298; 1,298 (stale) at 3; 30; 300; 1,000 | 0.01 | yes |
| register, write: frames | constant | the same | 8; 11.7; 12; 12 (stale) at 3; 30; 300; 1,000 | 0.01 | yes |
| register, write: bytes | constant | the same | 1,746; 2,538; 2,598; 2,598 (stale) at 3; 30; 300; 1,000 | 0.01 | yes |
| register, compare-and-set: frames | constant | a key has three replicas | 14.8; 20.3; 20.8; 20.6 (stale) at 3; 30; 300; 1,000 | 0.01 | yes |
| register, compare-and-set: bytes | constant | the same | 3,468; 4,738; 4,852; 4,808 (stale) at 3; 30; 300; 1,000 | 0.01 | yes |
| register, compare-and-set that finds another value: frames | constant | a key has three replicas | 12.7; 17.3; 17.7; 18 (stale) at 3; 30; 300; 1,000 | 0.01 | yes |
| map, write until every worker has it: rounds | log (n ÷ 3) | three replicas get it at once; from then on those that have it double | 0.02; 4.6; 8.75; 10.5 (stale) at 3; 30; 300; 1,000 | 0.28 | yes |
| hold, first use until every worker knows the voters: frames | n | every worker asks each of five voters once | 14; 295; 2,995; 9,995 (stale) at 3; 30; 300; 1,000 | 1.01 | yes |
| hold, acquire: frames | n | five voters, and every worker hears once who holds it | 11.5; 51.5; 322; 1,022 (stale) at 3; 30; 300; 1,000 | 0.80 | yes |
| hold, confirm: frames | constant | only the five voters are asked | 4; 9.67; 10; 10 (stale) at 3; 30; 300; 1,000 | 0.01 | yes |
| hold, handover: frames | n | five voters, and every worker hears once who holds it | 9; 68.7; 609; 2,009 (stale) at 3; 30; 300; 1,000 | 0.95 | yes |
| hold, replaced after a crash: rounds until the loss is known | log n | a probe, the wait for others' progress, then gossip | 8.07; 9.45; 14.5; 17 (stale) at 3; 30; 300; 1,000 | 0.18 | yes |
| hold, replaced after a crash: frames but for the announcement | constant | only the hold's voters are asked | 3; 9.12; 9.25; 10 (stale) at 3; 30; 300; 1,000 | 0.01 | yes |
| hold, replaced after a power loss: rounds until the loss is known | log n | a probe, the wait for others' progress, then gossip | 8.25; 9.55; 14.1; 15.9 (stale) at 3; 30; 300; 1,000 | 0.17 | yes |
| hold, replaced after a power loss: frames but for the announcement | constant | only the hold's voters are asked | 3.25; 10.6; 9.75; 10 (stale) at 3; 30; 300; 1,000 | −0.04 | yes |
| hold, replaced by plan: frames but for the announcement | constant | only the hold's voters are asked | 22.5; 40.8; 40.5; 42 (stale) at 3; 30; 300; 1,000 | −0.00 | yes |
| blob, put of 4 KiB: frames | constant | a blob has three replicas | 10.1; 17.6; 17.6; 17.2 (stale) at 3; 30; 300; 1,000 | 0.00 | yes |
| blob, put of 1 MiB: bytes | constant | the same | 2.1 M; 3.15 M; 3.15 M; 3.15 M (stale) at 3; 30; 300; 1,000 | 0.00 | yes |
| a group forms: rumors | constant | a worker announces its own record when it joins, and again only when what it says changes | 2.33; 4.23; 5.76; 20.5 (stale) at 3; 30; 300; 1,000 | 0.13 | **no** |
| a group forms: rounds after whole | log n | the last news of a member reaches every worker in about log n rounds | 2; 8.5; 119; 914 (stale) at 3; 30; 300; 1,000 | 1.15 | **no** |
| a group forms: catch-up pairs/questions per 100 pairs | constant | a worker that catches up asks each other once, and again only after a link to it closed, as an answerer keeps the view its answer named, so a view that changed after is no reason to ask again | 100; 101; 100 at 3; 30; 300 | −0.00 | yes |
| a group forms: catch-up pairs/answers per 100 pairs | constant | one answer to each question, and one push more where the answerer was catching up itself, which the asker cannot tell apart from a stall without the first | 133; 199; 200 at 3; 30; 300 | 0.00 | yes |
| a group forms: catch-up pairs/lists per 100 pairs | log (n ÷ 16) | in a mass join views do not converge while the answers come, so about one answer in each pair names a view the asker fetches, and a fetch takes about log₂(n ÷ 16) + 1 exchanges over a tree that names a range of at most 16 workers whole | 0; 278; 1,113 at 3; 30; 300 | 0.60 | yes |
| a group forms: catch-up pairs/list bytes per pair | n | a fetch names the d workers by which the answerer's view and the asker's list differ, and in a mass join, views in flux, d is about 0.44 n (13 at 30 workers, 131 at 300), nearly all of them workers the answerer has not yet heard of, at about 34 bytes each | 0; 463; 4,329 at 3; 30; 300 | 0.97 | yes |
| a group forms: catch-up/list bytes per worker | n² | a worker that joins with all the others fetches a list once in each of its n pairs, and each names about 0.44 n workers, as views are in flux while the answers come | 0; 12.5 k; 1.29 M at 3; 30; 300 | 2.01 | yes |
| one joins a formed group: lists | log (n ÷ 16) | the workers of a formed group give one digest of each list, which the joiner fetches once if at all; its list differs from the view in a few workers, and reaching them takes an exchange for each level of a tree that names a range of at most 16 workers whole | 0; 0; 2 at 3; 30; 300 | – | yes |
| one joins a formed group: list bytes | log (n ÷ 16) | the workers of a formed group give one digest of each list, which the joiner fetches once if at all; its list differs from the view in a few workers, and reaching them takes an exchange for each level of a tree that names a range of at most 16 workers whole | 0; 0; 243 at 3; 30; 300 | – | yes |
| a group forms: bytes | n log n | every worker learns the record of each other, passed on about log n times; the lists that catch-ups fetch are counted apart | 11.7 k; 174 k; 2.78 M; 21.5 M (stale) at 3; 30; 300; 1,000 | 1.20 | yes |
| effect key, kept, each round: frames | constant | only the worker that wrote it looks after it | 0.39; 0.58; 0.6; 0.6 (stale) at 3; 30; 300; 1,000 | 0.01 | yes |
| idle worker, each round: bytes | log n | news of members, each passed on about log n times | 755; 1,417; 2,454; 5,412 (stale) at 3; 30; 300; 1,000 | 0.24 | yes |
| idle worker, each round: links | log n | links to the workers that it has work with | 2; 29; 299; 999 (stale) at 3; 30; 300; 1,000 | 1.01 | **no** |
| idle worker, hold contested, each round: frames | constant | a worker that waits asks nobody | 2.57; 2.57; 2.52; 2.51 (stale) at 3; 30; 300; 1,000 | −0.01 | yes |
| idle worker, hold contested, each round: bytes | log n | as without a hold | 755; 1,417; 2,455; 5,412 (stale) at 3; 30; 300; 1,000 | 0.24 | yes |
| idle worker, hold contested, each round: frames of the busiest | constant | the holder asks five voters | 2.58; 2.69; 2.71; 2.73 (stale) at 3; 30; 300; 1,000 | 0.00 | yes |
| one worker crashes, all others drop it: rounds | log n | a probe, the wait for others' progress, then gossip | 9; 8; 11; 16; 19 at 3; 5; 30; 300; 1,000 | 0.14 | yes |
| a tenth of the group crashes, all others drop it: rounds | log n | a probe, the wait for others' progress, then gossip | 12; 20; 29 at 30; 300; 1,000 | 0.31 | **no** |
| almost half of the group crashes, all others drop it: rounds | log n | a probe, the wait for others' progress, then gossip | 9; 19; 42; 68 at 5; 30; 300; 1,000 | 0.40 | **no** |

<!-- end -->

Instructions are of one caller. "Log (n ÷ 3)" is log n for what starts at three replicas at once.

Broadcasts of NoXerve go from the sender to each worker, n − 1 calls. Broadcast trees (planned in NoXerve) have a declared growth of log n for their depth and of a constant for the copies each worker forwards; `noxerve-sim` measures 4 and 5 hops and 1.05 and 1.10 copies at [1,000](https://github.com/NoXerve/NoXerve/actions/runs/50420053022) and [5,000](https://github.com/NoXerve/NoXerve/actions/runs/50027170275) workers. It also measures the rounds until all know that a worker left, 5.6 and 6.9, and until the views agree after the last join, 23 and 29.5, at the same sizes. The rounds until each half of a split group drops the other, 82.5 and 121 at 1,000 and 2,000, have no declared growth yet.

### Graphs

Both axes are logarithmic, so a power of n is a straight line, and its slope is the exponent. The dashed line is the declared growth through the cost at 30 workers. A diamond marks a size where the cost breaks a rule [above](#how-ci-decides). Each step is judged from the size before it, so a point can lie above the line without a diamond.

<!-- counted: graphs -->

<p align="center"><img width="440" src="../imgs/growth/choosing-a-worker-for-a-call-without-a-key-instructions.svg" alt="choosing a worker for a call without a key: instructions: 4,870 at 3, 5,017 at 30, 5,173 at 300, 5,356 at 3,000 workers. Declared growth: constant."/> <img width="440" src="../imgs/growth/choosing-a-worker-for-a-call-by-key-its-ranking-not-kept-instructions.svg" alt="choosing a worker for a call by key, its ranking not kept: instructions: 3,662 at 3, 24.3 k at 30, 214 k at 300, 2.09 M at 3,000 workers. Declared growth: n."/></p>

<p align="center"><img width="440" src="../imgs/growth/place-of-3-replicas-instructions.svg" alt="place of 3 replicas: instructions: 2,708 at 3, 20.9 k at 30, 199 k at 300, 1.97 M at 3,000, 6.57 M at 10 k workers. Declared growth: n."/> <img width="440" src="../imgs/growth/call-by-key-frames.svg" alt="call, by key: frames: 2 at 3, 2 at 30, 2 at 300, 2 at 1,000 (stale) workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/call-by-key-bytes.svg" alt="call, by key: bytes: 187 at 3, 186 at 30, 186 at 300, 186 at 1,000 (stale) workers. Declared growth: constant."/> <img width="440" src="../imgs/growth/call-with-an-effect-key-frames.svg" alt="call, with an effect key: frames: 29.4 at 3, 44.3 at 30, 46.3 at 300, 43.9 at 1,000 (stale) workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/call-with-an-effect-key-bytes.svg" alt="call, with an effect key: bytes: 9,402 at 3, 14.3 k at 30, 14.9 k at 300, 15.2 k at 1,000 (stale) workers. Declared growth: constant."/> <img width="440" src="../imgs/growth/register-read-frames.svg" alt="register, read: frames: 4 at 3, 5.85 at 30, 6 at 300, 6 at 1,000 (stale) workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/register-read-bytes.svg" alt="register, read: bytes: 872 at 3, 1,269 at 30, 1,298 at 300, 1,298 at 1,000 (stale) workers. Declared growth: constant."/> <img width="440" src="../imgs/growth/register-write-frames.svg" alt="register, write: frames: 8 at 3, 11.7 at 30, 12 at 300, 12 at 1,000 (stale) workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/register-write-bytes.svg" alt="register, write: bytes: 1,746 at 3, 2,538 at 30, 2,598 at 300, 2,598 at 1,000 (stale) workers. Declared growth: constant."/> <img width="440" src="../imgs/growth/register-compare-and-set-frames.svg" alt="register, compare-and-set: frames: 14.8 at 3, 20.3 at 30, 20.8 at 300, 20.6 at 1,000 (stale) workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/register-compare-and-set-bytes.svg" alt="register, compare-and-set: bytes: 3,468 at 3, 4,738 at 30, 4,852 at 300, 4,808 at 1,000 (stale) workers. Declared growth: constant."/> <img width="440" src="../imgs/growth/register-compare-and-set-that-finds-another-value-frames.svg" alt="register, compare-and-set that finds another value: frames: 12.7 at 3, 17.3 at 30, 17.7 at 300, 18 at 1,000 (stale) workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/map-write-until-every-worker-has-it-rounds.svg" alt="map, write until every worker has it: rounds: 0.02 at 3, 4.6 at 30, 8.75 at 300, 10.5 at 1,000 (stale) workers. Declared growth: log (n ÷ 3)."/> <img width="440" src="../imgs/growth/hold-first-use-until-every-worker-knows-the-voters-frames.svg" alt="hold, first use until every worker knows the voters: frames: 14 at 3, 295 at 30, 2,995 at 300, 9,995 at 1,000 (stale) workers. Declared growth: n."/></p>

<p align="center"><img width="440" src="../imgs/growth/hold-acquire-frames.svg" alt="hold, acquire: frames: 11.5 at 3, 51.5 at 30, 322 at 300, 1,022 at 1,000 (stale) workers. Declared growth: n."/> <img width="440" src="../imgs/growth/hold-confirm-frames.svg" alt="hold, confirm: frames: 4 at 3, 9.67 at 30, 10 at 300, 10 at 1,000 (stale) workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/hold-handover-frames.svg" alt="hold, handover: frames: 9 at 3, 68.7 at 30, 609 at 300, 2,009 at 1,000 (stale) workers. Declared growth: n."/> <img width="440" src="../imgs/growth/hold-replaced-after-a-crash-rounds-until-the-loss-is-known.svg" alt="hold, replaced after a crash: rounds until the loss is known: 8.07 at 3, 9.45 at 30, 14.5 at 300, 17 at 1,000 (stale) workers. Declared growth: log n."/></p>

<p align="center"><img width="440" src="../imgs/growth/hold-replaced-after-a-crash-frames-but-for-the-announcement.svg" alt="hold, replaced after a crash: frames but for the announcement: 3 at 3, 9.12 at 30, 9.25 at 300, 10 at 1,000 (stale) workers. Declared growth: constant."/> <img width="440" src="../imgs/growth/hold-replaced-after-a-power-loss-rounds-until-the-loss-is-known.svg" alt="hold, replaced after a power loss: rounds until the loss is known: 8.25 at 3, 9.55 at 30, 14.1 at 300, 15.9 at 1,000 (stale) workers. Declared growth: log n."/></p>

<p align="center"><img width="440" src="../imgs/growth/hold-replaced-after-a-power-loss-frames-but-for-the-announcement.svg" alt="hold, replaced after a power loss: frames but for the announcement: 3.25 at 3, 10.6 at 30, 9.75 at 300, 10 at 1,000 (stale) workers. Declared growth: constant."/> <img width="440" src="../imgs/growth/hold-replaced-by-plan-frames-but-for-the-announcement.svg" alt="hold, replaced by plan: frames but for the announcement: 22.5 at 3, 40.8 at 30, 40.5 at 300, 42 at 1,000 (stale) workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/blob-put-of-4-kib-frames.svg" alt="blob, put of 4 KiB: frames: 10.1 at 3, 17.6 at 30, 17.6 at 300, 17.2 at 1,000 (stale) workers. Declared growth: constant."/> <img width="440" src="../imgs/growth/blob-put-of-1-mib-bytes.svg" alt="blob, put of 1 MiB: bytes: 2.1 M at 3, 3.15 M at 30, 3.15 M at 300, 3.15 M at 1,000 (stale) workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/a-group-forms-rumors.svg" alt="a group forms: rumors: 2.33 at 3, 4.23 at 30, 5.76 at 300, 20.5 at 1,000 (stale) workers. Declared growth: constant, broken at 300."/> <img width="440" src="../imgs/growth/a-group-forms-rounds-after-whole.svg" alt="a group forms: rounds after whole: 2 at 3, 8.5 at 30, 119 at 300, 914 at 1,000 (stale) workers. Declared growth: log n, broken at 300."/></p>

<p align="center"><img width="440" src="../imgs/growth/a-group-forms-catch-up-pairs-questions-per-100-pairs.svg" alt="a group forms: catch-up pairs/questions per 100 pairs: 100 at 3, 101 at 30, 100 at 300 workers. Declared growth: constant."/> <img width="440" src="../imgs/growth/a-group-forms-catch-up-pairs-answers-per-100-pairs.svg" alt="a group forms: catch-up pairs/answers per 100 pairs: 133 at 3, 199 at 30, 200 at 300 workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/a-group-forms-catch-up-pairs-lists-per-100-pairs.svg" alt="a group forms: catch-up pairs/lists per 100 pairs: 0 at 3, 278 at 30, 1,113 at 300 workers. Declared growth: log (n ÷ 16)."/> <img width="440" src="../imgs/growth/a-group-forms-catch-up-pairs-list-bytes-per-pair.svg" alt="a group forms: catch-up pairs/list bytes per pair: 0 at 3, 463 at 30, 4,329 at 300 workers. Declared growth: n."/></p>

<p align="center"><img width="440" src="../imgs/growth/a-group-forms-catch-up-list-bytes-per-worker.svg" alt="a group forms: catch-up/list bytes per worker: 0 at 3, 12.5 k at 30, 1.29 M at 300 workers. Declared growth: n²."/> <img width="440" src="../imgs/growth/one-joins-a-formed-group-lists.svg" alt="one joins a formed group: lists: 0 at 3, 0 at 30, 2 at 300 workers. Declared growth: log (n ÷ 16)."/></p>

<p align="center"><img width="440" src="../imgs/growth/one-joins-a-formed-group-list-bytes.svg" alt="one joins a formed group: list bytes: 0 at 3, 0 at 30, 243 at 300 workers. Declared growth: log (n ÷ 16)."/> <img width="440" src="../imgs/growth/a-group-forms-bytes.svg" alt="a group forms: bytes: 11.7 k at 3, 174 k at 30, 2.78 M at 300, 21.5 M at 1,000 (stale) workers. Declared growth: n log n."/></p>

<p align="center"><img width="440" src="../imgs/growth/effect-key-kept-each-round-frames.svg" alt="effect key, kept, each round: frames: 0.39 at 3, 0.58 at 30, 0.6 at 300, 0.6 at 1,000 (stale) workers. Declared growth: constant."/> <img width="440" src="../imgs/growth/idle-worker-each-round-bytes.svg" alt="idle worker, each round: bytes: 755 at 3, 1,417 at 30, 2,454 at 300, 5,412 at 1,000 (stale) workers. Declared growth: log n."/></p>

<p align="center"><img width="440" src="../imgs/growth/idle-worker-each-round-links.svg" alt="idle worker, each round: links: 2 at 3, 29 at 30, 299 at 300, 999 at 1,000 (stale) workers. Declared growth: log n, broken at 300."/> <img width="440" src="../imgs/growth/idle-worker-hold-contested-each-round-frames.svg" alt="idle worker, hold contested, each round: frames: 2.57 at 3, 2.57 at 30, 2.52 at 300, 2.51 at 1,000 (stale) workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/idle-worker-hold-contested-each-round-bytes.svg" alt="idle worker, hold contested, each round: bytes: 755 at 3, 1,417 at 30, 2,455 at 300, 5,412 at 1,000 (stale) workers. Declared growth: log n."/> <img width="440" src="../imgs/growth/idle-worker-hold-contested-each-round-frames-of-the-busiest.svg" alt="idle worker, hold contested, each round: frames of the busiest: 2.58 at 3, 2.69 at 30, 2.71 at 300, 2.73 at 1,000 (stale) workers. Declared growth: constant."/></p>

<p align="center"><img width="440" src="../imgs/growth/one-worker-crashes-all-others-drop-it-rounds.svg" alt="one worker crashes, all others drop it: rounds: 9 at 3, 8 at 5, 11 at 30, 16 at 300, 19 at 1,000 workers. Declared growth: log n."/> <img width="440" src="../imgs/growth/a-tenth-of-the-group-crashes-all-others-drop-it-rounds.svg" alt="a tenth of the group crashes, all others drop it: rounds: 12 at 30, 20 at 300, 29 at 1,000 workers. Declared growth: log n, broken at 1,000 and 1,000."/></p>

<p align="center"><img width="440" src="../imgs/growth/almost-half-of-the-group-crashes-all-others-drop-it-rounds.svg" alt="almost half of the group crashes, all others drop it: rounds: 9 at 5, 19 at 30, 42 at 300, 68 at 1,000 workers. Declared growth: log n, broken at 300 and 1,000 and 1,000."/></p>

<!-- end -->

## Limits

<!-- counted: limits -->

| Cost | Limit | Why | Measured, at workers | Holds |
|---|---|---|---|---|
| call, with an effect key: chain | at most 6 | the call, one round trip to claim its key and one to record its outcome | 13.4; 14.1; 14.2; 14.2 (stale) at 3; 30; 300; 1,000 | **not at 3, 30, 300** |
| register, write: syncs at one worker | at most 1 | one sync makes one batch of writes durable | 2; 2; 2; 2 (stale) at 3; 30; 300; 1,000 | **not at 3, 30, 300** |
| register, compare-and-set that finds another value: writes | at most 3 | only the three promises are stored: a round that ends on a value a write quorum holds tells the replicas so, and stores nothing | 3; 3; 3; 3 (stale) at 3; 30; 300; 1,000 | yes |
| map, write until every worker has it: bytes for each byte delivered | at most 2 | a repair sends what is missing and little else | 1.13; 5.86; 6.58; 10.1 (stale) at 3; 30; 300; 1,000 | **not at 30, 300** |
| hold, acquire: syncs at one worker | at most 1 | one sync makes one batch of votes durable | 2; 2; 2; 2 (stale) at 3; 30; 300; 1,000 | **not at 3, 30, 300** |
| hold, replaced after a crash: asked until known/frames | at most 15 up to 4 workers | until the voters know that the holder is lost, the next worker's pre-vote waits at the v voters; as the loss reaches them one at a time, they answer it, a grant round of it may fail at those not yet told, and it withdraws and asks again: at most 5v frames, the next's announcement apart | 2; 4.5; 5.5; 5 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a crash: asked until known/frames | at most 25 from 5 workers | until the voters know that the holder is lost, the next worker's pre-vote waits at the v voters; as the loss reaches them one at a time, they answer it, a grant round of it may fail at those not yet told, and it withdraws and asks again: at most 5v frames, the next's announcement apart | 2; 4.5; 5.5; 5 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a crash: frames once the loss is known | at most 10 up to 4 workers | once the voters know that the holder is lost, each of the v voters answers the next worker's waiting pre-vote, takes its grant and votes, 3v frames, and it withdraws from those that did not vote, at most ⌊v/2⌋: 3v + ⌊v/2⌋, with v = 3 in a group of three and 5 from five workers | 1; 4.62; 3.75; 4 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a crash: frames once the loss is known | at most 17 from 5 workers | once the voters know that the holder is lost, each of the v voters answers the next worker's waiting pre-vote, takes its grant and votes, 3v frames, and it withdraws from those that did not vote, at most ⌊v/2⌋: 3v + ⌊v/2⌋, with v = 3 in a group of three and 5 from five workers | 1; 4.62; 3.75; 4 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a crash: asked until known by one other/frames | at most 9 up to 4 workers | a candidate that ranks after the next makes way at most once as the loss reaches the views: it withdraws from the v voters, releases there the epoch they keep for it, and asks them again, 3v frames; one whose rank changes tells it its new rank only if the last back it took ranked after it | 0; 0; 0; 0 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a crash: asked until known by one other/frames | at most 15 from 5 workers | a candidate that ranks after the next makes way at most once as the loss reaches the views: it withdraws from the v voters, releases there the epoch they keep for it, and asks them again, 3v frames; one whose rank changes tells it its new rank only if the last back it took ranked after it | 0; 0; 0; 0 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a crash: share of runs where another than the next in order got it | at most 0 | every worker computes the same order | 0; 0; 0; 0 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a power loss: asked until known/frames | at most 15 up to 4 workers | until the voters know that the holder is lost, the next worker's pre-vote waits at the v voters; as the loss reaches them one at a time, they answer it, a grant round of it may fail at those not yet told, and it withdraws and asks again: at most 5v frames, the next's announcement apart | 2.38; 6.12; 4.75; 7 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a power loss: asked until known/frames | at most 25 from 5 workers | until the voters know that the holder is lost, the next worker's pre-vote waits at the v voters; as the loss reaches them one at a time, they answer it, a grant round of it may fail at those not yet told, and it withdraws and asks again: at most 5v frames, the next's announcement apart | 2.38; 6.12; 4.75; 7 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a power loss: frames once the loss is known | at most 10 up to 4 workers | once the voters know that the holder is lost, each of the v voters answers the next worker's waiting pre-vote, takes its grant and votes, 3v frames, and it withdraws from those that did not vote, at most ⌊v/2⌋: 3v + ⌊v/2⌋, with v = 3 in a group of three and 5 from five workers | 1; 4.5; 5.25; 3 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a power loss: frames once the loss is known | at most 17 from 5 workers | once the voters know that the holder is lost, each of the v voters answers the next worker's waiting pre-vote, takes its grant and votes, 3v frames, and it withdraws from those that did not vote, at most ⌊v/2⌋: 3v + ⌊v/2⌋, with v = 3 in a group of three and 5 from five workers | 1; 4.5; 5.25; 3 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a power loss: asked until known by one other/frames | at most 9 up to 4 workers | a candidate that ranks after the next makes way at most once as the loss reaches the views: it withdraws from the v voters, releases there the epoch they keep for it, and asks them again, 3v frames; one whose rank changes tells it its new rank only if the last back it took ranked after it | 0; 0; 0; 0 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a power loss: asked until known by one other/frames | at most 15 from 5 workers | a candidate that ranks after the next makes way at most once as the loss reaches the views: it withdraws from the v voters, releases there the epoch they keep for it, and asks them again, 3v frames; one whose rank changes tells it its new rank only if the last back it took ranked after it | 0; 0; 0; 0 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a power loss: share of runs where another than the next in order got it | at most 0 | every worker computes the same order | 0; 0; 0; 0 (stale) at 3; 30; 300; 1,000 | yes |
| hold, replaced after a cut: asked until known/frames | at most 15 up to 4 workers | until the voters know that the holder is lost, the next worker's pre-vote waits at the v voters; as the loss reaches them one at a time, they answer it, a grant round of it may fail at those not yet told, and it withdraws and asks again: at most 5v frames, the next's announcement apart | 1.75; 6.38; 7.25 at 3; 30; 300 | yes |
| hold, replaced after a cut: asked until known/frames | at most 25 from 5 workers | until the voters know that the holder is lost, the next worker's pre-vote waits at the v voters; as the loss reaches them one at a time, they answer it, a grant round of it may fail at those not yet told, and it withdraws and asks again: at most 5v frames, the next's announcement apart | 1.75; 6.38; 7.25 at 3; 30; 300 | yes |
| hold, replaced after a cut: links to voters once back | at most 3 up to 4 workers | back from a cut, a contender links directly to each of its v voters once, so that each sees a path from it; it waits for none of these links: v | 1.5; 3.25; 3 at 3; 30; 300 | yes |
| hold, replaced after a cut: links to voters once back | at most 5 from 5 workers | back from a cut, a contender links directly to each of its v voters once, so that each sees a path from it; it waits for none of these links: v | 1.5; 3.25; 3 at 3; 30; 300 | yes |
| hold, replaced after a cut: rounds in which both believed that they held | at most 0 from 30 workers | the holder stops on membership's word that it reaches too few voters, before the voters can give its hold to another; in a group of three it learns it later than the two others convict it. 1,000: not counted | 0; 0; 0 at 3; 30; 300 | yes |
| hold, replaced by plan: share of runs where another than the next in order got it | at most 0 | every worker computes the same order | 0; 0; 0; 0 (stale) at 3; 30; 300; 1,000 | yes |
| blob, put of 4 KiB: frames | at most 12 | each of three replicas is pinned, says so, asks once for the item and gets it | 10.1; 17.6; 17.6; 17.2 (stale) at 3; 30; 300; 1,000 | **not at 30, 300** |
| a group forms: catch-up pairs/questions per 100 pairs | at most 102 | a worker that catches up asks each other once, and again only after a link to it closed, as an answerer keeps the view its answer named, so a view that changed after is no reason to ask again | 100; 101; 100 at 3; 30; 300 | yes |
| a group forms: catch-up pairs/answers per 100 pairs | at most 201 | one answer to each question, and one push more where the answerer was catching up itself, which the asker cannot tell apart from a stall without the first | 133; 199; 200 at 3; 30; 300 | yes |
| one joins a formed group: catch-up pairs/questions per 100 pairs | at most 100 | the joiner asks each worker once | 100; 100; 100 at 3; 30; 300 | yes |
| one joins a formed group: catch-up pairs/answers per 100 pairs | at most 100 | every worker of a formed group answers in full, so none pushes | 100; 100; 100 at 3; 30; 300 | yes |
| idle worker, each round: frames | at most 4 | one probe, one answer, half a digest, and at most one link opening in a round | 2.57; 2.57; 2.52; 2.51 (stale) at 3; 30; 300; 1,000 | yes |
| idle worker, each round: kinds/link.hello/frames | at most 1 | links are bounded, so a probe may go to a worker it has no link to: at most one link opens in a round | – | not measured yet |
| idle worker, each round: frames, busiest ÷ mean | at most 2 | no worker has a special part | 1.01; 1.05; 1.09; 1.09 (stale) at 3; 30; 300; 1,000 | yes |
| idle worker, each round: bytes, busiest ÷ mean | at most 2 | the same | 1.03; 1.4; 2.45; 2.75 (stale) at 3; 30; 300; 1,000 | **not at 300** |
| idle worker, hold contested, each round: frames, busiest ÷ mean | at most 2 | the holder does little more than the others | 1.01; 1.05; 1.08; 1.09 (stale) at 3; 30; 300; 1,000 | yes |
| idle worker, hold contested, each round: bytes, busiest ÷ mean | at most 2 | the same | 1.03; 1.33; 2.45; 2.75 (stale) at 3; 30; 300; 1,000 | **not at 300** |

<!-- end -->

Two more limits have no measurement yet: after a crash, no call fails that another worker could answer, and no keyed operation fails where a majority of the key's replicas lives.

## What breaks its promise today

<!-- counted: excesses -->

| What has to change | Promises it breaks today |
|---|---|
| a message has room for 16 updates, so the news of many crashes waits in line | a tenth of the group crashes, all others drop it: rounds: 12; 20; 29 at 30; 300; 1,000, declared log n<br>almost half of the group crashes, all others drop it: rounds: 9; 19; 42; 68 at 5; 30; 300; 1,000, declared log n |
| a repair of a `map` sends every entry of a bucket that differs, with a digest of all buckets | map, write until every worker has it: bytes for each byte delivered: 1.13; 5.86; 6.58; 10.1 (stale) at 3; 30; 300; 1,000, declared at most 2; mostly map.repair 76%, map.delta 24% |
| a replica asks the other replicas for a blob's items as well as the writer, and each that has none yet answers that it misses them | blob, put of 4 KiB: frames: 10.1; 17.6; 17.6; 17.2 (stale) at 3; 30; 300; 1,000, declared at most 12; mostly blob.item 86%, blob.pin 5% |
| a worker announces a new record of itself each time a new link ranks above one of the workers that it lists as links to it | a group forms: rumors: 2.33; 4.23; 5.76; 20.5 (stale) at 3; 30; 300; 1,000, declared constant<br>a group forms: rounds after whole: 2; 8.5; 119; 914 (stale) at 3; 30; 300; 1,000, declared log n |
| a worker links to every other, and closes no link | idle worker, each round: links: 2; 29; 299; 999 (stale) at 3; 30; 300; 1,000, declared log n |
| each change of an effect record reads its slot first, then writes it with a compare-and-set | call, with an effect key: chain: 13.4; 14.1; 14.2; 14.2 (stale) at 3; 30; 300; 1,000, declared at most 6 |
| each write is a file of its own, synced with its directory | register, write: syncs at one worker: 2; 2; 2; 2 (stale) at 3; 30; 300; 1,000, declared at most 1<br>hold, acquire: syncs at one worker: 2; 2; 2; 2 (stale) at 3; 30; 300; 1,000, declared at most 1 |
| workers exchange whole member lists | idle worker, each round: bytes, busiest ÷ mean: 1.03; 1.4; 2.45; 2.75 (stale) at 3; 30; 300; 1,000, declared at most 2<br>idle worker, hold contested, each round: bytes, busiest ÷ mean: 1.03; 1.33; 2.45; 2.75 (stale) at 3; 30; 300; 1,000, declared at most 2 |

<!-- end -->

The scale checks of `noxerve-sim` keep two more known excesses, with one worker in eight starved and nobody joining (`--only joins`; at 3,000 workers each night, `--only joins-starved --seed 201`):

| What has to change | Promises it breaks today |
|---|---|
| a refutation goes ahead of failure news only where an accusation was heard, so its relays to workers that heard none pass it on as plain news, and it reaches the last of the workers that suspected the incarnation it answers by chance | of the workers that keep up and suspected an incarnation, those that hold its refutation 16 rounds after it was made: 100%; 99%; 70% at 300; 1,000; 3,000. Workers declared dead while they ran, in 200 rounds: 0; 0 to 1; 2 to 10 at 300; 1,000; 3,000, held below 15 at 3,000 as a regression guard |
| each worker passes on only so much per round, and a starved suspect's own backlog delays its refutation by about 20 rounds | a crash, all others drop it: 49 rounds at 3,000, over the calm bound of 42, held to 63 |

## Balance as a curve

The ratio of the busiest worker to the mean has a declared growth too, and the busiest worker's amount is listed next to it. From the same runs:

| What | Declared | Busiest ÷ mean | Busiest worker's amount |
|---|---|---|---|
| Keyed calls under skewed keys, with bounded loads | constant, at most 1.25 | 1.25 and 1.25 at 1,000 and 5,000 workers | 5 calls at 4 for each worker |
| The same without bounded loads, for comparison | – | 116 and 454 | 462 and 1,815 calls |
| Calls without a key, two choices | ln ln n | 1.25 and 1.38 | 10 and 11 calls at 8 for each worker |
| Copies forwarded in broadcast trees | constant, at most 1.2 | 1.08 and 1.10 | – |
| Replicas on a node | falls as keys for each node grow | 1.21 at 300 for each node, 1.70 at 30 | 363 and 51 replicas |
| Traffic of whole workers | constant, at most 2 | [above](#limits) | [above](#what-an-idle-worker-costs) |

Replicas spread by chance, so their ratio depends on how many there are for each node and hardly on how many nodes there are. A group with few keys is always uneven.

## Trade-offs

Some things are **never traded**: no acknowledged write is lost while a majority of its replicas keeps its state, each epoch has one holder, and every link proves who its peer is. They are conditions that every setting meets.

For the rest, improving one cost can worsen another. These are the pairs, the setting that moves each, and where it stands.

| Better | Against | Setting today | Where it stands |
|---|---|---|---|
| A crash is noticed sooner | wrong verdicts, probe traffic | 1 probe in a round, 3 helpers, 3 confirmations, a wait of 4 × max(1, log₁₀ n) rounds | 21 rounds at 1,000 workers; no wrong verdict at 10% loss; 2.05 messages in a round |
| News reaches everybody sooner | bytes | each worker passes an update on at most 4 × ⌈log₁₀(n + 1)⌉ times, 16 updates in a message, full lists every 30 rounds or more | a leaving worker is known after 5.6 rounds at 1,000 |
| A distant cluster's failure is noticed sooner | traffic between clusters | a quarter of the probes crosses clusters | 21% of messages cross instead of 67%; a failed cluster is dropped after 59 rounds instead of 47.5 |
| More copies survive more failures | bytes, syncs and disk for each write | `replicas`, 3 by default | one lost worker of three is survived; what a write costs is [above](#what-an-operation-costs) |
| Calls for a key stay on one worker | even load | at most 1.25 times the mean load | 65% of calls leave their key's first worker in the skewed load above, 6.2% with even keys |
| Fewer keys move | even load | none: placement by rendezvous hashing | 16.7% of replicas move when a tenth of the nodes is replaced; the least possible is 10% |
| A broadcast arrives sooner | copies each worker sends | 8 children in a tree | tree: 99% have it after 2.7 rounds and the sender sends 8 copies; direct: 5.3 rounds and 999 copies |
| A copied `map` is up to date sooner | idle traffic | digests with one random worker every 2 seconds | [half a frame in a round](#what-an-idle-worker-costs), and the rounds until every worker has a write [above](#declared-growths) |
| First call without a wait | memory and keep-alives of open links | none: no link is ever closed | a [known excess](#what-breaks-its-promise-today): every worker ends up with a link to every other |
| One sync for many writes | latency of the first of them | writes are not batched | not measured yet |

**The method.** Sweep one setting, measure both costs at each size, and keep only the values that no other value beats on both: the Pareto front. A setting is chosen on that front. A design that is beaten on both sides is waste to remove, not a trade-off; direct broadcast to 1,000 workers is an example. There is no total score, because it would hide what was given up.

**Who chooses.** NoXerve does, from what it knows, such as the size of the group, so the code of a service stays the same at every size. A service declares only what matters to it: the kind of its state, how many replicas it keeps, and the deadline of each call. Today's Rust code still lets a program set some of NoXerve's settings (`loads`, `relay_limits`, the options of `hold_with`); their defaults are chosen so that no program needs them, and they are in the [hardening list](security.md#principles-not-yet-enforced) until NoXerve chooses them itself.

## What is not measured yet

In the order in which they tell most about a running service:

1. **Operations other than calls that fail or wait after a crash**, and the rounds and bytes until full redundancy is back.
2. **Waste under contention** on one key, in rounds.
3. **Memory for each worker, link, member and key**, and allocations for each operation.
4. **Growth in keys, replicas and bytes**, and whole workers beyond 1,000: the simulated world needs more memory there than a CI machine has. `noxerve-sim` runs 5,000 workers, but without real member records. In NoXerve the member list travels in one frame of 1 MiB, so a group stops admitting workers at about 2,200 with short records ([hardening list](security.md#links-and-the-wire)).
5. **Latency and throughput under an open load**, cold start, speed-up from 1 to 30 workers, and COST, on a machine of their own with a clock. Which machine is not decided; nothing that can be counted waits for it.
6. **`noxerve-sim` below 10 workers** for every scenario. Today only the scenarios `crashes` and `joins` run 3 and 5.
7. **Many workers of many services in one host program** ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)). Each worker keeps its own group's membership, links and replication, as today, so the frames of a node each round stay those of its workers; what falls is memory, since the workers share NoXerve's compiled code through the code cache, and the package store and the node's folders, instead of each process carrying a whole NoXerve. NoXerve's logic as WebAssembly is expected to take 1.1 to 1.6 times the instructions of today's compiled code, since it is branches and maps rather than arithmetic. These are estimates for the design; the rows above with the status "Not measured yet" are what will replace them.

## References

- B. F. Cooper, A. Silberstein, E. Tam, R. Ramakrishnan, R. Sears. [Benchmarking cloud serving systems with YCSB](https://courses.cs.duke.edu/fall13/cps296.4/838-CloudPapers/ycsb.pdf). SoCC 2010.
- J. Dean, L. A. Barroso. [The tail at scale](https://www.barroso.org/publications/TheTailAtScale.pdf). CACM 56(2), 2013.
- F. McSherry, M. Isard, D. G. Murray. [Scalability! But at what COST?](https://files.usenix.org/s3fs-public/cdn/hotos15-paper-mcsherry.pdf) HotOS 2015.
- N. J. Gunther. [A general theory of computational scalability based on rational functions](https://arxiv.org/abs/0808.1431). 2008.
- S. F. Goldsmith, A. S. Aiken, D. S. Wilkerson. [Measuring empirical computational complexity](https://doi.org/10.1145/1287624.1287681). ESEC/FSE 2007.
- A. Das, I. Gupta, A. Motivala. [SWIM: scalable weakly-consistent infection-style process group membership protocol](https://www.cs.cornell.edu/projects/Quicksilver/public_pdfs/SWIM.pdf). DSN 2002.
- M. Athanassoulis, M. S. Kester, L. M. Maas, R. Stoica, S. Idreos, A. Ailamaki, M. Callaghan. [Designing access methods: the RUM conjecture](https://openproceedings.org/2016/conf/edbt/paper-12.pdf). EDBT 2016.
