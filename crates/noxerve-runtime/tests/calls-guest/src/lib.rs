//! The guest of the host's tests of the `call` interface. Its exports are
//! async, so one instance runs several of their calls at once, and each
//! call it makes gives up the instance while it waits.

wit_bindgen::generate!({
    path: ["../../../../wit", "wit"],
    world: "test:calls/guest",
    features: ["calls"],
    generate_all,
});

use exports::noxerve::platform::{callables, lifecycle};
use exports::test::calls::probe::{self, Item};
use noxerve::platform::call::{self, Failure, Gather, Route};
use noxerve::platform::types::{Error, Payload};
use noxerve::platform::values::{Element, Value};
use test::calls::park;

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
        answer(call::call(route(key), "probe.echo".into(), args(vec![item(&x)])).await)
    }

    async fn whoami(x: String) -> String {
        format!("{}:{x}", noxerve::platform::group::my_id())
    }

    async fn wait(tag: String) -> String {
        let released = park::park(tag).await;
        format!("{}:{released}", noxerve::platform::group::my_id())
    }

    async fn ask(key: Vec<u8>, tag: String) -> Result<Vec<String>, String> {
        let a = args(vec![vec![text(&tag)]]);
        answer(call::call(Route::Key(key), "probe.wait".into(), a).await)
    }

    async fn bounce(key: Vec<u8>, back: Vec<u8>, tag: String) -> Result<Vec<String>, String> {
        let a = args(vec![bytes(&back), vec![text(&tag)]]);
        answer(call::call(Route::Key(key), "probe.ask".into(), a).await)
    }

    async fn every(x: String) -> Result<Vec<String>, String> {
        let gather = Gather::new();
        gather.add_all("probe.whoami", args(vec![vec![text(&x)]]));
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
            gather.add(&Route::Any, "probe.wait", args(vec![vec![text(tag)]]));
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
        gather.add(&Route::Any, "probe.fail", args(Vec::new()));
        for tag in &tags {
            gather.add(&Route::Any, "probe.wait", args(vec![vec![text(tag)]]));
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
                call::call(Route::Any, "probe.charge".into(), a).await,
            )?);
        }
        Ok(out)
    }

    async fn hold(tag: String) -> String {
        <Self as probe::Guest>::wait(tag).await
    }
}

impl lifecycle::Guest for Guest {
    fn start() -> Result<(), Error> {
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

export!(Guest);
