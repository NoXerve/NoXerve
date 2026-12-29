# The Rust SDK

Terms, boundaries, versions and owners are defined in [model.md](model.md).

A service is a thin WebAssembly component. It holds only its own logic, and reaches NoXerve through the SDK. NoXerve is a WebAssembly library that each service links when it loads, like a shared library. The node compiles it once and every worker shares the compiled code through the code cache, while each worker runs in its own WebAssembly VM instance, with NoXerve linked in, in its own sandbox. The SDK is two things, typed stubs generated from WIT and law types that refuse at compile time the code listed in [What does not compile](#what-does-not-compile). The logic behind the stubs (calls, retries, deadlines, encoding, state caching) lives once, in NoXerve, so services written in any language behave the same ([architecture.md](architecture.md#noxerve-and-the-host)).

The `noxerve-sdk` crate is the SDK for Rust. Services import it as `noxerve`. It runs inside the service's WebAssembly component and builds for `wasm32-wasip2`.

**What is built today.** NoXerve is still Rust code (`noxerve-runtime`) that the host embeds as machine code in each worker process, and today's Rust SDK is thicker than stubs and law types, because it compiles parts of that logic into each component itself, such as retries, hedges, gathers, encoding and the callables registry. The move to the WebAssembly library thins it, and what a service writes stays the same; packages built today keep running at the first API level ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library), step 13).

A service author writes plain Rust that implements the service's API, each exported function stating its law by its receiver, `&self` if it reads and `&mut self` if it changes something, and a manifest. The SDK writes the API as a WIT interface from the Rust; an API that several services share is written in WIT first, and the SDK checks the Rust against it. The SDK generates the bindings, implements the platform exports every service needs, and wraps the platform imports in service primitives that help a service follow the [service rules](contract.md#the-contract); it refuses at compile time the code listed in [What does not compile](#what-does-not-compile).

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

`wit/notes.wit`, the API, which the SDK writes from `src/lib.rs` (`NOXERVE_WIT=write cargo build`). Its world includes `noxerve:platform/service-worker`:

```wit
// Written by #[noxerve::service] from the service's impl. Change the
// code, not this file; `NOXERVE_WIT=write cargo build` writes it again.
package example:notes@0.1.0;

interface notes {
    /// Law: once.
    ///
    /// Stores `text` under `key`.
    put: func(key: string, text: string) -> result<_, string>;

    /// Law: read-only.
    ///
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

`src/lib.rs`. Each exported function states its law by its receiver.

```rust
use noxerve::Value;

#[noxerve::service]
struct Notes;

#[noxerve::service]
impl Notes {
    /// Stores `text` under `key`.
    pub fn put(&mut self, key: String, text: String) -> Result<(), String> {
        self.state("notes")?.put(&key, &Value::Text(text))?;
        noxerve::info!("note {key} stored by worker {}", noxerve::my_id());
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

Build the component and pack it with `cargo noxerve` (install it once with `cargo install --path crates/cargo-noxerve` from the NoXerve repository):

```sh
cargo build --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/notes.wasm service.wasm
cargo noxerve pack . -o dist
```

`cargo noxerve pack` reads the laws from the component into the package's manifest, which is where a host reads them.

[`examples/pi`](../examples/pi) is Hello, world in this form, computing π by Monte Carlo. [`examples/hello`](../examples/hello) is a longer example, with a session and a callable, written in the second form, below.

### The second form: `Guest` by hand, laws in the manifest

A service may implement its interface's `Guest` trait by hand, and declare its laws in the `[laws]` table of `manifest.toml` ([Declaring laws](#declaring-laws)). It puts the attribute on its struct only, and implements `noxerve::Service` for the lifecycle hooks:

```rust
use exports::example::notes::notes::Guest;

#[noxerve::service]
struct Notes;

impl noxerve::Service for Notes {}

impl Guest for Notes {
    fn get(key: String) -> Result<Option<String>, String> { /* .. */ }
    // ..
}
```

This form is for what the attribute on the `impl` does not take yet. These are resources, such as sessions, and the `functions::` handles of [Calls](#calls), which are generated from `[laws]`. A service uses one form, and packing refuses a package whose manifest has a `[laws]` table next to laws in the code.

## The layout of a service project

The SDK fixes where everything in a service's project lives, the same for every language and tool. This is the design; today's projects have `manifest.toml`, `wit/` and the built component, as above, and the rest is planned.

| Path | What | Made by |
|---|---|---|
| `manifest.toml` | the service, the laws of its functions, its API levels (`min-level` and `target-level`), its state and its needs | the author; the packer adds its report of the levels the component needs and links |
| `wit/` | the service's own WIT | the author, or the SDK from the code |
| `wit/deps/noxerve/` | NoXerve's WIT at the service's API level, pinned by digest | a `cargo noxerve` command that fetches it for a level (planned) |
| `target/noxerve/bindings/<lang>/` | the generated stubs, views and level types | the SDK's generator; never committed |
| `target/noxerve/component.wasm` | the built component | the language's own build |
| `dist/<id>-<version>.nox` and `.nox.sig` | the package and its signature | `cargo noxerve pack` and `cargo noxerve sign` |
| `noxerve.lock` | the digests of NoXerve's WIT and of the SDK used | the SDK; committed |

### API levels in code

An **API level** is a version of NoXerve's WIT package. Level L is `noxerve:platform@1.L.0`, and every item carries the level that introduced it ([packages.md](packages.md#api-levels)). A service declares `[service] min-level`, the oldest level it runs at, and `target-level`, the level it was built and tested for. The SDK holds the service to `min-level` at compile time (planned, step 13 of the [roadmap](roadmap.md#the-move-to-the-webassembly-library)):

- **A call above `min-level` does not compile** unless it sits under a typed guard, which proves that the group's level has the item, and the error names the item and its level.
- **A guard reads the group's level**, not the node's: each service group runs at one level between `min-level` and `target-level`, raised by a fenced write once every node that hosts it can serve it, so a guard gives the same answer on every worker at one epoch, and a call reads the level once, when it starts.
- **The packer checks the same rule** against the component's imports, so the level a service needs is read from the binary, not taken on trust.

Today's SDK builds components of level 2 only, `noxerve:platform@1.2.0`: a service's manifest declares `min-level = 2`, and its world includes `noxerve:platform/service-worker@1.2.0`, or the service does not compile. It has no level types yet. The host still runs components of level 1, built with the previous SDK, beside those of level 2 for one release.

## What `#[noxerve::service]` does

On the struct, `#[noxerve::service]` does five things:

1. **Bindings.** It runs `wit_bindgen::generate!` for the service's world. It reads the world's name from `world` in the `[service]` table of `manifest.toml`, so the name is written once. `#[noxerve::service(world = "example:notes/service")]` names it explicitly. The platform WIT comes with the SDK, and the service's own WIT is read from its `wit/` directory. The platform imports are mapped to the SDK's own types, so a `noxerve::Payload`, `noxerve::Callable` or `noxerve::Error` passes between the service's code and the SDK unchanged. The service's own interfaces are generated as `wit_bindgen::generate!` always generates them: exported interfaces under `exports::<package>::<name>::<interface>`, each with a `Guest` trait.
2. **Platform exports.** It implements level 2's `lifecycle`, whose `start` is async, with the type's `noxerve::Service` hooks, and level 2's `callables`, whose `invoke` is async, with the SDK's callables registry.
3. **Export.** It exports the type as the component's implementation.
4. **Laws, in the second form.** When `manifest.toml` has a `[laws]` table, it reads the service's WIT and that table, and refuses to compile unless every function the world exports has exactly one valid law and every law names an exported function (see [Declaring laws](#declaring-laws)).
5. **Function handles, in the second form.** For every plain function of an exported interface it generates a handle typed by the function's law, `functions::<interface>::<FUNCTION>`: `functions::notes::GET` is a `Function<Reads>`, and a function declared `idempotent` in `[laws]` a `Function<Idempotent>`. Calls to other workers of the service go through these handles (see [Calls](#calls)).

The struct has no fields, because state, holds and imports are declared in the manifest. The attribute makes it the service's **view**, `Notes<'call, G>`, which is the value each function runs with as `self`. It borrows the call, so neither it nor anything borrowed from it can be kept past the call (`view_escapes`), and its grade `G` is the function's law, `noxerve::law::Reads` for a function that takes `&self` and `noxerve::law::Changes` for one that takes `&mut self`. The view is the call's own, made fresh for each call, so `&mut self` promises nothing it does not keep. The macro hands the body the view shared, whichever receiver the author wrote, so a function that changes spreads, joins and captures `self` as a function that reads does, and what it may do comes from the grade, not the borrow. The author writes `struct Notes` and `impl Notes`, and never names the parameters.

What a function may do is bounded by its grade, at compile time:

- `MayChange`, which only `Changes` has, is what changing needs. A function that takes `&self` and calls a function or a helper that changes does not compile (`change_in_read`, `change_from_read`).
- `CallableFrom<G>` says which functions a function of grade `G` may call. A function that reads may be called from every function, and one that changes only from one that changes. Each exported function is a method of every view that may call it, and its body runs on the view of its own law.

A helper, a function without `pub`, follows the same rule. One that takes `&self`, or no receiver, is on every view, and one that takes `&mut self` only on the views that may change. The view's primitives, `self.state(name)`, `self.invoke(&callable, args)` and `self.manage()`, each with the view's grade, are methods of the trait `noxerve::View`, which every view has and the attribute brings into scope where the `impl` is. They are a trait's so that every name on the view is the service's. A function of the service may take any name, `state`, `invoke` and `manage` among them, and a function of an interface written in WIT first keeps its name. A function of the service comes first on `self`, as a type's own method does before a trait's, so in a service with a function `invoke` the primitive is `View::invoke(self, &callable, args)` ([sdk-next.md](sdk-next.md#every-name-on-the-view-is-the-services)).

On the `impl`, it does six things:

1. **Laws.** Every `pub` function states its law by its receiver. `&self` reads, and is `read-only` in the manifest, and `&mut self` changes something, and is `once`. A `pub` function without either does not compile (`no_receiver`). The law attributes of the previous version, `#[read_only]`, `#[idempotent]` and `#[once]`, do not compile either, and the error says what to write instead (`removed_laws`). Every call already has a request id that its copies share, and NoXerve will derive each changing call's effect key from its place in its call tree, so that every changing call runs exactly once ([sdk-next.md](sdk-next.md#exactly-once-in-noxerve)). Until that is built, a call of a function that changes runs at most once, and `#[once(key = <parameter>)]` on a function that takes `&mut self` keeps the previous version's effect key, so the function runs once for each value of that parameter, and its manifest law is `once` with that `effect-key`. The key names a parameter, and goes on no function that reads and on no helper (`effect_key`). A function that takes `&self` cannot write declared state either, since `self.state(name)` writes only on a view that may change (`write_in_read`).
2. **The interface, from the Rust.** It writes the service's own interface in WIT: each `pub` function, with its parameters, its result and its doc comment, which starts with the function's law for readers (the WIT is never read for laws), under the name `[interfaces].exports` lists in the package of the service's world, and the world, which exports it with the manifest's other exports and imports the manifest's imports. Rust types map as wit-bindgen maps WIT types back: `u64` is `u64`, `String` `string`, `Vec<T>` `list<t>`, `Option<T>` `option<t>`, `Result<T, E>` `result<t, e>`, a tuple a `tuple`, and `noxerve::Result<T>` `result<t, failure>` with level 2's `failure`. An `async fn` is an `async func`. The attribute checks that `wit/<interface>.wit` is what it writes, and refuses to compile when it is not (`stale_wit`), saying the first line that differs; `NOXERVE_WIT=write cargo build` writes it. The file is kept in the repository, so that clients and other languages bind the interface without building the service. When the package of the world has several exports, `#[noxerve::service(interface = "notes")]` names the one the `impl` writes.
3. **Or the interface, from WIT.** An interface that several services implement, or that was designed before its code, is written in WIT, in `wit/` or `wit/deps/`. `#[noxerve::service(wit = "example:shop/cart@1.0.0")]` names it, and the attribute checks the `impl` against it: every function of the interface has a `pub` function, every `pub` function a function of the interface, and their parameters and results the same types (`wit_mismatch`).
4. **The `Guest` trait.** Each function of the interface runs the `pub` function of the same name, on the service. A function may be `async`. It is then an `async func`, which waits on its calls without holding its instance, so other calls run on the instance meanwhile; a function that makes calls is `async`.
5. **Hooks.** A function marked `#[start]` runs when the worker starts, and one marked `#[stop]` before it stops, each on a view of grade `start`, which reads. Every worker runs a hook, so a change made in one would take effect once per worker, and a hook that takes `&mut self` does not compile (`hook_changes`); one-time setup is a function that takes `&mut self`. `#[start]` is `async`, and may wait on calls; `#[stop]` is a plain `fn`, which does not wait, so it makes no call. A service has at most one of each, in any of its `impl`s.
6. **The laws, in the component.** It writes the laws as `[laws]` lines into a custom section of the component, `noxerve:laws`. `cargo noxerve pack` reads them into the package's manifest, and refuses a package that also declares laws in its manifest's `[laws]` table: a law is declared in one place.

The SDK also gives a service `noxerve::Result<T>`, which is `Result<T, noxerve::Error>`, and `noxerve::Error` is level 2's `failure`, whose cases are `NotFound`, `Unavailable`, `Denied`, `Invalid`, `Remote`, `Cancelled` (the call ended by its deadline or its caller's cancel), `Refused`, `Cycle` and `ReadOnly`, where `Denied` is about authority only, `Refused` about a limit, and `ReadOnly` is this worker's refusal of a call, an invocation or a gather that would change something from a call that reads, which every run would meet, so it is never sent again. A refusal of the same kind made on another worker and passed up by a function there comes back as `Invalid`, with a text that starts `read-only:`, as do the refusals of level 1's `state` and `hold`, and a file written in a call that reads fails with the file system's own `read-only` error. It also gives `bail!("..")`, which returns the function's own refusal as `Error::Remote`; `Error::is_unknown()`, which says whether a failed call may still have taken effect; `noxerve::seeded(n)`, draws from a seed that are the same on every worker and in every run (SplitMix64, with its published test vectors); and `noxerve::prelude`, which brings them into scope.

The service does not depend on `wit-bindgen` itself, because the generated code uses the copy the SDK re-exports.

### Typed calls

In the attribute form, every exported function is also a method of `self` that returns a typed call, `noxerve::calls::Call<'call, L, R>`, of the function on a worker of the group. It takes the function's arguments as Rust values and gives its result as one. A function that returns `noxerve::Result<T>` gives `T`, and its error is the call's. Awaiting the call runs it on a worker of the group, the caller included, which NoXerve chooses by load. `.by_key(k)` runs it on the worker that placement ranks first for the key, the caller included, which runs it in place when it is that worker (integers by their big-endian bytes, text by its UTF-8). `.on_all()` runs it on every worker of the group, each once, the others through the host and the caller's own share on the caller. That needs a function that reads, because a worker keeps nothing of its own, and a change made on every worker would take effect once per worker, a number that placement decides, so `on_all` does not compile for a function that changes (`on_all_change`). Its answers have no order, so the `AllWorkers` it gives has `all`, `at_least` and `first`, and no `in_order`.

```rust
let quote = self.price(item.clone()).await?;
let left = self.price(item.clone()).by_key(&item).await?;
let top: Max<u64> = self.price(item).on_all().at_least(2).await?;
```

No call names a worker or sets a retry. A call ends by the deadline of the call it runs for, which the host carries, and NoXerve repeats it only as the callee's law allows. `.within(d)` ends it sooner, and never later. A call made in `#[start]` runs for no call, so it has no deadline to inherit, and it does not compile without `.within(d)` (`start_call_without_within`). A call is a method only of the views whose law may call it (`CallableFrom`), so a function that reads and calls one that changes does not compile (`change_from_read`), and neither does a call kept past the call it runs for (`task_escapes`). A call that placement gives to the caller's own worker runs there, in place, and a call of a `once` function with an effect key, which only the manifest form declares, runs through its effect record. The calls `#[noxerve::service]` generates are made from a view and checked against the view's grade (`new_from_read_only` shows the check). Items whose names begin with `__` are what generated code uses, not an API, because code that calls them by hand can bypass the checks.

`Spread`, from the prelude, runs one task per item of an iterator, and gives a `Gather` of the parts. `all()` combines every part, `at_least(k)` the first `k`, and `first()` gives one. The combiner is the type asked for (`FromParts`). Parts that arrive in any order need a commutative monoid such as `Sum`, `Max`, `Min` or `SetUnion`, and a monoid that is not commutative, such as concatenation, does not compile there (`concat_unordered`). `FromParts` is sealed, so a type combines parts only by the laws it declares with `#[noxerve::laws]`. `.in_order()` puts the parts in the order of the items, where any monoid will do, `.list()` gives them as they are, and `FloatSum` adds floats in that order, because there is no `Sum` of floats (`float_sum`). `noxerve::join!(a, b, ..)` runs a fixed number of tasks and gives a tuple. A failure ends a spread or a join, and drops the tasks still running, which cancels their calls where they run; `first()` and `at_least(k)` drop the rest once they have what they need. There is no `spawn`.

```rust
let inside: Sum<u64> = (0..chunks)
    .spread(|c| self.hits(c).by_key(c))
    .all()
    .await?;
```

The tasks of a spread or a join run at once: each time the component wakes, it polls every task still running, so their calls are in flight together. Arguments and results convert as the host converts WIT values (`noxerve::value`). They cover values, lists, options, results and tuples of up to 12, and the records, variants, enums and flags of the service's WIT, for which the attribute writes the conversions. A function whose types include a resource, a stream, a future or a platform type other than `error` gets no typed call. Callables do not travel in typed calls yet; the second form's `functions::` handles carry them.

### Why a macro

wit-bindgen 0.64 offers two ways to share bindings between crates, and the SDK uses both:

- **`with:` mappings.** The SDK generates the platform imports once, and every service's bindings are mapped onto them. This is what makes the SDK's helpers and the service's generated code use the same types. wit-bindgen only maps imports: exported interfaces are always generated in the crate that calls `generate!`. So the `lifecycle` and `callables` traits live in the service, and the SDK cannot implement them from outside.
- **A procedural macro.** Writing the mappings, the path to the platform WIT and the two export implementations by hand would cost every service about 30 lines. `generate!` resolves every path from the directory of the crate that calls it. A `macro_rules!` macro in the SDK cannot supply the SDK's own location, because `env!` in its expansion reads the service's environment. A procedural macro knows where it was built. `#[noxerve::service]` uses that to find the platform WIT, then writes the `generate!` call and the two export implementations into the service.

The macro lives in `noxerve-sdk-macros`, because procedural macros need a crate of their own, with `#[noxerve::laws]`. It reads the WIT with `wit-parser` and parses the service's Rust with `syn`, both of which wit-bindgen's own macro already builds, and the manifest with `toml`. It finds the manifest in the nearest directory, from the source file up to the crate's directory, that holds a `manifest.toml`, and the service's WIT in that directory's `wit/`.

## Declaring laws

Every function a service exports states what running it twice does. That is its **law**, one of `read-only`, `idempotent` or `once`, with or without an effect key.

| Law | Means | What NoXerve may do |
|---|---|---|
| `read-only` | the function changes nothing; it implies `idempotent` | retry it, send a second copy to another worker (hedge), run copies concurrently |
| `idempotent` | copies of one call have the effect of one, whether they overlap or other calls run between them | retry it and hedge it |
| `once` | it must not run twice for one call | nothing: it is sent to one worker, once, and its failure goes back to the caller |
| `once`, with an effect key | it must not run twice for one value of the key | retry it and hedge it: the callee's NoXerve runs it at most once per key, on whichever worker claims the key first, and answers every other copy with that run's outcome |

A `put` of a whole value to a `merge` map is `idempotent` where its writers accept any order of their puts, because a copy may land after another worker's put, as a concurrent put may. A write to keyed state with `linearizable` consistency is `once`, because a copy that runs after another call's write brings the old value back, which no order of the calls explains. Adding to a balance or charging a card is `once`. A delete from a `merge` map is `idempotent`, because deleting twice leaves the same state as deleting once.

In the attribute form the laws come from the receivers ([A complete service](#a-complete-service)), as `read-only` and `once`, and from `#[once(key = ..)]`, as `once` with an effect key. The second form declares them in the `[laws]` table of `manifest.toml`, where all four are available to services that need them before NoXerve derives effect keys, and to other languages; a package carries them in its manifest either way. The table is keyed by `interface#function`, with the interface named as `[interfaces].exports` names it:

```toml
[laws]
"example:notes/notes@0.1.0#get" = "read-only"
"example:notes/notes@0.1.0#put" = "idempotent"
"example:billing/billing@1.0.0#charge" = { law = "once", effect-key = "order-id" }
"example:hello/greet@0.1.0#[constructor]session" = "once"
"example:hello/greet@0.1.0#[method]session.greet" = "once"
```

`#` separates the interface from the function, as in the Component Model's own export names; resource functions use their Component Model names (`[constructor]session`, `[method]session.greet`, `[static]session.find`). A function the world exports directly is keyed by its name alone. An entry is a law, or a table with `law` and, for a `once` function, `effect-key`, the parameter whose value names the effect, such as an order id. Calls with the same key and the same arguments are one effect. The callee's NoXerve claims the key in its effect records before the function runs, and every later copy of the call, on any worker, answers with the recorded outcome, while the record is kept (until every call tree that used it is 1,024 calls behind on the worker where it began; [foundations.md, R8](foundations.md#r8-effect-keys)). A call with the same key and other arguments is refused with `invalid`. A run cut short by a crash is recorded as one that may or may not have taken effect, and is never run again for that key.

There is no default law. A function without one is refused three times over. `#[noxerve::service]` does not compile, naming each function without a receiver, or each function missing from `[laws]`; `cargo noxerve pack` refuses the component; and a host refuses to install the package. Unknown laws, laws for functions the component does not export, and an `effect-key` that is not a parameter of its function are refused the same way.

**The callee's law is authoritative.** NoXerve, on the node that runs the service, reads the laws from its package and attaches each function's law to its routing. It retries or hedges a call only if the function's law is `read-only` or `idempotent`, or `once` with an effect key. A caller cannot make a `once` function repeatable, because the `idempotent` flag of the call frame is only a hint (see [protocol.md](protocol.md#93-calls-and-their-routing)).

**Why laws in the package's manifest, and not a laws file beside the WIT.** The package is what a host installs and what NoXerve reads, and a package holds the manifest, the component and assets, not the WIT sources. Laws in the manifest therefore travel with the code they describe, and are read and checked in one place, next to `[interfaces].exports`, whose names they use, with the same refusal of unknown keys. The WIT stays standard, so any language binds it. In Rust, the attribute keeps each law next to its function, and the component carries it to the package. A caller does not need the callee's laws to be safe, because the callee decides.

Laws of combiners, the operations that merge partial results, are declared in Rust, as types ([Combiners and their laws](#combiners-and-their-laws)).

## Who may call

A call presents its caller's credential, and NoXerve, on the node that runs the service, checks it against the root cluster's trust set before the function runs (see [protocol.md](protocol.md#149-credentials-on-calls)). The `[access]` table of `manifest.toml` says who may call each function, with the same keys as `[laws]`, and `*` for every function without an entry:

```toml
[access]
"*" = ["authenticated"]
"example:notes/notes@0.1.0#get" = ["anyone"]
"example:notes/notes@0.1.0#purge" = ["group:admins", "subject:ops"]
```

| Entry | Admits |
|---|---|
| `anyone` | every caller, with or without a credential |
| `authenticated` | every caller with a valid credential |
| `group:<name>` | a caller in that group |
| `subject:<name>` | that subject |

A call that no entry admits runs only if the root cluster's policy allows it; otherwise it fails with `denied`, and the function never sees it. Without `[access]`, every function is open to anyone, and the policy plays no part. `cargo noxerve pack` refuses an entry that names a function the component does not export.

The function reads who called with `noxerve::caller()`, which gives the subject, the groups, the credential's id and the issuer's key, or `None` for a call without a credential.

```rust
fn purge() -> Result<(), String> {
    let who = noxerve::caller().ok_or("no caller")?;
    noxerve::info!("{} purges the notes", who.subject);
    Ok(())
}
```

The calls a function makes to other workers of its service, and in kernel mode to other services, carry the same caller, because a service acts as its caller, never as itself.

## The API

### `Service`: start and stop

```rust
impl noxerve::Service for Hello {
    async fn start() -> Result<(), noxerve::Error> {
        noxerve::info!("worker {} started", noxerve::my_id());
        Ok(())
    }
    fn stop() {}
}
```

Both methods default to doing nothing, so `impl noxerve::Service for Hello {}` is enough. `start` may wait on calls, each with `.within(d)`, since it runs for no call: a typed call without one does not compile, and a call through a `functions::` handle without one is refused when it runs. `stop` does not wait, so it makes no call.

### Calls

In the second form, a call to another worker of the service goes through the function's handle, which `#[noxerve::service]` generates from `[laws]`. Awaiting it makes the call, from an `async` function:

```rust
use noxerve::{Payload, Value};

// The arguments: a list, one value per parameter.
let args = Payload::encode(&Value::List(vec![Value::Text(key.clone())]))?;

// read-only: the worker responsible for the key runs it, or the next in
// rank while that one is overloaded.
let text = functions::notes::GET.call_key(&key, args).await?;

// once, with the order id as its effect key: its handle is
// `Function<Keyed>`; the callee charges each order once, and a second
// copy answers with the first charge's receipt.
let order = Payload::encode(&Value::List(vec![Value::Text(order_id)]))?;
let receipt = functions::billing::CHARGE.call_any(order).await?;
```

| Method | What it does |
|---|---|
| `F.call_key(key, args)` | a call on the worker responsible for `key`: the first placement ranks, unless NoXerve sees it overloaded (bounded loads), then the next in rank |
| `F.call_any(args)` | a call on any worker, which NoXerve chooses by load |
| `F.broadcast(args)` | a call on every worker of the group, all at once, which gives a [`Gather`](#gathers); only a function that reads has it (`broadcast_change`) |
| `.within(d)` | ends the call `d` from when it goes out, if the deadline it inherits is later; it never extends it |

No call names its worker. NoXerve picks it, by key or by load, and a service cannot pick it instead (rule G1). No call sets a retry or a hedge: NoXerve sends a call again, to another worker, only as the callee's law allows (rule S2).

A call ends by the deadline of the call it runs for, which the host carries into every call a component makes, or by the sooner one `.within(d)` states (rule S3). A call made in `start` runs for no call: it needs `.within(d)`. For these handles, `F.call_any`, `F.call_key` and `F.broadcast`, that is checked when the call runs, not when it compiles: the host refuses one without a bound with `invalid`. Typed calls check it at compile time ([Typed calls](#typed-calls)). A `.within(d)` past the host's limit of a day leaves the inherited deadline as it is; in `start`, where there is none, the host refuses it with `invalid`. When the deadline passes, the call fails with `cancelled`, and a call that fails may or may not have run. Dropping a call that is in flight cancels it where it runs. A call whose arguments carry callables is sent once, because a handle cannot be copied.

### Gathers

In the manifest form a broadcast gives a `Gather<T>` of the parts that came back and the failures. It keeps the parts in the order of their encoded bytes, compared bytewise and lexicographically with a prefix first, and the failures with the definite ones first, then by kind and text, so a gather of the same answers is the same in every run. Parts whose bytes are equal but whose callables differ keep the order they arrived in, as a guest cannot tell one callable from another. `all()` and `at_least(k)` check how many answered, `first()` takes the first part in that order, and `map` and `try_map` change each part with a `Fn`, which keeps nothing from one part to the next (`map_keeps_state`). The attribute form's `noxerve::calls::Gather<'call, R, O>` combines its parts as they arrive, and its types allow only what that order cannot change ([Typed calls](#typed-calls)). Only its `all`, with a commutative combiner, gives the same answer in every run, while `first` and `at_least(k)` take whichever answers come first. Both forms give the failures in the same fixed order.

```rust
use noxerve::algebra::Sum;

let parts = functions::index::COUNT.broadcast(args).await;
let total: Sum<u64> = parts
    .at_least(2)?
    .try_map(|p| match p.decode()? {
        Value::Int(n) => Ok(Sum(n as u64)),
        other => Err(noxerve::Error::Invalid(format!("{other:?}"))),
    })
    .reduce();
```

The parts of a broadcast are `Unordered`, because they arrive in any order. `reduce()` combines them, and asks the parts' type for the laws the order needs. Unordered parts need a `CommutativeMonoid`. No order of a broadcast's replies is the same in every run, so a gather of them cannot be put in one, and a combiner that is only a `Monoid` cannot fold them (`broadcast_in_order`). `reduce` takes no closure, because a closure states no laws. In the attribute form, `spread`, `join!` and `on_all` give the same combiners, typed ([Typed calls](#typed-calls)).

### Combiners and their laws

A combiner is a type with `Combine::combine(self, other) -> Self`. Its laws are traits of `noxerve::algebra`:

| Trait | Law | Licenses |
|---|---|---|
| `Associative` | `(a ⊕ b) ⊕ c == a ⊕ (b ⊕ c)` | splitting parts anywhere, combining in a tree |
| `Identity` | `e ⊕ a == a == a ⊕ e` | combining no parts |
| `Commutative` | `a ⊕ b == b ⊕ a` | combining parts in arrival order |
| `Idempotent` | `a ⊕ a == a` | parts that arrive more than once |

`Monoid` is associative with an identity, `CommutativeMonoid` adds commutativity, and `Lattice` adds idempotence. The laws hold by construction for `Max`, `Min`, `Sum` (of integers, wrapping; there is no `Sum` of floating-point numbers, whose addition is not associative, as [L44](facts.md#layer-5-calls)), `SetUnion`, `MapUnion` (with the laws of its values) and tuples of combiners. A combiner of your own declares its laws with an attribute that also tests them:

```rust
#[derive(Clone, Debug, Default, PartialEq)]
#[noxerve::laws(associative, commutative, identity = Mean::default(), tested_by = means)]
struct Mean { sum: i64, count: u64 } // a monoid; the mean itself is not

impl noxerve::algebra::Combine for Mean {
    fn combine(self, other: Self) -> Self {
        Mean { sum: self.sum + other.sum, count: self.count + other.count }
    }
}

fn means() -> Vec<Mean> {
    vec![Mean::default(), Mean { sum: 3, count: 1 }, Mean { sum: -7, count: 4 }]
}
```

The attribute implements the law traits it names, and generates a `#[test]` that checks each declared law on every pair and triple of the samples that `tested_by` returns. Without `tested_by` it does not compile, and the law traits cannot be implemented by hand, so no law is declared without its test. A test catches a false law on the samples it is given, so include the identity and values on both sides of any edge the combiner has.

### Callables

A callable is an async closure of this worker that anyone can hold, pass on, store in replicated state and call later. NoXerve routes every call back to this worker. Here it reaches `callables.invoke`, which runs the closure registered under the handle's local id.

| Function | What it does |
|---|---|
| `callables::new(f) -> Callable` | registers `f` and returns a handle to it |
| `callables::register(f) -> u64` | registers `f` and returns its local id; ids start at 1 and are never reused |
| `callables::handle(id) -> Callable` | a new handle to an id registered earlier |
| `self.invoke(&callable, args).await` | calls a handle, wherever its callable lives, this worker included, from a function that takes `&mut self`. A service whose laws are in its manifest uses `Service::invoke` |
| `callables::invoke(id, args).await` | runs the closure; `#[noxerve::service]` connects it to the platform export |
| `callables::drop(id)` | frees the closure; called when no handle to it remains anywhere |

A closure takes a `Payload` and returns `Result<Payload, Error>`. It is async, so it may make calls and invoke callables with `.await`, and its worker runs other calls while it waits. Only the `async` before its parameters sets it apart from a plain closure:

```rust
fn greeter() -> noxerve::Callable {
    noxerve::callables::new(async |_args| {
        noxerve::Payload::encode(&noxerve::Value::Text("hello".into()))
    })
}
```

Before, the same closure was written `callables::new(|_args| { ... })` and could not wait, and `self.invoke(&callable, args)` returned at once. Now `callables::new(async |_args| { ... })` registers it, and `self.invoke(&callable, args).await` calls it. Nothing else changes in how it is written, and no type needs naming.

What changes is when it runs. Two runs of one closure, or a closure and the call that invoked it, may now run at the same time in one worker, each going on while the other waits. A closure that captures an `Rc<RefCell<_>>` and holds a mutable borrow of it across an `.await` panics when another run borrows it, and the panic traps the instance. Keep what runs share in NoXerve state, or borrow it only between awaits. Rule 5 of [many calls at once in one worker](sdk-next.md#many-calls-at-once-in-one-worker) says why.

A closure may register more callables. A callable lives only as long as the worker that created it.

Call a handle with `self.invoke` rather than `callable.call`. A callable runs under the law of the call that created it, and the types take the safe side, so only a function that changes something calls one. `self.invoke` in a function that takes `&self` does not compile, and in a call whose law is `read-only` the host refuses every callable created in a call that changes something, whatever the form or the language. A worker may hold a handle to one of its own callables, for instance one read back from state, and invokes it as any other. The invocation gives up the worker while it waits, so the closure runs as another call of the worker, under the law of the call that created it. So does a callable that calls back into a worker whose call is waiting on it, which then never waits on itself.

### Values and payloads

A `Payload` is the WIT record for a NoxDataType value, made of CBOR bytes plus the callables the value refers to (see [datatype.md](datatype.md)).

| Function | What it does |
|---|---|
| `Payload::encode(&value)` | encodes a value without callables |
| `Payload::encode_with(&value, callables)` | encodes a value whose `Value::Callable(i)` entries refer to `callables[i]` |
| `payload.decode()` | the value; callable indices refer to `payload.callables` |

`noxerve::Value` is the NoxDataType value from `noxerve-datatype`. A `noxerve::Error` converts into a `String`, so `?` works in functions whose WIT result has a `string` error.

### State

`self.state(name)` opens an object declared as `[state.<name>]`, which reads and writes `Value`s under byte keys. What it returns, like a callable, is a handle, that is, the typed form of a resource in the worker's own table ([handles.md](handles.md#in-one-worker)). The payload encoding stays hidden:

```rust
pub fn visit(&mut self, name: String) -> noxerve::Result<()> {
    let visitors = self.state("visitors")?;
    visitors.put(&name, &noxerve::Value::Int(7))?;
    let seen = visitors.get(&name)?;   // Some(Value::Int(7))
    visitors.remove(&name)?;
    Ok(())
}
```

The object has the grade of the function that opened it. Every function may `get`, and only a function that takes `&mut self` may `put` or `remove`, so a write in a function that takes `&self` does not compile (`write_in_read`). A service whose laws are in its manifest's `[laws]` opens state with its struct's own `state(name)`, such as `Hello::state("visitors")`, because its functions have no grade. The declared `kind` sets the consistency (see [replication.md](replication.md)). Opening fails with `Error::NotFound` when the manifest does not declare the object. Values that carry callables go through `state.store()`, the raw `state.store` handle, with `Payload::encode_with`, which only a function that changes has.

Writes are merges. `put` writes a whole value, and copies of a `map` that receive the same writes agree, in any order. There is no read-modify-write, because a value that is read, changed and written back loses the writes other workers made in between, and a retry applies the change twice. `visitors.update(key, |v| ...)` does not compile, and the error says why. Keep parts that change independently under separate keys.

### Storage

```rust
let dir = noxerve::storage::data()?;   // /data
let tmp = noxerve::storage::cache()?;  // /cache
let ui = noxerve::storage::assets()?;  // /assets, read-only
```

Each function returns the fixed path of a space (see [packages.md](packages.md#storage-fixed-places-not-arbitrary-paths)). If the manifest does not declare the space, or the package has no `assets/` directory, it returns `Error::Denied` with the line to add. A missing declaration then shows up at the first use, not as a file error later. Use `std::fs` for the files themselves.

A file write is a change, so it belongs in a function that takes `&mut self`, but types do not see `std::fs`, and a write there in a function that takes `&self` compiles. The host refuses it when it runs, with `read-only`, as it refuses every change from a call whose law is `read-only`. The accessors below are to give the folders with the function's grade, writable only from a function that changes, though a write by a literal path will still pass them.

A service sees fixed folders only, `/data`, `/cache`, `/tmp`, `/assets`, `/spaces/<name>` and, for the content it accepts, `/content/<kind>/<id>` ([content.md](content.md), planned), and nothing else of the node. Accessors generated from the manifest are to replace these functions (planned), so that a folder the manifest does not declare has no accessor and its use does not compile. Today `/data`, `/cache` and `/assets` exist.

### Holds

Holds are leaving the author's surface. Keyed objects, one live copy per key, will cover what they do, and only an object that acts on something outside NoXerve will see a fence token ([sdk-next.md](sdk-next.md#objects-one-live-copy-per-key)). Until then they are in `noxerve::interim`, a module that goes away once objects exist, and not in the prelude.

A hold declared as `[holds.<name>]` in the manifest lets one worker act at a time ([primitives.md](primitives.md#hold)). A service whose laws are in its manifest's `[laws]` opens it with its struct's own `holding(name, key)`, such as `Hello::holding("turn", None)`; a service whose laws are in its code has no holds, so a function that takes `&self` cannot take one. `acquire` contends until this worker holds it, and `try_acquire` takes it only if it is free; both give a `Token`, whose `stamp()` (the epoch) and `certificate()` go with every effect the holder sends to a fenced sink. `confirm` asks a majority of the voters whether the epoch is still this worker's, and `release` gives it up. For a hold declared with `assign = "runtime"`, NoXerve keeps the hold on one worker at a time; the service exports `noxerve:platform/holds` and implements the `noxerve::interim::Holds` trait, whose `held` and `lost` tell the worker when it holds the hold and when it lost it.

### Logging

`info!`, `warn!`, `error!`, `debug!` and `trace!` take `format!` arguments and write one line through the platform's `log` interface:

```rust
noxerve::warn!("{} retries left", n);
```

### This worker and its peers

| Function | What it returns |
|---|---|
| `my_id()` | this worker's id, for logs and status |
| `peers()` | the workers of this service in the current view, for logs and status |
| `caller()` | who made the call this worker is running, as its credential says (see [Who may call](#who-may-call)) |

No call or hold takes a worker id, so a service may not route by these. A call reaches the worker responsible for a key with `call_key`, and a hold's `handover` goes to the worker NoXerve places next for it.

### Everything else

`noxerve::platform` holds the raw bindings of the platform imports `types`, `group` (this worker's id, its peers), `state`, `hold` and `log`. The raw `peer` import is not part of the SDK's API, because its calls carry neither a deadline nor a law, so calls to other workers go through [function handles](#calls).

### Kernel mode

`noxerve::kernel` holds the kernel interfaces, for a service in kernel mode only (see [packages.md](packages.md#kernel-mode)). Its world includes `noxerve:platform/kernel-worker@0.1.0`, and its manifest says `mode = "kernel"`. `#[noxerve::service]` maps the platform interfaces that the world imports, so the same macro builds both kinds of service.

```rust
use noxerve::kernel::dynamic;

// Every service of the root cluster, and what one of them exports.
for s in dynamic::services()? {
    noxerve::info!("{} {} exports {:?}", s.id, s.version, s.exports);
}
let description = dynamic::describe("org.noxerve.example.hello")?.decode()?;

// A call by name: the arguments are a list, one value per parameter.
let hi = noxerve::Value::Text("hi".into());
let args = noxerve::Payload::encode(&noxerve::Value::List(vec![hi]))?;
let returned = dynamic::call("org.noxerve.example.hello", "greet.echo", args)?;
let echoed = returned.value.decode()?;

// The deployment, through its service manager.
let deployment = self.manage().status()?;
```

`self.manage()` opens the service management contract with the function's grade. `status` and `logs` read, and `start`, `stop`, `apply` and `rollback` change the deployment, so they compile only in a function that takes `&mut self`. A service whose laws are in its manifest uses `Service::manage()`. In a call whose law is `read-only`, the host refuses each change, and a `dynamic::call` of a function that is not read-only, before it is sent, whatever the form or the language.

These calls are not typed by the callee's laws in the SDK, unlike [function handles](#calls). NoXerve reads the callee's law from its description and sends a call again only when the law allows it, and it ends every call by its own deadline. A session the callee returns comes back as a `dynamic::Session`; dropping it closes the session.

A call made while the service runs a call for a caller presents that caller's credential, narrowed by NoXerve to calls of the service called (for the service manager, to calls and to managing services) and to this worker's peer ID; a call made for no caller presents none. A shell in kernel mode therefore acts as its user, and the callee checks the user's credential as its own (see [protocol.md](protocol.md#99-service-descriptions-and-calls-between-services)).

## What you decide, and what you don't

You declare **what** the service is, through its interfaces, its state, its `[needs]` and how far it may grow (`[workers] min` and `max`). You never decide **who, where, when or how**, such as which worker answers a call, which node a worker runs on, when more workers start, or how they reach each other. The SDK has no way to name a node, since it has no node type, no address and no per-node placement, and you need to know nothing about the nodes. NoXerve makes those choices and keeps the service running while enough eligible nodes are up and connected ([contract.md](contract.md#the-contract)), as long as the service follows the rules below; scaling the service between `min` and `max` is planned (G10). How often a call is repeated is NoXerve's choice, by the callee's law (principle 2); no call has a setting for it.

## The service rules

The [contract](contract.md#the-contract) lists the rules a service follows so that updates and failures never interrupt it, and [updates.md](updates.md) explains them. The SDK enforces what it can by construction, with a required argument, a trait bound, a missing method, or a refusal at compile or pack time. Some of what it does for the rules is still planned.

| Rule | How the SDK helps |
|---|---|
| S1. **No hidden state.** Durable data lives only in declared state. | `State` opens only what the manifest declares, and is the place for data other workers need. `storage::data()` (`/data`) survives a restart or an upgrade on the same node, not a move to another node, so keep there only what the worker can rebuild ([packages.md](packages.md)). Memory, sessions and callables last only as long as the worker. |
| S2. **Safe to repeat by default.** | Every exported function states its law, by its receiver in Rust or in `[laws]`; a service with a function that has none does not compile, and does not pack. A call ends as an answer, a definite failure, or an unknown outcome (`Error::is_unknown`). A call that changes something runs at most once today, or once per key with `#[once(key = ..)]`, so an unknown outcome of a call without a key must not be sent again blindly; with derived effect keys (planned) the same call sent again is safe. No call has a retry or a hedge, since NoXerve repeats a call only when the callee's law allows it. State takes whole values: `put`, and no read-modify-write. |
| S3. **Deadlines on every call.** | Every call ends by the deadline of the call it runs for, which the host carries, or sooner with `.within(d)`; service code sets no other duration. A call made in `start`, which runs for no call, does not compile without `.within(d)`. |
| S4. **No singletons.** | Use declared holds ([Holds](#holds)) for anything exclusive, and linearizable keyed state for a single value. `call_key` reaches the worker responsible for a key, which NoXerve picks, and `peers()` is the current view, which changes, so neither is a lock. |
| S5. **Start and stop fast.** | `Service::start` and `stop` do nothing unless the service overrides them. Do expensive work lazily, on the first call that needs it. |
| S6. **Any worker may vanish.** | Nothing in the SDK assumes this worker survives: state that others need goes to `State`, and a callable is tied to the worker that made it. Answers gathered from several workers are unordered, and reducing them needs a combiner whose result does not depend on which answered first. |
| S7. **Compatible with the previous version.** | `State` stores self-describing `Value`s, so version N+1 can read what N wrote and match on its shape. Add fields and functions; change them in two steps. `cargo noxerve pack --previous` refuses a version that breaks the previous one's callers or state without a new major version ([packages.md](packages.md#evolution)). |
| S8. **Declared laws hold.** | Each exported function's law is stated by its receiver or in `[laws]` (see [Declaring laws](#declaring-laws)), and `#[noxerve::service]` and `cargo noxerve pack` refuse a function without one. A combiner's laws are declared with `#[noxerve::laws(..)]`, which generates their law test. Code that relies on a law it was not given does not compile (below). |
| S9. **One mechanism each.** | The SDK offers declared state, holds and deadlines for copies, agreement and rhythm. It does not check that a service runs no replication or heartbeat of its own over calls. |
| S10. **Granted interfaces only.** | The host and the sandbox enforce it. `#[noxerve::service]` binds only the interfaces the service's world imports, and the kernel interfaces only for a world that includes `kernel-worker` ([Kernel mode](#kernel-mode)). |

## What does not compile

Each case below is a test that checks the code is refused, with the error it gives. Each is a compile-fail case in `crates/noxerve-sdk/tests/ui`, run with `trybuild`, except the last row, which is the macro's unit test `every_function_needs_a_law`.

| Code | Error |
|---|---|
| a call made in `start` without `.within(d)` (`start_call_without_within`) | ``Call<'_, Reads, u64, Unbounded>` is not a future``, with the note ``unsatisfied requirement: `Unbounded: Bounded` `` (rule S3) |
| `.by(..)`, `noxerve::Deadline` or `noxerve::scope` (`no_duration`) | ``no method named `by` found`` (rule S3) |
| `.retry(..)` or `.hedge_after(..)` (`retry_removed`, `hedge_removed`) | ``no method named `retry` found`` (rule S2) |
| `reduce` on unordered parts whose type is a monoid but not commutative | ``... cannot reduce parts in order `Unordered` `` and ``the trait `Commutative` is not implemented`` |
| `reduce` with a closure | `this method takes 0 arguments` |
| `update(key, \|v\| ..)` on declared state | ``declared state has no read-modify-write `update` `` (rule S2) |
| `#[noxerve::laws(..)]` without `tested_by` | `` `#[noxerve::laws]` needs `tested_by = <function>` `` |
| a law trait implemented by hand | `the laws of ... are not declared` |
| a call to a named worker | ``no method named `call` found`` (guarantee G1) |
| asking which workers placement gives a key | ``cannot find function `place` `` (guarantee G1) |
| a raw call through `peer` or `call` | ``cannot find `peer` in `platform` ``, ``cannot find `call` in `platform` `` |
| an exported function without a law in `[laws]` | `every exported function declares one law ...`, naming each function |
| a `pub` function without `&self` or `&mut self`, in the attribute form (`no_receiver`) | `` `greet` takes `&self` first if it reads, or `&mut self` if it changes something `` |
| a receiver written `self: &mut Self`, or `self` by value (`receiver_form`) | `` `charge` takes `&self` if it reads, or `&mut self` if it changes something, written so, since the receiver states the law `` |
| a law attribute of the previous version (`removed_laws`) | `` `#[once]` is gone, since a function that changes something takes `&mut self`; its calls run at most once today, and exactly once, under an effect key NoXerve derives, is planned; until then `#[once(key = <parameter>)]` names an effect key ``, and for `#[idempotent]` that its calls lose the retries and hedges it gave |
| a hook that takes `&mut self` (`hook_changes`) | `` `start` takes `&self`, since every worker runs a hook, and a change made there would take effect once per worker; make one-time setup a function that takes `&mut self` `` |
| a field in a service's struct (`undeclared_field`) | ``a service's struct has no fields in this version of the SDK`` |
| a service's own interface in `wit/` that is not what its `impl` writes (`stale_wit`) | ``wit/greet.wit is not the WIT this `impl` writes: at line 7, ...`` |
| an `impl` whose types are not those of the shared WIT it names (`wit_mismatch`) | ``... parameter `name` is `string` in `example:ui/greet@0.1.0`; this type is `u32` in WIT`` |
| a function that reads calling a helper or a function that changes (`change_in_read`, `change_from_read`) | ``a function that takes `&self` reads, and changes nothing, but this changes something`` |
| a service's view kept past its call (`view_escapes`) | ``borrowed data escapes outside of method`` |
| `on_all` or a broadcast of a function that changes (`on_all_change`, `broadcast_change`) | `` only a function that reads may be called on every worker `` |
| a combiner that is not commutative, over parts in any order (`concat_unordered`) | `` `Concat` cannot combine the parts of a gather in order `Unordered` `` |
| a `Sum` of floats (`float_sum`) | ``no `Sum` of `f64`: `Sum` adds integers, and addition of floats is not associative`` |
| a typed call kept past the call it runs for (`task_escapes`) | ``borrowed data escapes outside of method`` |

`cargo noxerve pack` also refuses a package whose manifest has a `[laws]` table next to laws declared in the code (`pack_refuses_laws_declared_twice`).

Exclusive effects need a hold's token ([Holds](#holds)), whose epoch a fenced sink checks; a token type per declared hold, so that only its token reaches its sink, is planned, so that rule has no case here. Epochs grow, but not always by one. A sink compares them, and nothing may count on the next number.

## Planned

- **Deadlines for callables and kernel calls.** Callable invocations and `dynamic` calls will carry the caller's deadline to NoXerve, as the `peer` calls do; today NoXerve gives each its own deadline of 10 seconds.
- **π's speedup, measured.** The calls of a spread run at once; a check that π on 5 workers takes at most a third of its time on one, counted in the steps of the deterministic runtime core, waits on that core.
- **Streams**, with at-least-once delivery typed: `fold` over such a stream will need a `Lattice` or keyed items.
- **State by kind.** Typed handles for each declared kind, generated from `[state]`: custom kinds as `Lattice` types that merge; compare-and-set on a `register`; counters and sets.
- **Typed holds.** A token type per declared hold, the only way to write to its fenced sink.
- **`health` and `drain`.** Two more `Service` hooks with defaults, once the platform WIT has them, which `#[noxerve::service]` exports like `start` and `stop`.
- **Generated law tests by property.** `tested_by` naming a generator of random values, besides a list of samples, and `#[derive(Lattice)]` for structs of lattices.

## How the SDK is built

The SDK has two parts, and both are made when the service is built:

- **Typed stubs**, generated from WIT: NoXerve's WIT (today the platform WIT in `wit/` at the repository root, later the WIT of the service's API level in `wit/deps/noxerve/`), and the service's own WIT in its `wit/` directory. `#[noxerve::service]` generates the bindings and a typed handle for each exported function ([What `#[noxerve::service]` does](#what-noxerveservice-does)). A stub hands its call to NoXerve and decides nothing itself.
- **Law types**: the traits of `noxerve::algebra`, the function handles and typed calls, typed by each function's law, and the calls of `start`, which can be awaited only once they have a bound. Level types are to join them (planned), so that code that calls an item above the service's `min-level` without a guard does not compile ([API levels in code](#api-levels-in-code)). They cost nothing when the service runs; they make code that breaks a law fail to compile.

An SDK for another language has the same two parts, generated from the same WIT, so services in every language reach the same NoXerve and behave alike. Only the Rust SDK exists today, and it still carries some of the logic itself (see the start of this page).

**Clients.** A program that only calls services, such as a command-line tool, is a client, not a service, and the SDK is not for it. Every client language is to load one WebAssembly client component through a WebAssembly runtime of its own (wasmtime-py for Python, jco for JavaScript, and so on), so that clients too share one implementation and per-language client libraries go away. Today the Rust client in `noxerve-runtime` and [`clients/python`](../clients/python) are separate implementations ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library), step 6).

In the repository:

- `crates/noxerve-sdk` (the library `noxerve`) and `crates/noxerve-sdk/macros` (`noxerve-sdk-macros`) form a workspace of their own. They are not part of the main workspace, because the SDK only means something inside a component. Their unit tests also run outside a component, on the build machine: `cargo test --manifest-path crates/noxerve-sdk/Cargo.toml --workspace`.
- The SDK reads the platform WIT from `wit/` at the repository root, the same file NoXerve's Rust code is built from, so the two cannot drift apart.
- `make testdata` builds `examples/hello`, `examples/files` and `examples/pi` with the SDK and prints the variables that name them, `NOXERVE_HELLO_WASM`, `NOXERVE_FILES_WASM` and `NOXERVE_PI_WASM`, for the tests that run them. No component is checked in: CI builds them from source before the tests, and outside CI a test without its component is skipped.
- `cargo +1.100 test --manifest-path crates/noxerve-sdk/Cargo.toml --test rules` runs the compile-fail cases. The expected errors are rustc's text, which changes between Rust releases, so they are written for one release, named in `tests/ui/rustc-version`; under another release the cases are skipped (CI runs them under that release). After changing an error message, or the release, `TRYBUILD=overwrite` rewrites the expected errors.
