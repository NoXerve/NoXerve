<p align="center">
  <!-- Width only: with both width and height, GitHub paints a grey placeholder box behind the transparent logo. -->
  <img width="250" src="imgs/NoXerveDark.png" alt="NoXerve"/>
</p>

<p align="center"><b>NoXerve: self-organizing services on clusters of any size.</b><br/>
Write a service once, in any language. Ship it as one self-contained package. Its workers find each other, place themselves and recover without a control plane.</p>

<p align="center"><i>A self-organizing chimera of services: each service is an organ with its own WebAssembly DNA, its workers are cells that specialize by where they are, and they signal each other directly, with none of them in charge.</i></p>

<p align="center"><b>Fully distributed</b> · <b>Zero center</b> · <b>Zero time</b> · <b>No planned downtime</b></p>

<p align="center">
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/ci.yml?query=branch%3Amaster"><img src="https://github.com/NoXerve/NoXerve/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"/></a>
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/fuzz.yml?query=branch%3Amaster"><img src="https://github.com/NoXerve/NoXerve/actions/workflows/fuzz.yml/badge.svg?branch=master" alt="Fuzz"/></a>
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/protocol.yml?query=branch%3Amaster"><img src="https://github.com/NoXerve/NoXerve/actions/workflows/protocol.yml/badge.svg?branch=master" alt="Protocol checks"/></a>
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/ci.yml?query=branch%3Amaster+event%3Apush"><img src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FNoXerve%2FNoXerve%2Fbadge-data%2Fcoverage.json" alt="Coverage"/></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="License: Apache-2.0"/></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/MSRV-1.97-blue?logo=rust" alt="Minimum supported Rust: 1.97"/></a>
</p>

---

> **Status: in progress.** The protocol (version 0, draft) and the runtime library work and are tested on Linux, macOS and Windows: placement, gossip membership, admission and joining, calls routed by key, callables lent across processes, replicated `map` and `register` state, content-addressed blobs replicated in checked chunks, fenced holds held by a majority of voters with their state stored on disk, signed `.nox` packages with revocation lists, and links over QUIC with mutual TLS and Unix sockets. A program embeds the library to run a worker with its own functions, or to host a WebAssembly component. A program on the same node, such as one in Python with the client library in [`clients/python`](clients/python), calls a worker over its Unix socket and has a hold through it; the worker learns who the program is from the kernel. A host can grant a WebAssembly service kernel mode, in which it describes and calls any service of its root cluster by name and calls the root cluster's service manager. Zero time is being finished: holds are fenced by epoch and membership counts rounds, with no clock; blob collection still waits a grace period counted in ticks, and moves to counters next. The shared-memory link follows. See [docs/roadmap.md](docs/roadmap.md).

## Declarative services, with placement transparency

A service declares what it is, and never how to run it. The runtime library decides the rest and hides it from the service:

| The service declares | The runtime library decides, and the service never sees |
|---|---|
| the interfaces it exports and imports | which worker answers each call, by key and by load, and whether that worker is local or remote |
| the state it keeps, and the kind of each part | where the copies of that state live |
| what a node must offer to run it (`[needs]`) | which nodes exist, and how they are configured |
| how far it may scale (`[workers] min` and `max`) | how many workers run, on which nodes, and when they start, stop or move |

No interface lets a service name a node, a worker, an address, a number of workers per node or a moment to act. Failure is not hidden: every call has a deadline, and returns a result or fails by then.

The contract has two sides. The service follows the [service rules](docs/updates.md#the-rules-every-service-follows). In return, the runtime library guarantees that the service behaves the same wherever its workers run, and keeps it available and elastic while enough nodes that meet its needs are up and connected. This is NoXerve's first [design principle](docs/README.md#design-principles); its full contract is in [docs/contract.md](docs/contract.md).

**Enforced by:** the WIT, whose user world has no function that takes a worker or a node (`the_user_world_names_no_worker`); the SDK, which has no call to a named worker, no placement query and no handover to a named worker, and sends no call without a deadline, each checked by a compile-fail test (`call_a_worker`, `place_a_key`, `hand_a_hold_to_a_worker`, `call_without_deadline`); and the runtime library, which ends every call by its deadline. Each design principle names its enforcer, and what none keeps true yet is in the [hardening list](docs/security.md#hardening-list).

## Parallel by default, coordinated only where correctness requires it

Every operation a service writes states the laws it obeys, and each law lets the runtime library do one thing without changing any result:

| The service declares | The runtime library may then, with the same results |
|---|---|
| a function is `read-only` or `idempotent` | retry it on another worker, or send a second copy when the first is slow |
| a function is `once` and names an effect key | retry it, because the effect is taken once per key |
| a combiner is associative and has an identity | split the work anywhere, combine the parts in any grouping, and batch |
| the combiner is also commutative | combine the parts in whatever order they arrive |
| state whose updates merge | apply each update on any copy, in any order, any number of times, with no agreement |

Parts of a call may always run one after another or at once, on any worker. The runtime library takes these freedoms by default. It coordinates, by waiting for or agreeing with other workers, only where the declared laws cannot keep a result or a declared invariant correct, and then in the weakest form of the [coordination ladder](docs/zero-center.md#the-coordination-ladder) that is correct.

Every exported function declares its law in the manifest, and packing refuses one that does not; the callee's law alone decides whether a call may be sent again. The Rust SDK refuses, at compile time, code that relies on a law it was not given: a call without a deadline, a retry of a `once` function without an effect key, a reduction over parts in arrival order with a combiner not declared commutative, a read-modify-write on state that merges. Streams and running the parts of a call at once are planned. Parallel work is never free: work that waits for every part runs at the pace of the slowest, so every wait says how many answers it needs and by when. This is NoXerve's second [design principle](docs/README.md#design-principles); the laws are in [docs/foundations.md](docs/foundations.md), and the building blocks that use them in [docs/primitives.md](docs/primitives.md).

**Enforced by:** `service!` and `cargo noxerve pack`, which refuse a function without a law; the SDK's compile-fail tests, one for each refusal above; the law tests of every runtime primitive; and, for repetition, the runtime library's own law tests and the laws of effect keys. Restraint for every reordering and regrouping is not yet enforced ([hardening list](docs/security.md#hardening-list)).

## What it is

NoXerve is two things, and nothing that runs by itself:

- **A protocol** ([docs/protocol.md](docs/protocol.md), [WIT](wit/noxerve.wit), [test vectors](spec/vectors/README.md)): how the workers of a service find each other, admit and join each other, divide work by deterministic placement, call each other, lend each other callables and replicate their state, with no center.
- **A runtime library** (`noxerve-runtime`, Rust): a program embeds it to become a **worker** of a service, answering calls with its own Rust functions or by hosting the service's WebAssembly component, or to become a **client** of a service.

NoXerve ships no daemon and no command. Every program belongs to a service built on it:

- A **service manager** runs services on a set of nodes (machines). NoxSystem is one: its daemon `noxsysd` is started by the operating system on each node, embeds the runtime library and hosts the workers it places there; its command `noxsys` is a client.
- A **shell** lets people call any service. NoxShell's `noxshell` is a client built on the runtime library.
- Any program can itself be a worker of its own service.

The rest follows from the protocol:

- A **service** is code that a group of **workers** runs, each in its own process with its own peer key and links. It ships as a `.nox` package (a WebAssembly component plus a manifest that declares its interfaces, its state and what it needs from a node) or is built into a program that embeds the runtime library.
- Workers of one service form a **group**: a newcomer joins through any worker, whose program decides admission. Gossip membership keeps each worker's **view**, and placement computes from it which worker handles each key, taking node profiles (capacity, cluster, features such as a GPU) into account.
- **NoxDataType** values carry callable handles (object capabilities) that stay valid across processes and nodes.
- Things that cannot be distributed, such as a GPU, a disk or a device, are wrapped in per-node services that others call like any service.
- A host can run trusted WebAssembly services in **kernel mode**: it links the kernel interfaces only into them, `dynamic` to describe and call any service by name and `manage` to manage the deployment through its service manager (more, such as starting processes, are planned). The package asks for it; the host program grants it. They are still ordinary distributed packages.

Hosted services are WebAssembly components. The contract between a service and its host is a [WIT](wit/noxerve.wit) interface, so a service can be written in Rust, Go, Python, JavaScript, C#, C or anything else that compiles to a WASI component.

No node, process or committee is special. Nothing is provisioned as a scheduler, registry, broker or master. Every worker computes the same placement from shared inputs, and agreement uses the weakest form that is correct: computed, coordination-free (CRDTs), leaderless quorum, or leaderless consensus. See [docs/zero-center.md](docs/zero-center.md).

## How it fits together

<p align="center">
  <!-- Width only, so GitHub adds no placeholder box. -->
  <img width="1000" src="imgs/how-it-fits.svg" alt="Three nodes (machines) run services X and Y. Each service runs as many workers, each its own process that embeds the NoXerve runtime library; a stack is several workers of one service on one node. Workers talk peer-to-peer: shared memory on the same node, QUIC with mutual TLS between nodes."/>
</p>

A service scales by its workers: each stack in the graph is several workers of one service on one node, and every service has workers on more than one node, so losing a node loses no service. Every worker of a service is alike, and calls to the service go to whichever worker placement picks.

Each node is a machine. Each worker on it is one process: the worker's code on top of the runtime library that its program embeds, with its own peer ID and links. A crash takes down one worker only. Workers of a service talk to each other directly, over whatever link they share: a Unix socket (later shared memory) on the same node, QUIC between nodes. No node is special: there is no scheduler, registry, broker or master.

Embedding the runtime library, as a worker with one function:

```rust
use noxerve_runtime::{Functions, Reply, SharedSecret, Worker};

let secret = SharedSecret::new(std::fs::read("echo.secret")?)?; // 16 random bytes or more
let worker = Worker::builder("org.example.echo")
    .key_file("echo.key")
    .listen("quic://0.0.0.0:43100")
    .advertise("quic://192.168.1.11:43100") // the address the others dial
    .join("quic://192.168.1.10:43100")    // any worker; leave out to start a group
    .admit_shared_secret(secret)          // peers prove the secret; it never crosses a link
    .functions(Functions::new().add("echo.say", |req| async move {
        Ok(Reply::new(req.arg(0)?.clone()))
    }))
    .start()
    .await?;
```

A hold grants epochs, each to one worker that acts for the group under it. Each grant names a newer epoch and carries the certificate of its grant, the signed votes of a majority of the voters, which the worker sends with its effects, so that a sink refuses a former holder's and any epoch nobody granted:

```rust
let worker = Worker::builder("org.example.jobs")
    .admit(admit)                         // the program's admission decision, as above
    .data_dir("jobs-data")                // where this worker's hold voter keeps its state
    .hold("scheduler")
    .start()
    .await?;
let hold = worker.hold("scheduler")?;
hold.acquire().await?;                   // waits until this worker has the hold
while let Some(epoch) = hold.held() {    // `None` once it learns of a newer epoch
    run_one_job(epoch, hold.certificate()).await?;   // a sink checks it with `Fence`
}
```

A hold scoped to a node (`HoldOptions::new().scope(Scope::Machine)`), on which the workers of that node vote, can be lent to programs on the node (`.lend("scheduler")`, with a `unix://` listen address). From Python, with [`clients/python`](clients/python):

```python
from noxerve import Client

c = Client.connect_unix("/run/jobs/worker.sock", key_file="me.key")
print(c.call("org.example.jobs", "jobs.whoami"))   # the worker knows this process's uid and pid from the kernel
with c.hold("scheduler") as hold:              # waits until granted
    while hold.held():                           # asks the worker; False once the hold is lost
        run_one_job(hold.token, hold.certificate)
```

The worker releases the hold as soon as the program's connection closes, so a killed program frees it at once, and when the program stops asking for a number of the worker's rounds.

See [docs/architecture.md](docs/architecture.md#the-runtime-library) for the whole API, and [`examples/`](examples) for complete programs.

## What NoXerve does not build

Each of these is left out on purpose; [docs/decisions.md](docs/decisions.md#what-noxerve-does-not-build) gives the reason for each and what keeps it out.

- **No daemon, no command, no process of its own.** Every program belongs to a service built on NoXerve.
- **No central coordinator.** No scheduler, registry, broker, master or designated entry point, and no leader that correctness needs.
- **No rule decided by time.** No timeout, grace period, expiry date or authority bounded by a clock decides correctness; counters do.
- **No state machine or simulation framework.** The runtime library's state machines implement its own `Machine` trait, whose laws are tested, and one seed replays a run.
- **No files service.** Replicated files are a service primitive built from `log` and `blob` (planned).
- **No assumption that any service is installed,** not even a service manager.
- **No way to name a node or a worker** in a service.

## Repository layout

```text
wit/noxerve.wit           the contract between a hosted service and its host (WIT)
spec/vectors/             test vectors for the protocol
crates/
  noxerve-runtime         the runtime library: workers (embedded or hosted), clients, admission, routing, state
  noxerve-net             links: peer keys and IDs, QUIC with mutual TLS, Unix sockets, shared memory
  noxerve-machine         the state machine trait of the runtime library and its laws: determinism, and the state is the whole state
  noxerve-membership      leaderless gossip membership counted in rounds and heartbeats, sans-IO
  noxerve-credential      caller credentials: issue, attenuate, check offline (Biscuit)
  noxerve-placement       rendezvous placement, views, node profiles and needs, choosing by load
  noxerve-replication     the coordination ladder: map (CRDT), log, blob, register (ABD), hold, stamps and quorums; queries labelled monotone or linear
  noxerve-datatype        values that carry callable handles (CBOR + handle table)
  noxerve-pkg             .nox packages: manifest, pack, inspect, unpack, signatures
  noxerve-sdk             the Rust SDK hosted services use (`noxerve::service!`; see docs/sdk.md)
  noxerve-sim             scale simulations, deterministic by seed: placement, balance, fan-out, relays, membership and failure detection under stress
  noxerve-bench           benchmarks of the hot paths, counted in instructions and held to a committed baseline
  cargo-noxerve           `cargo noxerve`: build tools for service authors (pack, inspect, place)
clients/
  python                  the client library for Python: calls and holds through a worker on the same node
examples/
  hello                   a hosted service written with the SDK
  pair                    a worker written in Rust; run it twice and the two pair
  hold                   workers that contend for a hold; kill the holder and another takes over
  local                   workers that programs on their node call and have a hold through, over Unix sockets
  host-wasm               a minimal host that runs one worker of a package
  challenges              classic distributed-systems problems, each solved with the runtime library and tested under crashes and partitions
docs/                     design documentation
```

## Quick start

Requires Rust 1.97 or later. The programs below are examples, not tools for running services: a service manager such as NoxSystem does that.

```sh
cargo test --workspace                       # every test, the examples' end-to-end tests included
cargo install --path crates/cargo-noxerve    # adds `cargo noxerve`
```

| Example | What it shows | Checked by |
|---|---|---|
| [`pair`](examples/pair) | two workers admit each other by a shared secret, call each other, lend a callable, and share a map and a register | [`tests`](examples/pair/tests) |
| [`hold`](examples/hold) | three workers contend for one hold; kill the holder and another takes it under a newer epoch | [`tests`](examples/hold/tests) |
| [`host-wasm`](examples/host-wasm) | three hosts run a WebAssembly service from its `.nox` package; a killed worker leaves every view and the rest keep serving | [`tests`](examples/host-wasm/tests) |
| [`local`](examples/local) | programs on a node call a worker and have a hold through it, over a Unix socket | [`test_local.py`](clients/python/tests/test_local.py) |
| [`challenges`](examples/challenges) | fifteen classic problems, from leader election and a linearizable store to sagas and rate limits, each kept under crashes, restarts and partitions | [`tests`](examples/challenges/tests) |

Each example's README has the full commands and output.

### Two workers

```sh
cargo run -p noxerve-example-pair -- --name ada --secret s3cret --listen quic://127.0.0.1:43100
cargo run -p noxerve-example-pair -- --name bob --secret s3cret --listen quic://127.0.0.1:43101 --join quic://127.0.0.1:43100
```

```console
ada: admit worker 4091227829607175728
ada: call 4091227829607175728 pair.hello: hello ada, from bob
ada: map notes[bob] = "bob was here"
ada: register topic = "set by ada"
```

A third worker with another secret is refused: `refused the join (denied): wrong secret`.

### A WebAssembly service on three hosts

```sh
make example        # builds the component and packs dist/org.noxerve.example.hello-0.1.0.nox
cargo run -p noxerve-example-host-wasm -- dist/org.noxerve.example.hello-0.1.0.nox --data h1 --listen quic://127.0.0.1:43200
cargo run -p noxerve-example-host-wasm -- dist/org.noxerve.example.hello-0.1.0.nox --data h2 --join quic://127.0.0.1:43200
cargo run -p noxerve-example-host-wasm -- dist/org.noxerve.example.hello-0.1.0.nox --data h3 --join quic://127.0.0.1:43200
```

```console
event: 3 worker(s) in view
event: failed 9076053794273897316      # after the third host is killed
event: 2 worker(s) in view
```

`cargo noxerve place` shows which workers placement picks for a key:

```console
$ cargo noxerve place bob --service org.noxerve.example.hello -w 4919038813703210518,8130669781134969928,9076053794273897316 -k 2
[9076053794273897316, 8130669781134969928]
```

### A service manifest

A minimal `manifest.toml` for a hosted service:

```toml
[service]
id = "org.example.hello"
name = "Hello"
version = "0.1.0"

world = "example:hello/service@0.1.0"

[interfaces]            # the API, declared; `cargo noxerve pack` checks it against the component
exports = ["example:hello/greet@0.1.0"]
imports = []            # other services' interfaces it may call

[state.visitors]        # replicated state, opened in code by name
kind = "map"            # coordination-free: last writer wins per key

[needs]                 # what a node must offer to run a worker
at-least = { ram-mb = 512 }

[workers]
min = 2
replicas = 3
```

## Documentation

Start with [docs/README.md](docs/README.md). Highlights:

- [Concepts](docs/concepts.md): every term, in one meaning: protocol, runtime library, node, worker, host, client, service manager, group, view, admission
- [Architecture](docs/architecture.md): the protocol and the runtime library, workers and hosts, joining, and how a call travels
- [Protocol](docs/protocol.md): the bytes on the wire, version 0 (draft)
- [Zero center](docs/zero-center.md): no special node, and the coordination ladder
- [Service primitives](docs/primitives.md): the building blocks services are written with, the laws each asks for, and the patterns composed from them
- [Foundations](docs/foundations.md): the runtime primitives, their laws and tests, when coordination is needed, and what parallelism costs
- [Placement and membership](docs/placement.md): who does what, computed from shared inputs and node profiles
- [Replication](docs/replication.md): state kinds, from CRDTs to leaderless quorums
- [Platform](docs/platform.md): what the runtime library needs from a node, and link drivers
- [NoxDataType](docs/datatype.md): passing functions between processes, nodes and languages
- [Availability and updates](docs/updates.md): no planned downtime; majority cutover; the rules services follow
- [Packages](docs/packages.md): the `.nox` format, the manifest, signatures and `cargo noxerve`
- [Decisions](docs/decisions.md): the checklist every design decision answers, and what NoXerve does not build
- [Runbook](docs/runbook.md): operating a group through joins, lost workers, partitions and amnesia

## License

Apache License 2.0. See [LICENSE](LICENSE).
