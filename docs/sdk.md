# The Rust SDK

The `noxerve-sdk` crate is what a service written in Rust builds on. Services import it as `noxerve`. It runs on the guest side, inside the worker's WebAssembly component, and builds for `wasm32-wasip2`. A host, a program that embeds the runtime library (`noxerve-runtime`), runs the component.

This SDK is for services shipped as WebAssembly packages. A program written in Rust can also be a worker natively, with no WebAssembly: it embeds the runtime library and registers its functions directly. See [architecture.md](architecture.md#the-runtime-library).

A service author writes two things: the service's API, as a WIT interface, and plain Rust that implements it. The SDK generates the bindings, implements the platform exports every service needs, and wraps the platform imports in small helpers.

## A complete service

This service stores notes in a replicated map. It has four files.

`Cargo.toml`:

```toml
[package]
name = "notes"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
noxerve-sdk = { git = "https://github.com/NoXerve/NoXerve" }
```

`wit/notes.wit`, the API. Its world includes `noxerve:platform/service-worker`:

```wit
package example:notes@0.1.0;

interface notes {
    /// Stores `text` under `key`.
    put: func(key: string, text: string) -> result<_, string>;
    /// The text under `key`, if any.
    get: func(key: string) -> result<option<string>, string>;
}

world service {
    include noxerve:platform/service-worker@0.1.0;
    export notes;
}
```

`manifest.toml` (see [packages.md](packages.md)):

```toml
[service]
id = "org.example.notes"
name = "Notes"
version = "0.1.0"
world = "example:notes/service@0.1.0"

[interfaces]
exports = ["example:notes/notes@0.1.0"]
imports = []

[state.notes]
kind = "map"
```

`src/lib.rs`:

```rust
use exports::example::notes::notes::Guest;
use noxerve::{State, Value};

noxerve::service!(Notes);

struct Notes;

impl noxerve::Service for Notes {}

impl Guest for Notes {
    fn put(key: String, text: String) -> Result<(), String> {
        State::open("notes")?.put(&key, &Value::Text(text))?;
        noxerve::info!("note {key} stored by worker {}", noxerve::my_id());
        Ok(())
    }

    fn get(key: String) -> Result<Option<String>, String> {
        match State::open("notes")?.get(&key)? {
            Some(Value::Text(text)) => Ok(Some(text)),
            Some(other) => Err(format!("not text: {other:?}")),
            None => Ok(None),
        }
    }
}
```

Build the component and pack it with `cargo nox` (install it once with `cargo install --path crates/cargo-nox` from the NoXerve repository):

```sh
cargo build --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/notes.wasm service.wasm
cargo nox pack . -o dist
```

[`examples/hello`](../examples/hello) is a longer example, with a session and a callable.

## What `service!` does

`noxerve::service!(Notes)` does three things:

1. **Bindings.** It runs `wit_bindgen::generate!` for the service's world. It reads the world's name from `world` in the `[service]` table of `manifest.toml`, so the name is written once. `noxerve::service!(Notes, "example:notes/service")` names it explicitly. The platform WIT comes with the SDK, and the service's own WIT is read from its `wit/` directory. The platform imports are mapped to the SDK's own types, so a `noxerve::Payload`, `noxerve::Callable` or `noxerve::Error` passes between the service's code and the SDK unchanged. The service's own interfaces are generated as `wit_bindgen::generate!` always generates them: exported interfaces under `exports::<package>::<name>::<interface>`, each with a `Guest` trait.
2. **Platform exports.** It implements `lifecycle` with the type's `noxerve::Service` hooks, and `callables` with the SDK's callables registry.
3. **Export.** It exports the type as the component's implementation.

The service does not depend on `wit-bindgen` itself: the generated code uses the copy the SDK re-exports.

### Why a macro

wit-bindgen 0.64 offers two ways to share bindings between crates, and the SDK uses both:

- **`with:` mappings.** The SDK generates the platform imports once, and every service's bindings are mapped onto them. This is what makes the SDK's helpers and the service's generated code use the same types. wit-bindgen only maps imports: exported interfaces are always generated in the crate that calls `generate!`. So the `lifecycle` and `callables` traits live in the service, and the SDK cannot implement them from outside.
- **A procedural macro.** Writing the mappings, the path to the platform WIT and the two export implementations by hand would cost every service about 30 lines. `generate!` resolves every path from the directory of the crate that calls it. A `macro_rules!` macro in the SDK cannot supply the SDK's own location, because `env!` in its expansion reads the service's environment. A procedural macro knows where it was built. `service!` uses that to find the platform WIT, then writes the `generate!` call and the two export implementations into the service.

The macro lives in `noxerve-sdk-macros`, because procedural macros need a crate of their own. It has no dependencies.

## The API

### `Service`: start and stop

```rust
impl noxerve::Service for Hello {
    fn start() -> Result<(), noxerve::Error> {
        noxerve::info!("worker {} started", noxerve::my_id());
        Ok(())
    }
    fn stop() {}
}
```

Both methods default to doing nothing, so `impl noxerve::Service for Hello {}` is enough.

### Callables

A callable is a closure of this worker that anyone can hold, pass on, store in replicated state and call later. The runtime library routes every call back to this worker. Here it reaches `callables.invoke`, which runs the closure registered under the handle's local id.

| Function | What it does |
|---|---|
| `callables::new(f) -> Callable` | registers `f` and returns a handle to it |
| `callables::register(f) -> u64` | registers `f` and returns its local id; ids start at 1 and are never reused |
| `callables::handle(id) -> Callable` | a new handle to an id registered earlier |
| `callables::call(&callable, args)` | calls a handle, wherever its callable lives; one of this worker's own runs here, directly |
| `callables::invoke(id, args)` | runs the closure; `service!` connects it to the platform export |
| `callables::drop(id)` | frees the closure; called when no handle to it remains anywhere |

A closure takes a `Payload` and returns `Result<Payload, Error>`:

```rust
fn greeter() -> noxerve::Callable {
    noxerve::callables::new(|_args| {
        noxerve::Payload::encode(&noxerve::Value::Text("hello".into()))
    })
}
```

A closure may register more callables. A callable lives only as long as the worker that created it.

Call a handle with `callables::call` rather than `callable.call`. A worker may hold a handle to one of its own callables, for instance one read back from state. The host cannot run that call, because a component cannot be entered again while it is running: it answers that the callable is the worker's own, and `callables::call` runs the closure in place. Such a call cannot pass callables in its arguments.

### Values and payloads

A `Payload` is the WIT record for a NoxDataType value: CBOR bytes plus the callables the value refers to (see [datatype.md](datatype.md)).

| Function | What it does |
|---|---|
| `Payload::encode(&value)` | encodes a value without callables |
| `Payload::encode_with(&value, callables)` | encodes a value whose `Value::Callable(i)` entries refer to `callables[i]` |
| `payload.decode()` | the value; callable indices refer to `payload.callables` |

`noxerve::Value` is the NoxDataType value from `noxerve-datatype`. A `noxerve::Error` converts into a `String`, so `?` works in functions whose WIT result has a `string` error.

### State

`State` opens an object declared as `[state.<name>]` and reads and writes `Value`s under byte keys. The payload encoding stays hidden:

```rust
let visitors = noxerve::State::open("visitors")?;
visitors.put("ada", &noxerve::Value::Int(7))?;
let seen = visitors.get("ada")?;   // Some(Value::Int(7))
visitors.remove("ada")?;
```

The declared `kind` sets the consistency (see [replication.md](replication.md)). `State::open` fails with `Error::NotFound` when the manifest does not declare the object. Values that carry callables go through `state.store()`, the raw `state.store` handle, with `Payload::encode_with`.

### Storage

```rust
let dir = noxerve::storage::data()?;   // /data
let tmp = noxerve::storage::cache()?;  // /cache
let ui = noxerve::storage::assets()?;  // /assets, read-only
```

Each function returns the fixed path of a space (see [packages.md](packages.md)). If the manifest does not declare the space, or the package has no `assets/` directory, it returns `Error::Denied` with the line to add. A missing declaration then shows up at the first use, not as a file error later. Use `std::fs` for the files themselves.

### Logging

`info!`, `warn!`, `error!`, `debug!` and `trace!` take `format!` arguments and write one line through the platform's `log` interface:

```rust
noxerve::warn!("{} retries left", n);
```

### This worker and its peers

| Function | What it returns |
|---|---|
| `my_id()` | this worker's id |
| `peers()` | the workers of this service in the current view |
| `place(key, k)` | the `k` workers responsible for `key`; every worker computes the same answer without communicating |

### Everything else

`noxerve::platform` holds the raw bindings of the platform imports: `types`, `group` (this worker's id, its peers, placement), `peer` (calls to other members of the group), `state`, `dynamic` (calls by service name) and `log`.

## What you decide, and what you don't

You declare **what** the service is: its interfaces, its state, its `[needs]` and how far it may grow (`[workers] min` and `max`). You never decide **who, where, when or how**: which worker answers a call, which node a worker runs on, when more workers start, or how they reach each other. The SDK has no way to name a node, and you need to know nothing about the nodes. The runtime library makes those choices and keeps the service running and scaled under any node conditions, as long as the service follows the rules below.

## The service rules

[updates.md](updates.md) lists the rules a service follows so that updates and failures never interrupt it. Some of what the SDK does for them is still planned.

| Rule | How the SDK helps |
|---|---|
| **No hidden state.** Durable data lives only in declared `[state]` or `/data`. | `State` and `storage::data()` are the two places to keep data, and both refuse what the manifest does not declare. Memory, sessions and callables last only as long as the worker. |
| **Compatible with the previous version.** | `State` stores self-describing `Value`s, so version N+1 can read what N wrote and match on its shape. Add fields and functions; change them in two steps. `cargo nox pack` compares versions (planned). |
| **Idempotent by default.** | Write each function so that running it twice is harmless: `put` a whole value instead of reading, changing and writing it back. The SDK will retry only idempotent calls (planned). |
| **Export `health` and `drain`.** | Planned: once the platform WIT has them, they become two more `Service` hooks with defaults, which `service!` exports like `start` and `stop`. |
| **Deadlines on every call.** | Planned: a default deadline on every call made through the SDK. |
| **No singletons.** | `place(key, k)` picks the workers responsible for a key, and every worker gets the same answer. `peers()` is the current view, which changes. Use declared registers and locks for anything exclusive. |
| **Start and stop fast.** | `Service::start` and `stop` do nothing unless the service overrides them. Do expensive work lazily, on the first call that needs it. |
| **Any worker may vanish.** | Nothing in the SDK assumes this worker survives: state that others need goes to `State`, and a callable is tied to the worker that made it. |
| **Declared laws hold.** | Planned: function laws beside the WIT interface, combiner laws as Rust traits whose declarations generate their own law tests, and refusals of code that relies on a law it was not given (see [primitives.md](primitives.md#declaring-laws)). |

## How the SDK is built

- `crates/noxerve-sdk` (the library `noxerve`) and `crates/noxerve-sdk/macros` (`noxerve-sdk-macros`) form a workspace of their own. They are not members of the main workspace, because the SDK only means something inside a component. Their unit tests also run natively: `cargo test --manifest-path crates/noxerve-sdk/Cargo.toml --workspace`.
- The SDK reads the platform WIT from `wit/` at the repository root, the same file the runtime library is built from, so the two cannot drift apart.
- `make testdata` rebuilds `examples/hello` with the SDK and refreshes the component that the runtime library's tests run.
