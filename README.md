<p align="center">
  <!-- Width only: with both width and height, GitHub paints a grey placeholder box behind the transparent logo. -->
  <img width="250" src="imgs/NoXerveDark.png" alt="NoXerve"/>
</p>

<p align="center"><b>NoXerve: a self-organizing service system for clusters of any size.</b><br/>
Write a service once, in any language. Ship it as one self-contained package. Its workers find each other, place themselves and recover, fully distributed, with no center, no single point of failure and no planned downtime.</p>

---

> **Status: rewrite in progress.** This is the Rust rewrite. The placement, replication, NoxDataType and package crates work and are tested; the NoXerve runtime hosts a WebAssembly worker in wasmtime; networking between workers is next. The original Node.js prototype (2019–2021) is preserved under the [`legacy-nodejs`](https://github.com/NoXerve/NoXerve/tree/legacy-nodejs) tag. See [docs/roadmap.md](docs/roadmap.md).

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
  noxerve-replication     stamps (fencing tokens) and quorum checks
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

Build and package the example service:

```sh
rustup target add wasm32-wasip2
make example        # builds the component, writes dist/org.noxerve.example.hello-0.1.0.nox
```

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

A node's `settings.toml` states facts, never roles:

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
- [Prior art and novelty](docs/prior-art.md): what is new here and what is not
- [History](docs/history.md): the 2019–2021 Node.js prototype and what changed

## License

Apache License 2.0. See [LICENSE](LICENSE).
