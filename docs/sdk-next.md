# The next Rust SDK

Status: in progress. This is a design for review, built step by step; [Built so far](#built-so-far) says which of the steps below are built. [sdk.md](sdk.md) describes the SDK that exists. This document replaces it once the steps in [Order of work](#order-of-work) are done.

A NoXerve program should read like the problem it solves, with nothing about the network in it. The next SDK has one goal for the code a person writes and five rules for what it refuses.

**The goal: clean by default, powerful when needed.** A service is a Rust struct and an `impl`. A function's law is one word above it. A call to another worker reads like a method call. Fanning work out and combining the results is one expression, and the type of the result picks the combiner. Declared state and holds are fields of `self`.

**The rules:**

1. **A service never chooses a worker.** No call, hold or query takes or returns a worker to act on. Placement belongs to NoXerve ([design principle 1](README.md#design-principles), guarantee G1).
2. **No durations and no clocks in service code.** A wait ends on an event: a reply, a cancel, a membership verdict or a closed link. Deadlines exist. They are set at the edge by the program that makes the outermost call, and the host carries them into everything a component does. Every call ends by its parent's remaining deadline, or by one the caller states, never later. Nothing decides correctness by time ([logical time](decisions.md#what-noxerve-does-not-build)).
3. **NoXerve chooses repetition.** The callee's declared law decides how often a call is retried and whether a second copy goes out. The caller has no setting for either ([design principle 2](README.md#design-principles), guarantees G3 and G11).
4. **Wrong code fails before it runs.** The Rust compiler refuses what it can. `cargo noxerve pack` refuses what it cannot, on the compiled component, for every language. The host refuses the rest at the call, with an error that names the rule.
5. **Situation first.** The author starts from what the service must do and picks the service primitive for that situation. Scope is a value and never a place.

## Hello, world

The first program estimates π by Monte Carlo over every worker of the group, and says hello with the number. The homepage's "Hello, world." page shows this program.

`Cargo.toml`:

```toml
[package]
name = "pi"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
noxerve-sdk = { git = "https://github.com/NoXerve/NoXerve" }
```

`manifest.toml`:

```toml
[service]
id = "org.example.pi"
name = "Pi"
package = "example:pi"
```

`src/lib.rs`:

```rust
//! Hello, world: π by Monte Carlo, spread over every worker.

use noxerve::prelude::*;

/// Points drawn in each chunk.
const POINTS: u64 = 1 << 20;

#[noxerve::service]
struct Pi;

#[noxerve::service]
impl Pi {
    /// How many of a chunk's points fall inside the quarter circle. The
    /// points are drawn from the chunk's number, so every run of a chunk,
    /// on any worker, counts the same.
    #[read_only]
    pub fn hits(&self, chunk: u64) -> u64 {
        let mut draws = noxerve::seeded(chunk);
        (0..POINTS)
            .filter(|_| {
                let (x, y) = (draws.u64() >> 33, draws.u64() >> 33);
                x * x + y * y < 1 << 62
            })
            .count() as u64
    }

    /// Hello, world, with π estimated from `chunks` chunks.
    #[read_only]
    pub async fn hello(&self, chunks: u64) -> Result<String> {
        let inside: Sum<u64> = (0..chunks)
            .spread(|c| self.hits(c).by_key(c))
            .all()
            .await?;
        let pi = 4.0 * inside.0 as f64 / (chunks * POINTS) as f64;
        Ok(format!("Hello, world. π ≈ {pi:.5}, from {chunks} chunks."))
    }
}
```

The whole program is these three files. There is no WIT file to write, no laws table, no payload to encode or decode, no duration and no worker. The SDK writes `wit/pi.wit` from the code, with `NOXERVE_WIT=write cargo build`, and every build checks it (see [The interface is written once](#the-interface-is-written-once)), and the package's manifest gets its laws from the attributes.

A program at the edge calls it and states how long it is willing to wait:

```rust
let pi = worker.client::<Pi>().deadline(Duration::from_secs(60));
println!("{}", pi.hello(1000).await?);
```

It prints `Hello, world. π ≈ 3.14…, from 1000 chunks.` The digits are fixed by the seeds. The homepage takes them from a run of the built SDK, because `noxerve::seeded`'s generator is part of what the first step builds.

### What it shows

**The program never names a node, so it runs unchanged on 3 or 300.** `by_key(c)` gives chunk `c` to the worker that placement ranks first for the key `c`, unless that worker is overloaded. With 3 workers each gets about a third of the chunks, and with 300 each gets a few. The number of chunks is part of the question, not of the deployment.

**Killing a node during a run gives the same π, digit for digit.**

- A chunk whose worker dies is sent on to the next worker for its key, because `hits` is `read-only`.
- That worker draws the same points from the same seed and counts the same hits.
- The hits are added as integers, and integer addition is associative and commutative, so the total does not depend on which worker answered or in what order.
- The one division by floats happens at the end, on identical integers.
- If the killed node was running `hello` itself, the edge's call fails over in the same way: `hello` is `read-only` too, so it runs again elsewhere and gives the same bits.

**The combiner's laws are checked.**

- `Sum<u64>` is a commutative monoid by construction.
- Annotating the result as `Vec<u64>` does not compile, because a gather's parts arrive in any order and a list is not commutative.
- A `Sum<f64>` does not exist, because float addition is not associative ([L44](facts.md#layer-5-calls)).
- A combiner of the service's own is declared with its laws, which the compiler requires and `cargo noxerve pack` tests on the compiled code.

**The law, not the code, decides what a failure does.**

- Change `#[read_only]` on `hits` to `#[once]`, and `hello` no longer compiles: ``a `read-only` function cannot call `once` function `hits`: a second copy of `hello` would run it again``.
- Mark `hello` `#[once]` too, and it compiles. Now a chunk whose worker dies is not run again. `hello` fails with `Error::Unavailable`, naming the chunk whose outcome is unknown, and the edge does not retry `hello` either.
- Nothing else in the program changed.

**`hits` is `read-only`, not `idempotent`, on purpose.** It writes nothing, and `read-only` is the strongest law: it also lets NoXerve run two copies at once and send a second copy to a free worker. A `read-only` function such as `hello` can only call `read-only` functions, so `hits` being `idempotent` would make `hello` `idempotent` too.

**Before the asynchronous platform interface lands, there is no speedup yet.** Until a component can wait on several calls at once, `spread` runs the chunks one after another, each on the worker its key gives. That is one of the schedules a task group allows. Everything above already holds: the same π on any number of nodes, the same π after a crash, the refusals and the failure behaviour. But 300 nodes take as long as one, plus a hop per chunk. The step that makes the speedup real is [Order of work, step 14](#order-of-work), the asynchronous platform interface. Then the chunks run at once on every worker, and the program does not change.

**A chunk whose key lands on the worker running `hello` runs in place.** That worker is busy with `hello`, so a hop to it would wait for itself. A call to a `read-only`, `idempotent` or unkeyed `once` function that lands on its caller's own worker therefore runs there as a nested call ([Calls](#calls)). A keyed `once` function never runs in place: a body run there writes no effect record.

### Before and after

The same service, written against the SDK that exists:

```rust
use std::time::Duration;
use exports::example::pi::pi::Guest;
use noxerve::{Error, Payload, Value, algebra::Sum};

noxerve::service!(Pi);
struct Pi;
impl noxerve::Service for Pi {}

const POINTS: u64 = 1 << 20;

impl Guest for Pi {
    fn hits(chunk: u64) -> u64 { /* the same eight lines */ }

    fn hello(chunks: u64) -> Result<String, String> {
        let gather = noxerve::scope(Duration::from_secs(60), |s| {
            for c in 0..chunks {
                let args = Payload::encode(&Value::List(vec![Value::Int(c as i64)]))?;
                s.spawn(functions::pi::HITS.call_key(c.to_be_bytes(), args));
            }
            Ok(())
        })?;
        let inside: Sum<u64> = gather
            .all()?
            .map(|p| match p.decode()? {
                Value::Int(n) => Ok(Sum(n as u64)),
                other => Err(Error::Invalid(format!("not a count: {other:?}"))),
            })
            .collect::<Result<_, _>>()?;
        let pi = 4.0 * inside.0 as f64 / (chunks * POINTS) as f64;
        Ok(format!("Hello, world. π ≈ {pi:.5}, from {chunks} chunks."))
    }
}
```

It also needs a `wit/pi.wit` of 12 lines and a `[laws]` table. Of its roughly 30 lines of Rust, 8 are the problem. The rest is payloads, a duration, a handle constant, and the plumbing between `Guest` and `service!`. The next SDK keeps the 8 lines and removes the rest.

## The syntax decisions, ranked

These are ranked by how much boilerplate each one removes across `examples/hello`, `examples/pair`, `examples/hold`, the fifteen challenges and π. Each is checked against the principles in [Check against the principles](#check-against-the-principles).

| Rank | Decision | What it removes |
|---|---|---|
| 1 | **Typed calls from the function's signature.** `self.hits(c)` is a call value typed by the callee's law and result. `.by_key(k)`, `.on_all()` and `.scope(..)` route it, and `.await` runs it. | All `Payload::encode`, `decode` and `Value` matching on calls and results, and the handle constants. This is about a third of the lines in `hello`, `pair` and the challenges. |
| 2 | **Declared state and holds as fields of `self`.** `#[merge] notes: Keyed<String, String>` is the declaration. In a method, `self.notes` is a handle typed by its kind, its value type and the method's law. | `State::open("name")?`, `worker.map(NAME)?`, the string constants, `Value` in and out of state, and the `[state]` and `[holds]` tables for Rust services. |
| 3 | **Laws as attributes, compiled into the component.** `#[read_only]`, `#[idempotent]`, `#[once]` and `#[once(key = booking)]`. | The `[laws]` table, `service!` together with `impl Guest`, and `Functions::new().add_with(name, law, closure)` with its `Arc` clones. |
| 4 | **The interface is written once.** The `impl` generates the WIT, or checks itself against a WIT the author wrote. | A WIT file kept by hand beside the code, for services whose interface is their own. |
| 5 | **Fan-out and reduce as one expression.** `iter.spread(f).all().await?`, with the combiner chosen by the result's type and its laws checked by trait bounds. | Hand-written gather loops, `scope(within, ..)`, per-task `spawn`, `.map(..).reduce()`, and the `missing` lists of challenge 8. |
| 6 | **Deadlines inherited.** A call made while serving a call ends by that call's deadline. The edge states one, `start` states one for each of its calls, and any call may state a shorter one. | `Duration` imports, `.within(..)` on every call and the budget of every task group. |
| 7 | **No repetition settings.** | `.retry(n)` and `.hedge_after(d)`. |
| 8 | **Hooks that are futures, cancelled when the hold is lost.** | The `thread_local!` holder state of `hello`, the `held` and `lost` bookkeeping, and the contend loop of `hold`. |
| 9 | **One error type and `?` everywhere.** `noxerve::Result<T>`, `bail!`. | `map_err(\|e\| format!("{e:?}"))` and `Result<_, String>` conversions. |
| 10 | **Workers in Rust code on the same surface.** `Worker::builder(..).serve::<Pair>()` | Hand-registered closures, and `peer.call(worker, "name", vec![Value::..], vec![])`. |

### What stays explicit, on purpose

Some things are visible in every program because they are decisions only the author can make.

- **The law of every function.** It is one word, and it is required: an exported function without one does not compile. The law is the contract that licenses retries, second copies and in-place runs, and NoXerve cannot infer it ([L45](facts.md#layer-6-service-interface)).
- **The effect key of a `once` function that may be repeated.** `#[once(key = booking)]` says what makes two calls the same effect. Only the domain knows: a booking id, a payment id, a message id.
- **The deadline at the edge.** `client.deadline(d)` is required on a call that no call is waiting for. How long a person or a program is willing to wait is a policy of the edge, so it is stated there once and carried everywhere else.
- **The consistency of each state field.** `#[merge]` or `#[linearizable]` is the rung of the ladder, and so the cost of every write. The author must see that cost.
- **How a call is routed: `by_key(k)`, any worker (the default), or `on_all()`.** Routing by key keeps related work together. This is a choice about data, not about workers.
- **`.await` and `?`.** Every point where a call can wait, fail or be cancelled is visible, and dropping a future is how cancellation happens.

### How the same shape reaches other languages

Each Rust form has a language-independent source of truth. Another language's bindings generator produces the same shape from it, and the packer and the host enforce the same rules ([design principle 14](README.md#design-principles)).

| Rust | What carries it for every language | What another language's bindings give |
|---|---|---|
| `pub fn` in the `#[noxerve::service] impl` | the generated WIT interface | the exported function, as NoXerve's bindings for that language generate it over `wit-bindgen` |
| `#[read_only]` and the other law attributes | the package manifest's `[laws]`. The Rust attributes reach it through a `noxerve:laws` custom section, which the packer reads. Other languages write `[laws]` in `manifest.toml`. | the same law, and the host refuses imports the law does not allow |
| `self.hits(c).by_key(c)` | the WIT 0.2 `call` interface: a target record and the callee's typed arguments | a generated stub per function with `by_key`, `on_all` and `scope` |
| `.spread(f).all()` | the `call` interface's `gather` | a helper over the stubs. Combiner laws are checked by the packer's law tests, not by types |
| `#[merge] notes: Keyed<..>` | the package manifest's `[state]`. Rust attributes reach it through the custom section, and other languages write it in `manifest.toml`. | a generated handle per declared object |
| a deadline at the edge | the call frame | the client library's call options |

Each name is declared once. A function's law, a state object or a hold is declared either by a Rust attribute or in `manifest.toml`, and `cargo noxerve pack` refuses a package that declares it in both.

## Situation to service primitive

An author starts here. Each row names the service primitive and the line to write. The sections below give its law and what is refused.

| Situation | Service primitive | What to write | Rung |
|---|---|---|---|
| Answer a call | an exported function with its law | `#[read_only] pub fn f(&self, ..)` | none |
| Ask the worker responsible for a key | call by key | `self.f(x).by_key(&k).await?` | 1, advisory |
| Ask any worker | call | `self.f(x).await?` | 1, advisory |
| Ask every worker, and combine | call to all; gather | `let t: Max<u64> = self.f(x).on_all().all().await?` | 1 |
| Split work and combine it | spread | `let t: Sum<u64> = items.spread(\|i\| self.f(i).by_key(i)).all().await?` | 1 |
| Run two things at once | join | `let (a, b) = noxerve::join!(self.f(x), self.g(y))?` | none |
| Call another service | import | `#[import] billing: Service<pay::Billing>`, then `self.billing.charge(..).await?` | 1 |
| Keep data that merges | keyed state, merge | `#[merge] notes: Keyed<K, V>`, then `self.notes.put(&k, &v)` | 2 |
| Count, or collect a set, from every worker | keyed state, merge counter or set | `#[merge(counter)] views: Keyed<K, u64>`, then `self.views.add(&k, 1)` | 2 |
| Need the exact latest value, or change it only if unchanged | keyed state, linearizable | `#[linearizable] seats: Keyed<K, V>`, then `self.seats.modify(&k, \|v\| ..)` | 3; compare-and-set 4 |
| Keep a history, in each writer's order | log | `#[log] events: Log<E>`, then `self.events.append(&e)` | 2 |
| Keep large bytes | blob | `#[blobs] files: Blobs`, then `self.files.put(reader)` | 2 |
| Follow changes of state | watch | `self.notes.watch(prefix, cursor)` | 2 |
| Let only one worker act | hold, and fenced effects | `#[hold] ledger: Hold`, then `let t = self.ledger.acquire().await?` | 3 |
| Keep one live object per key | keyed object | `#[object] carts: Objects<K, Cart>`, then `self.carts.at(&k).add(..).await?` | 3 |
| Repeat an effect safely | effect key | `#[once(key = id)]`, then `self.key("label")` for a callee | 3 |
| Hand work back to a caller | callable | `self.callable(\|this, a\| async { .. })` | none |
| Know who called | caller | `noxerve::caller()` | none |

The rungs are those of the [coordination ladder](zero-center.md#the-coordination-ladder): 1 computed, 2 coordination-free, 3 leaderless quorum, 4 leaderless consensus.

## The developer's surface

Everything a service author touches is listed here. Each service primitive comes with the situation it is for, its law, what is refused and where, and the [design principles](README.md#design-principles) it serves.

### The service: a struct and an `impl`

A service is declared by two attributes, both named `#[noxerve::service]`:

- **On a struct.** Its fields are what the service declares: state, holds, imported services, keyed objects, and data kept in one worker's memory. A service with none of these is a unit struct.
- **On the `impl`.** Its `pub` functions are the exported interface, each with a law attribute. Functions that are not `pub` are helpers.

```rust
#[noxerve::service]
struct Shop {
    /// Stock per item: the exact latest count, changed by compare-and-set.
    #[linearizable] stock: Keyed<String, u32>,
    /// Orders by id: each written once, read anywhere.
    #[merge] orders: Keyed<String, Order>,
    /// One worker at a time runs the nightly report.
    #[hold(assign)] reporter: Hold,
    /// The billing service.
    #[import] billing: Service<pay::Billing>,
    /// The currency this worker prices in, read at start: lost when the worker stops, never shared.
    #[memory] currency: String,
}
```

| Field attribute | Declares | `self.<field>` is |
|---|---|---|
| `#[merge]`, `#[merge(counter)]`, `#[merge(set)]`, `#[merge(with = T)]` | keyed state that merges: by last writer, as a counter, as a set, or by a declared lattice `T` | `Table<G, Merge<..>, K, V>` |
| `#[linearizable]` | keyed state at rung 3 | `Table<G, Linearizable, K, V>` |
| `#[linearizable] x: Register<V>` | one linearizable value | `Table<G, Linearizable, (), V>` with key-less methods |
| `#[log]`, `#[blobs]` | a log or a blob store | `Log<G, E>`, `Blobs<G>` |
| `#[fenced_by(hold)]` on any linearizable field | that the hold's token is needed to write it | `Table<G, FencedBy<hold::H>, K, V>` |
| `#[hold]`, `#[hold(assign)]`, `#[hold(voters = n)]` | a hold that workers contend for, or that NoXerve assigns | `Hold<G, hold::H>` |
| `#[object]` | a keyed object | `Objects<G, K, O>` |
| `#[import]` | a service this one calls, and its version range | `Service<G, I>` with a stub per function |
| `#[memory]` | data in this worker's memory only, set at start and read by its calls. It is lost on restart, never replicated, and is a cache at most (rule S1). It holds no cell, lock or atomic, because a worker runs several calls at once ([Many calls at once in one worker](#many-calls-at-once-in-one-worker)). | the field itself |
| `#[scope(machine)]` on state | a copy per node instead of per group | the same, with a narrower scope |

The macro rewrites the struct into `Shop<'call, G>`. Each field gets the handle type for the grade `G` of the function being run. Inside a method, `self` is the call's view of the service: it borrows the running call and is typed by the method's law. The author writes `struct Shop` and `impl Shop` and never names the generics.

A helper, which is a function without `pub`, is compiled for every grade it is called from. A helper that needs more than reads states the least law it needs, as in `#[once] fn change(&self, ..)`.

**Refused.**

| Code | Where | Error |
|---|---|---|
| a `pub` function without a law attribute | compile | ``every exported function needs a law: add `#[read_only]`, `#[idempotent]` or `#[once]` `` |
| a field without an attribute | compile | ``declare what `stock` is: `#[merge]`, `#[linearizable]`, `#[memory]` or another`` |
| a name declared both by an attribute and in `manifest.toml` | pack | names both places |
| `#[memory]` holding a `Token` or another call's view | compile | `Token` and the view do not outlive their call |
| a field whose type is a cell, a lock or an atomic (`Cell`, `RefCell`, `Mutex`, `RwLock`, `OnceCell`, `OnceLock`, `Atomic*` and the like) | compile | ``` `count`: `Cell` is interior mutability, which would let one call change what another call sees ``` (`interior_field`) |

**Serves:** principle 1 (a service declares what it is, and code reaches only what is declared), decision checklist question 4 (each declaration has one place), principle 16 (generated code inlines into the call, and the SDK stays one module).

### The interface is written once

There are two ways to state an interface, and either way the code and the WIT cannot drift apart.

- **Rust first.** This is the default for an interface that only this service exports.
  - `NOXERVE_WIT=write cargo build` writes `wit/<name>.wit` from the `pub` functions and their documentation.
  - The types map directly: `u64` to `u64`, `String` to `string`, `Vec<T>` to `list<T>`, `Option<T>` to `option<T>`, and `noxerve::Result<T>` to `result<T, error>`.
  - Structs and enums map with `#[derive(noxerve::Record)]` and `#[derive(noxerve::Variant)]`, and `Callable<A, R>` maps to `callable`.
  - The macro refuses to compile if the checked-in WIT differs from what the code would write, so every interface change shows in review as a WIT diff.
- **WIT first.** This is for an interface that several services export or that is designed before its code. `#[noxerve::service(wit = "example:kv/kv@1.0.0")]` checks each `pub` function against the WIT and refuses one that is missing, extra or typed differently.

The generated WIT includes each function's law as the first line of its documentation, for readers. It is generated and never read back. The package manifest is where laws are kept.

### Laws and grades

**Situation.** Every exported function runs for some call, and what it may do depends on its declared law.

**Law.** A function's law is its grade in the ordered monoid of [foundations.md, section 11](foundations.md#11-calls): read-only ≤ idempotent ≤ once. The SDK splits `once` in two, according to whether the function names an effect key. The two differ inside the function, not outside it:

| Attribute | Manifest | Outside: what NoXerve may do with a call | Inside: what the function may do |
|---|---|---|---|
| `#[read_only]` | `read-only` | retry, send a second copy, run copies at once, run in place | read state, call `read-only` functions, log |
| `#[idempotent]` | `idempotent` | retry, send a second copy, run in place | the above; write merge state with whole-value `put`, `remove` and `merge`; call `idempotent` functions, and keyed `once` functions with a derived key; make callables |
| `#[once(key = p)]` | `once` with `effect-key = "p"` | retry and send a second copy, since the callee runs once per key; never run in place, since only its effect record takes each key once | everything: linearizable writes, compare-and-set, holds, fenced writes, and calls of any law. `self.key(..)` derives from this call's own key. |
| `#[once]` | `once` | run in place, once: its caller is `once`, so the caller's body runs at most once (per key), and so does the call | everything. `self.key(..)` derives from the call's root. |

The grade is a type parameter of `self`, and every handle's methods carry bounds on it. A write in a `read-only` function is not a run-time check: the method does not exist on that handle's type. The bounds carry `#[diagnostic::on_unimplemented]` messages, so the error names the rule instead of a trait.

```rust
// noxerve::law
pub struct ReadOnly;
pub struct Idempotent;
pub struct Keyed;
pub struct Once;

/// A law, which is also the grade of `self`.
pub trait Law: sealed::Sealed {}
/// May write merge state and make repeatable calls: Idempotent, Keyed, Once.
pub trait MayMerge: Law {}
/// May act at rung 3 and above, and call unkeyed `once` functions: Keyed, Once.
pub trait MayAct: MayMerge {}
/// `Self` may be called from a function of grade `G`.
pub trait CallableFrom<G: Law>: Law {}
```

`CallableFrom<G>` holds as follows:

- `ReadOnly` may be called from every grade.
- `Idempotent` and `Keyed` may be called from `Idempotent`, `Keyed` and `Once`.
- `Once` may be called only from `Keyed` and `Once`.

A keyed callee's stub takes an `EffectKey` for its key parameter. So an `idempotent` function that calls a keyed function stays idempotent: every copy of the caller derives the same key, and the callee replays its first answer.

**What the grade does not see.** Rust cannot tell that a function reads a key and then writes a value computed from it, and a read followed by a write is not idempotent in general ([foundations.md, section 11](foundations.md#11-calls)). Three things cover that gap:

- Merge state has no read-modify-write method.
- `cargo noxerve pack` runs every `read-only` and `idempotent` function twice, and again after other writes ([Law checks at pack time](#law-checks-at-pack-time)).
- The host refuses, in an `idempotent` call, a whole-value write to a merge key that the same call read first.

**Refused.**

| Code | Where | Error |
|---|---|---|
| a write, a compare-and-set, a hold operation or a call that is not `read-only`, in a `read-only` function | compile | ``a `read-only` function writes nothing: `put` needs an `idempotent` or `once` function`` |
| an unkeyed `once` call from an `idempotent` function | compile | ``an `idempotent` function cannot call `once` function `charge` without an effect key: a second copy of this call would run it again`` |
| a linearizable write or a compare-and-set from an `idempotent` function | compile | ``a write to linearizable state is `once`: a copy that runs after another write brings the old value back`` |
| keeping `self`, or a handle borrowed from it, past the call | compile | borrow errors: the view borrows the call |
| any of these, from another language | host | the call fails with `denied`, naming the function's law and the import it used |

**Serves:** principle 2 (laws are declared, and code that relies on a law it was not given does not compile), restraint in [the principle stated formally](foundations.md#the-principle-stated-formally) (a function cannot take a freedom its law does not give), principle 14 (the host enforces the same table for every language).

### Calls

**Situation.** One worker needs a result, or an effect, from another worker of the service or from another service.

**Law.** The callee's law decides what NoXerve may do.

- It repeats a call only where the law allows (G3).
- It sends a call on to other workers when one fails or is lost, up to three.
- It sends a second copy to the next worker once the first has been overtaken by a counted number of the caller's later calls, and never after an elapsed time.
- Choosing the worker is rung 1 and advisory: a disagreement costs a forward. Correctness that depends on who answers rests on a hold, never on routing.

For each exported function, and each function of an imported service, `self` has a method that takes the function's arguments and returns a call value:

```rust
/// A call: a function, its typed arguments, a target and a scope.
/// The only constructors are the generated stubs.
#[must_use = "a call runs when it is awaited or spread"]
pub struct Call<'call, L: Law, R> { /* .. */ }

impl<'call, L: Law, R> Call<'call, L, R> {
    /// The worker responsible for `key`, unless it is overloaded.
    pub fn by_key(self, key: impl AsKey) -> Self;
    /// Every worker in scope, each once; the answers are gathered.
    pub fn on_all(self) -> Gather<'call, R>;
    /// The part of the group the call may go to. The default is `Scope::Group`.
    pub fn scope(self, scope: Scope) -> Self;
}
/// Awaiting a call runs it: on any worker, chosen by counted load, unless routed.
impl<'call, L: Law, R> IntoFuture for Call<'call, L, R> {
    type Output = Result<R>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    Group,   // the whole group
    Machine, // the group's workers on this worker's node
}
```

Here are a call to any worker, a call by key, and a call to every worker:

```rust
let quote = self.price(&item).await?;
let left = self.left(&event).by_key(&event).await?;
let total: Sum<u64> = self.count(&query).on_all().all().await?;
```

**How a call ends.** A call ends in one of these ways:

- its reply arrives;
- it is cancelled, which happens when its future is dropped by a `spread` or `join!` that already has what it needs, or by the call it runs for;
- membership declares its worker dead or gone;
- the link to its worker closes;
- the deadline of the call it runs for passes. The host carries that deadline.

**Every call ends by its parent's remaining deadline, or by one the caller states, never later.** A caller may state a shorter bound for one call, `.within(d)`, which the `call` import takes as `shorten`. It can only end the call sooner. A call made outside any call, from `start`, has no deadline to inherit, so it must state its own. The host refuses such a call without one with `invalid`, naming the rule (`a_call_outside_any_call_without_a_bound_is_refused`). The SDK requires `.within(d)` there at compile time too: a call made in `start` without one does not compile (`start_call_without_within`). A nested call has the deadline of its call, or the sooner one it states (`a_nested_call_has_the_deadline_of_its_call_or_a_sooner_one`). When a call's deadline passes, or its caller goes away, the host cancels it where it runs, and its waits on the host end, which frees its slot (`a_running_call_is_dropped_when_its_deadline_passes`). Level 1's `peer` interface is released and keeps its own rule in a component of level 1: a call without `within` ends by the host's deadline. In a component of level 2, its calls and the callables it invokes end by the deadline of the call they are made for too, or sooner, and end with that call when it is cancelled (`a_level_one_call_from_level_two_ends_by_the_deadline_of_its_call`).

**Calls that come back.** A hosted component runs one call at a time, until the asynchronous platform interface lets it run several. Two rules cover calls that come back to a worker:

- **Run in place.** A call to a `read-only`, `idempotent` or unkeyed `once` function that routes to its caller's own worker runs there, as a nested call. Rule S1 makes this correct, because such a function holds nothing bound to the instance. An unkeyed `once` callee is called only from a `once` caller, which is never repeated, so it still runs once. π relies on it.
- **A keyed `once` function runs in place only through its effect record.** Its effect record is what takes each key once, whichever worker a copy reaches. A body that the bindings ran in place would write none, and a retried `idempotent` caller alone in its group would run it twice for one key. So the bindings never run its body themselves, and `on_all` does not compile for it (`on_all_keyed`). Through the `call` import, NoXerve itself runs such a call on the caller's worker when routing sends it there. It runs as a task of the same instance, through its effect record, which is written and checked exactly as for a remote callee ([Many calls at once in one worker](#many-calls-at-once-in-one-worker)).
- **Refused at once.** Any other call whose path comes back to a worker that is waiting in the same call tree is refused with `Error::Cycle`. The error names the path as `service.function` at each hop, and there is no setting for re-entry. Each call carries its path from its root, as it already carries its root ([R8](foundations.md#r8-effect-keys)), so the refusal needs no message of its own. For now the path is kept within one worker only, so only a chain of calls in place is refused as a cycle. A chain across workers (A → B → A) is not refused yet, and ends by a worker's budget or by the deadline ([Known limits](#many-calls-at-once-in-one-worker)).

**Refused.**

| Code | Where | Error |
|---|---|---|
| a call naming a worker; asking which workers placement gives a key | compile | ``no method named `on_worker` ``, ``cannot find function `place` `` (G1) |
| `.retry(n)`, `.hedge_after(d)`, `.by(t)` | compile | ``no method named `retry` found``. The note says NoXerve repeats calls by the callee's law. |
| a call from `start` without `.within(d)` | compile | `start_call_without_within`; the host refuses it with `invalid` too |
| a call value that is never awaited or spread | compile, as a warning that CI denies | ``unused `Call` that must be used`` |
| a function of a service the struct does not import | compile | ``no field `billing` on `Shop` `` |
| an import whose exporter's law is weaker than the one the stub was generated with | host, at link time | the package does not start, naming the function and both laws |
| a call that would wait for itself | runtime | `Error::Cycle`, at once |
| a component that imports `wasi:clocks` | pack | `services read no clock: waits end on events`, naming the import |

**Not in the first steps.** These forms join the SDK only once NoXerve serves them. Until then they are absent, rather than present and failing at run time:

- a share target, which is select's exact and sampled shares;
- a scope at a cluster's radius;
- reply streams;
- one-way notices.

**Serves:**

- principle 1 (no target names a worker, and placement is computed);
- principle 2 (retries and second copies belong to NoXerve and follow the law);
- principle 5 (routing is a pure function of the view and counted load);
- principle 7 (every wait ends on an event);
- principle 11 (no call needs a particular worker);
- [R7](foundations.md#r7-task-groups-partly-planned) (dropping a future cancels its call and everything under it).

### Spread, join and combiners

**Situation.** A function does several things at once: it splits work over many workers, calls several services, or reads several keys.

**Law.** [R7](foundations.md#r7-task-groups-partly-planned), without budgets:

- No task outlives its group.
- An error in one task cancels the others and is raised in the group.
- A gather that has what it asked for cancels the rest.
- Cancellation flows only down.
- Running the tasks one after another is always one correct way to run them at once (a · b ≤ a ‖ b).

A gather is an unordered bag, so reducing it needs a commutative monoid, and parts that may arrive more than once need a lattice ([foundations.md, section 11](foundations.md#11-calls), and mixing rule M6).

```rust
/// A task group over an iterator: one task per item.
pub trait Spread: IntoIterator {
    fn spread<'call, F, T, R>(self, f: F) -> Gather<'call, R>
    where
        F: FnMut(Self::Item) -> T,
        T: IntoFuture<Output = Result<R>> + 'call;
}

impl<'call, R, O> Gather<'call, R, O> {
    /// Every part, combined by the result type's laws.
    pub async fn all<C: FromParts<R, O>>(self) -> Result<C>;
    /// At least `k` parts, combined. The rest are cancelled.
    pub async fn at_least<C: FromParts<R, O>>(self, k: usize) -> Result<C>;
    /// The first part to arrive. The rest are cancelled.
    pub async fn first(self) -> Result<R>;
    /// The parts in the order of the items, for a combiner that is not commutative.
    pub fn in_order(self) -> Gather<'call, R, Ordered>;
}

/// `C` combines parts of type `R` that arrive in order `O`. Implemented for
/// commutative monoids that can be made from `R` when `O` is `Unordered`, and
/// for any monoid, and `FloatSum`, when `O` is `Ordered`; `.in_order().list()`
/// gives the parts themselves.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot combine the parts of a gather in order `{O}`",
    note = "use a commutative combiner such as `Sum`, `Max` or `SetUnion`, or call `.in_order()` first"
)]
pub trait FromParts<R, O> {}
```

The closure passed to `spread` returns any future, so `spread` covers both calls and local work: `(0..n).spread(|i| async move { .. })`. For a fixed number of different tasks, `noxerve::join!(a, b, ..)` runs them under the same law and returns a tuple. The SDK has no `spawn`: a task that could outlive its function cannot be written.

The combiners stay as they are:

- `Max`, `Min`, `Sum` over integers, `SetUnion`, `MapUnion` and tuples of these hold their laws by construction.
- `#[noxerve::laws(commutative, idempotent, tested_by = gen)]` declares the laws of a combiner of the service's own, where `gen` generates random values.
- `#[derive(Lattice)]` on a struct whose fields are all lattices needs no test.
- Every declared combiner is also compiled into the component's `noxerve:platform/laws` export, so the packer tests it again on the compiled code.

**Floating point.** Float addition is not associative ([L44](facts.md#layer-5-calls)), so no combiner over floats is a monoid.

- A float total is written as `.in_order().all::<FloatSum>()`. That is one fixed order and one grouping, so every run gives the same bits.
- A `read-only` function whose result may differ between runs for another reason declares it, with the reason: `#[read_only(nondeterministic = "approximate quantiles")]`. The packer then compares its state, which must not change, and not its result. It lists the reason in the package's report.

**Refused.**

| Code | Where | Error |
|---|---|---|
| `all::<Vec<_>>()` or another combiner that is not commutative, on unordered parts | compile | `` `Vec<u64>` cannot combine the parts of a gather in order `Unordered` `` |
| `Sum<f64>`, or `FloatSum` on unordered parts | compile | ``no `Sum` of floats: addition of floats is not associative`` |
| `#[noxerve::laws]` without `tested_by`, or a law trait implemented by hand | compile | names the missing generator |
| a declared law that the compiled combiner breaks | pack | names the law and the values that break it |
| `nondeterministic` on a function that is not `read-only` | pack | ``only a `read-only` function may declare a result that varies`` |

**Before and after the asynchronous platform interface.** Until a component can wait on several calls at once, every host import completes before it returns. The SDK then drives an exported function's future by polling each task to completion in order, with no scheduling and no wakeups. Tasks therefore run one after another, which the law allows. Once the interface lands, the host runs them at once, and an error or a satisfied gather drops the rest. The API does not change.

**Serves:** principle 2 (confluence: the result depends on no order the laws do not fix), principle 16 (a spread is one deep module over the scheduling), [R2](foundations.md#r2-reduction-planned), [R7](foundations.md#r7-task-groups-partly-planned).

### Effect keys

**Situation.** A function must not run twice for one effect, but its callers must be free to retry. Examples are a charge, a booking and a message to the world outside.

**Law.** [R8](foundations.md#r8-effect-keys):

- A `once` function that names an effect key runs at most once per key while the key's record is kept.
- Every other copy of the call answers with the first run's outcome.
- A copy with other arguments is refused.
- The record also binds the key to its caller, so one caller cannot reuse or spoil another's key.

`#[once(key = booking)]` names the parameter that is the key, which must be a `String` or `Vec<u8>`. Inside the function, `self.effect_key()` is that key. An `EffectKey` has no public constructor, and there are three ways to get one. Each is stable across every copy of the call that derives it.

| Derivation | From | Use it for |
|---|---|---|
| `self.key(label)` or `self.key_for(label, &d)` in a keyed `once` function | the function's own effect key, the label and `d` | a callee's effect that belongs to this effect, so a resubmitted booking charges once |
| the same, in an `idempotent` function | a hash of the function's name and arguments, the label and `d` | the same, since equal arguments are the same effect, which is what idempotent means |
| the same, in an unkeyed `once` function | the call's root, the label and `d` | an effect of this run only |
| `EffectKey::from_fact(label, &fact)` | a value that triggered the decision | deciders on several workers that read the same fact and must act once between them ([mixing rule M7](foundations.md#mixing-rungs)) |

A keyed callee's stub takes its key parameter as an `EffectKey`, and the SDK encodes it as the WIT `string` or `list<u8>` that the parameter is. A client at the edge, such as a shell, sends any id it draws.

**Refused.**

| Code | Where | Error |
|---|---|---|
| a string or bytes where a callee's effect key goes | compile | ``expected `EffectKey`, found `String` ``. The note lists the derivations. |
| building an `EffectKey` | compile | ``cannot construct `EffectKey` with private fields`` |
| `key = p` naming a parameter that is not a `String` or `Vec<u8>` | compile and pack | names the attribute |
| the same key with other arguments | runtime | `invalid`, naming the hash of the key's first arguments |

**Serves:** principle 2 (an effect key turns a `once` function into one that may be repeated, so NoXerve keeps its freedom), [R8](foundations.md#r8-effect-keys), [L37](facts.md#layer-5-calls) (a key is a linear resource, taken once).

### State

**Situation.** Workers must see the same data. The declaration chooses the rung, and the code cannot.

**Law.** Each kind keeps the semantics of its rung (G6):

- Merge state is a join-semilattice, so copies that received the same writes agree.
- Linearizable state behaves as one copy.
- A log is a set of appends in each writer's order.
- A blob is immutable bytes, addressed by hash.

A name has one kind (mixing rule M9), fixed by its declaration, so the handle's type is fixed too.

```rust
impl<G: Law, C, K, V> Table<'_, G, C, K, V> {                       // every table, every law
    pub async fn keys(&self, prefix: &[u8], after: Option<&K>, limit: u32) -> Result<Page<K>>;
    pub fn watch(&self, prefix: &[u8], cursor: Option<Cursor>) -> Watch<K, V>;
}
impl<G: Law, M, K, V> Table<'_, G, Merge<M>, K, V> {
    pub async fn get(&self, key: &K) -> Result<Read<Option<V>, Merge<M>>>;
}
impl<G: MayMerge, K, V> Table<'_, G, Merge<LastWriter>, K, V> {
    pub async fn put(&self, key: &K, value: &V) -> Result<()>;
    pub async fn remove(&self, key: &K) -> Result<()>;
}
impl<G: MayMerge, K> Table<'_, G, Merge<Counter>, K, u64> {
    pub async fn add(&self, key: &K, n: u64) -> Result<()>;
}
impl<G: MayMerge, L: Lattice, K> Table<'_, G, Merge<L>, K, L> {
    pub async fn merge(&self, key: &K, delta: &L) -> Result<()>;
}
impl<G: Law, K, V> Table<'_, G, Linearizable, K, V> {
    pub async fn get(&self, key: &K) -> Result<Versioned<Option<V>>>;
}
impl<G: MayAct, K, V> Table<'_, G, Linearizable, K, V> {
    pub async fn put(&self, key: &K, value: &V) -> Result<()>;
    pub async fn compare_and_set(&self, seen: Versioned<Option<V>>, new: Option<V>) -> Result<Swap<V>>;
    /// Reads, applies `f`, and compare-and-sets, reading again while other
    /// writers change the value first. `f` may run several times.
    pub async fn modify<T>(&self, key: &K, f: impl Fn(Option<&V>) -> Result<(Option<V>, T)>) -> Result<T>;
}

/// A linearizable read: the value and the tag it was written under. It has
/// no public constructor and is not `Clone`, and a compare-and-set spends it.
pub struct Versioned<V> { /* table, key, tag, value */ }
#[must_use]
pub enum Swap<V> { Done(Versioned<V>), Moved(Versioned<V>) }
```

`compare_and_set` takes the read itself, not a value. The expected value can therefore only come from a linearizable read of that key, and it carries the tag that NoXerve compares. A merge read cannot stand in for it, and one read cannot feed two compare-and-sets. A `Versioned` from another table or key is refused with `invalid`.

`modify` is the compare-and-set loop that every linearizable counter and inventory writes. It exists only on linearizable tables, where a read-modify-write is correct. Merge tables have none, because a merge loses one of two concurrent read-modify-writes.

The other kinds follow the same pattern:

- `Log` has `append`, which needs `MayMerge`, and `fold::<C>()` and `watch`.
- `Blobs` has `put` from a reader, `get` to a reader, and `pin` and `unpin`.
- `watch` gives a read-only replica of part of the state, whose cursor never goes back ([replication.md](replication.md#watching-state)).
- A queue stays planned, waiting on the agreed sequence ([R9](foundations.md#r9-agreed-sequence-planned)).

Values are checked on write by the SDK and, for every language, by the host against the WIT type that the package carries.

**Refused.**

| Code | Where | Error |
|---|---|---|
| `put` in a `read-only` function | compile | see [Laws and grades](#laws-and-grades) |
| `compare_and_set` or `modify` on a merge table; `merge` or `add` on a linearizable table | compile | ``no method named `compare_and_set` found for `Table<.., Merge<..>, ..>` `` |
| `compare_and_set` with a value, or with a read already spent | compile | ``expected `Versioned<..>` ``; `use of moved value` |
| `update(key, \|v\| ..)` on a merge table | compile | ``merge state has no read-modify-write: a merge loses one of two concurrent updates`` (rule S2) |
| a value of the wrong type | compile, or host for other languages | ``expected `Order` ``; `invalid` |
| a whole-value write to a merge key that the same `idempotent` call read first | host | `denied`, naming the key: a read followed by a write is not idempotent |

**Serves:** principle 2 (each kind sits on the lowest rung that keeps it, and minimal coordination is declared rather than coded), principle 1 (no replica is named), mixing rules M1, M2 and M9 ([below](#mixing-rungs)), rule S1 (only declared state exists).

### Holds and fenced effects

**Situation.** Exactly one worker may act at a time. Examples are running a job that must run once, compacting a log, and driving a device that allows one client.

**Law.** [Section 10 of the ontology](foundations.md#10-holds-and-fences):

- There is at most one holder per epoch.
- Epochs only grow.
- Every effect factors through the epoch it was made under.
- A fenced sink never takes an older epoch after a newer one.

A hold orders holders. It does not exclude them in real time, so effects that must not overlap go through a fence.

```rust
#[noxerve::service]
struct Ledger {
    #[hold(assign)] writer: Hold,
    #[linearizable] #[fenced_by(writer)] entries: Keyed<u64, Entry>,
}

impl<G: Law, H> Hold<'_, G, H> {
    /// What this worker knows. It sends no message.
    pub fn held(&self) -> Option<Token<H>>;
}
impl<G: MayAct, H> Hold<'_, G, H> {
    /// Contends until held, or until cancelled.
    pub async fn acquire(&self) -> Result<Token<H>>;
    pub async fn try_acquire(&self) -> Result<Token<H>, Refusal>;
    /// A quorum read: still the holder?
    pub async fn confirm(&self, token: &Token<H>) -> Result<(), Lost>;
    pub async fn release(&self, token: Token<H>) -> Result<()>;
    /// Passes to NoXerve's next candidate.
    pub async fn handover(&self, token: Token<H>) -> Result<()>;
}

/// An epoch with the certificate of its grant. It has no public constructor
/// and is not `Clone`, and it cannot be stored in state or sent in a call.
#[must_use]
pub struct Token<H> { /* epoch, instance, certificate */ }

/// A fenced table has no `put`; its writes need that hold's token.
impl<G: MayAct, K, V> Table<'_, G, FencedBy<hold::Writer>, K, V> {
    pub async fn put(&self, token: &Token<hold::Writer>, key: &K, value: &V) -> Result<()>;
    pub async fn remove(&self, token: &Token<hold::Writer>, key: &K) -> Result<()>;
}
```

**Hooks are futures.** For a hold that NoXerve assigns, `#[on_held(writer)] async fn write(&self, token: Token<hold::Writer>) -> Result<()>` runs once each time this worker is given the hold. Its future is dropped when the hold is lost or the worker stops, which cancels every call it is waiting on. Work that must run "while I hold it" is a loop in that function, with no flag to check. `#[on_lost(writer)] fn lost(&self, epoch: Epoch, why: Lost)` is optional and serves logging.

Until the asynchronous platform interface lands, a component cannot leave a hook waiting, so `on_held` must return. Long work under a hold waits on that step.

`release` and `handover` take the token by value, so no effect can be written under it afterwards in the same code. A token is affine, not linear: dropping it does not release the hold, which lasts until a newer epoch exists. That is the hold's law. The fence stops a holder that lost the hold without knowing it, not the type.

An effect that leaves the group carries the token's epoch and certificate and an effect id. `EffectKey::from_fact` gives an id that a new holder redoing unanswered work derives again, so the sink takes it once.

**Refused.**

| Code | Where | Error |
|---|---|---|
| another hold's token to a fenced table | compile | ``expected `Token<Writer>`, found `Token<Reporter>` `` |
| a write to a fenced table without a token | compile | ``this method takes 3 arguments but 2 were supplied``. The note names the fence. |
| building a token; cloning one; storing one in state or in a `#[memory]` field | compile | ``cannot construct `Token` ``; ``no method named `clone` ``; ``the trait `IntoValue` is not implemented for `Token<Writer>` `` (mixing rule M4: a token read back from state no longer belongs to the holder) |
| using a token after `release` or `handover` | compile | `use of moved value` |
| `acquire` in a `read-only` or `idempotent` function | compile | see [Laws and grades](#laws-and-grades) |
| `#[fenced_by]` on a merge field | compile and pack | `a merge table cannot be fenced: a join cannot refuse an older epoch` |
| a stale token at a fenced table | runtime | `Error::Fenced`, naming the newest epoch |

**Serves:** principle 11 (acting alone needs a hold, and the hold passes to another worker), rule S4 (no singletons), principle 1 (`handover` names no successor), [L37](facts.md#layer-5-calls) (a token is spent by release), mixing rules M4 and M5 (a token is one of the ways up, and is never laundered through state).

### Keyed objects

**Situation.** Each key has a value that calls change one after another, and the value is cheaper to keep live in memory than to read and write whole on every call. Examples are a shell session with its variables and callables, a shopping cart, a document being edited, and a game's table.

**Law.**

- There is one live copy per key, kept by a hold per key that NoXerve assigns.
- State is saved, fenced by that hold's token, before any reply leaves.
- Calls for the key are routed to the holder.
- Cycles are refused.

This adds no runtime primitive. It is the composition of a hold per key, a linearizable table that the hold fences, and calls by key ([the sharded owner pattern](primitives.md#patterns)).

```rust
#[noxerve::service]
struct Shop {
    #[object] carts: Objects<String, Cart>,
}

#[derive(Default, noxerve::Record)]
struct Cart { items: Vec<String> }

#[noxerve::object]
impl Cart {
    #[once(key = op)]
    pub fn add(&mut self, op: String, item: String) -> u32 {
        self.items.push(item);
        self.items.len() as u32
    }

    #[read_only]
    pub fn items(&self) -> Vec<String> {
        self.items.clone()
    }
}

// A caller, in a keyed `once` function of `Shop`:
let n = self.carts.at(&client).add(self.key("add"), item).await?;
```

The generated code works as follows:

- It loads the object on its first call after the hold is granted.
- It runs each method on the object.
- It writes the object to the fenced table before the reply leaves.
- It drops the object when the hold is lost.

Methods keep their declared laws. A method that changes the object and may be retried names an effect key. A method that needs the service's state or calls takes `this: &Shop` after `self`, and the macro supplies the law.

**Refused.**

- A method without a law (compile).
- `#[object]` on a type that is not a `Record` (compile).
- A call that comes back to an object that is waiting in the same call tree (runtime, `Error::Cycle`).

**Serves:** rule S1 (the object's durable form is declared state), principle 11 (no worker is special, and the hold moves), principle 2 (the read-modify-write happens only under a hold's epoch, which is the one place where it is correct).

### Callables, sessions and values

- **Callables.** A callable is a function of this worker passed as a value, typed as `Callable<A, R>`.
  - `self.callable(|this, a: A| async move { .. })` makes one. This needs `MayMerge`, since a copy of the call makes a second callable.
  - The closure cannot capture `self`, because a callable outlives the call that made it. Each invocation gets `this` instead: a fresh view of the service, of grade `Once`, since NoXerve never sends an invocation twice.
  - `callable.call(a).await?` calls one, and runs it in place when the callable belongs to this worker.
  - Registration ids, `invoke` and `drop` move inside the macro.
- **Sessions.** `#[noxerve::resource]` on a struct and its `impl` declares a WIT resource for a handle bound to one connection. Its methods take laws like functions do. A session whose state must outlive its worker is a keyed object instead.
- **Values.** `noxerve::Value` and `Payload` stay for untyped values, which only kernel mode uses.

### This worker, the caller, logs and storage

- **`noxerve::caller()`** returns who made the call, as NoXerve checked the caller's credential. It is unchanged.
- **`noxerve::my_id()`** returns this worker's id, for logs. It has no order and no arithmetic, so it cannot elect. `peers()` leaves the SDK: listing workers in order to pick among them is selection, which belongs to NoXerve.
- **`noxerve::seeded(n)`** gives draws from a seed: the same on every worker, in every run, in every language that implements the same generator.
- **`info!`, `warn!`, `error!`, `debug!` and `trace!`** are unchanged. The host stamps each line, and the service reads no clock to do it.
- **`storage::data()`, `cache()` and `assets()`** are generated only for the declared spaces. A missing declaration is therefore a compile error, not `Error::Denied` at first use.
- **`#[noxerve::start]` and `#[noxerve::stop]`** mark one function each in the `impl`. `start` runs with the view of an unkeyed `once` call that has no caller and no deadline. It runs again in each new instance that the worker makes in place of one that ended (see the CPU bound in [Many calls at once in one worker](#many-calls-at-once-in-one-worker)), so it must be safe to run again.

### Workers in Rust code

A program that embeds NoXerve can also serve workers from its own Rust code, through today's `Worker::builder`. They use the same struct and `impl`, and the builder serves them:

```rust
let worker = Worker::builder("org.example.pair")
    .serve::<Pair>()
    .listen(&args.listen)
    .join_opt(args.join.as_deref())
    .admit(|peer| peer.proves(&secret))
    .start()
    .await?;
```

`serve::<S>()` registers the functions with their laws, and the state, holds and imports that `S` declares. This replaces `.map(..)`, `.register(..)`, `.hold_with(..)` and `.functions(Functions::new().add(..))`. The program's own concerns stay with the builder and the worker: listening, joining, admission, membership events and shutdown.

At the edge, `worker.client::<S>()` gives the same typed stubs. A client is not inside a call, so its calls need a deadline: `client.deadline(d)` returns a client whose stubs can be awaited, and a client without one has no call methods.

### Kernel mode

`noxerve::kernel::{dynamic, manage}` stay as they are. They are untyped by design, for tools that learn interfaces at run time. Their calls carry the running call's deadline once the host carries it, and the callee's law still decides repetition.

### Errors

`noxerve::Error` follows the WIT. It keeps `NotFound`, `Unavailable`, `Denied`, `Invalid` and `Remote`, and has five new cases.

- **`Refused(String)`** is a definite no that names its reason, and the same call may succeed once what the reason names changes. A function makes it with `bail!("only {left} seats left")`, and NoXerve makes it for a limit, before the function runs (planned, [users.md](users.md#what-a-service-author-sees)). One rule says whether it is recorded, as for every case. Only an answer that a run of the function gave is recorded under the call's effect key, so a function's own refusal is recorded like any answer of its run, and NoXerve's refusal of a limit, which no run gave, is not.
- **`Cancelled`** replaces `Timeout`. The call ended because its caller's deadline passed or it was cancelled, and it may or may not have taken effect.
- **`Cycle(path)`** is a call that would have waited for itself.
- **`Fenced(epoch)`** is a write refused for an older epoch. It names the newest epoch.
- **`Busy`** (planned) is a call that a worker refused before it ran, because its queue or its room for kept resources was full. It is never recorded, and the call may always be sent again.

The refusals of budgets and fair shares (planned, [users.md](users.md#what-a-service-author-sees)) are definite failures, since the call never ran. `Denied` stays for authority, a call not allowed whatever happens. A write past a budget and a call that brings too little credit are limits, and arrive as `Refused`, which may succeed once the account frees credit or carries more. A worker whose queue or room for kept resources is full answers with `Busy`, never with `Unavailable`, whose outcome is unknown. Neither is recorded, since no run gave it, and a call that got either may be sent again. Today's host gives its own refusal for a full share of its resource table as `Refused` (`HostError::failure`), and it moves to `Busy`. A kept resource whose room is taken back ends with the reason `reclaimed`, and a later use of it fails with `NotFound`, which names that reason.

`noxerve::Result<T>` is `Result<T, Error>`, and an exported function that returns it has the WIT result `result<T, error>`.

## Before and after, for every example

Each example is rewritten against the next SDK. The "after" versions are complete except where marked. A line count is the Rust the example needs, without comments and blank lines.

### `examples/hello`

Before: 120 lines of Rust and a 22-line `[laws]` and `[state]` manifest. The heaviest parts are `relay`, `seen`, and the holder state kept in a `thread_local!`:

```rust
fn relay(key: String) -> Result<String, String> {
    let none = Payload::encode(&Value::List(Vec::new()))?;
    let reply = functions::greet::GREETER
        .call_key(&key, none)
        .within(Duration::from_secs(5))
        .retry(1)
        .send()?;
    let Some(greeter) = reply.callables.first() else {
        return Err(format!("the worker for {key} returned no callable"));
    };
    let greeting = noxerve::callables::call(greeter, Payload::encode(&Value::Null)?)?;
    match greeting.decode()? {
        Value::Text(text) => Ok(text),
        other => Err(format!("not a greeting: {other:?}")),
    }
}
```

After: about 45 lines, with the manifest reduced to `[service]`:

```rust
#[noxerve::service]
struct Hello {
    /// Names that were greeted, from any worker.
    #[merge] greeted: Keyed<String, bool>,
    /// One worker leads at a time; NoXerve picks it.
    #[hold(assign)] leader: Hold,
    /// Workers take turns on request.
    #[hold] turn: Hold,
}

#[noxerve::service]
impl Hello {
    #[read_only]
    pub fn echo(&self, text: String) -> String {
        text
    }

    #[idempotent]
    pub async fn greet(&self, name: String) -> Result<String> {
        self.greeted.put(&name, &true).await?;
        Ok(format!("Hello, {name}, from worker {}.", my_id()))
    }

    #[read_only]
    pub async fn seen(&self, name: String) -> Result<bool> {
        Ok(self.greeted.get(&name).await?.into_inner().unwrap_or(false))
    }

    #[idempotent]
    pub fn greeter(&self) -> Callable<(), String> {
        self.callable(|_, ()| async { Ok(format!("hello from worker {}", my_id())) })
    }

    #[idempotent]
    pub async fn relay(&self, key: String) -> Result<String> {
        let greeter = self.greeter().by_key(&key).await?;
        greeter.call(()).await
    }

    #[read_only]
    pub fn leader(&self) -> Option<u64> {
        self.leader.held().map(|t| t.epoch())
    }

    #[on_held(leader)]
    async fn lead(&self, token: Token<hold::Leader>) -> Result<()> {
        info!("hello: leading in epoch {}", token.epoch());
        Ok(())
    }

    #[once]
    pub async fn take_turn(&self) -> Result<u64> {
        Ok(self.turn.try_acquire().await?.epoch())
    }

    #[once]
    pub async fn end_turn(&self) -> Result<()> {
        match self.turn.held() {
            Some(token) => self.turn.release(token).await,
            None => Ok(()),
        }
    }
}
```

What changed:

- `whoami` loses its peer list, which was selection material.
- `leader()` asks the host instead of a `thread_local!` that the hooks kept.
- The session resource becomes a keyed object, as in [challenge 14](#exampleschallenges).
- The tenure record loses its holder: a hold's holder is NoXerve's business, and a sink needs only the epoch and certificate.

### `examples/hold`

Before: 166 lines. The program builds a worker with `hold_with`, watches the hold's events in one task, and contends in another with a loop that retries `acquire`.

After: the service part is one declaration and one hook. NoXerve contends on the worker's behalf because the hold is assigned:

```rust
#[noxerve::service]
struct Election {
    #[hold(assign, voters = 3)] leader: Hold,
}

#[noxerve::service]
impl Election {
    #[on_held(leader)]
    async fn lead(&self, token: Token<hold::Leader>) -> Result<()> {
        say!("held {}", token.epoch());
        Ok(())
    }

    #[on_lost(leader)]
    fn lost(&self, epoch: Epoch, why: Lost) {
        say!("lost {epoch} {why:?}");
    }
}
```

The program keeps its arguments, `serve::<Election>()`, and its wait for `quit`. The `holder <worker> <epoch>` lines come from `worker.hold_events("leader")`. This is a program-level observation of the group, not something the service acts on.

### `examples/pair`

Before: 321 lines. Seven closures registered by name with `Value` arguments, and an exchange that calls the joined peer by its worker id:

```rust
let hello = worker
    .call(peer, "pair.hello", vec![Value::Text(name.into())], vec![])
    .await?;
```

After: the functions are typed methods, and the exchange asks every worker instead of a named one:

```rust
#[noxerve::service]
struct Pair {
    #[merge] notes: Keyed<String, String>,
    #[linearizable] topic: Register<String>,
    #[linearizable] count: Register<i64>,
}

#[noxerve::service]
impl Pair {
    #[read_only]
    pub fn hello(&self, from: String) -> String {
        format!("hello {from}, from worker {}", my_id())
    }

    #[idempotent]
    pub fn counter(&self) -> Callable<(), i64> {
        self.callable(|this, ()| async move {
            this.count
                .modify(|n| {
                    let next = n.unwrap_or(&0) + 1;
                    Ok((Some(next), next))
                })
                .await
        })
    }

    #[read_only]
    pub async fn note(&self, name: String) -> Result<Option<String>> {
        Ok(self.notes.get(&name).await?.into_inner())
    }

    #[idempotent]
    pub async fn write_note(&self, name: String) -> Result<()> {
        self.notes.put(&name, &format!("{name} was here")).await
    }

    #[once]
    pub async fn set_topic(&self, text: String) -> Result<()> {
        self.topic.put(&text).await
    }
}

// The program, when membership reports a join:
let pair = worker.client::<Pair>().deadline(Duration::from_secs(5));
for greeting in pair.hello(name.clone()).on_all().in_order().all::<Vec<_>>().await? {
    say!("call pair.hello: {greeting}");
}
```

What changed:

- The demo greets every worker in the group, not the one that joined. With two workers that is the same output, minus the peer's id in the line.
- `pair.ask(worker)` and `pair.borrow(worker)` go, because no call names a worker.
- The `for _ in 0..50 { sleep(100 ms) }` wait for the peer's note becomes `pair.notes.watch(name.as_bytes(), None)`, which ends when the note arrives.
- About 110 lines remain, most of them the program's arguments, events and admission.

### `examples/challenges`

The challenges' workers are in Rust code, so they move to the same surface with `serve::<S>()`. Five of them show the largest changes.

**8, scatter-gather (`aggregate.rs`).** Before: 187 lines, including a `Monoid` trait of its own, `place(key, 1) == me` to decide each worker's part, and `Value` maps in both directions. After:

```rust
#[read_only]
pub async fn query(&self) -> Result<Stats> {
    let readings: MapUnion<String, i64> = self.part().on_shares().all().await?;
    Ok(readings.stats())
}

#[read_only]
pub async fn part(&self) -> Result<MapUnion<String, i64>> {
    self.readings.in_share().collect().await
}
```

- The SDK's `MapUnion` lattice replaces the hand-written monoid.
- A missing part is `Error::Unavailable` from `all()`, or a smaller answer from `at_least(k)`, instead of a `missing` list.
- The double count that the challenge demonstrates no longer compiles: `all::<Stats>()` on parts that may overlap is refused, because `Stats` is not idempotent.
- `on_shares()` and `in_share()` wait on select's shares in NoXerve. Until then, the challenge reads every reading on one worker, from merge state that every worker holds.

**2, replicated key-value store (`kv.rs`).** Before: `add_with("kv.get", Law::ReadOnly, ..)`, `add_keyed("kv.put", 2, ..)` with a parameter index, and `req.text(0)?`. After:

```rust
#[noxerve::service]
struct Kv {
    #[linearizable] kv: Keyed<String, Value>,
}

#[noxerve::service]
impl Kv {
    #[read_only]
    pub async fn get(&self, key: String) -> Result<Option<Value>> {
        Ok(self.kv.get(&key).await?.into_value())
    }

    #[once(key = write)]
    pub async fn put(&self, key: String, value: Value, write: String) -> Result<()> {
        self.kv.put(&key, &value).await
    }

    #[once]
    pub async fn cas(&self, key: String, expect: Option<Value>, new: Value) -> Result<bool> {
        let seen = self.kv.get(&key).await?;
        if seen.value() != expect.as_ref() {
            return Ok(false);
        }
        Ok(matches!(self.kv.compare_and_set(seen, Some(new)).await?, Swap::Done(_)))
    }
}
```

**9, lock with fencing (`lock.rs`).** Before: 50 lines of `fenced_put`, which stores the token next to the value and compare-and-sets until no newer token has written. After: `#[fenced_by(lock)]` on the register, and `self.files.put(&token, &key, &contents).await?`. NoXerve keeps the fence, so the challenge's test becomes a test of NoXerve's fenced writes. This waits on fenced writes to keyed state.

**14, sessions (`sessions.rs`).** Before: a callable that closes over an `Arc<AtomicI64>` and saves to a map on each call. After: a keyed object.

```rust
#[noxerve::service]
struct Sessions {
    #[object] sessions: Objects<String, Count>,
}

#[derive(Default, noxerve::Record)]
struct Count { n: i64 }

#[noxerve::object]
impl Count {
    #[once(key = op)]
    pub fn add(&mut self, op: String, by: i64) -> i64 {
        self.n += by;
        self.n
    }
}
```

The property gets stronger. A call after the session's worker dies does not fail: it reaches the new holder, which loads the saved state.

**3, counters (`counter.rs`).** Before: 150 lines, including a key of the form `<worker>/<life>` per start, a watch, and a sum kept by hand. After: `#[merge(counter)] views: Keyed<String, u64>` with `self.views.add(&page, 1)`, and `#[linearizable] total: Register<u64>` with `self.total.modify(|n| Ok((Some(n.unwrap_or(&0) + 1), ())))`. The merge counter waits on counter kinds in NoXerve.

The other ten challenges change in the same ways: typed methods instead of registered closures, fields instead of `worker.map(NAME)?`, and no `place`.

- The challenges that use placement to share out work (5, work distribution; 7, sharded cache) use calls by key. NoXerve already routes those by the same ranking, and their tests check the same property through what the calls return.
- Challenge 13, the saga, imports the payment service as a field, and its charges are keyed by `self.key("charge")`.

## Mixing rungs

The nine [mixing rules](foundations.md#mixing-rungs) take this form in the SDK. The SDK enforces mixes through proof values, values that only a read at the right rung can produce. It does not track every value computed from a read. Rust could check explicit flows through wrapper types, but not values computed from them or branches taken on them, and wrapping every derived value would turn plain code into closures.

| Rule | In the SDK | Where |
|---|---|---|
| M1: reads carry their rung | A merge read returns `Read<T, Merge<..>>` and a linearizable read returns `Versioned<T>`. Both dereference to the value. | types |
| M2: a sink takes only values at its rung or above | The rung-3 sinks take proof values, not plain values. A compare-and-set takes a `Versioned` of its key, and a fenced write takes a `Token` of its hold. A value computed from a merge read cannot be passed to them, because nothing turns it into a proof value. | types |
| M3: going down the chain carries the read's order | `table.put_after(&versioned, key, value)` writes news of a register value into a merge table, under its tag as the premise. | types; waits on premises in NoXerve |
| M4: stored values read back at the weaker rung | `Token` and `Versioned` cannot be stored or sent, because they have no `IntoValue`. | types |
| M5: three ways up | Read again at the stronger rung, or present a token to a fenced sink. The SDK has no third way, since nothing needs to endorse a value that no strong sink accepts. | types |
| M6: a gather is an unordered bag | `Gather<R, Unordered>`, whose `all` needs a commutative combiner. The parts of a gather of reads are each at their own instant, not a snapshot. | trait bounds |
| M7: acting once on a weak trigger | `EffectKey::from_fact`, so that concurrent deciders collide on one key. | types |
| M8: quorum writes fed by merge reads | handled by the runtime protocol | runtime |
| M9: one rung per name | Each name's kind is fixed by its declaration, and the generated handle has one type. | compile; NoXerve's check on open |

**What this does not catch.** A decision taken on a merge value and written as a fresh value to linearizable state, as in `if self.notes.get(k).await?.is_some() { self.seats.put(..) }`, is not caught. A strong sink fed this way gets a value whose basis may already be stale. The pack-time checks do not see it either; review against M2 does. Typing every derived value is listed under [Do not build](#do-not-build) until a service shows this bug.

## Law checks at pack time

`cargo noxerve pack` runs the compiled component before it packs it, for every language. A package whose laws fail is refused, and the error shows the inputs that broke the law. This is the language-independent floor under the Rust types. No tool proves laws, so checks sample them ([L45](facts.md#layer-6-service-interface)).

**The scratch host.** The packer starts the component in a host of its own:

- Declared state is kept in memory.
- Calls to the service's own functions are answered by a second instance of the same component, on the same state.
- Calls through imports are answered with `unavailable`.
- Draws are seeded from the check's own seed.

Every run is a function of that seed, which the report prints.

**Functions.** Each exported function `f` is run for each of `n` argument values. The values are generated from the WIT types by the seed, or from a generator the service exports with `#[noxerve::samples(f)]`.

| Law | Check |
|---|---|
| `read-only` | From state S, run `f(x)` twice. Both runs leave S unchanged and give equal results. |
| `idempotent` | From S, `f(x)` and `f(x); f(x)` give equal states and results. In addition, for each other exported function `g` that writes, and an argument `y`, `f(x); g(y); f(x)` and `f(x); g(y)` give equal states: a late copy of `f` after another write changes nothing. |
| `once` with an effect key | NoXerve's records make it repeatable, so the packer runs it once per key and checks that a second copy with the same key replays the first answer. |
| `once` | Not repeated, so not checked. |

Results are compared as NoxDataType values, with callables compared by shape. A function that calls an import is checked along the paths where the import is unavailable, and the report marks it as checked in part.

**Combiners and merge types.** Each combiner declared with `#[noxerve::laws]`, and each lattice named by `#[merge(with = T)]`, is compiled into the `noxerve:platform/laws` export together with its generator. The packer draws values and checks each declared law on the compiled code: associative, commutative, a neutral element and idempotent, plus the laws of a join-semilattice for a merge.

**Floats and nondeterminism.** A float combiner must be fixed-order, which the packer checks by running it twice in the same order. A function that declares `nondeterministic` is compared on its state only.

**Clocks and randomness.**

- A component that imports `wasi:clocks` is refused.
- The host links `wasi:random/insecure` and `insecure-seed` to draws by the call's pedigree, so a copy of a call draws what its first try drew.
- `wasi:random/random` is linked only to a component whose manifest declares `[capabilities] random = "secure"`, and the report lists it.

**What the packer prints.** The report lists:

- the functions checked, and how many values each;
- the functions checked in part;
- every `nondeterministic` reason;
- every component that declares secure random;
- the seed.

The same report is written into the package, so `cargo noxerve inspect` shows it.

## The manifest and the generated handles

For a Rust service, the manifest keeps only what is about the deployment: `[service]`, `[workers]`, `[access]`, `[needs]` and `[storage]`. The other tables move to attributes, and the packer writes them into the package's manifest, which is what the host and importers read. Another language writes them in `manifest.toml` as before. For every language, the package manifest changes as follows.

| Table | Change | In Rust, from |
|---|---|---|
| `[service]` | adds `package = "<namespace>:<name>"`, the WIT package the interface is generated into. The version comes from `Cargo.toml`. | the manifest |
| `[laws]` | adds `nondeterministic = "<reason>"` for `read-only` functions | law attributes |
| `[state.<name>]` | `kind = "keyed" \| "log" \| "blob"`. For `keyed`: `consistency = "merge" \| "linearizable"` and `merge = "last-writer" \| "counter" \| "set" \| "<lattice>"`. Also `value = "<WIT type>"`, `scope` and `fenced-by`. `kind = "map"` and `"register"` are read as `keyed` for one release, with a warning. | state fields |
| `[holds.<name>]` | unchanged | `#[hold]` fields |
| `[objects.<name>]` | new: `key`, `value` and the methods | `#[object]` fields |
| `[imports."<interface>"]` | new: the interface, its version range and the laws the stubs were generated with | `#[import]` fields |
| `[capabilities]` | adds `random = "secure"` | the manifest |

No table takes a duration, a worker or a node. A scope is `"group"` or `"machine"`. A cluster's radius comes when NoXerve computes clusters, and then as a parameter that the deployment binds, never as a number in a package.

`cargo noxerve add example:pay/billing@1` fetches an exporter's WIT and laws into `wit/deps/`. The `#[import]` stubs are generated from them, and the host checks at link time that the running exporter's laws are at least those.

## The WIT and the host

### What changes in the WIT

The platform package becomes `noxerve:platform@0.2.0`. A host links 0.1 and 0.2 side by side for one release, so packages built with the current SDK keep running while services move.

| Interface | 0.2 |
|---|---|
| `types` | `error` loses `timeout` and gains `refused(string)`, `cancelled`, `cycle(list<string>)` and `fenced(u64)`. `duration` goes. |
| `peer` | becomes `call`, with one `call` and one `gather` function that take a `target` record (selector `key(list<u8>)`, `any` or `all`, plus `scope`), and `caller`. There are no `-within` forms, since the host carries the running call's deadline itself, and no `attempt`, since NoXerve chooses where each attempt goes. A call to a `read-only`, `idempotent` or unkeyed `once` function that routes to the caller's own worker returns `here`, and the bindings run it in place; a keyed `once` one never does. |
| `group` | keeps `my-id`. `peers` leaves the user world. |
| `state` | `store` becomes `table`. `get` returns the value and its tag. There are `put`, `remove`, `merge`, `add`, a `compare-and-set` that takes the tag read, fenced `put` and `remove` that take a token, `keys` and `watch`. The `log` and `blobs` resources join it. |
| `hold` | unchanged, except that `refusal` loses the worker id of `held` |
| `holds` | the export gains the hold's name only, with no key or worker |
| `laws` (new export) | `combine`, `empty`, `merge` and `sample`, by name. This is what the packer tests and what replicas call to merge a declared lattice. A host calls it with no platform import linked, so a merge cannot reach state. |
| `lifecycle`, `callables`, `log`, `dynamic`, `manage` | unchanged |

`the_user_world_names_no_worker` keeps checking that no function of the user world takes a worker. It is joined by `the_user_world_takes_no_duration`.

### What changes in the host

| Change | Why | Status |
|---|---|---|
| The host carries the deadline of the call a component runs into every call, callable invocation, kernel call and state operation the component makes, and ends each by it. | rule S3 without durations in service code; G4 for hosted components | in flight in NoXerve (hosted-function deadlines) |
| The host runs a component's calls and waits concurrently, through the asynchronous platform interface. | spreads that run at once; cancellation by drop; hooks that wait while a hold is held | in progress: `call` and `gather` behind the WIT feature `calls`, and one serving loop per worker ([below](#many-calls-at-once-in-one-worker)) |
| The host exposes the `log` kind to components. | `Log` handles | in flight (log-kind exposure) |
| The host knows each running call's law and refuses imports it does not allow: a write in a `read-only` call; an unkeyed `once` call from an `idempotent` call; and, in an `idempotent` call, a whole-value write to a merge key the call read first. | the floor under the grades for every language | new |
| Each call carries its path. A call to a `read-only`, `idempotent` or unkeyed `once` function that lands on its caller's worker runs in place; a keyed `once` call that lands there runs through its effect record, written and checked as for any other worker; any other call that comes back to a waiting worker is refused with `cycle`. | calls that come back | new; lands in the calls state machine of the worker's deterministic core |
| `wasi:random/insecure` is linked to draws by pedigree, and `wasi:clocks` is not linked for 0.2 components. | copies of a call draw alike; no clocks in service code | new; uses the seeded draws of the deterministic core |
| `compare-and-set`, fenced writes and typed values in `state.table` | linearizable and fenced state for components | compare-and-set exists for workers in Rust code; fenced writes to keyed state are new in NoXerve |
| Calls through imports in user mode, with the link-time check of laws | `#[import]` fields | planned in NoXerve (calls to other services) |
| Retries and second copies follow the callee's law and counted overtakes, never a caller's count or a time. | rule 3 | retries by law exist; second copies by counted overtakes come with logical time for calls |

### Many calls at once in one worker

**Rule.** A worker may run several calls of its exports at once. Each call sees the service as if every other call ran on another worker of the same group. Nothing a call does in place is visible to another call except through NoXerve, under the callee's law.

The SDK makes the rule hold by construction:

1. A service struct has only declared fields: handles to NoXerve state, and data set at start. No field lets one call change something for another. The macro refuses a field whose type is a cell, a lock or an atomic (`interior_field`). It sees only the names of types, so an alias or a wrapper goes unseen.
2. Every export gets `&self`, never `&mut self`. The generated code holds no lock over a call, so one call that waits does not stop another.
3. Each state operation is one NoXerve operation under the law. It already has to be correct when another worker runs the same function at the same time, so two calls in one instance add no new interleaving.
4. A chain of calls in place carries its path, the functions still waiting on it in this worker, and a call that would come back to one of them is refused at once with `cycle` and that path. A chain in place is at most 16 calls deep, and a deeper call is refused with `refused`. Cycles across workers (A → B → A) are not refused yet: the path does not travel in the call frame, so such a chain runs until a worker's budget or the deadline ends it. They will be refused once the path travels in the frame, with the calls machine.
5. Rust statics, `thread_local!` and interior mutability reached through them are outside the model. They act as a cache that each worker, and each call, may see in a different state.

**How the host runs it.** Each worker serves its jobs in one loop on its store. Each call and each callable invocation is a task of the component model. A task that waits on an import that gives up the store, such as `call.call` or `gather.next`, leaves the instance to the other tasks. The component model does not tell an import which call it runs for. So the task-group hook tells the host which group of tasks runs, and the host keeps each group's caller, pedigree, deadline, path and attempts. The calls a task makes inherit these. Exports and imports that hold the store keep running one at a time. These are the synchronous exports, and the 0.1 `peer` interface, which waits while it holds the store. A synchronous export cannot wait on an async import at all, so level 2's `lifecycle.start` is async, and runs in the same loop as the calls it makes. Calls to the worker wait until it ends, except those of its own call tree. `lifecycle.stop` and the hooks of holds stay synchronous, so they cannot make calls: a call from one of them traps.

**In place.** Routing counts the caller's own worker among the group's workers. A call that it sends there runs in place, as a task of the same instance:

- a call to a `read-only`, `idempotent` or unkeyed `once` function runs as it would on any worker;
- a call to a keyed `once` function runs through its effect record, which is written and checked exactly as for a remote callee, so the key still runs once (`a_keyed_call_to_its_own_worker_runs_through_its_record`).

A gather of every worker (`add-all`) includes this worker, which runs its own call in place.

**The limit.** A worker runs at most 64 calls at once, the task slots. Its links never stop reading. A call over the limit waits, admitted and unstarted, in a queue of at most 64 calls. It counts as load where it was sent from, and it ends by its own deadline. Two kinds of call take no slot:

- a call whose call tree already runs a task on this worker, so that a chain that comes back to its worker (A.f → B.g → A.h) never waits on itself;
- a call the worker makes to itself in place, which belongs to the tree of the call that made it.

One instance runs one task at a time, so the slots bound how many calls wait inside it and what they keep in its memory, not how many run in parallel. 64 is a first choice, to be measured.

**The budget.** Slots bound the calls that arrive. A worker also has one budget, 1024 calls, that counts every call it runs and every call it has made and still waits on. A call it runs in place counts twice, once as made and once as run. A call made past the budget, a `gather.add` among them, is refused at once, so a sync loop of adds or a gather that calls itself ends refused while the worker's memory stays bounded (`a_loop_of_adds_is_refused_past_the_budget`, `a_gather_of_itself_ends_refused_and_stays_bounded`).

When the queue is full or the budget is spent, a new call is refused at once with `refused`, which says why, such as `refused("worker at its limit")`. On the wire, the refusal is an `unavailable` failure whose message begins `refused:`. That needs no new frame or failure kind. Until a dedicated kind comes, with the change of the call-path frame, a component sees a refusal from another worker as `unavailable("refused: …")`, and only a refusal on its own worker as `refused`. No code reads the message's prefix: the host knows a refusal by the failure's local part, which never goes on the wire. Each refusal is counted, and none is dropped silently. The call never started, so routing treats the refusal as load: the caller's NoXerve sends the call to another worker if the callee's law allows it, that is for a `read-only`, `idempotent` or keyed `once` function. Credit frames, which would let a caller see a worker's free slots before it sends, are left to a later wire step.

**Known limits.**

- NoXerve cannot stop one guest task that is running. When a call's deadline passes or its caller goes away, the host answers its caller at once and cancels the call. The task's waits on the host, `call.call` and `gather.next`, then end with `cancelled`, but the code between two waits runs on to the next wait, and the call keeps its slot until its task ends. A cancelled gather answers each of its calls still out with `cancelled`, so that `none` still means that every call answered, and refuses a later `add` with `cancelled` (`a_cancelled_gather_answers_each_call_cancelled_and_sends_no_more`).
- **The CPU bound.** A guest runs one task at a time, so a task that never waits blocks every task of its instance, and the host cannot end one task. So the bound is a count of the engine's epoch ticks: a task that runs on past its own call's deadline, for 10 ticks after that deadline passed, or for 10 ticks after its worker was told to stop, ends its instance. Its waits on the host end at once from then on, so a task that reaches one ends there first. A caller that goes away cancels its call, whose waits end, but counts no tick: the call's own deadline still bounds it, so that one caller that leaves, or a gather that drops a call it no longer needs, never ends the instance for every other caller (`a_caller_that_goes_away_ends_no_instance`). Ending the instance ends every call on it. Their callers hear `unavailable`, and may send again as their laws allow. The worker stays in its group: an instance holds nothing that the group needs (rule S1), so the worker drops it, makes a new one of the same component in its place and runs `lifecycle.start` again, which must therefore be safe to run again. It keeps its membership, its holds, its state and the calls queued for it, which the new instance answers (`a_call_that_never_waits_ends_its_instance_once_its_deadline_passes`); it tells the new instance through `holds` of each assigned hold it holds, once. The ids of the callables an instance hands out name it, so a handle to one of an instance that ended gets `not-found`, and its release frees nothing of the new instance. The id a component chooses for a callable is below 2^40, and a larger one traps; the bits above it number the instance, so a worker makes at most 2^24 instances, and leaves its group rather than make one more; session numbers go on from the old instance's (`a_callable_of_an_instance_that_ended_reaches_nothing_of_the_next`). Each fault renews the instance, however many come, and the worker never leaves its group for them (`a_stuck_call_renews_the_instance_and_the_worker_keeps_its_place`): the fault comes from the service's own code, which every worker runs, so leaving would fix nothing, and would let any caller take workers out with a few calls aimed by key. So the trigger is plain: a task that runs on past its own call's deadline. Each fault ends every call in flight on that worker, so a caller that can reach a function that spins without waiting can keep a worker renewing. The fix for that is in the service's code, which must wait or yield within its deadline; the `Fault` event names the function, its caller and its deadline, so that the program sees which function did it. Only a new instance that cannot be made, or whose `start` fails or traps, takes the worker out of its group; then the calls queued for it end with `unavailable`, and its holds go to the workers that stay. A `start` that runs again has no deadline, so one that runs on without waiting ends only when the worker is told to stop; meanwhile the calls routed to the worker end by their deadlines. A `start` that can fail for a passing reason, such as a call that fails, lets a fault at that moment take the worker out, so `start` should not depend on calls that can fail. The bound is level 2's: a component of level 1 keeps its rules, and its tasks only yield at each tick. The renewal is not: a component of level 1 whose instance traps, as one that panics does, also gets a new instance and `start` again, where before it stayed broken and its worker left its group. That is a deliberate change of level 1's behaviour, and level 1's `lifecycle.start` says it may run again.
- A shutdown ends `lifecycle.start`, the hooks of holds and `lifecycle.stop` by the same bound: once the worker is told to stop, their waits end, and one that reaches none ends the instance within the same count of ticks (`a_start_that_never_waits_ends_when_the_worker_is_told_to_stop`). A `start` that never waits, and is never stopped, keeps only its own worker from serving. It harms no other worker, and is left so.
- A chain of calls between workers (A → B → A) ends by a worker's budget or by the deadline, whichever comes first, since the path does not cross workers yet. With a budget of 1024 calls, the deadline may come first. The test gives each worker a budget of 32, so that the chain always ends refused within a few hops (`a_gather_of_itself_ends_refused_and_stays_bounded`). Once the call path crosses workers, such a chain is refused as a cycle at its second hop.
- The budget is one count for the whole worker, not one for each call tree. One tree that spends it all, as a chain or a loop of adds does, leaves none for the others, whose calls are refused until it gives some back.
- There is no cancel frame on the wire yet. Dropping a call to another worker stops only the waiting for it; the callee runs the call to its end.

### What stays

- The `[laws]` format, and the rule that the callee's law decides.
- `[access]`, `[needs]`, `[workers]`, `[storage]` and the package format.
- `#[noxerve::laws]` and the combiners of `algebra`.
- `caller()`, `my_id()` and the logging macros.
- Kernel mode and its two interfaces.
- Callables as NoxDataType values.
- `lifecycle`, `callables` and `log` in the WIT.

## Check against the principles

Every choice above, against the [design principles](README.md#design-principles) and the laws of [foundations.md](foundations.md), with what keeps it true.

| Choice | Serves | Enforced by |
|---|---|---|
| No target, hold operation or query names a worker, and `peers()` leaves | 1 (placement transparency), 11 (zero center) | compile-fail `call_a_worker`, `place_a_key`, `peers_removed`; WIT test `the_user_world_names_no_worker` |
| No duration in services and no clock import | 7 (event-based), [logical time](decisions.md#what-noxerve-does-not-build) | compile-fail `no_duration`; WIT test `the_user_world_takes_no_duration`; pack refusal `clock_import` |
| Deadlines set at the edge and carried by the host, shortened and never extended | 1 (failure stays visible), G4 | compile-fail `start_call_without_within`, and `client_without_deadline` (planned, with the client-call change); host tests `a_call_ends_by_the_deadline_of_the_call_it_runs_for`, `shortening_ends_a_call_sooner_and_never_extends_it`, `a_nested_call_has_the_deadline_of_its_call_or_a_sooner_one`, `a_level_one_call_from_level_two_ends_by_the_deadline_of_its_call` and `a_call_outside_any_call_without_a_bound_is_refused` |
| Repetition chosen by NoXerve from the callee's law | 2 (freedom and restraint), G3, G11 | compile-fail `retry_removed`, `hedge_removed`; `the_callee_law_decides_retries` |
| Laws as attributes, grades as types | 2 (code that relies on a law it was not given does not compile), checklist question 4 (one declaration per name) | compile-fail `missing_law`, `write_in_read_only`, `once_from_idempotent`, `linearizable_from_idempotent`, `view_escapes`; pack refusal `declared_twice`; host tests of the grade monitor |
| Typed calls generated from the interface | 14 (the WIT stays the contract), 16 (shallow nesting) | compile-fail `stale_wit`, `wit_mismatch`; `hot_paths_are_shallow` |
| Derived effect keys only | 2 (an effect key licenses repetition), [R8](foundations.md#r8-effect-keys) | compile-fail `fabricated_key`, `string_for_key`; `a_resubmitted_call_derives_the_same_key` |
| State and holds as typed fields | 1 (declare what), rule S1, M9 | compile-fail `undeclared_field`, `cas_on_merge`, `merge_on_linearizable`, `update_on_merge` |
| Compare-and-set spends a `Versioned` | M2, M5 | compile-fail `cas_with_value`, `cas_twice` |
| Typed, affine tokens; fenced tables that need one | 11, rule S4, M4, M5 | compile-fail `wrong_hold_token`, `put_without_token`, `forge_token`, `token_in_state`, `token_after_release`; refusal `fence_a_merge_field` |
| Spread and join without spawn or budgets | [R7](foundations.md#r7-task-groups-partly-planned), sequence refines concurrency | compile-fail `task_escapes`; `an_error_cancels_the_siblings` once tasks run at once |
| Combiners chosen by type, float sums in a fixed order | 2 (confluence), M6, [L44](facts.md#layer-5-calls) | compile-fail `concat_unordered`, `float_sum`; pack law tests |
| Law checks on the compiled component | 2, 14 (every language), [L45](facts.md#layer-6-service-interface) | the planted-bug pack refusals listed below |
| In-place runs and cycle refusal | 7 (a wait ends on an event), [L36](facts.md#layer-5-calls) | `a_read_only_call_to_its_own_worker_runs_in_place`, `a_call_cycle_is_refused_at_once_with_its_path` on the calls bus |
| Keyed objects as a composition | checklist question 4 (the hold owns exclusivity), S1 | `an_object_saves_before_it_replies`, `an_object_moves_with_its_hold` |
| Workers in Rust code on the same surface | 14 (one shape for every way of running), 15 (the program keeps only its own concerns) | `examples/hold` and `examples/pair` built on it |
| Generated code inlines into the call, and the SDK stays one module | 16 (shallow nesting, deep modules), 9 (light) | `hot_paths_are_shallow`; instruction counts held to `baseline.json` |

## What does not compile, pack or run

Every refusal is a test:

- compile cases are `trybuild` cases in `crates/noxerve-sdk/tests/ui`;
- pack cases are tests of `cargo-noxerve` with a component built for them;
- host and runtime cases are tests of NoXerve.

| Test | Code | Where |
|---|---|---|
| `missing_law`, `undeclared_field` (new) | a `pub` function without a law; a field without an attribute | compile |
| `stale_wit`, `wit_mismatch` (new) | a checked-in WIT that differs from the code; an `impl` that differs from a given WIT | compile |
| `write_in_read_only`, `once_from_idempotent`, `linearizable_from_idempotent` (new) | grades | compile |
| `view_escapes` (new) | `self`, or a handle, kept past the call | compile |
| `retry_removed`, `hedge_removed`, `no_duration` (new; they replace `retry_once`, `hedge_once`, `call_without_deadline` and `broadcast_without_deadline`) | `.retry(..)`, `.hedge_after(..)`, `.by(..)`, `Deadline`, `scope(..)`; `.within(d)` stays, and only shortens | compile |
| `client_without_deadline` (new; planned, with the client-call change) | awaiting a call from a client with no deadline | compile |
| `call_a_worker`, `place_a_key` (kept), `peers_removed` (new) | a worker as a target; `place`; `peers` | compile |
| `fabricated_key`, `string_for_key` (new) | building an `EffectKey`; a `String` as a callee's effect key | compile |
| `cas_on_merge`, `merge_on_linearizable`, `cas_with_value`, `cas_twice` (new) | the wrong method for the kind; a value instead of a read; a read spent twice | compile |
| `update_on_merge` (renamed from `state_update`) | read-modify-write on a merge table | compile |
| `wrong_hold_token`, `put_without_token`, `forge_token`, `token_in_state`, `token_after_release` (new) | misuses of tokens and fenced tables | compile |
| `task_escapes` (renamed from `task_escapes_scope`) | a task kept after its spread | compile |
| `concat_unordered` (replaces `reduce_unordered_monoid`), `float_sum` (new) | combinations that the laws do not license | compile |
| `laws_without_test`, `laws_by_hand` (kept) | a combiner's law declared without a generator, or implemented by hand | compile |
| `raw_platform` (replaces `raw_peer_call` and `reduce_with_closure`) | the raw bindings | compile |
| `effect_key_type` (new) | `key = p` on a parameter that is not a `String` or `Vec<u8>` | compile and pack |
| `fence_a_merge_field` (new) | `#[fenced_by]` on merge state | compile and pack |
| `declared_twice` (new) | a name declared both by an attribute and in `manifest.toml` | pack |
| `clock_import`, `secure_random_undeclared` (new) | `wasi:clocks`; `wasi:random/random` without the declaration | pack |
| `pack_refuses_a_read_only_function_that_writes`, `pack_refuses_an_increment_declared_idempotent`, `pack_refuses_a_late_copy_that_changes_state`, `pack_refuses_a_false_commutative_law`, `pack_refuses_a_merge_that_is_not_a_join` (new) | false laws on the compiled component | pack |
| `nondeterministic_only_read_only` (new) | `nondeterministic` on a function that writes | pack |
| `weaker_law_needs_a_major_version` (kept) | `pack --previous` | pack |
| `a_read_only_call_cannot_write`, `an_idempotent_call_cannot_call_once`, `an_idempotent_call_cannot_clobber` (new) | the grade monitor, for a component whose code calls the raw imports past the SDK's types | host |
| `a_read_only_call_to_its_own_worker_runs_in_place`, `a_call_cycle_is_refused_at_once_with_its_path` (new) | calls that come back | runtime |
| `an_import_weaker_than_declared_is_not_linked` (new) | an exporter's laws below the importer's stubs | host |

## Migration

### From the current SDK

| Current | Next | What to do |
|---|---|---|
| `noxerve::service!(S)`, `impl Guest for S`, `impl noxerve::Service for S` | `#[noxerve::service] struct S` and `#[noxerve::service] impl S` | move the functions into the `impl` and add `&self` |
| `[laws]` in `manifest.toml` | `#[read_only]` and the other law attributes | delete the table |
| `wit/<name>.wit` written by hand | generated, or kept with `#[noxerve::service(wit = "..")]` | choose one |
| `functions::<i>::<F>.call_key(k, payload).within(d).retry(n).send()` | `self.f(args..).by_key(k).await` | drop the deadline and the retry count; the arguments are typed |
| `.call_any(..)`, `.broadcast(..)` | `self.f(..).await`, `self.f(..).on_all()` | |
| `noxerve::scope(within, \|s\| ..)` and `Gather::reduce` | `iter.spread(..).all::<C>().await` | drop the deadline |
| `State::open("name")?` with `Value` in and out | a `#[merge]` or `#[linearizable]` field, typed | delete the `[state]` table |
| `store.put` on a `register` | `put`, `compare_and_set` or `modify` in a `once` function | a register write is `once` |
| `hold::Holding::open("n", None)`, `impl Holds` | a `#[hold]` field, `#[on_held]`, `#[on_lost]` | delete the `[holds]` table |
| `callables::new(f)`, `callables::call(&c, p)` | `self.callable(f)`, `c.call(a).await` | |
| `peers()` | none; `my_id()` for logs | |
| `Error::Timeout`, `Result<_, String>` | `Error::Cancelled`, `noxerve::Result<_>` and `bail!` | |
| `kind = "map"`, `kind = "register"` | `#[merge]`, `#[linearizable]` | accepted for one release, with a warning |
| `Worker::builder(..).map(..).register(..).functions(Functions::new().add(..))` | `Worker::builder(..).serve::<S>()` | workers in Rust code, once step 22 lands |
| `worker.call(peer, ..)`, `worker.place(..)`, `hold.handover(to)` | `client.f(..)`, `by_key`, `hold.handover(token)` | workers in Rust code, once step 22 lands |

`hello` and `files` move with the step that changes what they use, and `make testdata` rebuilds the component that NoXerve's tests run, so each step leaves them building.

### What breaks for the services built on NoXerve

**NoxShell.** Its service is a kernel-mode component built with the SDK, so it changes at each step that touches what it uses:

- Its six exported functions move into a `#[noxerve::service] impl`, with their laws as attributes.
- Its `sessions` map becomes a field.
- `noxerve::peers()` goes. NoxShell reads it to tell a handle whose worker left from one held elsewhere. NoXerve's `not-found` for a callable whose worker is gone says that instead.
- `callables::call` becomes `Callable::call`.
- Its `dynamic` and `manage` calls stay, and carry the running call's deadline once the host carries it.
- Its sessions are read, changed and written back whole on a merge map, which loses a concurrent write. They are the case keyed objects are for, and they become an `#[object]` field when that step lands.
- Its client, a program on NoXerve, is affected only if it moves to the program-worker surface.

**NoxSystem.**

- Its test console is a kernel-mode component built with the SDK. It moves to the attribute form, and its `dynamic` and `manage` calls stay.
- Its daemon and client are programs on NoXerve. The SDK's component steps change nothing for them.
- With step 22, the daemon's `peers()` in its status output becomes a program-level read of the view, which programs keep, and its watches and functions move to `serve::<S>()`.

**NoxIdentity.**

- Its workers are in its programs' Rust code, and the component steps change nothing for them.
- With step 22, its publisher's check of whether placement ranks this worker among a subscriber's offerers, made with `Worker::place`, goes. Offers become the work of an assigned hold per subscriber, or of calls by the subscriber's key.

**NoxSecrets.**

- Its workers are in its programs' Rust code, and the component steps change nothing for them.
- With step 22, its check that placement ranks this worker first for a register key (`Worker::place(k, 1)`) goes, and so does the in-process turn lock beside it.
- Changes to one entry already end in a compare-and-set, which decides between them. The ranking only spared conflicts, so it becomes `modify` behind a call by key.
- An entry that must have one writer becomes a keyed object.

## Do not build

| Do not build | Why, and what instead |
|---|---|
| A retry count, a hedge delay or any setting for repeating a call | The callee's law decides repetition (rule 3). A caller's count would be a second owner of the same mechanism. |
| A `Duration`, a timer, a sleep or a timeout in service code | Waits end on events. Deadlines come from the edge, and the host carries them. |
| A target, hold operation or query that names or returns a worker to act on, or an "am I responsible for this key" test | G1. Acting alone takes a hold, and reaching a key's worker takes a call by key. |
| A setting for re-entry into a component that runs one call at a time | Calls to `read-only`, `idempotent` and unkeyed `once` functions run in place, keyed `once` calls only through their effect records, and other calls that come back are refused at once. A setting would make a deadlock a configuration choice. |
| SDK forms for service primitives NoXerve does not serve yet, failing with "unsupported" at run time | Wrong code fails before it runs. A form appears in the SDK when it works. |
| A `spawn`, a thread pool or a scheduler inside the SDK | Concurrency comes from the asynchronous platform interface, which the host owns. Until then, futures are polled to completion in order, which the law allows. |
| A journal or a replay of service code | The callees' effect records are the journal: a copy of a call derives the same keys and gets the recorded answers. |
| Tracking of every value derived from a read, and an `endorse!` to escape it | Proof values cover the sinks that need a rung. Full tracking would turn plain code into closures, for a bug no service has shown yet. |
| A fourth public law between `idempotent` and `once` | `idempotent` means that a late copy after other writes changes nothing. A function that is only safe to repeat in sequence declares `once` with an effect key. |
| A consistency level chosen per call | A name has one kind and one rung (M9). A different rung is a different name. |
| Read-modify-write on merge state, or a lock of the service's own | A merge loses one of two concurrent writes. Read-modify-write belongs under a hold (keyed objects) or in `modify` on linearizable state. |
| A float `Sum`, or any combiner over floats that claims associativity | [L44](facts.md#layer-5-calls). Use a fixed order instead. |
| Heartbeats, timers or failure detection in a service | Rule S9: membership owns them. |
| Macros that hide `.await` or `?` | Every point where a call can wait, fail or be cancelled stays visible. |
| A second copy of the SDK's rules in each language's SDK | The packer and the host hold the rules for every language. A language's SDK adds types where its compiler can. |
| A batch-call import that runs a spread's calls at once before the asynchronous platform interface | It would be a second owner of concurrency, and that interface is in flight. |

## Decided

These questions were open in review and are now settled.

1. **Async functions.** Every call to another worker is an `async` call with `.await`, and dropping its future cancels it. A plain `fn` stays allowed for a function that makes no call, as `hits` shows. A blocking form could not be cancelled by dropping it, could not run calls at once, and would differ from workers in Rust code.
2. **`self` is the call's view.** It carries the grade. The macro rewrites the struct into a generic one and generates type aliases for helpers outside the `impl`, such as `shop::View<'_, Keyed>`.
3. **The interface comes from Rust.** A service's own interface is generated from its `impl`. An interface that several services share is written in WIT first, and the code is checked against it.
4. **Laws stay out of the WIT.** They travel in the package manifest, and the packer and the host enforce them. The generated WIT shows them only as documentation.
5. **Deadlocks between call trees.** A call from a worker that this worker is itself waiting on is refused at once: that is the cycle of two, and it needs no message. Longer cycles are found by a probe sent along the waits (edge chasing: Chandy, Misra and Haas, 1983) once the calls state machine is in the worker's deterministic core.
6. **No spare instances.** A second instance per worker for `read-only` calls costs memory (principle 9), and the asynchronous platform interface gives most of the gain within one instance. This is revisited only with measurements.
7. **`idempotent` means that a late copy after other writes changes nothing** (`f; g; f = f; g`). The packer checks it with other writes in between. A function that only meets `f; f = f` declares an effect key.
8. **No clocks in components.** The packer refuses `wasi:clocks`; the host stamps log lines, and a service that shows a time to a person takes it as an argument from the edge. Insecure randomness is linked to draws by pedigree, and secure randomness only by declaration. A spike confirms first that a Rust component that uses `std` builds without clock imports.
9. **The host's clobber check** in `idempotent` calls is built after the pack-time checks, as the floor for components whose code calls the raw imports past the SDK's types. The packer packs only components that carry their SDK's section ([c-and-cpp.md](c-and-cpp.md#laws-without-a-type-system)), so such code is the only way around the types.
10. **Proof values, not labels on every derived value** ([Mixing rungs](#mixing-rungs)). This is revisited if review finds a strong sink fed by a merge value in a real service.
11. **Platform 0.1 beside 0.2 for one release.** Then 0.1 is refused at install, and `cargo noxerve pack` warns throughout that release.
12. **`noxerve::seeded` is SplitMix64** (Steele, Lea and Flood, 2014): short, published and easy to port, with test vectors in the repository.
13. **The homepage's π page waits for this SDK.** It shows the π of [Hello, world](#hello-world) once the SDK builds it, with the digits from a real run.

## Order of work

Each step is small, leaves `master` building, and ends with a check that CI runs. "Waits on" names runtime work still in flight:

- hosted-function deadlines: the host carrying a running call's deadline into what the component does;
- the asynchronous platform interface;
- log-kind exposure.

It also names other runtime work that has not started. A step that waits on nothing can start now.

| Step | What | CI check | Waits on |
|---|---|---|---|
| 0 | This design | review | nothing |
| 1 | The attribute form: `#[noxerve::service]` on a struct and an `impl`; law attributes compiled into the `noxerve:laws` section; the packer reads it and refuses names declared twice; `noxerve::Result` and `bail!`; `noxerve::seeded`; sync and async functions, polled to completion | `trybuild`: `missing_law`, `undeclared_field`; pack refusal `declared_twice`; `examples/hello` and `files` rebuilt | nothing |
| 2 | The interface written once: WIT generated from the `impl`, or checked against a given WIT | `trybuild`: `stale_wit`, `wit_mismatch` | step 1 |
| 3 | Grades as types: the view `S<'call, G>`, bounds with diagnostics | `trybuild`: `write_in_read_only`, `view_escapes` | step 1 |
| 4 | Typed calls: stubs, `by_key`, `on_all`, `scope`; `spread`, `join!` and `Combine`; the π example; `functions::` and `Payload` on calls go | `trybuild`: `once_from_idempotent`, `concat_unordered`, `float_sum`, `task_escapes`; host tests of typed round trips; π gives the same digits on 1, 3 and 5 workers, and after a worker is killed | step 3 |
| 5 | Calls that come back: run in place for `read-only`, `idempotent` and unkeyed `once` functions, never for keyed `once` ones; the path on each call; `Error::Cycle` | `trybuild`: `on_all_keyed`; `a_read_only_call_to_its_own_worker_runs_in_place`; `a_keyed_call_to_its_own_worker_runs_through_its_record`; `a_call_cycle_is_refused_at_once_with_its_path` | the in-place part, nothing; the path, the calls state machine in the worker's deterministic core (in progress) |
| 6 | Repetition leaves the caller: `.retry` and `.hedge_after` go | `trybuild`: `retry_removed`, `hedge_removed`; `the_callee_law_decides_retries` | step 4 |
| 7 | State fields over `map` and `register`: typed values, `get`, `put`, `remove`, `keys` | `trybuild`: `cas_on_merge`, `merge_on_linearizable`, `update_on_merge`, `linearizable_from_idempotent` | step 3 |
| 8 | Compare-and-set and `modify` for components: `Versioned`, `Swap`, tags on reads in the WIT | `trybuild`: `cas_with_value`, `cas_twice`; host test of a contended `modify` | step 7 |
| 9 | Hold fields: markers, affine tokens, `on_held` and `on_lost`, with hooks that return | `trybuild`: `wrong_hold_token`, `forge_token`, `token_in_state`, `token_after_release` | step 3 |
| 10 | Law checks at pack time: the scratch host, the double-run and late-copy checks, the report | the five planted-bug `pack_refuses_..` tests; `examples/*` pack clean | step 1 |
| 11 | The `laws` export: combiners and lattices compiled in with their generators, and tested by the packer | `pack_refuses_a_false_commutative_law`, `pack_refuses_a_merge_that_is_not_a_join` | step 10 |
| 12 | Derived effect keys: `#[once(key = ..)]`, `self.key`, `from_fact`; keyed parameters typed in stubs | `trybuild`: `fabricated_key`, `string_for_key`, `effect_key_type`; `a_resubmitted_call_derives_the_same_key` | effect keys that belong to their caller (in progress) |
| 13 | The host's grade monitor | `a_read_only_call_cannot_write`, `an_idempotent_call_cannot_call_once`, with a test component that calls the raw imports, which the host runs without packing it | nothing |
| 14 | **Concurrent calls, which make π's speedup real**: spread and join run at once; dropping a future cancels its call; a satisfied gather cancels the rest; `on_held` hooks may wait while the hold is held | `an_error_cancels_the_siblings`; `a_gather_cancels_what_it_no_longer_needs`; π on 5 workers takes at most a third of its time on one, counted in the bus's steps. That check waits on the deterministic runtime core, which lets the bus drive hosted workers under one seed | the asynchronous platform interface (in flight); the deterministic runtime core |
| 15 | Deadlines leave service code: `by`, `Deadline` and `scope(within, ..)` go, and `.within(d)` only shortens; `Error::Cancelled`; clients need `deadline(d)` | `trybuild`: `no_duration`, `client_without_deadline`, `start_call_without_within`; `a_call_ends_by_the_deadline_of_the_call_it_runs_for`, `shortening_ends_a_call_sooner_and_never_extends_it`, `a_call_outside_any_call_without_a_bound_is_refused` | hosted-function deadlines (in flight) |
| 16 | WIT 0.2: `call` replaces `peer`, `peers` leaves, the errors change; 0.1 is linked beside it | WIT tests, including `the_user_world_takes_no_duration`; components of both worlds run in the host tests | step 15 |
| 17 | Clocks and randomness: the packer refuses `wasi:clocks`, and the host links insecure randomness to pedigree draws; the spike of decision 8 | pack refusals `clock_import`, `secure_random_undeclared`; `a_copy_of_a_call_draws_what_its_first_try_drew` | seeded draws in the deterministic core (in progress) |
| 18 | Logs: `#[log]` fields with `append`, `fold` and `watch` | host tests of a component's log | log-kind exposure (in flight) |
| 19 | Watches for components | host test of a watch that resumes from a stored cursor | step 14; watches for hosted services in NoXerve |
| 20 | Fenced state: `#[fenced_by]`, `Error::Fenced`; then the host's clobber check | `trybuild`: `put_without_token`, `fence_a_merge_field`; `a_stale_token_is_fenced`; `an_idempotent_call_cannot_clobber` | fenced writes to keyed state in NoXerve (not started) |
| 21 | Merge counters, sets and declared lattices | law tests through the `laws` export; host tests | counter and set kinds in NoXerve (not started) |
| 22 | Workers in Rust code on the same surface: `serve::<S>()`, `client::<S>()`; `place`, `call(worker)`, `peers` and `handover(to)` deprecated for one release, then removed; `examples/hold`, `pair` and the challenges rewritten | the examples' end-to-end tests and the challenges' properties, unchanged | steps 1 to 9 |
| 23 | Imports: `#[import]` fields, `cargo noxerve add`, the link-time check of laws | `an_import_weaker_than_declared_is_not_linked` | calls to other services in user mode (not started) |
| 24 | Keyed objects: `#[object]` and `#[noxerve::object]`; NoxShell's sessions moved | `an_object_saves_before_it_replies`; `an_object_moves_with_its_hold` | steps 5, 14 and 20; holds per key in NoXerve (not started) |
| 25 | Shares for gathers: `on_shares()`, `in_share()`; challenge 8 rewritten | the challenge's property | select's shares in NoXerve (not started) |
| 26 | `sdk.md`, `primitives.md` and `contract.md` describe what each step built. Rule S3 reads: "every call ends by its caller's deadline or a cancel, and service code sets no duration". | the docs CI checks | each step, as it lands |

Steps 1 to 13 wait on nothing that is in flight, except the parts marked. Services can be written against them now. A service written at step 13 changes only by deletions when steps 14 to 16 land, and π gains its speedup at step 14 without a change to its code.

### Built so far

- **Step 6.** `.retry(n)` and `.hedge_after(d)` are gone, and so is any other repetition setting: NoXerve sends a call again only as the callee's law allows (`retry_removed`, `hedge_removed`, `the_callee_law_decides_retries`).
- **Step 14, the SDK side.** A spread polls all its calls at once, and so does `join!`: a spread from an SDK component has several calls in flight at once (`a_spread_has_its_calls_in_flight_at_once`). An error ends the gather and drops the calls still running, and a satisfied `first` or `at_least` drops the rest; dropping a call cancels it where it runs (`an_error_cancels_the_siblings`, `a_gather_cancels_what_it_no_longer_needs`, each with the calls guest and with a guest built with the SDK). The π speedup check still waits on the deterministic runtime core, and `on_held` hooks that wait come with step 9's hold fields.
- **Step 15, but for clients.** `by`, `Deadline` and `scope(within, ..)` are gone, `.within(d)` only shortens, and `Error` is level 2's `failure`, with `Cancelled` in place of `Timeout` (`no_duration`, `start_call_without_within`, and the deadline tests of the calls guest and of the SDK guest). The client rule (`client_without_deadline`) is settled with the planned client-call change, in which a client's call ends by its answer, by its link closing or by membership's verdict; until then a client's `Options.deadline` stays as it is.

The SDK of this release builds components of level 2 only: a service's manifest declares `min-level = 2`, and its world includes `service-worker@1.2.0`, or the service does not compile. The host still runs components of level 1, linked beside level 2 for one release, so a package built with the previous SDK keeps running, and a guest of level 1 built without the SDK keeps that tested (`tests/level-one-guest`); NoxShell stays on the previous SDK until it moves. The components NoXerve's own tests run are built from source in CI, and `make testdata` builds them locally; none is checked in.
