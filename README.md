<p align="center">
  <!-- Width only: with both width and height, GitHub paints a grey placeholder box behind the transparent logo. -->
  <img width="250" src="imgs/NoXerveDark.png" alt="NoXerve"/>
</p>

<p align="center"><b>NoXerve: a self-organizing service system for clusters of any size.</b><br/>
Write a service once, in any language. Ship it as one self-contained package. Its workers find each other, place themselves and recover without a control plane.</p>

<p align="center"><b>Fully distributed</b> · <b>Zero center</b> · <b>Zero time</b> · <b>No planned downtime</b><br/>
<sub><a href="docs/concepts.md#what-the-properties-mean">What each property guarantees, and when</a></sub></p>

<p align="center">
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/ci.yml?query=branch%3Amaster"><img src="https://github.com/NoXerve/NoXerve/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"/></a>
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/fuzz.yml?query=branch%3Amaster"><img src="https://github.com/NoXerve/NoXerve/actions/workflows/fuzz.yml/badge.svg?branch=master" alt="Fuzz"/></a>
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/protocol.yml?query=branch%3Amaster"><img src="https://github.com/NoXerve/NoXerve/actions/workflows/protocol.yml/badge.svg?branch=master" alt="Protocol checks"/></a>
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/ci.yml?query=branch%3Amaster+event%3Apush"><img src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FNoXerve%2FNoXerve%2Fbadge-data%2Fcoverage.json" alt="Coverage"/></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="License: Apache-2.0"/></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/MSRV-1.97-blue?logo=rust" alt="Minimum supported Rust: 1.97"/></a>
</p>

---

> **Status: in progress.** The protocol (version 0, draft) and the runtime library work and are tested on Linux, macOS and Windows: placement, gossip membership, admission and joining, calls routed by key, callables lent across processes, replicated `map` and `register` state, content-addressed blobs replicated in checked chunks, fenced leases held by a majority of voters with their state stored on disk, signed `.nox` packages with revocation lists, and links over QUIC with mutual TLS and Unix sockets. A program embeds the library as a native worker or to host a WebAssembly component. A program on the same node, such as one in Python with the client library in [`clients/python`](clients/python), calls a worker over its Unix socket and holds a lease through it; the worker learns who the program is from the kernel. A host can grant a WebAssembly service kernel mode, in which it describes and calls any service of its deployment by name and calls the deployment's service manager. Zero time is being finished: leases, membership and blob collection still read local timers, and move to counters next. The shared-memory link follows. See [docs/roadmap.md](docs/roadmap.md).

## Declarative services, with placement transparency

A service declares what it is, and never how to run it. The runtime library decides the rest and hides it from the service:

| The service declares | The runtime library decides, and the service never sees |
|---|---|
| the interfaces it exports and imports | which worker answers each call, by key and by load, and whether that worker is local or remote |
| the state it keeps, and the kind of each part | where the copies of that state live |
| what a node must offer to run it (`[needs]`) | which nodes exist, and how they are configured |
| how far it may scale (`[workers] min` and `max`) | how many workers run, on which nodes, and when they start, stop or move |

No interface lets a service name a node, an address, a number of workers per node or a moment to act. Failure is not hidden: every call has a deadline, and returns a result or fails by then.

The contract has two sides. The service follows the [service rules](docs/updates.md#the-rules-every-service-follows). In return, the runtime library guarantees that the service behaves the same wherever its workers run, and keeps it available and elastic while enough nodes that meet its needs are up and connected. This is NoXerve's first [design principle](docs/README.md#design-principles); its full contract is in [docs/contract.md](docs/contract.md).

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

Every exported function declares its law in the manifest, and packing refuses one that does not; the callee's law alone decides whether a call may be sent again. The Rust SDK refuses, at compile time, code that relies on a law it was not given: a call without a deadline, a retry of a `once` function, a reduction over parts in arrival order with a combiner not declared commutative, a read-modify-write on state that merges. Effect keys, streams and running the parts of a call at once are planned. Parallel work is never free: work that waits for every part runs at the pace of the slowest, so every wait says how many answers it needs and by when. This is NoXerve's second [design principle](docs/README.md#design-principles); the laws are in [docs/foundations.md](docs/foundations.md), and the building blocks that use them in [docs/primitives.md](docs/primitives.md).

## What it is

NoXerve is two things, and nothing that runs by itself:

- **A protocol** ([docs/protocol.md](docs/protocol.md), [WIT](wit/noxerve.wit), [test vectors](spec/vectors/README.md)): how the workers of a service find each other, admit and join each other, divide work by deterministic placement, call each other, lend each other callables and replicate their state, with no center.
- **A runtime library** (`noxerve-runtime`, Rust): a program embeds it to become a **worker** of a service, answering calls with its own Rust functions or by hosting the service's WebAssembly component, or to become a **client** of a service.

NoXerve ships no daemon and no command. Every program belongs to a service built on it:

- A **service manager** runs services on a set of nodes (machines). NoxSystem is one: its daemon `noxsysd` is started by the operating system on each node, embeds the runtime library and hosts the workers it places there; its command `noxsys` is a client.
- A **shell** lets people call any service. NoxShell's `noxshell` is a client built on the runtime library.
- Any program can itself be a worker of its own service.

The rest follows from the protocol:

- A **service** is code that a group of **workers** runs, each in its own process with its own peer key and links. It ships as a `.nox` package (a WebAssembly component plus a manifest that declares its interfaces, its state and what it needs from a node) or is built into a native program.
- Workers of one service form a **group**: a newcomer joins through any member, whose program decides admission. Gossip membership keeps each member's **view**, and placement computes from it which member handles each key, taking node profiles (capacity, site, features such as a GPU) into account.
- **NoxDataType** values carry callable handles (object capabilities) that stay valid across processes and nodes.
- Things that cannot be distributed, such as a GPU, a disk or a device, are wrapped in per-node services that others call like any service.
- A host can run trusted WebAssembly services in **kernel mode**: it links the kernel interfaces only into them, `dynamic` to describe and call any service by name and `manage` to manage the deployment through its service manager (more, such as starting processes, are planned). The package asks for it; the host program grants it. They are still ordinary distributed packages.

Hosted services are WebAssembly components. The contract between a service and its host is a [WIT](wit/noxerve.wit) interface, so a service can be written in Rust, Go, Python, JavaScript, C#, C or anything else that compiles to a WASI component.

No node, process or committee is special. Nothing is provisioned as a scheduler, registry, broker or master. Every member computes the same placement from shared inputs, and agreement uses the weakest form that is correct: computed, coordination-free (CRDTs), leaderless quorum, or leaderless consensus. See [docs/zero-center.md](docs/zero-center.md).

## How it fits together

<p align="center">
  <!-- Width only, so GitHub adds no placeholder box. -->
  <img width="1000" src="imgs/how-it-fits.svg" alt="Three nodes (machines) run services X and Y. Each service runs as many workers, each its own process that embeds the NoXerve runtime library; a stack is several workers of one service on one node. Workers talk peer-to-peer: shared memory on the same node, QUIC with mutual TLS between nodes."/>
</p>

A service scales by its workers: each stack in the graph is several workers of one service on one node, and every service has workers on more than one node, so losing a node loses no service. Every worker of a service is alike, and calls to the service go to whichever worker placement picks.

Each node is a machine. Each worker on it is one process: the worker's code on top of the runtime library that its program embeds, with its own peer ID and links. A crash takes down one worker only. Workers of a service talk to each other directly, over whatever link they share: a Unix socket (later shared memory) on the same node, QUIC between nodes. No node is special: there is no scheduler, registry, broker or master.

Embedding the runtime library, as a native worker with one function:

```rust
use noxerve_runtime::{Decision, Functions, Reply, Worker};

let worker = Worker::builder("org.example.echo")
    .key_file("echo.key")
    .listen("quic://0.0.0.0:43100")
    .advertise("quic://192.168.1.11:43100") // the address the others dial
    .join("quic://192.168.1.10:43100")    // any member; leave out to start a group
    .credential(b"s3cret".to_vec())
    .admit(|peer| match peer.credential {
        b"s3cret" => Decision::Allow,
        _ => Decision::Deny("wrong secret".into()),
    })
    .functions(Functions::new().add("echo.say", |req| async move {
        Ok(Reply::new(req.arg(0)?.clone()))
    }))
    .start()
    .await?;
```

A lease lets one worker at a time act. Each grant carries a fencing token that only grows, which the worker sends with its effects:

```rust
let worker = Worker::builder("org.example.jobs")
    .admit(admit)                         // the program's admission decision, as above
    .data_dir("jobs-data")                // where this worker's lease voter keeps its state
    .lease("scheduler")
    .start()
    .await?;
let lease = worker.lease("scheduler")?;
lease.acquire().await?;                   // waits until this worker holds it
while let Some(token) = lease.held() {    // `None` once its own deadline has passed
    run_one_job(token).await?;
}
```

A worker can also lend its lease to programs on its node (`.lend("scheduler")`, with a `unix://` listen address). From Python, with [`clients/python`](clients/python):

```python
from noxerve import Client

c = Client.connect_unix("/run/jobs/worker.sock", key_file="me.key")
print(c.call("org.example.jobs", "jobs.whoami"))   # the worker knows this process's uid and pid from the kernel
with c.lease("scheduler", wait=30) as lease:      # raises if refused or not granted in time
    while lease.held():                           # False once this process's own deadline passes
        run_one_job(lease.token)
```

The worker releases the lease as soon as the program's connection closes, so a killed program frees it at once, and when the program stops asking in time.

See [docs/architecture.md](docs/architecture.md#the-runtime-library) for the whole API, and [`examples/`](examples) for complete programs.

## Repository layout

```text
wit/noxerve.wit           the contract between a hosted service and its host (WIT)
spec/vectors/             test vectors for the protocol
crates/
  noxerve-runtime         the runtime library: workers (native or hosted), clients, admission, routing, state
  noxerve-net             links: peer keys and IDs, QUIC with mutual TLS, Unix sockets, shared memory
  noxerve-membership      leaderless gossip membership (SWIM with Lifeguard), sans-IO
  noxerve-credential      caller credentials: issue, attenuate, check offline (Biscuit)
  noxerve-placement       rendezvous placement, views, node profiles and needs, choosing by load
  noxerve-replication     the coordination ladder: map (CRDT), log, blob, register (ABD), lease, stamps and quorums
  noxerve-datatype        values that carry callable handles (CBOR + handle table)
  noxerve-pkg             .nox packages: manifest, pack, inspect, unpack, signatures
  noxerve-sdk             the Rust SDK hosted services use (`noxerve::service!`; see docs/sdk.md)
  noxerve-sim             placement, routing and membership simulations at 1,000 members
  cargo-noxerve           `cargo noxerve`: build tools for service authors (pack, inspect, place)
clients/
  python                  the client library for Python: calls and leases through a worker on the same node
examples/
  hello                   a hosted service written with the SDK
  pair                    a native worker; run it twice and the two pair
  lease                   native workers that contend for a lease; kill the holder and another takes over
  local                   native workers that programs on their node call and hold a lease through, over Unix sockets
  host-wasm               a minimal host that runs one worker of a package
docs/                     design documentation
```

## Quick start

Requires Rust 1.88+ (edition 2024). The programs below are examples, not tools for running services: a service manager such as NoxSystem does that.

```sh
cargo test --workspace                     # every test, the examples' end-to-end tests included
cargo install --path crates/cargo-noxerve      # adds `cargo noxerve`
```

### Two native workers

`examples/pair` is a native worker: its functions are Rust closures registered with the runtime library. Start one, then a second that joins through it. Both must present the same secret; the admission callback refuses any other. When they meet, each calls the other, borrows a counter callable from it and invokes it twice, writes a shared map, and sets a shared register. Typing `quit` (or closing stdin) makes a worker leave the group.

```sh
cargo run -p noxerve-example-pair -- --name ada --secret s3cret --listen quic://127.0.0.1:43100
cargo run -p noxerve-example-pair -- --name bob --secret s3cret --listen quic://127.0.0.1:43101 --join quic://127.0.0.1:43100
cargo run -p noxerve-example-pair -- --name eve --secret guess --join quic://127.0.0.1:43100
```

```console
ada:
worker: 4819607042101427473
listen: quic://127.0.0.1:43100
refuse worker 7256419816575539949: wrong secret
admit worker 4091227829607175728
admit worker 4091227829607175728
event: joined 4091227829607175728 name=bob
event: view [4091227829607175728, 4819607042101427473]
call 4091227829607175728 pair.hello: hello ada, from bob
invoke callable:4091227829607175728/1: 1, 2
map notes[ada] = "ada was here"
map notes[bob] = "bob was here"
register topic = "set by ada"
event: updated 4091227829607175728 name=bob status=ready
event: left 4091227829607175728
event: view [4819607042101427473]

bob:
worker: 4091227829607175728
listen: quic://127.0.0.1:43101
joined through quic://127.0.0.1:43100: 1 worker(s) there
admit worker 4819607042101427473
event: joined 4819607042101427473 name=ada
event: view [4091227829607175728, 4819607042101427473]
call 4819607042101427473 pair.hello: hello bob, from ada
invoke callable:4819607042101427473/1: 1, 2
map notes[bob] = "bob was here"
map notes[ada] = "ada was here"
register topic = "set by ada"
event: updated 4819607042101427473 name=ada status=ready

eve:
error: quic://127.0.0.1:43100 refused the join (denied): wrong secret
```

Each side decides admission on every link the other opens, so ada prints `admit` once for bob's join and once for his link to the group. After `quit`, a worker prints `left the group`, and the other reports `event: left`.

### A lease between three processes

`examples/lease` is a native worker that contends for the lease `leader` and prints when it holds or loses it, with the time of the system clock in milliseconds. `--data` is the worker's directory: its peer key and its lease voter's state. Start three, the second and third joining through the first:

```sh
cargo run -p noxerve-example-lease -- --data lease-ada --listen quic://127.0.0.1:43300
cargo run -p noxerve-example-lease -- --data lease-bob --join quic://127.0.0.1:43300
cargo run -p noxerve-example-lease -- --data lease-cy --join quic://127.0.0.1:43300
```

Once the three are in one view, they pin the voter set and one of them holds the lease. Here cy held it, was killed, and bob held it under a larger token 2.3 s later, once the voters' promises of 2 s had run out:

```console
cy: held 2.1 at 1797385635995
cy: voters: [1329621771772575582, 4554591954190187823, 7855105872604505506]
ada: holder 7855105872604505506 2.1 at 1797385635996
bob: holder 7855105872604505506 2.1 at 1797385636006
bob: held 2.2 at 1797385639761
ada: holder 1329621771772575582 2.2 at 1797385639761
```

The end-to-end test in [`examples/lease/tests`](examples/lease/tests/lease.rs) does the same with `SIGKILL` (or `TerminateProcess` on Windows), and checks from the printed times that the new holder appears within the lease plus 3 s, with no overlap.

### Three hosts of a WebAssembly service

Build the example service, a WebAssembly component, and pack it with `cargo noxerve pack` (`make example` does both):

```sh
rustup target add wasm32-wasip2
cargo build --release --target wasm32-wasip2 --manifest-path examples/hello/Cargo.toml
cp examples/hello/target/wasm32-wasip2/release/noxerve_example_hello.wasm examples/hello/service.wasm
cargo noxerve pack examples/hello -o dist      # writes dist/org.noxerve.example.hello-0.1.0.nox
cargo noxerve inspect dist/org.noxerve.example.hello-0.1.0.nox
```

`examples/host-wasm` is a minimal host: it installs the package, runs one worker of it and prints the group's events. Start three, the second and third joining through the first (any member will do):

```sh
cargo run -p noxerve-example-host-wasm -- dist/org.noxerve.example.hello-0.1.0.nox --data h1 --listen quic://127.0.0.1:43200
cargo run -p noxerve-example-host-wasm -- dist/org.noxerve.example.hello-0.1.0.nox --data h2 --listen quic://127.0.0.1:43201 --join quic://127.0.0.1:43200
cargo run -p noxerve-example-host-wasm -- dist/org.noxerve.example.hello-0.1.0.nox --data h3 --listen quic://127.0.0.1:43202 --join quic://127.0.0.1:43200
```

The first host's output, as the group forms and the third host is then killed:

```console
[Level::Info] org.noxerve.example.hello#4919038813703210518: hello: worker 4919038813703210518 started
service: org.noxerve.example.hello 0.1.0 (blake3:07b37a0d8efa8c072b8d788ad2b2b147aa4c8ddf90ed9765f0b4d3eb4a90d47c)
worker: 4919038813703210518
listen: quic://127.0.0.1:43200
event: joined 8130669781134969928
event: 2 worker(s) in view
event: joined 9076053794273897316
event: 3 worker(s) in view
event: failed 9076053794273897316
event: 2 worker(s) in view
```

A killed worker leaves every view within a bound that grows with the logarithm of the group's size, at most 10 seconds for three workers, and the others keep serving. The end-to-end test in [`examples/host-wasm/tests`](examples/host-wasm/tests/three_hosts.rs) drives the same three processes through the client library: every worker sees three peers, a session opened on one worker records a visitor that another reads from the replicated map, a call with a key runs on the worker placement picks, and a callable lent by one worker is invoked through another.

`cargo noxerve place` shows which workers placement picks for a key, here the two that hold the key `bob` among the three workers above:

```console
$ cargo noxerve place bob --service org.noxerve.example.hello -w 4919038813703210518,8130669781134969928,9076053794273897316 -k 2
[9076053794273897316, 8130669781134969928]
```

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

## License

Apache License 2.0. See [LICENSE](LICENSE).
