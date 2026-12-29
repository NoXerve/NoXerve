<p align="center">
  <!-- Width only: with both width and height, GitHub paints a grey placeholder box behind the transparent logo. -->
  <img width="250" src="imgs/NoXerveDark.png" alt="NoXerve"/>
</p>

<p align="center"><b>NoXerve: self-organizing services on clusters of any size.</b><br/>
Write a service once, in any language. Ship it as one self-contained package. Its workers find each other, divide the work among themselves and recover without a control plane.</p>

<p align="center"><i>A self-organizing chimera of services: the workers of many services live side by side on the same nodes, specialize by where they are, and signal each other directly, with none of them in charge.</i></p>

<p align="center"><b>Fully distributed</b> · <b>Zero center</b> · <b>Logical time</b> · <b>No planned downtime</b></p>

<p align="center">
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/ci.yml?query=branch%3Amaster"><img src="https://github.com/NoXerve/NoXerve/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"/></a>
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/fuzz.yml?query=branch%3Amaster"><img src="https://github.com/NoXerve/NoXerve/actions/workflows/fuzz.yml/badge.svg?branch=master" alt="Fuzz"/></a>
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/protocol.yml?query=branch%3Amaster"><img src="https://github.com/NoXerve/NoXerve/actions/workflows/protocol.yml/badge.svg?branch=master" alt="Protocol checks"/></a>
  <a href="https://github.com/NoXerve/NoXerve/actions/workflows/ci.yml?query=branch%3Amaster+event%3Apush"><img src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FNoXerve%2FNoXerve%2Fbadge-data%2Fcoverage.json" alt="Coverage"/></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="License: Apache-2.0"/></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/MSRV-1.97-blue?logo=rust" alt="Minimum supported Rust: 1.97"/></a>
</p>

---

> **Status: in progress.** The protocol (version 0, draft) works and is tested on Linux, macOS and Windows. NoXerve's logic is built and tested, but still as a Rust library that each worker process carries; moving it into the WebAssembly library that every worker links is in progress, and logical time and no planned downtime are not finished. What is built and what is next is in [docs/roadmap.md](docs/roadmap.md).

## Declarative services, with placement transparency

A service declares what it is, and never how to run it. NoXerve decides the rest and hides it from the service:

| The service declares | NoXerve decides, and the service never sees |
|---|---|
| the interfaces it exports and imports | which worker answers each call, by key and by load, and whether that worker is local or remote |
| the state it keeps, and the kind of each part | where the copies of that state live |
| what a node must offer to run it (`[needs]`) | which nodes exist, and how they are configured |
| how far it may scale (`[workers] min` and `max`) | how many workers run, on which nodes, and when they start, stop or move |

No interface lets a service name a node, a worker, an address, a number of workers per node or a moment to act. Failure is not hidden: every call has a deadline, and returns a result or fails by then.

The contract has two sides. The service follows the [service rules](docs/contract.md#the-contract). In return, NoXerve guarantees that the service behaves the same wherever its workers run, and keeps it available and elastic while enough nodes that meet its needs are up and connected. This is NoXerve's first [design principle](docs/README.md#design-principles); its full contract is in [docs/contract.md](docs/contract.md).

**Enforced by:** the WIT and the SDK, which let no service name a worker or a node (guarantee G1 in [docs/contract.md](docs/contract.md)); the SDK, which sends no call without a deadline (compile-fail test `call_without_deadline`); and NoXerve, which ends every call it routes by its deadline. Not yet enforced: starting workers on nodes that meet their needs and scaling them are planned, and in today's code a component's callable invocations and kernel calls end by the host's own deadline of 10 seconds. Each design principle names its enforcer, and what none keeps true yet is in the [hardening list](docs/security.md#hardening-list).

## Parallel by default, coordinated only where correctness requires it

Every operation a service writes states the laws it obeys, and each law lets NoXerve do one thing without changing any result:

| The service declares | NoXerve may then, with the same results |
|---|---|
| a function is `read-only` or `idempotent` | retry it on another worker, or send a second copy when the first is slow |
| a function is `once` and names an effect key | retry it, because the effect is taken once per key |
| a combiner is associative and has an identity | split the work anywhere, combine the parts in any grouping, and batch (planned) |
| the combiner is also commutative | combine the parts in whatever order they arrive (planned) |
| state whose updates merge | apply each update on any copy, in any order, any number of times, with no agreement |

Parallelism carries through every level: across nodes by placement, across the cores of a node by many workers, and inside a call by spreading, gathering and combining under declared laws. Parts of a call may always run one after another or at once, on any worker. NoXerve takes these freedoms by default. It coordinates, by waiting for or agreeing with other workers, only where the declared laws cannot keep a result or a declared invariant correct, and then in the weakest form of the [coordination ladder](docs/zero-center.md#the-coordination-ladder) that is correct.

Every exported function declares its law in the manifest, and packing refuses one that does not; the callee's law alone decides whether a call may be sent again. The Rust SDK refuses, at compile time, code that relies on a law it was not given: a call from an `idempotent` function to an unkeyed `once` one, a reduction over parts in arrival order with a combiner not declared commutative, a read-modify-write on state that merges. A call has no retry or hedge setting, and ends by the deadline of the call it runs for; one made in `start`, which runs for no call, does not compile without a bound of its own. The parts of a spread or a join run at once, and a failure or a satisfied gather cancels the rest. Streams are planned. Parallel work is never free: work that waits for every part runs at the pace of the slowest, so every wait says how many answers it needs and by when. This is NoXerve's second [design principle](docs/README.md#design-principles); the laws are in [docs/foundations.md](docs/foundations.md), and the building blocks that use them in [docs/primitives.md](docs/primitives.md).

**Enforced by:** `#[noxerve::service]` and `cargo noxerve pack`, which refuse a function without a law, and one that breaks the law it declares when the packer runs it; the SDK's compile-fail tests, one for each refusal above; the law tests of the runtime primitives; and, for repetition, NoXerve's own law tests and the laws of effect keys. Restraint for every reordering and regrouping is not yet enforced ([hardening list](docs/security.md#hardening-list)).

## What it is

NoXerve is two things, packed with a WebAssembly virtual machine, and nothing that runs by itself.

- **A protocol** ([docs/protocol.md](docs/protocol.md), [WIT](wit/noxerve.wit), [test vectors](spec/vectors/README.md)): how the workers of a service find each other, admit and join each other, divide work by deterministic placement, call each other, lend each other callables and replicate their state, with no center.
- **A WebAssembly library** that every service links, like a shared library. Each node compiles it once, and every worker runs its own copy in its own sandbox. It holds the protocol's logic and what services once carried themselves: calls, retries, deadlines, encoding, state and placement. It updates through signed packages, and services reach it through the SDK at the API level they declare.

A program embeds the pack, with the virtual machine (wasmtime) and a thin host that gives the library the network, files and clock. NoxSystem's node program is one such program, and any app can be another.

NoXerve is never a process, and nothing of it runs on its own. Every worker runs in its own WebAssembly VM instance, with NoXerve linked in and its own memory and limits, and its own NoXerve runs the worker's membership, links and replication for its service group, as the protocol says. Workers on a node share only files: NoXerve's compiled code, the package store and the node's folders. They share no running instance, so no part of a node is a choke point, and a node runs its workers in parallel across all its cores.

NoXerve ships no daemon and no command. Every program belongs to a service built on it:

- A **service manager** runs services on a set of nodes (machines). NoxSystem is one: its program `noxsysd` is started by the operating system on each node, embeds the pack and runs the workers it places there; its command `noxsys` is a client.
- A **shell** lets people call any service. NoxShell's `noxshell` is a client, which loads the client component.
- Any app can embed the pack and run the services it ships.

The rest follows from the protocol:

- A **service** is code that a group of **workers** runs. It ships as a `.nox` package: a thin WebAssembly component plus a manifest that declares its interfaces, its state and what it needs from a node. Each worker is one running copy of that component, sandboxed and sharing nothing with the others, with its own peer ID and its own view.
- Workers of one service form a **group**: a newcomer joins through any worker, which admits it by its credential. Gossip membership keeps each worker's **view**, and placement computes from it which worker handles each key. Node profiles (capacity, cluster, features such as a GPU) are built into the placement crate, and placement by them is planned in NoXerve.
- **NoxDataType** values carry callable handles (object capabilities) that stay valid across workers and nodes.
- **Everything is a handle.** A worker uses a service, a state object, a hold or a package's contents only through a handle it holds, which names what it points to, its rights and the account it acts for. The SDK holds and passes handles, so a service's code never sees one. Holding one is the permission to use it, rights only narrow as handles are passed, and NoXerve checks and revokes each by epoch where its object lives, before the service's code runs (design principle 19, partly built, since callables, sessions and the access check on caller credentials work this way today; see [docs/handles.md](docs/handles.md)).
- Things that cannot be distributed, such as a GPU, a disk or a device, are wrapped in per-node services that others call like any service.
- **Many users** share one root cluster (planned). Every installation and piece of state belongs to one user's compartment, each user signs a deployment of their own, budgets of stored bytes are held as credits by each installation's own workers, a caller pays with credit its call carries for what it makes a service keep, and every worker serves the accounts that call it by fair shares. Service authors write none of it. There is no root account. Administrators manage the cluster, and reading a user's data needs the approval of k of n owners or the user's consent, recorded where the user sees it ([docs/users.md](docs/users.md)).
- A host can run trusted services in **kernel mode**: it links the kernel interfaces only into them, `dynamic` to describe and call any service by name and `manage` to manage the calling account's deployment through its service manager (more, such as starting processes, are planned). The package asks for it; the program that embeds the host grants it. They are still ordinary distributed packages.

Services reach NoXerve through the SDK: typed stubs generated from the [WIT](wit/noxerve.wit) interfaces, plus law types that the compiler checks. A service can be written in Rust, Go, Python, JavaScript, C#, C or anything else that compiles to a WASI component, and it behaves the same in each, because the logic lives once in NoXerve. The Rust SDK is the first.

What runs as WebAssembly and what stays in the host follows one rule: everything is WebAssembly unless it can't be (the virtual machine and its compiler), it calls the operating system (given out as imports), it is the root of trust (checking signatures before code loads), or a benchmark in CI shows that it needs a hardware primitive. Everything inside WebAssembly is deterministic, so the simulator tests the code that ships; untrusted bytes are parsed in WebAssembly or by memory-safe, fuzzed parsers; components share nothing; and NoXerve and the host cross into each other in batches. The rules and their reasons are in [docs/decisions.md](docs/decisions.md#one-method-noxerve-as-a-webassembly-library).

This is NoXerve's architecture, and the code is on its way there. Today NoXerve's logic is still a Rust library that each worker process carries; the steps of the move, and the decisions still pending, are in [docs/roadmap.md](docs/roadmap.md#the-move-to-the-webassembly-library).

No node, process or committee is special. Nothing is provisioned as a scheduler, registry, broker or master. Every worker computes the same placement from shared inputs, and agreement uses the weakest form that is correct: computed, coordination-free (CRDTs), leaderless quorum, or leaderless consensus. See [docs/zero-center.md](docs/zero-center.md).

## How it fits together

<p align="center">
  <!-- Width only, so GitHub adds no placeholder box. -->
  <img width="1000" src="imgs/how-it-fits.svg" alt="Three nodes (machines) run services X and Y. Every worker is a card of two layers, its service over NoXerve and the WebAssembly VM, which every worker runs for itself. Below them, the operating system holds the only things workers on a node share, files: the compiled NoXerve, packages and folders. Nodes talk peer to peer over QUIC with mutual TLS."/>
</p>

A service scales by its workers: each stack in the graph is several workers of one service on one node, and every service has workers on more than one node, so losing a node loses no service. Every worker of a service is alike, and calls to the service go to whichever worker placement picks.

Each node is a machine. From top to bottom it holds the services' workers, each a service over its own NoXerve and WebAssembly VM, and the operating system with the files they share; the thin host that gives them links, files and clock is mechanism, and the picture leaves it out. Every worker on the node links the same compiled NoXerve, and none shares memory or state with another, so a fault in one component stops that worker only. Workers of a service talk to each other directly, through NoXerve, over QUIC with mutual TLS between nodes; the host runs QUIC and TLS as machine code, and NoXerve decides which peers to accept. A worker keeps its link to each worker it has talked to while both stay in the view, so in a long-running group every worker tends to hold a link to every other.

A service is plain code against its own API. This one stores notes in a replicated map that its manifest declares. Each function's receiver is its law, `&self` if it reads and `&mut self` if it changes something, so NoXerve knows which calls it may run again:

```rust
use noxerve::Value;

#[noxerve::service]
struct Notes;

#[noxerve::service]
impl Notes {
    /// Stores `text` under `key`.
    pub fn put(&mut self, key: String, text: String) -> Result<(), String> {
        self.state("notes")?.put(&key, &Value::Text(text))?;
        Ok(())
    }

    /// The text under `key`, if any.
    pub fn get(&self, key: String) -> Result<Option<String>, String> {
        match self.state("notes")?.get(&key)? {
            Some(Value::Text(text)) => Ok(Some(text)),
            Some(other) => Err(format!("not text: {other:?}")),
            None => Ok(None),
        }
    }
}
```

A hold grants epochs, each to one worker that acts for the group under it. Each grant names a newer epoch and carries the certificate of its grant, the signed votes of a majority of the voters, which the worker sends with its effects, so that a sink refuses a former holder's and any epoch nobody granted. A Rust service is to use holds through keyed objects, one live copy per key, which NoXerve keeps under a hold of its own; until objects land, the hold API is in `noxerve::interim`, which goes away then ([sdk.md](docs/sdk.md#holds)).

Programs that only call services, such as command-line tools, are clients. Every client language is to load one WebAssembly client component through its own WebAssembly runtime, so that clients too share one implementation. Today Python has a client of its own, [`clients/python`](clients/python), which calls services and has a hold through NoXerve on its node, over a Unix socket:

```python
from noxerve import Client

c = Client.connect_unix("/run/jobs/worker.sock", key_file="me.key")
print(c.call("org.example.jobs", "jobs.whoami"))   # the worker knows this process's uid and pid from the kernel
with c.hold("scheduler") as hold:              # waits until granted
    while hold.held():                           # asks the worker; False once the hold is lost
        run_one_job(hold.token, hold.certificate)
```

The worker releases the hold as soon as the program's connection closes, so a killed program frees it at once.

See [docs/sdk.md](docs/sdk.md) for the whole SDK, [docs/architecture.md](docs/architecture.md#noxerve-and-the-host) for NoXerve and the host, and [`examples/`](examples) for complete services.

## What NoXerve does not build

Each of these is left out on purpose; [docs/decisions.md](docs/decisions.md#what-noxerve-does-not-build) gives the reason for each and what keeps it out.

- **No daemon, no command, no process of its own.** Every program belongs to a service built on NoXerve.
- **No central coordinator.** No scheduler, registry, broker, master or designated entry point, and no leader that correctness needs.
- **No rule decided by time.** No timeout, grace period, expiry date or authority bounded by a clock decides correctness; counters do. The waits not yet moved to counters are in the [hardening list](docs/security.md#logical-time).
- **No state machine or simulation framework.** NoXerve's state machines implement its own `Machine` trait, whose laws are tested, and one seed replays a run.
- **No shared writable filesystem in the core.** A shared file tells NoXerve nothing of its laws, so it cannot be distributed safely. Files are read-only content or a worker's own local files, and shared data is state or a `map` of blob handles; programs that need shared files go through a planned service that runs existing programs, with its limits ([docs/handles.md](docs/handles.md#files)).
- **No central handle service, no global registry of handles, no names used as permissions.** Every handle is checked where its object lives, inside NoXerve.
- **No assumption that any service is installed,** not even a service manager.
- **No way to name a node or a worker** in a service.
- **No root account or superuser,** and no role that reads users' data or acts without an audit record.
- **No shared queue of deployment epochs.** Each user's deployment moves on its own.
- **No node-wide counter.** Budgets are held as credits by each account's own workers.
- **No cache or dedup of private data across accounts.**

## Repository layout

```text
wit/noxerve.wit           the contract between a hosted service and its host (WIT)
wit/host/                 noxerve:host, unstable: what NoXerve, linked into each worker, imports from its host (WIT)
spec/vectors/             test vectors for the protocol
crates/
  noxerve-runtime         NoXerve's logic in Rust today: workers, clients, admission, routing, state; it splits into the WebAssembly library, the host (`noxerve-host`, planned) and the client component (planned)
  noxerve-net             links: peer keys and IDs, QUIC with mutual TLS, Unix sockets, shared memory
  noxerve-machine         the state machine trait of NoXerve and its laws: determinism, and the state is the whole state
  noxerve-membership      leaderless gossip membership counted in rounds and heartbeats, sans-IO
  noxerve-credential      caller credentials: issue, attenuate, check offline (Biscuit)
  noxerve-placement       rendezvous placement, views, node profiles and needs, choosing by load
  noxerve-replication     the coordination ladder: map (CRDT), log, blob, register (ABD), hold, stamps and quorums; queries labelled monotone or linear
  noxerve-datatype        values that carry callable handles (CBOR + handle table)
  noxerve-pkg             .nox packages: manifest, pack, inspect, unpack, signatures
  noxerve-version         the four version numbers: protocol version, API level, NoXerve's release, a service's version
  noxerve-layout          a node's file tree, as paths: the five roots on each system, the store, each worker's folders, what a service sees
  noxerve-sdk             the Rust SDK hosted services use (`#[noxerve::service]`; see docs/sdk.md)
  noxerve-sim             scale simulations, deterministic by seed: placement, balance, fan-out, relays, membership and failure detection under stress
  noxerve-bench           benchmarks of the hot paths, counted in instructions and held to a committed baseline
  cargo-noxerve           `cargo noxerve`: build tools for service authors: packing with law checks, inspecting, signing, threshold keys and placement
clients/
  python                  today's client for Python: calls and holds through NoXerve on the same node; the client component replaces it
examples/
  hello                   a hosted service written with the SDK
  pi                      Hello, world: π by Monte Carlo, a hosted service with its laws in its code
  pair                    two workers on today's Rust code; run it twice and the two pair
  hold                    workers that contend for a hold; kill the holder and another takes over
  local                   workers that programs on their node call and have a hold through, over Unix sockets
  host-wasm               a minimal host that runs one worker of a package
  challenges              classic distributed-systems problems, each solved on NoXerve's Rust code and tested under crashes and partitions
docs/                     design documentation
```

## Quick start

Requires Rust 1.97 or later. The programs below are examples, not tools for running services: a service manager such as NoxSystem does that.

The examples run on NoXerve's logic as it is built today, a Rust library (`noxerve-runtime`) that each worker process carries. `hello` and `host-wasm` show services as they are meant to be written, as WebAssembly components; `pair`, `hold`, `local` and `challenges` drive the Rust library directly to test its mechanisms, and are not a way to write a service. The move to the WebAssembly library is staged in [docs/roadmap.md](docs/roadmap.md#the-move-to-the-webassembly-library).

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
SECRET=$(openssl rand -hex 16)
cargo run -p noxerve-example-pair -- --name ada --secret "$SECRET" --listen quic://127.0.0.1:43100
cargo run -p noxerve-example-pair -- --name bob --secret "$SECRET" --listen quic://127.0.0.1:43101 --join quic://127.0.0.1:43100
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

Start with [docs/README.md](docs/README.md), and with [docs/model.md](docs/model.md) for the words, boundaries, versions and owners every document uses. Highlights:

- [Model](docs/model.md): service, worker, group, node, host, program and client in one meaning each; the two WIT boundaries; the four version numbers; one owner per mechanism; the node's file tree

- [Concepts](docs/concepts.md): every term, in one meaning: protocol, NoXerve, host, node, worker, client, service manager, group, view, admission
- [Architecture](docs/architecture.md): the protocol and NoXerve, the host and its WebAssembly virtual machine, workers, joining, and how a call travels
- [Protocol](docs/protocol.md): the bytes on the wire, version 0 (draft)
- [Zero center](docs/zero-center.md): no special node, and the coordination ladder
- [Service primitives](docs/primitives.md): the building blocks services are written with, the laws each asks for, and the patterns composed from them
- [Foundations](docs/foundations.md): the runtime primitives, their laws and tests, when coordination is needed, and what parallelism costs
- [Placement and membership](docs/placement.md): who does what, computed from shared inputs and node profiles
- [Replication](docs/replication.md): state kinds, from CRDTs to leaderless quorums
- [Platform](docs/platform.md): what the host gives NoXerve, and link drivers
- [NoxDataType](docs/datatype.md): passing functions between processes, nodes and languages
- [Handles](docs/handles.md): everything a worker uses, it uses through handles it holds, checked and revoked by epoch where the object lives
- [Availability and updates](docs/updates.md): no planned downtime and majority cutover (planned)
- [Packages](docs/packages.md): the `.nox` format, the manifest, signatures and `cargo noxerve`
- [Users](docs/users.md): many users on one root cluster, with budgets, fair shares, isolation, administrators, owners and audit
- [Decisions](docs/decisions.md): the checklist every design decision answers, and what NoXerve does not build
- [Runbook](docs/runbook.md): operating a group through joins, lost workers, partitions and amnesia

## License

Apache License 2.0. See [LICENSE](LICENSE).
