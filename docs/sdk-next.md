# The next Rust SDK

Status: in progress. This is a design for review, built step by step; [Built so far](#built-so-far) says which steps are built. [sdk.md](sdk.md) describes the SDK that exists, and this document replaces it once the steps in [Order of work](#order-of-work) are done.

**The goal.** A service author writes business logic and nothing else. Two rules decide what an author sees.

1. **A concept stays on the author's surface only if it is theoretically unavoidable.** Everything else NoXerve does, or infers from the types.
2. **NoXerve takes on the rest with a low footprint.** A call pays for a mechanism only when it needs it, and no mechanism adds a timer.

The rules that every NoXerve program keeps stay as they were. A service never names a worker (guarantee G1). Service code reads no clock, and its only durations are `.within(d)`, which shortens a deadline set at the edge and never lengthens it, and the bound that a call made in `start` gives. NoXerve, not the caller, decides how often a call runs, from the callee's law (G3). Wrong code fails before it runs, at compile time, at pack time or at the call, with an error that names the rule.

## What an author writes

The whole surface is five things.

| Thing | What the author writes | What NoXerve does with it |
|---|---|---|
| **Functions** | `pub fn f(&self, ..)` if it reads, `pub fn f(&mut self, ..)` if it changes something | repeats or hedges reads freely; runs each call that changes at most once today, and exactly once by default when effect keys are derived (planned, step 6) |
| **Calls** | `self.f(x).await?`, `.by_key(&k)`, or `.on_all()` with a typed combiner | chooses the worker, repeats as the law allows, carries the deadline |
| **State** | a field whose type says what it is, such as `Keyed<String, u32>` or `Keyed<String, Counter>` | merges what merges, and keeps a plain value exact (planned, step 7) |
| **Objects** | `Objects<K, O>`, one live copy of `O` per key | keeps one owner per key, saves before each reply, moves the owner when a worker goes (planned, step 12) |
| **The caller** | `noxerve::caller()` | checked the caller's credential before the function ran |

Everything else, such as effect keys, holds, fences, grades, scopes, shares, rungs, retries and deadlines, is NoXerve's ([What NoXerve keeps](#what-noxerve-keeps)). Only functions are built today ([Built so far](#built-so-far)). Each default below that is not built yet is proposed, and the owner confirms it.

## The decisions, from theory

Each decision keeps a concept only where a theorem or a law of [foundations.md](foundations.md) makes it unavoidable.

| Concept | Kept for authors? | Why |
|---|---|---|
| Reads or changes | yes, by the receiver | Repeating a read is free and repeating a change is not, so no system can choose repetition without knowing which ([foundations.md, section 11](foundations.md#11-calls)). |
| `idempotent` as a separate law | no | A changing call is made safe to repeat by its effect key (planned, step 6), so authors gain nothing from a third grade, and the class is easy to get wrong (`set(x, 5)` is not idempotent once other writes come between two copies). |
| Effect keys, keyed and unkeyed `once` | no | NoXerve derives each call's key from its place in its call tree, which every copy of the call shares ([R8](foundations.md#r8-effect-keys)); planned, step 4. An edge keeps the id it drew for one logical request with the request, as a form keeps its submission's, so that the request's retries, a double submit and a restart of the client are one call (step 2). Dedupe across separate requests, such as two that act on the same order, is an object's, keyed by the order (step 12). Until step 6, `#[once(key = <parameter>)]` keeps today's named effect key (built). |
| Merge or exact state | yes, by the value's type | Only monotone state is free of coordination ([When coordination is needed](foundations.md#when-coordination-is-needed)), and the type already says whether a value is monotone. |
| Holds and fenced effects | no, objects instead | Mutual exclusion is unavoidable for logic with one owner, and one live copy per key gives it. A fence is unavoidable only for an effect outside NoXerve, so only that place sees a token. |
| Laws of combiners | yes, by types (`Sum`, `Max`, `SetUnion`) | The parts of a gather arrive in any order, so only a commutative combiner gives one answer ([section 11](foundations.md#11-calls)). |
| `by_key` | optional | A placement hint that keeps related work together. A program without it is correct. |
| Scopes, shares, rungs, sites, retries, deadlines | no | They follow from the declarations, or from the edge. |
| Kernel mode | no, a separate module for system services | It is untyped by design and serves tools that learn interfaces at run time. |

These decisions change the SDK only. The manifest and the protocol keep their grades, `read-only`, `idempotent` and `once` with or without an effect key, and the SDK maps onto them ([Laws in the manifest](#laws-in-the-manifest)).

### Still on the surface, and the step that removes it

What an author still sees today that no theorem makes unavoidable, each with the step that takes it away.

| On the surface today | Why it is not unavoidable | Removed by |
|---|---|---|
| `#[once(key = <parameter>)]` | NoXerve can derive every change's key from its call tree | step 6 |
| "a call whose outcome is unknown must not be sent again blindly" | copies of one call meet at one record, so sending again under the same key is safe | step 6 |
| `.within(d)` | a deadline comes from the edge, and a call made in `start` can take the start limit the manifest declares | step 10, with decision 15 (proposed) |
| state opened by a string name, holding `Value`s | a field's type can say what the state is and what it holds | step 7 |
| two forms with different powers, the attribute form and the manifest form with `[laws]`, holds and the `holds` export only in the second | objects replace holds, and the services in the manifest form move to the attribute form; the manifest form then stays only for code in other languages, which the host rule covers | step 12 |
| callables that take and give a `Payload` | a callable could be typed by the function it stands for | no step yet (a follow-up) |
| a new request id after a recorded definite failure, if the model check refuses superseding | an outcome of having attempted nothing holds no effect, so a later copy can supersede it | step 6, with its model check |
| a refusal of a change in a call that reads, made on another worker, arriving as `invalid` with a message that starts `read-only:` | the wire can carry a kind for refusals | step 10, which carries level 2's `read-only` on the wire |
| a callable that runs under the law of the call that minted it, so one minted in a call that changes is refused to a call that reads | a callable could carry the law of the function it stands for | no step yet, with typed callables (a follow-up) |

## Hello, world

The first program estimates π by Monte Carlo over every worker of the group, and says hello with the number. The homepage's "Hello, world." page shows it.

`manifest.toml`:

```toml
[service]
id = "org.example.pi"
name = "Pi"
min-level = 2
world = "example:pi/service@0.1.0"

[interfaces]
exports = ["example:pi/pi@0.1.0"]
```

`src/lib.rs`:

```rust
use noxerve::prelude::*;

/// Points drawn in each chunk.
const POINTS: u64 = 1 << 20;

#[noxerve::service]
struct Pi;

#[noxerve::service]
impl Pi {
    /// How many of a chunk's points fall inside the quarter circle.
    pub fn hits(&self, chunk: u64) -> u64 {
        let mut draws = seeded(chunk);
        (0..POINTS)
            .filter(|_| {
                let (x, y) = (draws.u64() >> 33, draws.u64() >> 33);
                x * x + y * y < 1 << 62
            })
            .count() as u64
    }

    /// Hello, world, with π estimated from `chunks` chunks.
    pub async fn hello(&self, chunks: u64) -> Result<String> {
        let inside: Sum<u64> = (0..chunks).spread(|c| self.hits(c).by_key(c)).all().await?;
        let pi = 4.0 * inside.0 as f64 / (chunks * POINTS) as f64;
        Ok(format!("Hello, world. π ≈ {pi:.5}, from {chunks} chunks."))
    }
}
```

With `Cargo.toml`, that is the whole program. There is no attribute on a function, no WIT to write, no laws table, no payload, no duration and no worker. The SDK writes `wit/pi.wit` from the code (`NOXERVE_WIT=write cargo build`), every build checks it, and the package's manifest gets the laws from the receivers. A program at the edge is to state how long it will wait, `worker.client::<Pi>().deadline(Duration::from_secs(60))`, and call `pi.hello(1000).await?` (planned, steps 10 and 14).

**What it shows.**

- **It runs unchanged on 3 or 3,000 nodes.** `by_key(c)` gives chunk `c` to the worker placement ranks first for it, unless that one is overloaded. The number of chunks belongs to the question, not to the deployment.
- **Killing a node gives the same π, digit for digit.** Both functions take `&self`, so NoXerve sends a lost chunk to the next worker, which draws the same points from the same seed. The counts are integers, added by a commutative monoid, so the order of the answers does not matter.
- **The combiner's laws are checked.** `Sum<u64>` is a commutative monoid. Asking for a `Vec<u64>` does not compile, because the parts arrive in any order, and there is no `Sum<f64>`, because adding floats is not associative.
- **The receiver is the law.** Change `hits` to take `&mut self`, and `hello` no longer compiles, because a function that reads cannot call one that changes. Change `hello` to `&mut self` too, and it compiles. Each chunk then runs at most once, and a chunk whose worker dies fails `hello` as unknown instead of moving on. With step 6 each chunk runs exactly once, and a lost chunk is sent on under the same effect key.

### Before and after

The same π with the SDK of the last release put a law attribute above each function:

```rust
#[read_only]
pub fn hits(&self, chunk: u64) -> u64 { /* the same */ }

#[read_only]
pub async fn hello(&self, chunks: u64) -> Result<String> { /* the same */ }
```

The attributes carried what the receiver already says. A stateful service shows more. With the last design it read as follows.

```rust
#[noxerve::service]
struct Shop {
    #[linearizable] stock: Keyed<String, u32>,
    #[merge(counter)] views: Keyed<String, u64>,
    #[hold(assign)] reporter: Hold,
    #[import] billing: Service<pay::Billing>,
}

#[noxerve::service]
impl Shop {
    #[read_only]
    pub async fn left(&self, item: String) -> Result<u32> { /* .. */ }

    #[idempotent]
    pub async fn look(&self, item: String) -> Result<()> {
        self.views.add(&item, 1).await
    }

    #[once(key = order)]
    pub async fn buy(&self, order: String, item: String) -> Result<()> {
        self.stock.modify(&item, |n| /* one less, or refuse */).await?;
        self.billing.charge(self.key("charge"), item).await
    }

    #[on_held(reporter)]
    async fn report(&self, token: Token<hold::Reporter>) -> Result<()> { /* .. */ }
}
```

The same service now:

```rust
#[noxerve::service]
struct Shop {
    /// Stock per item. A plain number, so every read is exact.
    stock: Keyed<String, u32>,
    /// Views per item. A counter, so it merges, and an add waits on no
    /// quorum of its own.
    views: Keyed<String, Counter>,
    /// The nightly report, one live copy for the whole shop.
    reports: Objects<(), Report>,
    /// The billing service.
    billing: Service<pay::Billing>,
}

#[noxerve::service]
impl Shop {
    /// How many are left.
    pub async fn left(&self, item: String) -> Result<u32> {
        Ok(self.stock.get(&item).await?.unwrap_or(0))
    }

    /// Counts a view.
    pub async fn look(&mut self, item: String) -> Result<()> {
        self.views.add(&item, 1).await
    }

    /// Buys one, and charges for it once, however often the call is sent
    /// (with step 6; at most once until then).
    pub async fn buy(&mut self, item: String) -> Result<()> {
        self.stock
            .modify(&item, |n| match n {
                Some(&n) if n > 0 => Ok(Some(n - 1)),
                _ => bail!("sold out"),
            })
            .await?;
        self.billing.charge(item).await
    }
}

// At the edge, the page drew a request id when it showed the order form, and
// kept it in the form, so a double submit or a restart is one purchase.
shop.buy(item).with_id(form.request_id).await?;
```

What went:

- the four law attributes, and the order id as a parameter that only made the effect key; the edge keeps a request id with the form instead (planned, step 2). Until step 6, `buy` keeps `#[once(key = order)]` on `&mut self`, with its order id, to stay exactly once per order, and without it runs at most once;
- `self.key("charge")`, since the charge's key comes from its place in `buy`'s call tree;
- the attributes on fields, since `u32` is exact, a `Counter` merges, `Objects` is an object and `Service` an import;
- the hold, its token type and its hook, since the report is an object with one live copy.

`look` changes something, so it takes `&mut self`. Its one effect is an add whose target, value and occurrence are fixed by its arguments, so `look` may write its one record at its end. `buy` claims its record before its compare-and-set, its first effect that is not absorbed, because that write depends on what it read, and writes the outcome at its end ([Exactly once, in NoXerve](#exactly-once-in-noxerve)). If `buy` is cut short after its claim, its outcome stays unknown and it never runs again, so a shop that wants the purchase checks the stock and the charge and buys under a new request. Every field type here, `Objects` and `with_id` are planned (steps 2, 7, 12 and 13), and only the laws are built.

## Functions: reads or changes

**A function's receiver is its law.**

- `&self` says the function reads. NoXerve may run a call again, send a second copy to another worker, run copies at once, or run it in place on the caller's worker. It may read state, call functions that read, and log. In the manifest its law is `read-only`.
- `&mut self` says the function changes something. It may do anything a service may do. In the manifest its law is `once`.

**What `&mut self` means today, and with step 6.** Today NoXerve runs each call of a function that changes at most once. It never sends one again, neither on a lost worker nor as a hedge, so a function that the previous SDK declared `idempotent` loses those automatic retries and hedges until step 6. A call whose outcome is unknown must not be sent again blindly. A failure that such a function returns may follow changes it already made, whatever its kind, so today only a failure of a function that reads says that nothing happened. A function that takes `&mut self` and is marked `#[once(key = <parameter>)]` keeps today's effect records instead, runs once for each value of the parameter, and may be sent again, until step 6 makes the mark needless (built). With step 6 (proposed, the owner confirms), every call that changes is exactly once by default, and every copy, sent after a lost worker or by a caller that runs again, carries the same derived effect key and answers with the first run's outcome ([Exactly once, in NoXerve](#exactly-once-in-noxerve)).

**The view is the call's own.** The macro gives each call a fresh view of the service, which borrows the call and is typed by its grade, `Reads` or `Changes`. No other call shares it, so `&mut self` promises nothing it does not keep. The macro then hands the body the view shared, whichever receiver the author wrote, so a function that changes spreads, joins and captures `self` in closures as a function that reads does. What a function may do comes from the grade, not the borrow. A call to a changing function, a helper that takes `&mut self`, and a write to declared state exist only on a view of grade `Changes`. `self.state(name)` opens state with the view's grade, and its `put`, `remove` and `store` need `Changes` (`write_in_read`, built). `self.invoke(&callable, args).await` calls a callable, which a function that reads may call only if it was minted in a call that reads, so the type asks `Changes`, the safe side, and so do `self.manage()`'s `start`, `stop`, `apply` and `rollback` in kernel mode. Copying the view therefore gains nothing. Types do not see `std::fs` or the raw `Callable::call` binding, so a file write or such a call in a function that takes `&self` compiles, and the host refuses it ([the host rule](#the-host-rule-a-call-that-reads-changes-nothing), built). A service whose laws are in `[laws]` has no grades, and opens state, holds, callables and the management contract with its struct's own `state(name)`, `holding(name, key)`, `invoke(callable, args)` and `manage()`, and the host rule alone keeps its functions that read from changing anything.

### The host rule, a call that reads changes nothing

Built, the slice of step 9 that refuses changes. In any call whose law is `read-only`, the host refuses every import that changes something, naming the function and what it tried. That is the same rule for both forms and every language, since the host reads the law from the manifest and the import from the call, not from the SDK's types. The refusal is definite, since every run of the call would be refused alike. It is `read-only` at level 2, and `invalid`, with a message that starts `read-only:`, at level 1 and on the wire, until the wire has a kind for refusals (step 10), so no caller sends the call again (`a_read_only_refusal_is_not_sent_again`). It covers the following.

- `state` writes and removals.
- `hold` acquire, release and handover, and try-acquire, which answers `gives-way`, since the frozen 0.1 interface has no case of its own for it.
- Callable invocations of a callable minted in a call that changes something. A callable runs under the law of the call that minted it, so one minted in a call that reads may be invoked from a call that reads, and runs as a call that reads. The host writes that law into the top bit of the callable's id when it mints it, so the law travels with every handle and the host keeps no table of laws. The invoker checks it first, before the invocation is routed or anything says whether the callable is gone, so the refusal is its own on every route. The owner checks it again against a flag that each invocation carries, and a callable of Rust code, whose id says that it may change something, is refused to a call that reads. A callable minted in `#[start]` is minted in a call that reads, so it reads for as long as it lives (`a_callable_runs_under_the_law_of_the_call_that_made_it_on_any_worker`).
- Calls by `call`, gathers and `peer`, and `dynamic` calls and session calls in kernel mode, of a function that is not read-only, refused before they are sent. A call of a function that reads goes through.
- `manage`'s `start`, `stop`, `apply` and `rollback`. `status` and `logs` read.
- Writes to the worker's storage spaces through the host's own `wasi:filesystem`, which answer `read-only`. That covers an open that creates, truncates or asks to write, and every write, resize, time change, link, rename and removal. A write stream asks, at each write, the law of the call that runs at that moment, so a stream kept from a call that changed something writes nothing in a call that reads, even while that call waits (`a_kept_stream_writes_only_in_calls_that_change_something`).
- Everything `#[start]` does, since every worker runs it and decision 12 makes it read (`start_reads`).

Every other import a component may use reads, or is logging, so none is left unclassed, and `every_import_has_a_class` lists every function of the platform's imports, at every level, and fails on one without a class. Two gaps stay (planned, in the hardening list). The hooks of holds, `held` and `lost`, and `#[stop]` have no law at the host yet, though decision 12 makes them read, so the host does not refuse a change there. And the rule sees the function the host called, so a function that reads, run in place by the SDK inside a call that changes something, is held to reading by the SDK's types alone, in the attribute form, and by nothing in the manifest form. The tests are `a_read_only_call_cannot_write`, for each route with the hello component in the manifest form, `a_read_only_call_cannot_write_to_its_spaces` with the files component, and the kernel test of `manage` and `dynamic`. The attribute form cannot write from a function that takes `&self` at all, which `write_in_read` checks at compile time. The rest of step 9, the grade monitor's checks of what a call that changes may do, is still planned.

A helper, a function without `pub`, follows the same rule. A helper that takes `&self` is on every view, and one that takes `&mut self` only on views that may change. The hooks take `&self`, because every worker runs them, so a change made in one would take effect once per worker, as one sent with `on_all` would (`hook_changes`). `#[start]` reads, and `#[stop]` makes no call. One-time setup is a function that takes `&mut self`, called once from the edge, or, with step 12, an object keyed by `()`.

### Errors

A call ends in one of three ways, and the caller can tell which. The kinds are the platform's failure kinds, so the split needs no new mechanism, only `Error::is_unknown`, which names it (built). On the wire the unknown kind is `unavailable`, and `Cancelled` is the caller's own deadline or cancel, so these two are unknown, today and with step 6. What the other kinds mean below is proposed, the owner confirms, and built with step 6.

| Outcome | In Rust | Meaning |
|---|---|---|
| answer | `Ok(v)` | The call ran once, and `v` is its answer. |
| definite failure | `Err(e)`, `!e.is_unknown()` | Today, NoXerve's refusal before the run took no effect, but a function passes a failure up with `?` in the kind it came with, so a failure of any of these kinds from a function that changes something may follow changes it already made, and the caller cannot tell the two apart. With step 6, the run attempted no effect. |
| unknown | `Err(e)`, `e.is_unknown()` | `Unavailable` or `Cancelled`. It may or may not have taken effect. NoXerve has sent it again as far as its law allows. Today a call that changes something is not sent again, and must not be sent again blindly. With step 6, sending it again under the same key is safe, because its copies share one record. |

**Definite failures, with step 6.** A definite failure comes only from a call that attempted no effect. It is one of three things.

- **A refusal before the run started**, which keeps its kind. `NotFound`, `Denied` (authority only), `Invalid` and `Cycle` give the same failure again until something outside the call changes. `Refused` is a limit, a worker at its declared limit, an account over its quota or a call carrying too little credit. `Busy`, with the multi-user design, is a full queue or a full room of kept resources. `Refused` and `Busy` are safe to send again.
- **The host's refusal of a change in a call that reads**, `ReadOnly`, which the import answers, and for an invocation the invoker's host ([the host rule](#the-host-rule-a-call-that-reads-changes-nothing), built). A call that reads makes no effect it is allowed to make, so it has nothing to record.
- **A failure from a run that attempted no effect**, which is `Remote`, whatever kind the function passed up with `?`. The run attempted no write, not even one that was refused or that a second run would absorb, and made no call that changes something, except one refused before it ran. `bail!` gives it, and a function that refuses before it attempts anything, as `buy` does when the item is sold out, gets a definite failure. A child that changes something counts as having attempted nothing only if exactly one copy of it was sent and that copy was refused before it ran, with `Refused`, `Busy` or another refusal, or every copy sent was refused so. If any copy may have run, the child may have taken effect, and the parent is unknown. The parent claimed its record before it called the child, so its outcome is recorded under that claim, and a claim never returns to empty. What it records is that it attempted nothing, with the answer its copies give. That answer may be sent again when the run ended by passing up a refusal of a child that a caller may send again, such as `Busy` or a full queue, and NoXerve then answers it as `unavailable`, not settled. A later copy of the same call may supersede such an outcome, and only such an outcome, by compare-and-set, with a claim of its own, so that a passing refusal does not fail the request id for good. A definite answer, such as the failure that `bail!` gives when the item is sold out, is never superseded, since every copy must give the same answer (proposed, the owner confirms, and it waits on a model check, `a_retryable_outcome_is_superseded_by_one_copy_at_a_time`). It is sound because such a record holds no effect to lose. The run attempted none, and the copy that supersedes it starts from the same empty state. Copies that race to supersede it meet at the compare-and-set, as copies meet at a claim, so one copy at a time supersedes it. The record stays one record, so superseding adds no state however often it happens, and each time is a copy of the call that arrived, so a record is superseded at most once for each copy sent. NoXerve sends a call at most three times, and a client's resends with the same request id count as copies. If the model check finds it unsound, the rule stays that a recorded definite failure is final, and a caller that wants the effect after one calls again with a new request id, which the table of [what is still on the surface](#still-on-the-surface-and-the-step-that-removes-it) lists.

**Unknown, with step 6.** A run that attempted any effect and then failed ends as unknown, whatever kind the function passed up, because part of it may have happened. That counts attempted effects, not applied ones, so a write that was refused, a sink's refusal of a former holder's write, and a call that changes something whatever it answered all count. So does a run cut short after its claim, and a call whose reply never came. A run cut short by its deadline and one whose home was lost follow one rule, and both are unknown. This keeps "did not take effect" true at the cost of more unknown outcomes, and a function that checks before it writes keeps its refusals definite. Sending the call again under the same key is safe either way, and answers with the recorded outcome.

**What is recorded.** A call that changes something records its answer, its `Remote` failure, its unknown outcome, or that it attempted nothing, under the claim it took before its first effect. Refusals before the run, before any claim, `Refused`, `Busy` and the host's refusal of a change in a call that reads are never recorded, so none of them can cross a record. While another copy of a call is still running, the caller is shown neither a `Refused` or `Busy` from one copy, nor an unknown outcome from a copy that was lost, and waits for the copy that runs.

**Filed wrong today.** A function's failure passes up with the kind its function gave, so four cases were filed wrong. The second and third come as `unavailable` now (built, step 3), and step 6 moves the first.

- A kind that a function that changes something passes up with `?` after a write, such as a child's `NotFound`, reads as definite though the write was made.

- A copy that finds its key's run cut short was answered as `Remote`, though its outcome is unknown. It is `unavailable` now (built).
- A copy that comes after its key's record was collected, the effects machine's `Step::Closed` ("the call this copy belongs to has ended"), was answered as `Remote` too, though the first run may have taken effect. It is `unavailable` now (built). A record written by an earlier release keeps the kind it was written with.
- A full queue's refusal reached a caller over the wire as `unavailable`, which erred the other way, safely. Envelope 11 has the failure kind `refused` (built), so a refusal is definite wherever it is made, as for a full queue or budget, a full share of the resource table (`HostError::failure`), a chain in place too deep, a worker that leaves, and a call with no worker to go to. A call whose root and mark do not fit the link it came on is `invalid`, as every worker would refuse it alike. A refusal that a run met and passed up is `unavailable`, since the run may have changed something before it (built), and a worker admits a call with an effect key before it claims the key, so a refusal at its limit leaves the key unclaimed (built). With the multi-user design a full queue is to become `Busy`, and a full share of the table too. A kept resource whose room is taken back ends with the reason `reclaimed`, and a later use of it fails with `NotFound`, which names that reason.

**Refused at compile time, and by the host.**

| Code | Where | Error |
|---|---|---|
| a `pub` function without `&self` or `&mut self` (`no_receiver`) | compile | `` `hello` takes `&self` first if it reads, or `&mut self` if it changes something `` |
| a receiver written `self: &mut Self`, or `self` by value (`receiver_form`) | compile | `` `charge` takes `&self` if it reads, or `&mut self` if it changes something, written so, since the receiver states the law `` |
| `#[read_only]`, `#[idempotent]`, `#[once]` (`removed_laws`) | compile | `` `#[idempotent]` is gone, since a function that changes something takes `&mut self`; its calls run at most once, and lose the retries and hedges `idempotent` gave, until NoXerve derives an effect key for every change (step 6 of docs/sdk-next.md) ``, and the like for the others |
| a function that reads and calls a function or helper that changes, or writes declared state (`change_from_read`, `change_in_read`, `write_in_read`) | compile | `` a function that takes `&self` reads, and changes nothing, but this changes something `` |
| `#[once(key = ..)]` on a function that reads or on a helper, or naming no parameter (`effect_key`) | compile | `` `#[once(key = ..)]` names the effect key of an exported function that changes something, so `price` would be `pub` and take `&mut self` `` and `` the effect key `id` is not a parameter of `charge` `` |
| `on_all` or a broadcast of a function that changes (`on_all_change`, `broadcast_change`) | compile | `` only a function that reads may be called on every worker `` |
| a hook that takes `&mut self`, or no receiver (`hook_changes`) | compile | `` `start` takes `&self`, since every worker runs a hook, and a change made there would take effect once per worker; ... `` and `` `stop` is a hook, and takes `&self`, since every worker runs it `` |
| the view, or a call, kept past its call (`view_escapes`, `task_escapes`) | compile | borrow errors |
| `self.invoke`, or `self.manage()`'s changes, in a function that takes `&self` (`write_in_read`) | compile | `` a function that takes `&self` reads, and changes nothing, but this changes something `` |
| any change from a call whose law is `read-only`, from code that calls the raw imports past its SDK's types, in any language, or from a service in the manifest form | host | `` read-only: `seen` reads, and a write to declared state changes something ``, as `read-only` at level 2 and `invalid` at level 1, never sent again, and `read-only` from the file system (built, [the host rule](#the-host-rule-a-call-that-reads-changes-nothing)) |

### Laws in the manifest

The SDK writes each function's law into the component, and `cargo noxerve pack` reads it into the package's manifest, where the host and importers read it.

| Rust | Manifest | Protocol |
|---|---|---|
| `&self` | `read-only` | may repeat |
| `&mut self` | `once` | runs at most once today; with the derived key of [Exactly once, in NoXerve](#exactly-once-in-noxerve), may repeat (step 6) |
| `&mut self` with `#[once(key = order)]` | `{ law = "once", effect-key = "order" }` | runs once for each value of `order` while its record is kept, and may repeat (built, until step 6) |

`idempotent` stays in the manifest and the protocol, for other languages and for services that write `[laws]` by hand, and so does `once` with an `effect-key`, which the attribute form also writes until step 6. The host's grade monitor and the pack-time law checks read the manifest's grades, so they keep working unchanged. The generated WIT shows each law in a function's documentation, for readers, and is never read for laws.

### Every name on the view is the service's

Built. The view's primitives, `state`, `invoke` and `manage`, are methods of one trait, `noxerve::View`, which every view has and the attribute brings into scope where the `impl` is, so a function writes `self.state(name)` as before. A function of the service may take any name, those three among them, and so may a function of an interface written in WIT first, such as a shell service's `invoke`, which then moves to the attribute form and keeps its name on the wire. Rust resolves a type's own method before a trait's, so in a service with a function `invoke`, `self.invoke(command)` is the typed call of that function, and the primitive is `View::invoke(self, &callable, args)`. A service that names none of them writes nothing new. A primitive added later is a method of the same trait, so it takes no name from a service that already has it, and the release that adds it breaks no service.

The attribute's own items on the view follow the same rule. Their names begin with `__noxerve_`, and an exported function's body is `__noxerve_fn_<name>`, a prefix that none of the others has, so a function named `view` or `start` meets no generated item. The case `names` (`tests/ui/names`) has an interface written in WIT with the functions `state`, `invoke`, `manage`, `view` and `start`. It compiles, each export runs the Rust function of its name, `self.invoke(..)` is the typed call, and the primitives work through `View`. The case `primitives` (`tests/ui/calls/pass`) calls all three on `self` with no import, and `write_in_read` keeps their grades. A list of taken names, or a primitive that is the view's own method again, fails the case `names`.

The second form, `Guest` by hand with its laws in `[laws]`, has no such collision, since its functions are methods of `Guest`, a trait. Its struct keeps its associated `state`, `holding`, `invoke` and `manage` until that form goes, with step 12.

**Rejected, a mark that binds a Rust function to its WIT name**, such as `#[wit(name = "invoke")] pub fn run(..)`. It keeps the list of names the view takes from the service, and every primitive added later lengthens that list, so a release of the SDK breaks each service that already has a function of the new name until its author renames or marks it. It also gives one function two names, `run` in Rust and `invoke` on the wire, which every caller and reader of the code then maps.

**Rejected, a field for the primitives**, such as `self.nx.state(name)`. No WIT name reaches a field, but every use of a primitive in every service pays for it, and the state fields of step 7 would share the struct's fields with it.

## Exactly once, in NoXerve

Status: planned, steps 2 to 6, and proposed, the owner confirms. Until step 6 a call that changes something runs at most once, NoXerve never sends it again, and a call whose outcome is unknown must not be sent again blindly. A function that names its effect key with `#[once(key = <parameter>)]` keeps today's records, and runs once for each value of that parameter (built).

With step 6, every call that changes something is exactly once by default, and the author names no key.

**What exactly once means here.**

- Copies and retries of one call are one run. A copy sent after a lost worker, a hedge, and a caller or client that sends the call again with the same request id all answer with the first run's outcome.
- A run cut short after its claim, by a lost worker, a lost home or the end of its deadline, stays unknown for its key, and is never run again. Its copies answer as unknown, and a caller that wants the effect checks what happened, in state, and calls with a new request.
- It holds while the call's record is kept, inside the windows below. A late copy whose root its window has passed is unknown, and takes no effect twice. It claims nothing, records nothing, and every absorbed write it attempts is refused.
- `#[start]` only reads, and callable invocations and sessions have no stable root, so a call made through a callable or a session runs at most once.

**The key.** Every call already has a request id that all its attempts and copies share ([protocol.md, section 9.3](protocol.md#93-calls-and-their-routing)).

- A root's key is H(calling account, service, function, request id, salt), so two accounts, or two functions, never share a key. The salt is 128 bits that the rooting start draws at random when it opens. It is a secret the caller keeps and presents with every copy of the root's calls, and the start's register keeps it too, so a key is unguessable, at about 2^127 guesses, even between callers without a credential, who share the empty account. Request ids carry their root's coordinates in clear, and the coordinates alone never yield the salt. A copy whose salt is not its start's is refused as `denied`, and never claims, so nobody who only read a request id can run a call under its root. A retry on another worker checks the salt with the read of the start's register that it makes anyway for the floor before it claims an empty key, so the check adds no message, and a copy that finds its key's record needs no read, since the key holds the salt. A call that reuses a root's id with other arguments is refused as `invalid`, by the argument hash in its record.
- A request id carries the coordinates of the root it began, the client's start and the connection it was first sent on, so a retry on a new connection finds its first root instead of opening another (step 2).
- An edge's id is a pair, the client's start and a sequence that the client draws in order. A client that must survive its own restart keeps the pair and its start's salt with the request, as a web form keeps its submission's, so that a double submit, or a restart that sends the request again, is one call.
- A child's key is H(parent's key ‖ path). The path is taken when the call is created, never when it is sent, and is made of the call's place in its task's sequence, the branch of a `join!`, and the item of a spread. A spread names an item by its encoded bytes and its occurrence among equal items, never by its position, and an iteration over a map whose order is not fixed names each item by its key. The child's record keeps its callee, service and function, and the hash of its arguments, and a copy that reaches the key with another callee or other arguments is refused at once, as `invalid`, and never runs.

**The base rule, claim first.** A call that changes something claims its record before its first effect of any kind, a write, a call to a function that changes, or an attempted write, a refused one included, and writes its outcome to the record at its end. A change costs two writes. A call that reads claims nothing.

**Where a call runs, and where its record lives.** A changing call runs where `by_key` or load places it, as any call does, so `by_key` keeps its meaning for every law. Its record lives at its effect key's home, the replicas placement gives that key (step 5). Copies meet at the record. The claim is a compare-and-set, only the first copy's succeeds, and a later copy waits on that claim, with the existing `effect-wait` and `effect-done` frames, and answers with its outcome. Running every copy at the key's home instead would make `by_key` a dead letter for changes, and would move work away from its data for no gain, since the record already orders the copies.

**Windows and floors** (proposed, the owner confirms). Every window has a floor behind it, and a late copy below the floor is unknown, and takes no effect twice. Each account has its own window in each rooting start, so one account's calls never push another's out. A worker start's window is 1,024 roots (RETAIN) for each account it roots calls for, a client connection's is its last 256 calls on it, and an edge's ids are the account's own window, a quota the account pays for rather than a fixed number. Today a floor lives in the slot whose records it dropped. Step 5 drops the slots, so floors move to the roots. Each pair of an account and a rooting start keeps its floor in one register that only rises, at that start's home, raised before any record whose users it closes is dropped. A key's home reads the floor of a copy's rooting start before it claims an empty key, and before it writes a lazy call's end record. Floors only rise, so a copy of the floor that already closes the root answers at once without a read.

**Starts per account.** Every root belongs to a start that its account's counter numbers. A client's starts and an edge's are drawn from it, and so is a worker's, for each account it roots calls for. The first root a worker start opens for an account draws an account start, and its later roots for that account are numbered inside it. A client or a worker reserves a block of start numbers from the counter at once, so a start costs no compare-and-set at the account's counter. A number counts only once its first root is drawn, so numbers reserved and never used hold nothing and count against no quota. A start's register exists from its first root until the start closes, and a copy whose start has no register is closed, since no copy of a root is sent before its register is written, so a closed start keeps nothing. The counter only rises, and each account also has one start floor, which closes every start of its below it at once.

A start closes on an event, never by a timer.

- A worker's start for an account closes once the worker has no open root for that account, and at the latest when the worker start is over. The worker is the caller of the roots it opens, and sends a call again only while its root is open, so no answer is lost.
- A client's start closes with the client's next start, when its account's start floor passes it, or once the client has no open connection and no open root. A client that reconnects with the same start after that finds its old roots closed, and they answer as closed, a settled answer that is never sent again. A client that must survive a lost connection keeps its start's salt, the start and the sequence with the request, as an edge does.
- A start of a caller without a credential closes with its connection. Such callers share the empty account, so none of them can resume another's start, and none keeps one open past its connection.
- An edge's start closes only by its own register or its account's start floor, never by a timer or by a later start of the worker that took its request, since it is no worker's incarnation ([the amendment to R8](foundations.md#amendment-for-exactly-once-by-default), an owner decision).

**What bounds the starts.** An open worker start for an account holds at least one of that account's open roots, so an account has at most R of them, its quota of open roots, whatever the number of workers. Client and edge starts are the ones an account opens on purpose, and an account has at most S of them open, each client start counted against that quota. A new start that finds the account full closes its oldest client start that has no open root, and its copies answer as closed, definitely. If every client start of the account has an open root, the new start is refused with `Busy` before its first root, which is definite, so no start that may still be running is closed. An edge's start is never closed this way. No account needs S to grow with the number of workers, its own service's account included, since its workers' starts count against R.

**Laziness, an optimization.** A call may write one record at its end, instead of claiming first and finishing, only when every effect it makes is an absorbed write. An absorbed write is named without depending on order, by its target, its value's bytes and its occurrence among equal writes, and its value is fixed by the call's arguments and path before anything that may differ between runs was read. Blob puts, joins into a lattice that only grows, and counter adds and log appends that carry an op id can be absorbed writes.

**The op id**, the one definition. An op id is the root's start and sequence, in clear, and H(effect key ‖ path), 32 bytes in all. A write carries its value's hash beside its op id, never inside it, so that a second write under the same op id with another value is refused as a divergence, never absorbed in silence. A call to a function that changes is never absorbed, and neither is a last-writer put, a linearizable write, a compare-and-set, a hold operation, a callable's invocation or an effect outside NoXerve.

- **Who decides.** NoXerve, at run time, since it sees every import. A call starts lazy, and claims before its first effect that is not absorbed, where a write made after any read that may differ between runs is not absorbed. A call that ends without such an effect writes one record at its end. Two copies that race up to the claim have made only absorbed writes, which take effect once, and the claim lets only one of them on. The pack-time checks (step 8) only tell the author ahead which functions stay lazy.
- **The end record** is a compare-and-set too. A copy that loses it answers with the winner's answer, never its own.
- **A copy below its root's floor absorbs nothing** (proposed, the owner confirms). A lazy copy writes before it reaches any record, so the floor is checked where it writes. An absorbing target keeps, for each account that writes to it and each of that account's open starts, the floor it folded, which counts as one of the account's P op ids until its start closes, and refuses an op whose root, read in clear from its op id, is at or below that floor, or whose start is below the account's start floor. The alternative, a read of the root's floor before a lazy call's first absorbed write, costs a round trip to the start's home for every lazy call and gives up what laziness saves. Root coordinates in clear cost 16 bytes more for each op id a target keeps and one comparison per write, with no message added, so they are the choice (`a_lazy_copy_below_its_floor_absorbs_nothing`, planned with step 6). The end record's compare-and-set reads the floor as a claim does, so such a copy also records nothing.

**What counts as an effect, and what may differ between runs.** Every import is one of three things.

- **Effects**, which only a function that changes may make. These are `state` writes, writes through `wasi:filesystem` to the worker's storage spaces, `hold` acquire, try-acquire, release and handover, calls of functions that change, every invocation of a callable minted in a call that changes, `dynamic` calls of functions that change and `manage`'s `start`, `stop`, `apply` and `rollback` in kernel mode, and any effect outside NoXerve.
- **Reads that may differ between runs**, which a lazy call may not let into a write's value. These are `state` reads and watches, the results of calls and gathers and of callable invocations, `group` (`me`, the view and its peers), `hold` reads (`held`, `confirm`, `voters`), `wasi:random` in all its forms, reads through `wasi:filesystem`, the environment, stdin and the terminal through `wasi:cli`, which pollable is ready through `wasi:io/poll`, and `dynamic` calls of functions that read and `manage`'s `status` and `logs`.
- **Neither**, which repeat harmlessly. These are logging, and stdout and stderr.

`wasi:clocks` is refused at pack time (step 8), and step 8 also links insecure randomness to the call's pedigree, so step 6 waits on step 8.

**Why the record cannot be avoided.** A run that changes something may depend on what it reads, and two runs may answer differently. Once a caller can see an answer, every copy must give the same one, so the answer has to be fixed where every copy finds it, and that is a record. A call that reads changes nothing, so any answer it gives is one a run could give, and it needs none.

**What a record keeps.** Its argument hash, its callee for a child, its users, its claim, and its outcome. A recorded answer is at most 64 KiB (proposed). A run whose answer is larger delivers it to the copy that ran, and records that it ran and that its answer was not kept. Later copies answer as unknown, so nothing claims that its effects did not happen, and a function with a large result keeps it in state and answers with its key.

**What it costs.** A change claimed first costs two writes, the claim and the outcome, and waits on the claim's quorum compare-and-set round before its first effect. A lazy change costs one write at its end and waits on nothing before it. A call that reads costs neither. Today a record write costs about 46 frames and 16 KB at 1,000 workers against 2 frames for a call by key ([R8](foundations.md#r8-effect-keys)), because each write rewrites a whole slot and a function's records share 1,024 slots. Step 5 moves records to the key's home, one register key per effect key, which removes the contention of a hot function's shared slots and makes each write's cost constant, and it measures both before step 6 writes a record for every change. Records are collected by the floors, by counted roots, never by time. No timer is added.

**Who pays** (proposed, the owner confirms). A root, its records, its children's records and its op ids are charged to the calling account, the root's, whichever service keeps them. Each account has four quotas, of open roots R (the edge's window among them), of records Q, of record bytes B, and of op ids kept P, and a quota S of open client and edge starts. A root, a claim or an absorbed write that would pass one is refused before its effect, with `Refused`, which is definite. Every root belongs to one of the account's open starts, at most S of them a client's or an edge's and at most R a worker's, so the windows and floors are the account's, whatever the number of workers. An account therefore keeps at most B bytes of records, P entries of at most 40 bytes at targets, one register of 32 bytes for each of its open starts, its floor of 16 bytes and its salt of 16, and its start floor of 16 bytes. An entry is a 32-byte op id with a 64-bit hash of its value or an amount, or a folded floor. That is at most B + 40·P + 32·(S + R) + 16 bytes. Neither the number of nodes nor the number of workers enters, at 3 nodes as at 3,000. With R = 10,000, P = 10,000, S = 16 and B = 64 MiB, one account keeps at most about 64.7 MiB, and a counter that 100 such accounts add to once per call holds at most 100 × 10,000 × 40 bytes, 40 MB. A counter folds an add into its base sum once the add's root is past its window's floor, a linearizable value keeps the op id of each write inside the same windows, and a log keeps its op ids with its entries until the floors pass them. Step 5 counts all of it.

**Acting once on a weak trigger.** A decider that must act once on a fact it read from merged state, wherever and however often it reads it, has no call tree in common with the other deciders. That waits on objects (step 12). The deciders call the object for the fact's key, and its one live copy acts once.

**Calls in place.** With step 6, a changing call that placement gives its caller's own worker runs there in place, and claims and records as any other call does.

### Replay of a run cut short, an option

Status: an option, not the base rule. It waits on a model check, and the owner chooses between it and the base rule before step 6.

The base rule leaves a run cut short after its claim unknown. A replay would run it again instead, and answer from the children's records where the first run had reached. That is only sound with all of the following, each a cost the base rule does not pay.

- **A claim epoch.** A takeover raises the claim's epoch by compare-and-set, and every child call and write of the run carries it, so that the first run, if it is still alive somewhere, is refused at its next effect, with a failure case that fenced state adds.
- **Children checked.** A child is keyed by H(parent ‖ path), and its record keeps its callee and its argument hash, so that a replay that reaches a path with another callee or other arguments stops there, unknown, before it runs anything new.
- **Failures recorded.** A compare-and-set that failed and a write that was refused are recorded under their op ids, so that the replay sees the same failure the first run saw.
- **Reads recorded.** Every read that may differ between runs is recorded, so that the replay sees what the first run read, which costs a write for every such read.

The base rule needs none of these, and its authors need not know that their code may run twice. The option would let a long call that was cut short finish without its caller, at the price of recording reads and of authors whose code must take the same path when run again.

## Calls

A call to another worker reads like a method call, and NoXerve chooses the worker.

```rust
let quote = self.price(&item).await?;                        // any worker, by load
let left = self.left(&event).by_key(&event).await?;           // the worker for the key
let top: Max<u64> = self.count(&q).on_all().all().await?;     // every worker
let total: Sum<u64> = items.spread(|i| self.f(i).by_key(i)).all().await?;
let (a, b) = noxerve::join!(self.f(x), self.g(y)).await?;
let n = self.billing.charge(order).await?;                   // another service (planned, step 13)
```

- **The callee's law decides repetition.** There is no retry count or hedge delay, and a second copy goes out after a counted number of the caller's later calls, never after a time.
- **`by_key` is a hint.** It keeps related work on one worker, and costs a forward if two workers disagree on the view. Correctness never rests on it.
- **`on_all` asks every worker, and only of a function that reads.** A worker keeps nothing of its own (rule S1), so a change made on every worker would take effect once per worker, a number that placement decides.
- **A gather's parts arrive in any order**, so `all()` needs a commutative combiner, chosen by the result's type. `.in_order()` fixes the order of the items, where any monoid does, and `FloatSum` adds floats in it.
- **Deadlines come from the edge.** A call ends by its parent's remaining deadline, or sooner with `.within(d)`, never later. A call made in `start`, which runs for no call, needs `.within(d)` (`start_call_without_within`).
- **Dropping a call cancels it**, and an error in a spread or a join cancels the rest. There is no `spawn`.
- **A call that comes back** to a worker waiting in the same call tree is refused at once with `Error::Cycle` and the path. A call that routes to the caller's own worker runs there in place.

The forms that wait on NoXerve stay out of the SDK until they work, rather than fail at run time. They are shares for gathers, scopes at a cluster's radius, reply streams and one-way notices.

## State: the type decides

Status: planned, step 7. Today a function opens declared state with `self.state(name)`, which only a function that takes `&mut self` may write (built), and the manifest's `[state]` table gives its kind.

A state field's type says what it is, so no attribute is needed. Only monotone state is free of coordination, and a value's type already says whether it is monotone.

| Field type | Kind | Writes | Rung |
|---|---|---|---|
| `Keyed<K, V>` with a plain `V` | exact (linearizable) | `put`, `modify`, `compare_and_set` | 3 |
| `Register<V>` | one exact value | the same, without a key | 3 |
| `Keyed<K, Counter>` | merges, as a counter | `add` | 2 |
| `Keyed<K, Set<T>>`, `Keyed<K, Max<T>>`, `Keyed<K, L>` with `L: Lattice` | merges, by the lattice's join | `merge` | 2 |
| `Keyed<K, Latest<V>>` | merges, the last writer winning | `put`, `remove` | 2 |
| `Log<E>` | merges, a set of appends in each writer's order | `append` | 2 |
| `Blobs` | merges, bytes addressed by their hash | `put` | 2 |
| `Objects<K, O>` | one live copy per key ([Objects](#objects-one-live-copy-per-key)) | the object's methods | 3 |
| `Service<I>` | an imported service | its functions, as calls | none |

The rungs are those of the [coordination ladder](zero-center.md#the-coordination-ladder). A field of any other type does not compile (`undeclared_field`), and neither does a cell, a lock or an atomic (`interior_field`), because a worker runs several calls at once, each as if the others ran on other workers. A worker keeps nothing of its own (rule S1).

Every write needs a view of grade `Changes`, as `self.state(name)` already does, so writes exist only in a function that takes `&mut self`. Reads exist on every view, and `watch(prefix, cursor)` follows the changes of any kind, with a cursor that never goes back ([replication.md](replication.md#watching-state)).

**The refusals that stay.**

- Merge state has no read-modify-write method, because a merge loses one of two concurrent read-modify-writes (rule S2). `modify` and `compare_and_set` exist only on exact state.
- `compare_and_set` takes the exact read itself, a `Versioned`, which it spends, so a value computed from a merge read cannot stand in for it and one read cannot feed two writes.
- A value of the wrong type does not compile, and the host checks it for other languages.

The manifest's `[state]` table keeps its form for other languages, with `consistency = "merge" | "linearizable"` and the merge kind. The SDK writes it from the field types.

## Objects: one live copy per key

Status: planned, step 12, and proposed, the owner confirms.

**Situation.** Each key has a value that calls change one after another, and the value is cheaper to keep live than to read and write whole on every call, such as a session with its variables, a shopping cart, a document being edited or a game's table. Logic that needs a single owner is one object with the key `()`.

```rust
#[noxerve::service]
struct Shop {
    carts: Objects<String, Cart>,
}

#[derive(Default, noxerve::Record)]
struct Cart {
    items: Vec<String>,
}

#[noxerve::object]
impl Cart {
    pub fn add(&mut self, item: String) -> u32 {
        self.items.push(item);
        self.items.len() as u32
    }

    pub fn items(&self) -> Vec<String> {
        self.items.clone()
    }
}

// In a function of `Shop` that takes `&mut self`:
let n = self.carts.at(&client).add(item).await?;
```

The surface of this paragraph is decided for every object, with or without a lookback. Inside an object's method, a call that changes another object returns nothing. It leaves as a consequence once the method's revision is saved ([as-of.md](as-of.md#2-order-at-each-object)), so the call above, which returns `n`, is a service function's, and the same call in a method is written `this.carts.at(&client).add(item);` and gives no count. A method reads only its own object and state whose key is known before it runs, an object whose handle its call passes or a key fixed in its code.

Here `&mut self` is literal, since the method changes the live copy. NoXerve keeps one live copy per key under a hold per key that it assigns, routes the key's calls to the holder, saves the copy, fenced by that hold, before any reply leaves, and loads it on the next holder when a worker goes. A changing method runs exactly once per call with step 6, as any changing function does. A method that needs the service's state or calls takes `this: &Shop` after `self`. Inside the method, whatever kind of state it reaches through `this`, a read is fetched when the call is admitted and saved with the call, and a change or a call leaves in the object's outbox once the method's revision is saved, so the method never waits on a quorum and a replay reads what the first run read.

**Fences only at the edge of NoXerve.** Inside NoXerve, the hold and its fence are NoXerve's. An object that acts on something outside NoXerve, such as a device that allows one client, asks for `self.fence()`, which gives the epoch, its certificate and the call's effect id for that one effect, so that the sink refuses a former owner's late effect and takes each effect once. That is the only place a fence is unavoidable, and the only place an author sees one.

**Until objects land.** Objects wait on holds per key in NoXerve. Until then the hold API is out of the prelude and the author docs, in `noxerve::interim`, a module that goes away once objects exist, for the services that write `[laws]` by hand and use holds today, as `examples/hello` does with `Hello::holding("turn", None)`. A service whose laws are in its code has no holds.

## Combiners

Gathers combine by the result's type, and the type carries its laws.

- `Max`, `Min`, `Sum` over integers, `SetUnion`, `MapUnion` and tuples of these hold their laws by construction.
- `#[noxerve::laws(associative, commutative, identity = .., tested_by = gen)]` declares a combiner of the service's own, with the test of each law. A declaration without `tested_by` does not compile, and a law trait implemented by hand does not either.
- Floats add only in a fixed order, `.in_order().all::<FloatSum>()`, so every run gives the same bits.

## What NoXerve keeps

These leave the author's surface. Each still exists, inside NoXerve or in a module for system services.

| Concept | Where it goes |
|---|---|
| `idempotent`, keyed and unkeyed `once` | the manifest and the protocol, for other languages and `[laws]` written by hand |
| effect keys, `EffectKey`, `self.key(..)`, `from_fact` | derived by NoXerve from the call tree; deciders that must act once on the same fact call the object for its key; `#[once(key = ..)]` until step 6 |
| holds, tokens, `on_held`, `on_lost`, fenced tables | inside objects; `noxerve::interim` until objects land |
| grades, `MayChange`, `CallableFrom` | types that only error messages show |
| scopes, shares, sites, rungs | placement and the declarations |
| retries, hedges, deadlines | the callee's law, and the edge |
| `#[memory]` fields | gone, since a worker keeps nothing of its own (rule S1), and a cache stays inside a function |
| kernel mode, `Value`, `Payload` | `noxerve::kernel`, for system services only, never in the author docs |

### The mixing rules that remain

Most of the [mixing rules](foundations.md#mixing-rungs) leave the author's view. Types carry M1 and M9, derived keys carry M4 and M5, objects carry M7, and NoXerve carries M3 and M8. Four rules stay visible, because each guards a theorem the types cannot hide.

| Rule | Why it stays |
|---|---|
| A function that reads cannot change, or call a change. | Repeating a read is free and repeating a change is not. |
| `on_all`, broadcasts and hooks only read. | A change made once per worker would depend on placement (principle 1). |
| No read-modify-write on merge state; compare-and-set spends an exact read. | A merge loses one of two concurrent updates (M2, rule S2). |
| A gather combines only by a commutative combiner, or in order. | Its parts arrive in any order (M6). |

## The interface is written once

A service's own interface is written from its `impl`. `NOXERVE_WIT=write cargo build` writes `wit/<name>.wit` from the `pub` functions and their documentation, and every build refuses a checked-in WIT that differs (`stale_wit`). An interface that several services share is written in WIT first, and `#[noxerve::service(wit = "example:kv/kv@1.0.0")]` checks the `impl` against it (`wit_mismatch`). Each Rust form reaches other languages through what carries it for every language, the WIT for functions and types, the package manifest for laws and state, and the call frame for deadlines.

## Workers in Rust code, and the edge

A program that embeds NoXerve serves the same struct and `impl` with `Worker::builder(..).serve::<S>()`, and keeps only its own concerns, such as listening, joining, admission and shutdown. At the edge, `worker.client::<S>()` gives the same typed stubs. A client is not inside a call, so its calls need a deadline, `client.deadline(d)`. Each call carries a request id that the client draws and reuses on its own retries, on any connection. An edge that must survive its own restart draws the id when it shows the request and keeps it with the request, as `shop.buy(item).with_id(form.request_id)`, so that a restart of the client or a double submit is one call (planned, steps 2 and 14).

## Law checks at pack time

Status: partly built, step 8. The checks of functions and combiners, the refusal and the escape are built; the `laws` export, the refusal of `wasi:clocks` and randomness linked to the call's pedigree are planned.

`cargo noxerve pack` runs the packed component against the laws its manifest declares, for every language, and refuses to pack a component that breaks one. The refusal names the law, the function or combiner, the seed and the inputs, and shows what each side gave. It also refuses to pack when a declared law cannot be checked, naming each function or combiner and why, unless `[unchecked]` gives the reason it holds. Nothing is written until every check passes.

**What is checked.** Two outcomes are the same only bit for bit. A float equals only a float of the same bits, so `-0.0` differs from `0.0`. A callable is the same as a callable of the same name, the worker that owns it and its id there. Callables of different names may still do the same, which the check cannot tell, so such outcomes leave the function unchecked. A definite failure is an outcome too, the same as another of its kind and text.

| Declared | Check |
|---|---|
| `read-only` | On one state, `f(x)` runs twice, and both runs give the same result. The host rule already keeps the state as it was. |
| `idempotent` | `f(x)` runs once, then again. Both runs give the same result, and leave the same state. The state compared is every entry of every declared `map`; every declared `register` at every key the check can name, the keys of the maps and every text and byte string drawn as an argument, since a register lists no keys; every file, directory and link of the storage spaces, read through the host's own file-space layer; and what every `read-only` function of the service answers to its probe inputs. A component changes state through the host in maps and registers alone, which are all a store opens, and in its storage spaces, so that is all the state there is. When the host serves another kind to components, the check reads it too. |
| `once`, with or without an effect key | Never run. Nothing licenses running it twice, so there is nothing to compare, and its effects are its own. |
| combiner, `associative` | (a ⊕ b) ⊕ c is a ⊕ (b ⊕ c) |
| combiner, `commutative` | a ⊕ b is b ⊕ a |
| combiner, `idempotent` | a ⊕ a is a |

A combiner is declared in `[combiners.<name>]` of the manifest ([packages.md](packages.md#combiners)). It names an exported function, whose law is `read-only`, that takes two values of one type and gives one of that type, and the laws it keeps. A merge is a combiner with all three. A combiner that declares neither `associative` nor `commutative` is combined in a fixed order, by key or by worker rank, so every run gives the same bits, and one that declares no laws has nothing to check, which the report says. The shape of a combiner is checked before `[unchecked]` is read, so the escape never hides a combiner that takes or gives the wrong type.

**Floats.** A combiner whose values hold floats and that declares an order law is checked on floats of every class, and its sides must agree bit for bit. Three draws of four are fractions whose sums round, such as 0.1 and 0.7, and the fourth is one of the other classes, zeros of both signs, units, the largest magnitudes, the smallest subnormal, the infinities and NaN, which absorb what they meet and so would hide rounding if drawn as often. A sum of floats therefore fails associativity, and the refusal says to declare no order laws, so that NoXerve combines it in a fixed order, or to declare it `nondeterministic`. A `nondeterministic` combiner says that its results may differ in their bits with the order of its parts, which the package records. It must hold floats and declare an order law, or it is refused. Its laws are then checked on small integers, where the arithmetic of floats is exact, and on the zeros of both signs, the infinities and NaN, which a host gives back in one canonical form. A sum still keeps its laws there, and a combiner whose result depends on the order of its parts in other ways, as a maximum that picks the first of two equal zeros does, is still caught.

**Inputs.** Every input is a draw from the check's seed, the BLAKE3 hash of the component, so one component gives the same inputs on every machine and in every run, and a refusal can be run again. Each draw is a function of the seed, the function or combiner it is for and its index, so the inputs of one function do not move when another is added. Nothing reads a clock or the system's randomness, and the walk below counts rounds, never time. Values follow the WIT types from small domains, integers from −2 to 3, texts of up to two letters, lists and maps of up to two items, so inputs meet each other and a run lands on the keys the runs before it wrote. A function that takes a handle, a callable or a stream cannot be checked, since no value of those exists before a call, and neither can a resource's function, since a resource is made by its constructor, which is `once`. Each needs an `[unchecked]` entry.

**The walk.** The functions are checked in 8 rounds. In each round every `read-only` function, then every `idempotent` one, in the order of their keys, takes the round's input. The runs of the `idempotent` functions move the state that later rounds start from. Each `read-only` function also has 3 probe inputs, drawn once, which observe the state after each run of an `idempotent` one. When two states differ only in a read, the read runs again on one state, and a read that answers two ways is refused as the `read-only` function at fault. Each combiner is checked on 128 triples, so that a sum of floats, which breaks associativity on about one triple in five, passes with a probability near 10⁻¹².

**Running the component alone.** The packed component runs as a group of one worker, with NoXerve linked in, hosted in wasmtime from the package's manifest by the same `Host` a node runs it with. Its declared state is that worker's own, in memory, calls the component makes to its own service go through that worker's call path, and calls to other workers or services find none. A kernel-mode service is granted kernel mode over a deployment of no other service. The worker listens on a loopback address only and admits no peer, and the component has no sockets. The check holds no decision of the runtime. It draws inputs, calls the component through `Worker::call`, reads the declared state through the worker's `Store` and the storage spaces through the host's file-space layer, and compares. Whether a failure is definite is NoXerve's own rule, `Failure::is_retryable`. A definite failure, `denied` among them, is an outcome and is compared. A failure that another try might not give, `unavailable` or `timeout`, as from a call that waits for other workers or holds with several voters, or that never ends, is no breach of a law, but the worker may still be busy with it, so the walk stops there. Packing is then refused, naming that function and every one the walk had not finished, unless `[unchecked]` leaves them out. The worker's `lifecycle.start` has the deadline of a call to end in, or packing is refused naming it. A call that never ends keeps its worker from shutting down, since a level-1 component only yields at each tick of the engine's epoch and nothing stops it inside a call, so the check leaves that worker, as it leaves one whose start did not end, and refuses, and the worker ends with the process. Stopping such a call is a gap of the host.

**Bounds and cost.** With F₁ functions that read, F₂ idempotent ones and C combiners, the walk makes at most 8 · (2F₁ + 2F₂(1 + 3F₁)) calls, and 3F₁ more when it looks for a read at fault before a refusal, and each combiner at most 128 · 7, so the worst case is 8 · (2F₁ + 2F₂(1 + 3F₁)) + 3F₁ + 896C calls. Each observation also reads the declared maps, the registers at the keys the check names, and the storage spaces, each bounded by the state the service holds and the spaces' declared sizes. Each call is bounded as every call is, by its deadline and its worker's memory limit, and adds no limit of its own. A function that cannot run costs one call before it leaves the walk. Inputs are of bounded size, since WIT types do not nest without end and every list is short. The report prints the seed and the number of calls.

**The escape.** `[unchecked]` is the one escape. It takes a function, keyed as `[laws]` keys it, or a combiner, as `combiners.<name>`, with the written reason for leaving its laws unchecked. The packer skips that check and prints the reason, and since the entry is part of the packed manifest, `cargo noxerve inspect` and every host see which declared laws were not checked and why. An entry without a reason, one that names nothing the component exports or declares, and one that names a `once` function, which nothing checks, are refused.

**Planned.** Each combiner declared with `#[noxerve::laws]`, and each lattice a field's type names, is compiled into the `noxerve:platform/laws` export with its generator, and the packer checks it with the checks above. Until then a combiner is checked through the exported function `[combiners]` names, which a service in the manifest form declares by hand. A component that imports `wasi:clocks` is refused, insecure randomness is linked to draws by the call's pedigree, and secure randomness only by declaration. The `idempotent` check gains a write of another function between the two runs, f ∘ g ∘ f = g ∘ f.

## The WIT and the host

Status: planned, steps 9 to 11.

The platform package becomes `noxerve:platform@0.2.0`, linked beside 0.1 for one release. `types.error` loses `timeout` and gains `refused`, `cancelled`, `cycle` and `read-only`, and `duration` goes. `peer` becomes `call`, whose target is a key, any worker or all, and which has no `-within` forms and no attempt number. `group.peers` leaves the user world. `state` gains tags on reads, `compare-and-set`, fenced writes, `log` and `blobs`. A new `laws` export holds `combine`, `empty`, `merge` and `sample`. `the_user_world_names_no_worker` and `the_user_world_takes_no_duration` check the user world.

The host carries each running call's deadline into everything the component does, runs a component's calls and waits concurrently, keeps each call's path for the cycle refusal, refuses imports a call's law does not allow (the grade monitor, of which [the host rule](#the-host-rule-a-call-that-reads-changes-nothing) for calls that read is built), and repeats a call only as its callee's law allows.

### Many calls at once in one worker

**Rule.** A worker may run several calls of its exports at once. Each call sees the service as if every other call ran on another worker of the same group. Nothing a call does in place is visible to another call except through NoXerve, under the callee's law.

The SDK makes the rule hold by construction:

1. A service struct has only declared fields, which are handles to NoXerve state. No field lets one call change something for another. The macro refuses a field whose type is a cell, a lock or an atomic (`interior_field`). It sees only the names of types, so an alias or a wrapper goes unseen.
2. Every call gets a view of its own, whichever receiver its function takes, and the generated code holds no lock over a call, so one call that waits does not stop another.
3. Each state operation is one NoXerve operation under the law. It already has to be correct when another worker runs the same function at the same time, so two calls in one instance add no new interleaving.
4. A chain of calls in place carries its path, the functions still waiting on it in this worker, and a call that would come back to one of them is refused at once with `cycle` and that path. A chain in place is at most 16 calls deep, and a deeper call is refused with `refused`. A callable's invocation is a step of the chain as a call is, named `callables.invoke:<local-id>` on the path, so a chain through callables comes back or goes deep under the same rules (`an_invocation_that_comes_back_to_its_chain_is_a_cycle`, `a_chain_through_invocations_deeper_than_its_bound_is_refused`). Cycles across workers (A → B → A) are not refused yet, since the path does not travel in the call frame. Every wait in such a cycle gives up its worker, calls and invocations alike, so it costs only the waits of its own calls, and it runs until a worker's budget or the deadline of its root ends it. They will be refused once the path travels in the frame, with the calls machine.
5. Rust statics, `thread_local!` and interior mutability reached through them are outside the model. They act as a cache that each worker, and each call, may see in a different state.

**How the host runs it.** Each worker serves its jobs in one loop on its store. Each call and each callable invocation is a task of the component model. A task that waits on an import that gives up the store, such as `call.call`, `call.invoke` or `gather.next`, leaves the instance to the other tasks. Level 2's `callables.invoke` is async too, so a callable may wait on what it calls, and a callable that calls back into a worker whose call waits on it runs there as another task, under the law it was minted with (`a_callable_that_calls_back_into_its_invoker_runs_while_its_invoker_waits`). The component model does not tell an import which call it runs for. So the task-group hook tells the host which group of tasks runs, and the host keeps each group's caller, pedigree, deadline, path and attempts. The calls a task makes inherit these. Exports and imports that hold the store keep running one at a time. These are the synchronous exports, and the 0.1 `peer` interface and `callable.call`, which wait while they hold the store. A synchronous export cannot wait on an async import at all, so level 2's `lifecycle.start` is async, and runs in the same loop as the calls it makes. Calls to the worker wait until it ends, except those of its own call tree. `lifecycle.stop` and the hooks of holds stay synchronous, so they cannot make calls: a call from one of them traps.

**In place.** Routing counts the caller's own worker among the group's workers. A call that it sends there runs in place, as a task of the same instance:

- a call to a function that reads, or to a function whose manifest law is `once` without an effect key, runs as it would on any worker;
- a call to a `once` function with an effect key runs through its effect record, which is written and checked exactly as for a remote callee, so the key still runs once (`a_keyed_call_to_its_own_worker_runs_through_its_record`). Once NoXerve keys every call that changes ([Exactly once, in NoXerve](#exactly-once-in-noxerve)), every such call runs in place this way.

A gather of every worker (`add-all`) includes this worker, which runs its own call in place.

**The limit.** A worker runs at most 64 calls at once, the task slots. Its links never stop reading. A call over the limit waits, admitted and unstarted, in a queue of at most 64 calls. It counts as load where it was sent from, and it ends by its own deadline. Two kinds of call take no slot:

- a call whose call tree already runs a task on this worker, so that a chain that comes back to its worker (A.f → B.g → A.h) never waits on itself;
- a call the worker makes to itself in place, which belongs to the tree of the call that made it.

One instance runs one task at a time, so the slots bound how many calls wait inside it and what they keep in its memory, not how many run in parallel. 64 is a first choice, to be measured.

**The budget.** Slots bound the calls that arrive. A worker also has one budget, 1024 calls, that counts every call it runs and every call it has made and still waits on. A call it runs in place counts twice, once as made and once as run. A call made past the budget, a `gather.add` among them, is refused at once, so a sync loop of adds or a gather that calls itself ends refused while the worker's memory stays bounded (`a_loop_of_adds_is_refused_past_the_budget`, `a_gather_of_itself_ends_refused_and_stays_bounded`).

When the queue is full, or when the budget is spent, a new call is refused at once with `refused`, which says why, such as `refused("worker at its limit")`. With the multi-user design, a full queue is to answer `busy` instead. Both are definite and safe to send again. On the wire, the refusal is a failure of the kind `refused` (protocol.md, section 9.1), so a component sees a refusal from another worker as `refused` too, as one on its own worker. Level 1's `error` has no such case, and gets `unavailable("refused: …")`. Each refusal is counted, and none is dropped silently. The call never started, so routing treats the refusal as load, and the caller's NoXerve sends the call to another worker, whatever the callee's law, since nothing of it ran. The refused attempt counts as none of the three, and its worker is not tried again, so the view bounds how far the call goes. The call fails with `refused` only if no attempt of it may have run; after an attempt with an unknown outcome, it fails with that outcome. Credit frames, which would let a caller see a worker's free slots before it sends, are left to a later wire step.

**Known limits.**

- NoXerve cannot stop one guest task that is running. When a call's deadline passes or its caller goes away, the host answers its caller at once and cancels the call. The task's waits on the host, `call.call` and `gather.next`, then end with `cancelled`, but the code between two waits runs on to the next wait, and the call keeps its slot until its task ends. A cancelled gather answers each of its calls still out with `cancelled`, so that `none` still means that every call answered, and refuses a later `add` with `cancelled` (`a_cancelled_gather_answers_each_call_cancelled_and_sends_no_more`).
- **The CPU bound.** A guest runs one task at a time, so a task that never waits blocks every task of its instance, and the host cannot end one task. So the bound is a count of the engine's epoch ticks: a task that runs on past its own call's deadline, for 10 ticks after that deadline passed, or for 10 ticks after its worker was told to stop, ends its instance. Its waits on the host end at once from then on, so a task that reaches one ends there first. A caller that goes away cancels its call, whose waits end, but counts no tick: the call's own deadline still bounds it, so that one caller that leaves, or a gather that drops a call it no longer needs, never ends the instance for every other caller (`a_caller_that_goes_away_ends_no_instance`). Ending the instance ends every call on it. Their callers hear `unavailable`, and may send again as their laws allow. The worker stays in its group: an instance holds nothing that the group needs (rule S1), so the worker drops it, makes a new one of the same component in its place and runs `lifecycle.start` again, which must therefore be safe to run again. It keeps its membership, its holds, its state and the calls queued for it, which the new instance answers (`a_call_that_never_waits_ends_its_instance_once_its_deadline_passes`); it tells the new instance through `holds` of each assigned hold it holds, once. The ids of the callables an instance hands out name it, so a handle to one of an instance that ended gets `not-found`, and its release frees nothing of the new instance. The id a component chooses for a callable is below 2^40, and a larger one traps; the bits above it number the instance, so a worker makes at most 2^24 instances, and leaves its group rather than make one more; session numbers go on from the old instance's (`a_callable_of_an_instance_that_ended_reaches_nothing_of_the_next`). Each fault renews the instance, however many come, and the worker never leaves its group for them (`a_stuck_call_renews_the_instance_and_the_worker_keeps_its_place`): the fault comes from the service's own code, which every worker runs, so leaving would fix nothing, and would let any caller take workers out with a few calls aimed by key. So the trigger is plain: a task that runs on past its own call's deadline. Each fault ends every call in flight on that worker, so a caller that can reach a function that spins without waiting can keep a worker renewing. The fix for that is in the service's code, which must wait or yield within its deadline; the `Fault` event names the function, its caller and its deadline, so that the program sees which function did it. Only a new instance that cannot be made, or whose `start` fails or traps, takes the worker out of its group; then the calls queued for it end with `unavailable`, and its holds go to the workers that stay. A `start` that runs again has no deadline, so one that runs on without waiting ends only when the worker is told to stop; meanwhile the calls routed to the worker end by their deadlines. A `start` that can fail for a passing reason, such as a call that fails, lets a fault at that moment take the worker out, so `start` should not depend on calls that can fail. The bound is level 2's: a component of level 1 keeps its rules, and its tasks only yield at each tick. The renewal is not: a component of level 1 whose instance traps, as one that panics does, also gets a new instance and `start` again, where before it stayed broken and its worker left its group. That is a deliberate change of level 1's behaviour, and level 1's `lifecycle.start` says it may run again.
- A shutdown ends `lifecycle.start`, the hooks of holds and `lifecycle.stop` by the same bound: once the worker is told to stop, their waits end, and one that reaches none ends the instance within the same count of ticks (`a_start_that_never_waits_ends_when_the_worker_is_told_to_stop`). A `start` that never waits, and is never stopped, keeps only its own worker from serving. It harms no other worker, and is left so.
- A chain of calls between workers (A → B → A) ends by a worker's budget or by the deadline, whichever comes first, since the path does not cross workers yet. With a budget of 1024 calls, the deadline may come first. The test gives each worker a budget of 32, so that the chain always ends refused within a few hops (`a_gather_of_itself_ends_refused_and_stays_bounded`). Once the call path crosses workers, such a chain is refused as a cycle at its second hop.
- The budget is one count for the whole worker, not one for each call tree. One tree that spends it all, as a chain or a loop of adds does, leaves none for the others, whose calls are refused until it gives some back.
- There is no cancel frame on the wire yet. Dropping a call to another worker stops only the waiting for it; the callee runs the call to its end.

## What does not compile, pack or run

Every refusal is a test. Compile cases are `trybuild` cases in `crates/noxerve-sdk/tests/ui`, pack cases are tests of `cargo-noxerve`, and host cases are tests of NoXerve.

| Test | Code | Where |
|---|---|---|
| `no_receiver`, `receiver_form`, `removed_laws`, `effect_key` | a `pub` function without `&self` or `&mut self`; a receiver written another way; the law attributes of the last release; an effect key out of place | compile |
| `change_in_read`, `change_from_read`, `new_from_read_only`, `write_in_read`, `state_update` | a function that reads and calls a helper or a function that changes, or writes declared state; read-modify-write on state | compile |
| `on_all_change`, `broadcast_change`, `hook_changes` | `on_all` or a broadcast of a function that changes; a hook that takes `&mut self` | compile |
| `view_escapes`, `task_escapes` | the view or a call kept past its call | compile |
| `stale_wit`, `wit_mismatch` | a WIT that differs from the code | compile |
| `retry_removed`, `hedge_removed`, `no_duration`, `start_call_without_within` | repetition settings, durations, a call from `start` without `.within(d)` | compile |
| `call_a_worker`, `place_a_key`, `peers_removed` (planned) | a worker as a target; `place`; `peers` | compile |
| `concat_unordered`, `float_sum`, `laws_without_test`, `laws_by_hand` | combinations the laws do not license | compile |
| `undeclared_field`, `interior_field` | a field that is no NoXerve type; a cell, a lock or an atomic | compile |
| `update_on_merge`, `cas_on_merge`, `cas_with_value`, `cas_twice` (planned, with state fields) | read-modify-write on merge state; a compare-and-set without a fresh exact read | compile |
| `pack_refuses_laws_declared_twice` | laws in the code and in `[laws]` | pack |
| `pack_refuses_a_read_only_function_that_answers_two_ways`, `pack_refuses_an_idempotent_function_that_counts`, `pack_refuses_a_combiner_that_is_not_associative`, `..._not_commutative`, `..._not_idempotent`, `floats_combined_in_any_order_are_refused_unless_nondeterministic`, `an_unchecked_law_needs_its_reason_and_travels_in_the_package` (built) | false laws on the compiled component | pack |
| `a_read_only_call_cannot_write`, `a_read_only_call_cannot_write_to_its_spaces`, `manage_calls_the_service_manager` | the host rule, for a component in the manifest form, whose code reaches the imports past any grade, and for the kernel imports (built) | host |
| `an_idempotent_call_cannot_call_once`, with a C component (planned) | the rest of the grade monitor | host |
| `a_change_claims_before_its_first_effect`, `a_lazy_change_writes_one_record`, `a_call_that_reads_writes_no_record`, `a_copy_of_a_change_answers_its_outcome`, `a_claimed_run_cut_short_stays_unknown`, `a_child_with_another_callee_is_refused`, `a_late_copy_below_its_floor_is_unknown`, `a_failure_after_an_attempted_effect_is_unknown`, `a_root_id_with_other_arguments_is_invalid` (planned) | exactly once, in NoXerve | host |

## Order of work

Each step is small, leaves `master` building and ends with a check that CI runs. A step that waits on nothing can start now.

| Step | What | CI check | Waits on |
|---|---|---|---|
| 1 | Laws from receivers, where `&self` reads and `&mut self` changes; the law attributes go, but for `#[once(key = ..)]`, which stays until step 6; on_all, broadcasts and hooks only read; state writes only from `&mut self`; holds move to `noxerve::interim`; `Error::is_unknown` | the `trybuild` cases `no_receiver`, `receiver_form`, `removed_laws`, `effect_key`, `change_in_read`, `change_from_read`, `write_in_read`, `on_all_change`, `broadcast_change`, `hook_changes`, and `keyed_by_key`; `examples/pi` and the host's SDK guest rebuilt | nothing (built) |
| 2 | The client draws a request id for each call, a pair of its start and a sequence that carries the root's first connection, and reuses it on its own retries on any connection; an edge keeps one with its request, `with_id`; the account's window of edge ids is a quota it pays for | a client retry on a new connection, and a restarted client with the kept id, reach the same record; a copy below its start's floor is unknown | nothing |
| 3 | A copy whose run was cut short, and a copy that comes after its record was collected (the effects machine's `Step::Closed`), come as `unavailable`, not as the function's own failure, so they read as unknown | `a_run_cut_short_by_a_restart_never_runs_again` checks the kind (built); a copy after collection (planned) | nothing (built) |
| 4 | Effect keys derived as H(parent's key ‖ path), from the call's structured path (its place in its task's sequence, its `join!` branch, its spread item); the callee's service and function and the argument hash are kept in the child's record and checked there, not hashed into the key. Naming a spread item by its bytes bounds `Spread::Item` by an encoding, which breaks code that spreads over items without one | the vectors of `effects.json` gain derived keys; a spread over a map in two orders gives the same keys | nothing |
| 5 | Records at the key's home, one register key per effect key, so that a write's cost does not grow with the group and a hot function's records no longer share 1,024 slots; floors move from the slots to one register per rooting start | the costs check holds a record write's frames and bytes constant from 3 to 1,000 workers, measures a hot function's contention, and counts a counter's op-id memory per account; `a_late_copy_below_its_floor_is_unknown` | nothing |
| 6 | Exactly once by default. A changing call claims before its first effect that is not absorbed and writes its outcome at its end, its copies meet at the record, a run cut short after its claim stays unknown, and a call whose effects are all absorbed writes one record at its end; counter adds, log appends and exact writes carry op ids with their value's hash; children's records keep their callee and argument hash; a run's failure is `Remote` if it attempted no effect and unknown if it did; roots and records are charged to the calling account's quota; `once` without an effect key may repeat by its derived key, and `#[once(key = ..)]` goes | the host tests of [What does not compile](#what-does-not-compile-pack-or-run); `the_callee_law_decides_retries`, extended; the calls bus with derived keys and runs cut short | steps 2 to 5, and step 8 |
| 7 | State fields typed by their kind, with `get`, `put`, `remove`, `keys`, `modify`, `compare_and_set` and `Versioned` | the `trybuild` cases `update_on_merge`, `cas_on_merge`, `cas_with_value`, `cas_twice` | nothing for `Latest` and exact values; counter and set kinds in NoXerve for the rest |
| 8 | Law checks at pack time (built) and the `laws` export; `wasi:clocks` refused; insecure randomness linked to the call's pedigree | the planted-bug pack tests (built), with the planted bug `law-checks-always-pass`; a component that imports `wasi:clocks` does not pack; two runs of one call draw the same | nothing |
| 9 | The host's grade monitor. Its first slice, the host rule that a call that reads changes nothing, is built; the checks of what a call that changes may call are still planned | `a_read_only_call_cannot_write` and `a_read_only_call_cannot_write_to_its_spaces` (built); `an_idempotent_call_cannot_call_once`, with a test component that calls the raw imports, which the host runs without packing it | nothing |
| 10 | Deadlines for clients; WIT 0.2, with `peers` out of the user world | `client_without_deadline`, `the_user_world_takes_no_duration` | hosted-function deadlines (in flight) |
| 11 | Logs, blobs and watches for components | host tests | log-kind exposure (in flight); watches for hosted services |
| 12 | Keyed objects, with `Objects<K, O>`, `#[noxerve::object]`, `self.fence()`; `noxerve::interim` goes; NoxShell's sessions moved | `an_object_saves_before_it_replies`, `an_object_moves_with_its_hold` | holds per key in NoXerve (not started) |
| 13 | Imports, with `Service<I>` fields and the link-time check of laws | `an_import_weaker_than_declared_is_not_linked` | calls to other services in user mode |
| 14 | Workers in Rust code on the same surface, with `serve::<S>()` and `client::<S>()` | the examples' and the challenges' tests, unchanged | steps 1 and 7 |
| 15 | Shares for gathers | the scatter-gather challenge's property | select's shares in NoXerve |
| 16 | `sdk.md`, `primitives.md` and `contract.md` describe what each step built | the docs CI checks | each step, as it lands |

### Built so far

- **Calls.** Typed calls, `by_key`, `on_all`, spreads and joins, with their calls in flight at once; an error or a satisfied gather drops the rest, which cancels their calls (`a_spread_has_its_calls_in_flight_at_once`, `an_error_cancels_the_siblings`, `a_gather_cancels_what_it_no_longer_needs`).
- **No repetition settings and no durations.** `.retry`, `.hedge_after`, `by`, `Deadline` and `scope(within, ..)` are gone, and `.within(d)` only shortens (`retry_removed`, `hedge_removed`, `no_duration`, `start_call_without_within`). The client rule waits on the client-call change.
- **Step 1, laws from receivers.** A function's receiver is its law, written `&self` or `&mut self`, and the law attributes are refused with what to write instead, but for `#[once(key = <parameter>)]` on a function that takes `&mut self`, which keeps the last release's effect key until step 6. A helper that takes `&mut self`, and a write to declared state through `self.state(name)`, exist only on views that may change. `on_all`, `Function::broadcast` and the hooks take only what reads. `Error::is_unknown` names the three outcomes, and holds are in `noxerve::interim`, opened by a service with `[laws]` through its struct's `holding(name, key)`. The manifest's grades and the protocol did not change, and a call that changes without an effect key runs at most once.

- **The host rule.** In a call whose law is `read-only`, and in `#[start]`, the host refuses every change, definitely, so that no caller sends it again, and a file write with `read-only`, a kept write stream's included, for both forms and every language. A callable runs under the law of the call that minted it. `self.invoke` and `self.manage()`'s changes need a function that takes `&mut self` ([the host rule](#the-host-rule-a-call-that-reads-changes-nothing)). This is the first slice of step 9.
- **Step 3.** A copy of a run cut short, and one that comes after its record was collected, answer `unavailable`, so `is_unknown()` is true for them.
- **Step 8, the law checks at pack time.** `cargo noxerve pack` runs the packed component on a worker of its own and refuses one that breaks a law it declares, for functions that read, idempotent functions and the combiners of `[combiners]`, with the inputs shown and `[unchecked]` as the one escape ([Law checks at pack time](#law-checks-at-pack-time)).
- **Names.** The view's primitives are `noxerve::View`'s, so every name on `self` is the service's, and an interface written in WIT first keeps its functions' names, `state`, `invoke` and `manage` included ([every name on the view is the service's](#every-name-on-the-view-is-the-services)).

The SDK of this release builds components of level 2 only. The host still runs components of level 1 beside them for one release, so a package built with the previous SDK keeps running.

## What breaks for the services built on the SDK

Each sibling service pins the NoXerve it was built with, so nothing breaks until it moves. Step 1 breaks none of them when it does, because none uses the law attributes or the hold API, and the manifest's `[laws]` table, `idempotent` included, keeps its meaning.

**NoxShell.** Its service implements `Guest` by hand with its laws in `[laws]`, in kernel mode.

- Its exported functions can move into a `#[noxerve::service] impl`, each under its own name, `invoke` included ([every name on the view is the service's](#every-name-on-the-view-is-the-services)), and each taking `&self` or `&mut self`. `close`, declared `idempotent`, then takes `&mut self`, so it loses NoXerve's automatic retries and hedges until step 6, which makes it exactly once.
- A session is read from the `sessions` map and written back after every call, so two calls of one session at once lose one write. It becomes an `Objects` field with step 12.
- Where it reads a failure, `Error::is_unknown` tells an outcome that may have happened from a definite failure, rather than treating `Unavailable` as a failure.
- Its `dynamic` and `manage` calls stay as they are.

**NoxSystem.** Its test console is a kernel-mode component in the same form, and moves as NoxShell does. Its daemon and client embed NoXerve, which this change leaves alone until step 14.

**NoxIdentity.** Its workers are in its programs' Rust code, which this change leaves alone. With step 14, its check of whether placement ranks this worker among a subscriber's offerers goes, and offers become calls by the subscriber's key, or an object per subscriber.

## Do not build

| Do not build | Why, and what instead |
|---|---|
| A law attribute, or a third author law between reads and changes | The receiver says it, and an effect key makes every change safe to repeat. |
| An effect key that the author names, after step 6 | NoXerve derives it from the call tree. An edge's id for one logical request is the root's request id, and dedupe across separate requests is an object's, by its key. `#[once(key = ..)]` stays only until step 6. |
| A record for a call that reads, or a second record for one call | A call that reads changes nothing, and one record fixes a changing call's outcome. |
| A retry count, a hedge delay or any setting for repeating a call | The callee's law decides repetition. |
| A duration, a timer, a sleep or a timeout in service code, or a timer for records | Waits end on events. Records are collected by counted roots. |
| A target, hold operation or query that names or returns a worker | G1. One owner takes an object, and a key's worker takes a call by key. |
| A hold, token or fence on the author's surface | Objects own exclusion, and `self.fence()` serves the one effect outside NoXerve. |
| A field attribute that repeats what the type says | `u32` is exact and `Counter` merges. |
| Read-modify-write on merge state, or a lock of the service's own | A merge loses one of two concurrent writes. Read-modify-write belongs in an object or in `modify` on exact state. |
| SDK forms for service primitives NoXerve does not serve yet | Wrong code fails before it runs, and a form appears when it works. |
| A `spawn`, a thread pool or a scheduler inside the SDK | Concurrency is the host's. |
| A journal of service code's own steps | A run cut short after its claim stays unknown, so nothing runs service code again against a journal. Replay is a separate option, which waits on a model check ([Replay of a run cut short](#replay-of-a-run-cut-short-an-option)). |
| Macros that hide `.await` or `?` | Every point where a call can wait, fail or be cancelled stays visible. |

## Decided

A decision marked proposed is a default that the owner confirms before its step is built.

1. **The receiver is the law.** `&self` reads and `&mut self` changes, with no attribute. The macro hands the body its view shared, so the receiver is a declaration whose grade the types enforce, and the view is the call's own, so `&mut self` promises nothing it does not keep. This was checked against the alternative of one `#[reads]` attribute, which would be needed only if the receiver could not be made honest. A function that takes `&self` cannot call a change, write declared state, invoke a callable or change the deployment, which does not compile (built); a file write, which types do not see, is refused by the host, as is any change from a call that reads in either form and any language (built).
2. **Exactly once by default, claim first, no replay** (proposed). A root's key is H(account, service, function, request id, salt), where the salt is the rooting start's secret, presented with every copy and checked against the start's register, and a child's H(parent's key ‖ path), whose record keeps its callee and argument hash, so a mismatch is refused at once. A changing call claims its record before its first effect that is not absorbed, attempted ones included, and writes its outcome at its end, two writes. It runs where `by_key` or load places it, and its copies meet at the record at the key's home. A run cut short after its claim stays unknown for its key and never runs again. Every window has a floor, and a late copy below it is unknown. Writing one record at the end is an optimization, which NoXerve applies at run time to a call whose every effect is an absorbed write. A call that reads writes none. Roots, records and op ids are charged to the calling account's quota, the edge's window among them. Replay of a run cut short is a separate option, which waits on a model check, and the owner chooses. Until step 6, a call that changes runs at most once, or once per key with `#[once(key = ..)]`.
3. **Three outcomes.** An answer, a definite failure and an unknown outcome, told apart by the failure kinds that exist, with `Error::is_unknown` to name them (built). With step 6 (proposed), a definite failure comes only from a call that attempted no effect, and a run that attempted any effect and then failed is unknown. `Refused` (a limit) and `Busy` (a full queue or room, with the multi-user design) are definite, safe to send again and never recorded, and neither they nor a lost copy's unknown outcome are shown while another copy runs. `ReadOnly`, the host's refusal of a change in a call that reads, is definite and never sent again, since every run meets it.
4. **The type decides the state's kind** (proposed). A plain value is exact, and a lattice, a counter, `Latest`, a log or blobs merge.
5. **Objects replace holds on the author's surface** (proposed). A fence token appears only for an effect outside NoXerve.
6. **No worker-local fields.** A worker keeps nothing of its own (rule S1).
7. **Async functions.** A call is `async`, and dropping its future cancels it. A plain `fn` stays allowed for a function that makes no call.
8. **The interface comes from Rust**, and a shared interface is written in WIT first and checked.
9. **Laws stay out of the WIT.** They travel in the package manifest, and the generated WIT shows them only as documentation.
10. **No clocks in components** (planned, step 8). The packer refuses `wasi:clocks`, and insecure randomness is linked to draws by the call's pedigree, and secure randomness only by declaration. Step 6 waits on it.
11. **Platform 0.1 beside 0.2 for one release.**
12. **What reaches every worker only reads** (built, the owner confirms). `on_all`, `Function::broadcast` and the hooks take functions that read, because a change made on every worker takes effect once per worker. One-time setup is a function that takes `&mut self`, or an object keyed by `()`.
13. **State writes need a function that changes** (built). `self.state(name)` opens state with the view's grade, and `put`, `remove` and `store` need `Changes`. A service with `[laws]` has no grades, and opens state and holds through its struct's `state(name)` and `holding(name, key)`, the only way left to open them, so the raw bindings of `state` and `hold` are no longer public.
14. **`#[once(key = ..)]` until step 6** (built). It keeps the last release's exactly once per key for a function such as `buy`, and goes when every change gets a derived key.
15. **Fewer hook forms** (proposed, the owner confirms, not built). A call made in `start` could inherit the start limit the manifest declares (rule S5), so that `.within(d)` leaves service code entirely, and `#[stop]`, which makes no call and runs on no worker that vanishes (rule S6), could go, leaving logging at stop to NoXerve.
16. **A call that reads changes nothing, enforced by the host** (built). In any call whose law is `read-only`, and in `#[start]`, the host refuses every import that changes something, whatever the form or the language, and the SDK's types give the same refusal earlier, at compile time, in the attribute form. The refusal is definite, `read-only` at level 2 and `invalid` with `read-only:` at level 1 and on the wire, so it is never sent again. A callable runs under the law of the call that minted it, which its id carries and only workers of the group may name, so every worker runs it under that law, its own included. The invoker refuses on that law first, before it sends the invocation and before anything says whether the callable is gone, so the answer is the same on every route. The law is in the id the invoker already holds, so the refusal tells it nothing of the instance that follows, which is why a callable of an ended instance is now refused on its law, where it was first reported as gone. Beyond that, a kept write stream checks the running call's law at each write, and every platform import has a class that a test checks. Callables and `manage`'s changes need `&mut self`, and the free `callables::call` is hidden.
17. **Floors reach absorbed writes** (proposed, the owner confirms). Op ids carry their root's start and sequence in clear, 16 bytes more each and no message, so a target refuses an op at or below the floor it folded, rather than a lazy call reading its floor first, a round trip each.
18. **A claim is never released** (proposed, the owner confirms). A child counts as having attempted nothing only if exactly one copy was sent, or every copy sent was refused. A run that attempted nothing records so after its claim, and if its answer may be sent again, as after a child's passing `Busy`, a later copy may supersede that outcome by compare-and-set, if a model check finds it sound, so the request id does not fail for good. A definite answer is never superseded. R8 keeps no transition back to an empty key. A record is superseded at most once for each copy that reaches it, one at a time, and a call's copies are bounded by its three tries and its caller's own sends. A settled outcome, unknown or closed, is marked so on the wire and stops every retry.
19. **Quotas and windows per account** (proposed, the owner confirms). Roots, records, record bytes, op ids and folded floors are counted per account and refused with `Refused` before the effect. Every root belongs to a start its account's counter numbers, a worker's included, drawn in blocks so no start costs a compare-and-set at the counter. A start closes on an event, a worker's once it has no open root, so its worker starts are bounded by R, and each account has at most S open client and edge starts. A new start that finds them full closes the oldest client start with no open root, whose copies answer as closed, or is refused with `Busy`, and a caller without a credential has its start closed with its connection. An account's memory is bounded by its quotas, never by the number of nodes or workers. Named effect keys include the calling account, so two accounts never share one. The edge-start rule amends R8, an owner decision ([foundations.md](foundations.md#amendment-for-exactly-once-by-default)).
20. **Every name on the view is the service's** (built). The view's primitives are methods of `noxerve::View`, a trait every view has, so a function of any name keeps it, a WIT function named `state`, `invoke` or `manage` among them, and a primitive added later takes no name from a service. A function of the service comes first on `self`, and the primitive is then `View::state(self, ..)`. A mark that binds a Rust function to its WIT name was rejected, since it keeps a list of taken names that grows with each primitive ([every name on the view is the service's](#every-name-on-the-view-is-the-services)).
