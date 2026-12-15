<p align="center">
  <!-- Width only: with both width and height, GitHub paints a grey placeholder box behind the transparent logo. -->
  <img width="250" src="imgs/NoXerveDark.png" alt="NoXerve"/>
</p>

<p align="center"><b>A self-organizing service system for clusters of any size.</b><br/>
Write a service once, in any language. Install it like an app. Its workers find each other, place themselves and recover without a control plane.</p>

<p align="center">NoXerve project is powered by Tapiocafox.</p>

---

> **Status: rewrite in progress.** This is the Rust rewrite. The placement, replication, NoxDataType and package crates work and are tested; the runtime that hosts WebAssembly services is a skeleton. The original Node.js prototype (2019–2021) is preserved under the [`legacy-nodejs`](https://github.com/NoXerve/NoXerve/tree/legacy-nodejs) tag. See [docs/roadmap.md](docs/roadmap.md).

## What NoXerve is

NoXerve runs **installable services across a cluster of machines**, with no control plane:

- A **service** is an installable package: a WebAssembly component plus a manifest that declares what it needs and what it may do.
- A service runs as many **workers** on many machines. They find each other and divide the work by deterministic placement.
- Clients, called **activities**, reach a service through its declared interface.
- **NoxDataType** values carry callable handles (object capabilities) that stay valid across machines.
- Each machine runs one **NoXerve runtime**. Together the runtimes form a distributed operating system in which no node is special.

Services are WebAssembly components. The contract between a service and the runtime is a [WIT](wit/noxerve.wit) interface, so a service can be written in Rust, Go, Python, JavaScript, C#, C or anything else that compiles to a WASI component.

Nothing in a deployment is provisioned as a scheduler, registry or broker. Every runtime computes the same placement from shared inputs, and the coordination roles that remain (who agrees on membership) rotate through the workers themselves. As the original project put it: *distributed not for decentralization, but for scalability and self-adoption*.

## How it fits together

```text
┌──────────────────── machine A ────────────────────┐   ┌──── machine B ────┐
│ ┌─────────┐ ┌─────────┐ ┌─────────┐               │   │ ┌─────────┐       │
│ │ service │ │ service │ │ service │  .wasm        │   │ │ service │  ...  │
│ │ worker  │ │ worker  │ │ worker  │  components   │   │ │ worker  │       │
│ └────┬────┘ └────┬────┘ └────┬────┘               │   │ └────┬────┘       │
│      └───── noxerve:agent WIT interface ──┘       │   │      │            │
│ ┌───────────────────────────────────────────────┐ │   │ ┌────┴──────────┐ │
│ │ NoXerve runtime (Rust, wasmtime)              │◄┼───┼►│ NoXerve       │ │
│ │ placement · replication · NoxDataType · packages · net│ │   │ │ runtime       │ │
│ └───────────────────────────────────────────────┘ │   │ └───────────────┘ │
└───────────────────────────────────────────────────┘   └───────────────────┘
          runtimes connect peer-to-peer (QUIC + mutual TLS); no central server
```

## Repository layout

```text
wit/noxerve.wit           the service ⇄ runtime contract (WIT)
crates/
  noxerve-placement       rendezvous placement, membership views, rotating master group
  noxerve-replication     epoch-fenced quorum records (successor of the Absence Tolerance Record)
  noxerve-datatype            values that carry callable handles (CBOR + handle table)
  noxerve-pkg             .nox packages: manifest, pack, inspect, unpack
  noxerve-net             peer-to-peer transport interfaces (QUIC planned)
  noxerve-runtime         the per-machine runtime (skeleton)
  noxerve-cli             the `noxerve` command
examples/hello            a service written against the WIT interface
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
kind = "map"

[workers]
min = 2
replicas = 3
```

## Documentation

Start with [docs/README.md](docs/README.md). Highlights:

- [Architecture](docs/architecture.md): runtime, services, workers, and how a call travels
- [Concepts](docs/concepts.md): service, worker, interface, activity, session, peer call, state, NoxDataType
- [Placement and membership](docs/placement.md): how workers agree on who does what without a coordinator
- [Replication](docs/replication.md): quorum records with epochs
- [NoxDataType](docs/datatype.md): passing functions between machines and languages
- [Packages](docs/packages.md): the `.nox` format and the manifest
- [Prior art and novelty](docs/prior-art.md): what is new here and what is not
- [History](docs/history.md): the 2019–2021 Node.js prototype and what changed

## License

Apache License 2.0. See [LICENSE](LICENSE).
