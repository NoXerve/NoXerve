//! The guest of the host's tests of the `call` interface. Its exports are
//! async, so one instance runs several of their calls at once, and each
//! call it makes gives up the instance while it waits.

wit_bindgen::generate!({
    path: ["../../../../wit", "../../../../wit/level-2", "wit"],
    world: "test:calls/guest",
    generate_all,
});

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::Write;

use exports::noxerve::platform0_1_0::holds;
use exports::noxerve::platform1_2_0::{callables, lifecycle};
use exports::test::calls::probe::{self, Item};
use noxerve::platform0_1_0::types::{Callable, Payload};
use noxerve::platform0_1_0::{group, hold};
use noxerve::platform1_2_0::call::Failure;
use noxerve::platform1_2_0::call::{self, Gather, Route};
use noxerve::platform1_2_0::values::{Element, Value};
use test::calls::park;

/// How long the calls of `lifecycle.start` may take, which have no
/// deadline to inherit: a minute, in nanoseconds.
const START_BOUND: u64 = 60_000_000_000;

/// The id of the guest's callable that calls `charge` on any worker.
const CHARGER: u64 = 1;

/// The id of the guest's callable that calls `charge` on the worker for
/// the key `lend-routed` was given.
const ROUTED: u64 = 2;

/// The id of the guest's callable that calls `recur` again.
const RECUR: u64 = 3;

/// The id of the guest's callable that invokes itself again.
const AGAIN: u64 = 4;

/// The id of the guest's callable for step 0 of `deepen`. Step `n` has the
/// id `DEEP + n`.
const DEEP: u64 = 100;

thread_local! {
    /// The file `keep` keeps open, for later calls to write to.
    static KEPT: RefCell<Option<std::fs::File>> = const { RefCell::new(None) };
    /// The callable `lifecycle.start` made, for `lend-started`.
    static STARTED: RefCell<Option<Callable>> = const { RefCell::new(None) };
    /// The key `ROUTED` calls `charge` by.
    static CHARGE_KEY: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// The key `RECUR` calls `recur` by.
    static RECUR_KEY: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// The step at which `deepen`'s callables answer.
    static HOPS: RefCell<u64> = const { RefCell::new(0) };
}

/// Makes the guest's callable in the call that runs now, and calls
/// `target(callable, order)` on the worker for `key`.
async fn lend_to(key: Vec<u8>, target: String, order: String) -> Result<Vec<String>, String> {
    lend_this(Callable::new(CHARGER), key, target, order).await
}

/// Calls `target(callable, order)` on the worker for `key`.
async fn lend_this(
    callable: Callable,
    key: Vec<u8>,
    target: String,
    order: String,
) -> Result<Vec<String>, String> {
    let value = Value {
        elements: vec![Element::List(2), Element::Callable(0), Element::Text(order)],
        callables: vec![callable],
    };
    answer(call::call(Route::Key(key), target, value, None).await)
}

/// Invokes `c` with the arguments of `charge(order)`, through the async
/// import, which gives up the instance while the callable runs.
async fn apply_to(c: Callable, order: String) -> Result<String, String> {
    park::note(&format!("apply:waiting:{order}"));
    let answer = call::invoke(&c, args(vec![vec![text(&order)]]), None).await;
    park::note(&format!("apply:answered:{order}"));
    answer
        .map(|_| "ran".to_string())
        .map_err(|e| format!("{e:?}"))
}

/// Invokes this guest's callable `id` with no arguments, and gives `ran`
/// or the failure.
async fn invoke_own(id: u64) -> Result<String, String> {
    call::invoke(&Callable::new(id), args(Vec::new()), None)
        .await
        .map(|_| "ran".to_string())
        .map_err(|e| format!("{e:?}"))
}

/// Writes `what` to the kept file, and gives `ok`, `none`, or the kind of
/// error.
fn write_kept(what: &[u8]) -> String {
    KEPT.with(
        |k| match k.borrow_mut().as_mut().map(|f| f.write_all(what)) {
            None => "none".into(),
            Some(Ok(())) => "ok".into(),
            Some(Err(e)) => format!("{:?}", e.kind()),
        },
    )
}

struct Guest;

/// A value of elements with no callables.
fn value(elements: Vec<Element>) -> Value {
    Value {
        elements,
        callables: Vec::new(),
    }
}

fn text(s: &str) -> Element {
    Element::Text(s.to_string())
}

/// The arguments of a call: a list of one value per parameter, each given
/// by its elements.
fn args(params: Vec<Vec<Element>>) -> Value {
    let mut elements = vec![Element::List(params.len() as u32)];
    for p in params {
        elements.extend(p);
    }
    value(elements)
}

fn bytes(b: &[u8]) -> Vec<Element> {
    vec![Element::Bytes(b.to_vec())]
}

fn item(x: &Item) -> Vec<Element> {
    let mut out = vec![Element::Map(6)];
    out.extend([text("data"), Element::Bytes(x.data.clone())]);
    out.extend([
        text("maybe"),
        x.maybe
            .map_or(Element::Null, |m| Element::Int(i64::from(m))),
    ]);
    out.extend([text("n"), Element::Int(x.n)]);
    out.extend([text("name"), text(&x.name)]);
    out.extend([text("ratio"), Element::Float(x.ratio)]);
    out.push(text("tags"));
    out.push(Element::List(x.tags.len() as u32));
    out.extend(x.tags.iter().map(|t| text(t)));
    out
}

/// The elements of a value, as text.
fn describe(v: &Value) -> Vec<String> {
    v.elements
        .iter()
        .map(|n| match n {
            Element::Null => "null".to_string(),
            Element::Boolean(b) => format!("bool:{b}"),
            Element::Int(i) => format!("int:{i}"),
            Element::Float(f) => format!("float:{f}"),
            Element::Text(t) => format!("text:{t}"),
            Element::Bytes(b) => format!("bytes:{b:?}"),
            Element::List(n) => format!("list:{n}"),
            Element::Map(n) => format!("map:{n}"),
            Element::Callable(i) => format!("callable:{i}"),
        })
        .collect()
}

fn failure(f: &Failure) -> String {
    format!("{f:?}")
}

/// The case of an error.
fn kind(e: &Failure) -> &'static str {
    match e {
        Failure::NotFound(_) => "not-found",
        Failure::Unavailable(_) => "unavailable",
        Failure::Denied(_) => "denied",
        Failure::Invalid(_) => "invalid",
        Failure::Remote(_) => "remote",
        Failure::Cancelled => "cancelled",
        Failure::Refused(_) => "refused",
        Failure::Cycle(_) => "cycle",
        Failure::ReadOnly(_) => "read-only",
    }
}

/// A call's answer, as text.
fn answer(a: Result<Value, Failure>) -> Result<Vec<String>, String> {
    a.map(|v| describe(&v)).map_err(|f| failure(&f))
}

fn route(key: Option<Vec<u8>>) -> Route {
    match key {
        Some(k) => Route::Key(k),
        None => Route::Any,
    }
}

/// A ticket a client keeps as a session.
struct Ticket {
    name: String,
}

impl probe::GuestTicket for Ticket {
    fn new(name: String) -> Self {
        Ticket { name }
    }

    fn name(&self) -> String {
        self.name.clone()
    }
}

impl probe::Guest for Guest {
    type Ticket = Ticket;

    async fn echo(x: Item) -> Item {
        x
    }

    async fn relay(key: Option<Vec<u8>>, x: Item) -> Result<Vec<String>, String> {
        answer(call::call(route(key), "probe.echo".into(), args(vec![item(&x)]), None).await)
    }

    async fn whoami(x: String) -> String {
        format!("{}:{x}", group::my_id())
    }

    async fn wait(tag: String) -> String {
        let released = park::park(tag).await;
        format!("{}:{released}", group::my_id())
    }

    async fn ask(key: Vec<u8>, tag: String) -> Result<Vec<String>, String> {
        let a = args(vec![vec![text(&tag)]]);
        answer(call::call(Route::Key(key), "probe.wait".into(), a, None).await)
    }

    async fn bounce(key: Vec<u8>, back: Vec<u8>, tag: String) -> Result<Vec<String>, String> {
        let a = args(vec![bytes(&back), vec![text(&tag)]]);
        answer(call::call(Route::Key(key), "probe.ask".into(), a, None).await)
    }

    async fn every(x: String) -> Result<Vec<String>, String> {
        let gather = Gather::new();
        gather
            .add_all("probe.whoami", args(vec![vec![text(&x)]]), None)
            .map_err(|e| failure(&e))?;
        let mut out = Vec::new();
        while let Some((_, a)) = gather.next().await {
            out.extend(answer(a)?);
        }
        out.sort();
        Ok(out)
    }

    async fn first(tags: Vec<String>) -> Result<Vec<String>, String> {
        let gather = Gather::new();
        for tag in &tags {
            let a = args(vec![vec![text(tag)]]);
            gather
                .add(&Route::Any, "probe.wait", a, None)
                .map_err(|e| failure(&e))?;
        }
        let mut last = Err("no answer".to_string());
        while let Some((_, a)) = gather.next().await {
            last = answer(a);
            if last.is_ok() {
                break;
            }
        }
        drop(gather);
        last
    }

    async fn failfast(tags: Vec<String>) -> Result<Vec<String>, String> {
        let gather = Gather::new();
        gather
            .add(&Route::Any, "probe.fail", args(Vec::new()), None)
            .map_err(|e| failure(&e))?;
        for tag in &tags {
            let a = args(vec![vec![text(tag)]]);
            gather
                .add(&Route::Any, "probe.wait", a, None)
                .map_err(|e| failure(&e))?;
        }
        while let Some((_, a)) = gather.next().await {
            let a = answer(a)?;
            if a.first().is_some_and(|n| n == "map:1") && a.get(1).is_some_and(|n| n == "text:err")
            {
                drop(gather);
                return Err(a.join(" "));
            }
        }
        Ok(Vec::new())
    }

    async fn fail() -> Result<String, String> {
        Err("failed on purpose".into())
    }

    async fn charge(order: String) -> String {
        park::note(&format!("charge:{order}"));
        format!("charged {order}")
    }

    async fn restock(order: String) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        for _ in 0..2 {
            let a = args(vec![vec![text(&order)]]);
            out.extend(answer(
                call::call(Route::Any, "probe.charge".into(), a, None).await,
            )?);
        }
        Ok(out)
    }

    async fn hold(tag: String) -> String {
        <Self as probe::Guest>::wait(tag).await
    }

    async fn spray(x: String) -> Result<Vec<String>, String> {
        let gather = Gather::new();
        let mut added = 0u32;
        // No call answers meanwhile: the loop never gives up the instance.
        let refused = loop {
            match gather.add(
                &Route::Any,
                "probe.whoami",
                args(vec![vec![text(&x)]]),
                None,
            ) {
                Ok(_) => added += 1,
                Err(e) => break e,
            }
        };
        drop(gather);
        Ok(vec![added.to_string(), kind(&refused).to_string()])
    }

    async fn bomb() -> Result<Vec<String>, String> {
        let gather = Gather::new();
        let mut kinds = BTreeSet::new();
        match gather.add_all("probe.bomb", args(Vec::new()), None) {
            Ok(_) => {
                while let Some((_, a)) = gather.next().await {
                    match a {
                        Ok(v) => kinds.extend(
                            describe(&v)
                                .into_iter()
                                .filter_map(|e| e.strip_prefix("text:").map(str::to_string)),
                        ),
                        Err(e) => {
                            kinds.insert(kind(&e).to_string());
                        }
                    }
                }
            }
            Err(e) => {
                kinds.insert(kind(&e).to_string());
            }
        }
        Ok(kinds.into_iter().collect())
    }

    async fn caller(tag: String) -> String {
        park::park(tag).await;
        noxerve::platform0_1_0::peer::caller().map_or("none".into(), |c| c.subject)
    }

    async fn relayed(key: Vec<u8>, tag: String) -> Result<Vec<String>, String> {
        let a = args(vec![vec![text(&tag)]]);
        answer(call::call(Route::Key(key), "probe.caller".into(), a, None).await)
    }

    async fn commit(key: Vec<u8>, tag: String) -> Result<Vec<String>, String> {
        let a = args(vec![vec![text(&tag)]]);
        answer(call::call(Route::Key(key), "probe.hold".into(), a, None).await)
    }

    async fn spin(tag: String) -> String {
        park::note(&format!("spin:{tag}"));
        loop {
            std::hint::spin_loop();
        }
    }

    async fn settle(tag: String) -> String {
        park::park(tag.clone()).await;
        park::note(&format!("settle:{tag}"));
        loop {
            std::hint::spin_loop();
        }
    }

    async fn inherited() -> String {
        format!("{:?}", park::deadline())
    }

    async fn nests(shorten: Option<u64>) -> Result<Vec<String>, String> {
        let outer = format!("{:?}", park::deadline());
        let inner = call::call(
            Route::Any,
            "probe.inherited".into(),
            args(Vec::new()),
            shorten,
        )
        .await
        .map_err(|e| failure(&e))?;
        let mut out = vec![format!("text:{outer}")];
        out.extend(describe(&inner));
        Ok(out)
    }

    async fn gathered(tag: String) -> String {
        let gather = Gather::new();
        let a = args(vec![vec![text(&tag)]]);
        if let Err(e) = gather.add(&Route::Any, "probe.wait", a, None) {
            return format!("add failed: {}", failure(&e));
        }
        let first = match gather.next().await {
            Some((t, Ok(_))) => format!("next:{t}:ok"),
            Some((t, Err(e))) => format!("next:{t}:{}", kind(&e)),
            None => "next:none".to_string(),
        };
        park::note(&first);
        let a = args(vec![vec![text(&tag)]]);
        let added = match gather.add(&Route::Any, "probe.whoami", a, None) {
            Ok(t) => format!("add:{t}"),
            Err(e) => format!("add:{}", kind(&e)),
        };
        park::note(&added);
        let then = match gather.next().await {
            Some(_) => "then:some",
            None => "then:none",
        };
        park::note(then);
        then.to_string()
    }

    async fn peered(key: Vec<u8>, args: Vec<u8>) -> Result<Vec<u8>, String> {
        let payload = Payload {
            data: args,
            callables: Vec::new(),
        };
        noxerve::platform0_1_0::peer::call_key(&key, 0, "probe.inherited", payload)
            .map(|reply| reply.data)
            .map_err(|e| format!("{e:?}"))
    }

    async fn lend(key: Vec<u8>, target: String, order: String) -> Result<Vec<String>, String> {
        lend_to(key, target, order).await
    }

    async fn lend_reading(
        key: Vec<u8>,
        target: String,
        order: String,
    ) -> Result<Vec<String>, String> {
        lend_to(key, target, order).await
    }

    async fn apply(c: Callable, order: String) -> Result<String, String> {
        apply_to(c, order).await
    }

    async fn apply_changing(c: Callable, order: String) -> Result<String, String> {
        apply_to(c, order).await
    }

    async fn mint() -> Callable {
        Callable::new(CHARGER)
    }

    async fn lend_routed(
        key: Vec<u8>,
        target: String,
        order: String,
        charge_key: Vec<u8>,
    ) -> Result<Vec<String>, String> {
        CHARGE_KEY.with(|k| *k.borrow_mut() = charge_key);
        lend_this(Callable::new(ROUTED), key, target, order).await
    }

    async fn lend_started(
        key: Vec<u8>,
        target: String,
        order: String,
    ) -> Result<Vec<String>, String> {
        let started = STARTED.with(|s| s.borrow_mut().take());
        let Some(callable) = started else {
            return Err("start made no callable".into());
        };
        lend_this(callable, key, target, order).await
    }

    async fn recur(key: Vec<u8>) -> Result<String, String> {
        RECUR_KEY.with(|k| *k.borrow_mut() = key);
        invoke_own(RECUR).await
    }

    async fn reinvoke() -> Result<String, String> {
        invoke_own(AGAIN).await
    }

    async fn deepen(hops: u32) -> Result<String, String> {
        HOPS.with(|h| *h.borrow_mut() = u64::from(hops));
        let answer = call::invoke(&Callable::new(DEEP), args(Vec::new()), None).await;
        match answer {
            Ok(v) => Ok(describe(&v).join(" ")),
            Err(e) => Err(format!("{e:?}")),
        }
    }

    async fn keep(tag: String) -> Result<String, String> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("/data/kept")
            .map_err(|e| format!("open:{:?}", e.kind()))?;
        KEPT.with(|k| *k.borrow_mut() = Some(file));
        let first = write_kept(b"a");
        park::park(tag).await;
        let last = write_kept(b"c");
        if (first.as_str(), last.as_str()) != ("ok", "ok") {
            return Err(format!("a:{first} c:{last}"));
        }
        std::fs::read_to_string("/data/kept").map_err(|e| format!("read:{:?}", e.kind()))
    }

    async fn scribble() -> String {
        format!("b:{}", write_kept(b"b"))
    }

    async fn book(order: String, tag: String) -> String {
        park::note(&format!("book:start:{order}"));
        park::park(tag).await;
        park::note(&format!("book:{order}"));
        format!("booked {order}")
    }

    async fn punch(t: probe::Ticket) -> String {
        t.get::<Ticket>().name.clone()
    }

    async fn within(key: Vec<u8>, tag: String, shorten: u64) -> Result<Vec<String>, String> {
        let a = args(vec![vec![text(&tag)]]);
        match call::call(Route::Key(key), "probe.wait".into(), a, Some(shorten)).await {
            Ok(v) => Ok(describe(&v)),
            Err(e) => Err(kind(&e).to_string()),
        }
    }
}

impl lifecycle::Guest for Guest {
    /// When the test asks, waits on the tag `start`, then calls
    /// `whoami("start")` on every worker, this one in place, and notes
    /// each answer. A call without a bound of its own is refused here, and
    /// so noted, and so is the refusal of its call of `charge`. Or, when
    /// the test asks, runs on and never waits.
    async fn start() -> Result<(), Failure> {
        if park::spinning() {
            park::note("start-spin");
            loop {
                std::hint::spin_loop();
            }
        }
        // A callable made here is made in a call that reads.
        STARTED.with(|s| *s.borrow_mut() = Some(Callable::new(CHARGER)));
        if !park::starting() {
            return Ok(());
        }
        park::park("start".into()).await;
        let unbounded = call::call(Route::Any, "probe.whoami".into(), args(Vec::new()), None);
        match unbounded.await {
            Ok(_) => park::note("start-unbounded:answered"),
            Err(e) => park::note(&format!("start-unbounded:{}:{}", kind(&e), failure(&e))),
        }
        let gather = Gather::new();
        gather.add_all(
            "probe.whoami",
            args(vec![vec![text("start")]]),
            Some(START_BOUND),
        )?;
        while let Some((_, a)) = gather.next().await {
            match a {
                Ok(v) => {
                    for e in describe(&v) {
                        park::note(&format!("start:{e}"));
                    }
                }
                Err(e) => park::note(&format!("start-failed:{}", failure(&e))),
            }
        }
        // `start` reads, so its call of a function that changes something
        // is refused, and so noted.
        let a = args(vec![vec![text("start")]]);
        match call::call(Route::Any, "probe.charge".into(), a, Some(START_BOUND)).await {
            Ok(_) => park::note("start-charge:answered"),
            Err(e) => park::note(&format!("start-charge:{}:{}", kind(&e), failure(&e))),
        }
        Ok(())
    }

    fn stop() {}
}

impl callables::Guest for Guest {
    /// The guest's callables call `charge` with the arguments they are
    /// invoked with, which a call that reads may not do. Each waits on its
    /// call through the async import, so the instance runs other tasks
    /// meanwhile.
    async fn invoke(local_id: u64, args: Value) -> Result<Value, Failure> {
        let route = match local_id {
            CHARGER => Route::Any,
            ROUTED => Route::Key(CHARGE_KEY.with(|k| k.borrow().clone())),
            RECUR => {
                let key = RECUR_KEY.with(|k| k.borrow().clone());
                let again = self::args(vec![bytes(&key)]);
                return call::call(Route::Key(key), "probe.recur".into(), again, None).await;
            }
            AGAIN => return call::invoke(&Callable::new(AGAIN), args, None).await,
            step if step >= DEEP && step - DEEP < HOPS.with(|h| *h.borrow()) => {
                let next = Callable::new(step + 1);
                return call::invoke(&next, args, None).await;
            }
            step if step >= DEEP => return Ok(value(vec![text("bottom")])),
            _ => return Err(Failure::NotFound(format!("no callable {local_id}"))),
        };
        call::call(route, "probe.charge".into(), args, None).await
    }

    fn drop(_local_id: u64) {}
}

impl holds::Guest for Guest {
    fn held(name: String, _key: Option<Vec<u8>>, _token: hold::Token) {
        park::note(&format!("held:{name}"));
    }

    fn lost(name: String, _key: Option<Vec<u8>>, _token: hold::Token) {
        park::note(&format!("lost:{name}"));
    }
}

export!(Guest);
