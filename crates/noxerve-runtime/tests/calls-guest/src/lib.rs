//! The guest of the host's tests of the `call` interface. Its exports are
//! async, so one instance runs several of their calls at once, and each
//! call it makes gives up the instance while it waits.

wit_bindgen::generate!({
    path: ["../../../../wit", "../../../../wit/level-2", "wit"],
    world: "test:calls/guest",
    generate_all,
});

use std::collections::BTreeSet;

use exports::noxerve::platform0_1_0::{callables, holds};
use exports::noxerve::platform1_2_0::lifecycle;
use exports::test::calls::probe::{self, Item};
use noxerve::platform0_1_0::{group, hold};
use noxerve::platform0_1_0::types::{Error, Payload};
use noxerve::platform1_2_0::call::Failure;
use noxerve::platform1_2_0::call::{self, Gather, Route};
use noxerve::platform1_2_0::values::{Element, Value};
use test::calls::park;

/// How long the calls of `lifecycle.start` may take, which have no
/// deadline to inherit: a minute, in nanoseconds.
const START_BOUND: u64 = 60_000_000_000;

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
        Failure::Fenced(_) => "fenced",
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

impl probe::Guest for Guest {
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
    /// so noted. Or, when the test asks, runs on and never waits.
    async fn start() -> Result<(), Failure> {
        if park::spinning() {
            park::note("start-spin");
            loop {
                std::hint::spin_loop();
            }
        }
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
        Ok(())
    }

    fn stop() {}
}

impl callables::Guest for Guest {
    fn invoke(_local_id: u64, _args: Payload) -> Result<Payload, Error> {
        Err(Error::NotFound("this guest makes no callables".into()))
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
