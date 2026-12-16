<p align="center">
  <!-- Width only: with both width and height, GitHub paints a grey placeholder box behind the transparent logo. -->
  <img width="250" src="imgs/NoXerveDark.png" alt="NoXerve"/>
</p>

<p align="center"><b>NoXerve: a self-organizing service system for clusters of any size.</b><br/>
Write a service once, in any language. Ship it as one self-contained package. Its workers find each other, place themselves and recover, fully distributed, with no center, no single point of failure and no planned downtime.</p>

---

> **Status: in progress.** Placement, membership, replication (`map` and `register`), NoxDataType, packages and links (QUIC with mutual TLS, Unix sockets) work and are tested. The NoXerve runtime hosts a WebAssembly worker in wasmtime, and services are written with the Rust SDK. Worker processes of one service join into a group through any member, route calls by key, lend callables to each other and replicate their declared state; the frames between them are version 0 and provisional. Calls between different services, admission and the shared-memory link are next. See [docs/roadmap.md](docs/roadmap.md).

## What it is

NoXerve runs **installable services across a cluster of nodes**, with no control plane and no center:

- A **service** is an installable package: a WebAssembly component plus a manifest that declares its interfaces, its state, what it needs from a node and what it may do.
- A **node** is a host: one machine in the deployment.
- A service runs as many **workers**, spread over the nodes. Each worker runs in its own process, on top of its own copy of the **NoXerve runtime** (links, membership, placement, routing, state, and wasmtime). Workers never share a process, so every worker is a peer, even next to others on the same node.
- Workers find each other by gossip and divide the work by deterministic placement, which takes each node's profile (capacity, site, features such as a GPU) into account.
- Clients, called **activities**, reach a service through its declared interface.
- The core is fully distributed. Things that cannot be distributed, such as a GPU, a disk or a device, are wrapped in per-host services (planned) that others call like any service.
- As in Linux, a service runs in **user mode** or **kernel mode**. Privileged services, such as a node's init service or a service manager, run in kernel mode, with interfaces such as starting processes. They are still ordinary distributed packages, and NoXerve depends on none of them in particular (planned).
- **NoxDataType** values carry callable handles (object capabilities) that stay valid across nodes.

Services are WebAssembly components. The contract between a service and the runtime is a [WIT](wit/noxerve.wit) interface, so a service can be written in Rust, Go, Python, JavaScript, C#, C or anything else that compiles to a WASI component.

No node, process or committee is special. Nothing is provisioned as a scheduler, registry, broker or master. Every node computes the same placement from shared inputs, and agreement uses the weakest form that is correct: computed, coordination-free (CRDTs), leaderless quorum, or leaderless consensus. As the original project put it: *distributed not for decentralization, but for scalability and self-adoption*. See [docs/zero-center.md](docs/zero-center.md).

## How it fits together

<p align="center">
  <!-- Width only, so GitHub adds no placeholder box. -->
  <img width="870" src="imgs/how-it-fits.svg" alt="Three nodes (hosts). Each worker is its own process: the worker on top of its own NoXerve runtime, on the node's operating system. Workers talk peer-to-peer: shared memory on the same node, QUIC with mutual TLS between nodes."/>
</p>

Each node is a host. Each worker on it is one process: the worker on top of its own NoXerve runtime, with its own peer ID and links. A crash takes down one worker only. Workers reach the platform only through WIT interfaces, and workers talk to each other peer-to-peer over whatever link they share: shared memory on the same node, QUIC between nodes. No node is special: there is no scheduler, registry, broker or master.

## Repository layout

```text
wit/noxerve.wit           the service ⇄ runtime contract (WIT)
crates/
  noxerve-placement       rendezvous placement, views, node profiles and needs
  noxerve-membership      leaderless gossip membership (SWIM with Lifeguard), sans-IO
  noxerve-replication     the coordination ladder: map (CRDT), register (ABD), stamps and quorums
  noxerve-datatype        values that carry callable handles (CBOR + handle table)
  noxerve-pkg             .nox packages: manifest, pack, inspect, unpack
  noxerve-net             links: peer keys and IDs, QUIC with mutual TLS, Unix sockets
  noxerve-runtime         the NoXerve runtime: settings, wasmtime hosting
  noxerve-cli             the `noxerve` command
  noxerve-sdk             the Rust SDK services use (`noxerve::service!`; see docs/sdk.md)
examples/hello            a service written with the SDK
docs/                     design documentation
```

## Quick start

Requires Rust 1.88+ (edition 2024).

```sh
cargo test --workspace                     # run all tests
cargo run -p noxerve-cli -- place 13100 -w 1,2,3,4,5,6,7,8,9,10 -k 4
                                           # which 4 of 10 workers own task 13100?
```

Build and package the example service, then install it, run a worker and call it. `make example` builds the component and runs `noxerve pack`:

```sh
rustup target add wasm32-wasip2
make example                              # writes dist/org.noxerve.example.hello-0.1.0.nox
cargo install --path crates/noxerve-cli   # puts `noxerve` on the PATH
```

`install` verifies the package and adds it to the node's package store, keyed by its BLAKE3 digest. Installing it again changes nothing.

```console
$ noxerve install dist/org.noxerve.example.hello-0.1.0.nox
installed org.noxerve.example.hello 0.1.0
digest: blake3:27aad2823504e35413197b0395ed83791c7f15c6749dd7eb1876c9ce6a449896
```

`run` starts one worker process of an installed service, named by its id or digest. The worker gets its own peer key, kept in its directory under the data directory (`./noxerve-data` unless `--data-dir` or the settings say otherwise). It listens on a Unix socket, or on QUIC where there are none (`--listen quic://127.0.0.1:43100` chooses), and serves calls until Ctrl-C:

```console
$ noxerve run org.noxerve.example.hello
org.noxerve.example.hello 0.1.0 (blake3:27aad2823504e35413197b0395ed83791c7f15c6749dd7eb1876c9ce6a449896)
worker: 5403153792272054335
peer:   95f7b77e6e5c707e1e0212884cb48947c994e9e199a4a7a86021ccc8330a185f
listen: unix:///private/tmp/noxerve-demo/noxerve-data/run/5403153792272054335.sock
[Level::Info] org.noxerve.example.hello#5403153792272054335: hello: worker 5403153792272054335 started
```

`call` connects to that address, calls `interface.function` with one JSON value per argument, and prints the result as JSON. `--list` lists the functions, `--peer <peer-id>` refuses any other worker, and `--invoke <json>` invokes the callable that the call returns:

```console
$ W=unix:///private/tmp/noxerve-demo/noxerve-data/run/5403153792272054335.sock
$ noxerve call $W greet.echo '"hello"'
"hello"
$ noxerve call $W greet.whoami
{"peers":[5403153792272054335],"worker":5403153792272054335}
$ noxerve call $W greet.greeter
"callable:5403153792272054335/1"
$ noxerve call $W greet.greeter --invoke null
"hello from worker 5403153792272054335"
$ noxerve call $W --list
greet.[constructor]session
greet.[method]session.greet
greet.[method]session.count
greet.echo
greet.whoami
greet.greeter
greet.seen
greet.relay
```

A callable prints as an opaque handle, `callable:<owner>/<id>`.

### Three workers

Start more workers of the same service, each joining through one that runs (`--worker new` gives each its own peer key). Any member will do as the address to join; here the second and third join through the first. Each runtime reports who joins its view:

```console
$ noxerve run org.noxerve.example.hello
org.noxerve.example.hello 0.1.0 (blake3:27aad2823504e35413197b0395ed83791c7f15c6749dd7eb1876c9ce6a449896)
worker: 6541516879357713522
peer:   dac822f17e569c72908c36502a3125b3dc72dfee37a10a7faec735befc81ca45
listen: unix:///private/tmp/noxerve-demo/noxerve-data/run/6541516879357713522.sock
[Level::Info] org.noxerve.example.hello#6541516879357713522: hello: worker 6541516879357713522 started
noxerve: worker 5897041526096432873 joined
noxerve: 2 workers in view
noxerve: worker 7186444655375435858 joined
noxerve: 3 workers in view

$ W1=unix:///private/tmp/noxerve-demo/noxerve-data/run/6541516879357713522.sock
$ noxerve run org.noxerve.example.hello --worker new --join $W1
org.noxerve.example.hello 0.1.0 (blake3:27aad2823504e35413197b0395ed83791c7f15c6749dd7eb1876c9ce6a449896)
worker: 7186444655375435858
peer:   63bb6156b1a84852e640b5faf4b4367038d456eb2e2fd878c987935a69b74c19
listen: unix:///private/tmp/noxerve-demo/noxerve-data/run/7186444655375435858.sock
join:   unix:///private/tmp/noxerve-demo/noxerve-data/run/6541516879357713522.sock
[Level::Info] org.noxerve.example.hello#7186444655375435858: hello: worker 7186444655375435858 started
noxerve: worker 6541516879357713522 joined
noxerve: worker 5897041526096432873 joined
noxerve: 3 workers in view

$ noxerve run org.noxerve.example.hello --worker new --join $W1    # the third, likewise
```

Every worker now sees all three. A call with `--key` runs on the worker that placement picks for the key, whichever worker it is sent to; that worker forwards it once. Here the key `bob` belongs to worker 1, and the call goes to worker 2:

```console
$ W2=unix:///private/tmp/noxerve-demo/noxerve-data/run/7186444655375435858.sock
$ W3=unix:///private/tmp/noxerve-demo/noxerve-data/run/5897041526096432873.sock
$ noxerve call $W2 greet.whoami
{"peers":[5897041526096432873,6541516879357713522,7186444655375435858],"worker":7186444655375435858}
$ noxerve call $W2 --key bob greet.whoami
{"peers":[5897041526096432873,6541516879357713522,7186444655375435858],"worker":6541516879357713522}
$ noxerve call $W2 --key bob greet.greeter --invoke null
"hello from worker 6541516879357713522"
```

Worker 1's greeter was lent to the client through worker 2, and invoking it went back to worker 1. A worker can do the same itself: `relay` gets another worker's greeter with a peer call and invokes it. Declared state is replicated: a session opened on worker 1 records its visitor in the `visitors` map, and worker 3 reads it:

```console
$ noxerve call $W3 greet.relay 6541516879357713522
{"ok":"hello from worker 6541516879357713522"}
$ noxerve call $W1 'greet.[constructor]session' '"ada"'
{"ok":"session:1"}
$ noxerve call $W3 greet.seen '"ada"'
6541516879357713522
```

If a worker crashes, the others drop it from their views within a few seconds (at most 10 for three workers) and place its keys on the workers that remain. A call is never repeated on another worker unless it is marked `--idempotent`; `--timeout <seconds>` sets its deadline (10 by default). The frames between runtimes and clients are version 0 and provisional ([protocol.md, section 9](docs/protocol.md#9-frames-between-runtimes-version-0-provisional)).

A minimal `manifest.toml`:

```toml
[service]
id = "org.example.hello"
name = "Hello"
version = "0.1.0"

world = "example:hello/service@0.1.0"

[interfaces]            # the API, declared; pack checks it against the component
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

A node's `settings.toml` states facts, never roles. Without one, the node forms a deployment of its own:

```toml
deployment-seed = "lab"
join = ["quic://192.168.1.10:43100"]   # any member will do

[node]                  # this node's (host's) profile, used by placement
weight = 2
site = "home"
features = ["gpu"]
amounts = { ram-mb = 32000 }

[links.quic]
listen = "[::]:43100"
```

## Documentation

Start with [docs/README.md](docs/README.md). Highlights:

- [Architecture](docs/architecture.md): nodes (hosts), workers, and how a call travels
- [Concepts](docs/concepts.md): node, service, worker, interface, activity, session, peer call, state, NoxDataType
- [Zero center](docs/zero-center.md): no special node, and the coordination ladder
- [Placement and membership](docs/placement.md): who does what, computed from shared inputs and node profiles
- [Replication](docs/replication.md): state kinds, from CRDTs to leaderless quorums
- [Platform](docs/platform.md): what the runtime needs from a host, and link drivers
- [NoxDataType](docs/datatype.md): passing functions between nodes and languages
- [Availability and updates](docs/updates.md): no planned downtime; majority cutover; the rules services follow
- [Packages](docs/packages.md): the `.nox` format and the manifest

## License

Apache License 2.0. See [LICENSE](LICENSE).
