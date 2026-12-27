//! A call whose law is `read-only` changes nothing, so the host refuses every
//! import that would change something with `refused`, whatever language
//! or form the component was written in. These tests run the hello
//! component, written in the manifest form, whose types do not stop such
//! a write, and call each route straight from a call the host knows.

use wasmtime::component::Resource;

use super::*;

/// The hello manifest with the laws of `functions` set to `read-only`.
fn reading(functions: &[&str]) -> Manifest {
    let mut text = HELLO_MANIFEST.to_string();
    for f in functions {
        let line = format!("\"example:hello/greet@0.1.0#{f}\" = ");
        let start = text.find(&line).unwrap_or_else(|| panic!("{f} has a law"));
        let end = start + text[start..].find('\n').unwrap();
        text.replace_range(start..end, &format!("{line}\"read-only\""));
    }
    Manifest::parse(&text).unwrap()
}

/// Whether `e` is the host's refusal of a change in a read-only call.
fn refused(e: &WitError) -> bool {
    matches!(e, WitError::Unavailable(m) if m.starts_with("refused: ") && m.contains("is read-only"))
}

/// A value as text, to look for the host's words in a guest's answer.
fn words(v: &Value) -> String {
    format!("{v:?}")
}

#[tokio::test]
async fn a_read_only_call_cannot_write() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let manifest = reading(&["[constructor]session", "relay"]);
    let mut w = spawn_with(dir.path(), manifest, None).await.unwrap();
    w.start(&mut None).await.unwrap().unwrap();
    w.know_laws();

    // Declared state, through the component's own code. The session's
    // constructor records its visitor, and the host refuses the write.
    let opened = w
        .call_as("greet.[constructor]session", &[Value::Text("ada".into())])
        .await
        .unwrap();
    assert!(words(&opened.value).contains("is read-only"), "{opened:?}");
    let mesh = w.mesh().clone();
    let visitor = mesh.state.get(&mesh, "visitors", b"ada").await.unwrap();
    assert!(visitor.is_none(), "nothing was written");

    // A call of a function that is not read-only, and a callable. `relay`
    // calls `greeter`, which is `idempotent`, and the host refuses it
    // before it is sent.
    let relayed = w
        .call_as("greet.relay", &[Value::Text("ada".into())])
        .await
        .unwrap();
    assert!(
        words(&relayed.value).contains("is read-only"),
        "{relayed:?}"
    );

    // A read-only function still reads.
    let seen = w
        .call_as("greet.seen", &[Value::Text("ada".into())])
        .await
        .unwrap();
    assert_eq!(seen.value, Value::Null);

    // Each route, as the import itself, in a call of `relay`.
    let s = w.store.data_mut();
    s.set_outside(tasks::Context {
        path: vec!["greet.relay".into()],
        ..Default::default()
    });
    let payload = |s: &mut WorkerState| s.give(&Value::List(Vec::new()), Vec::new()).unwrap();

    // A write to state and a removal.
    let store = state::HostStore::open(s, "visitors".into())
        .await
        .unwrap()
        .unwrap();
    let borrowed = Resource::new_borrow(store.rep());
    let value = s.give(&Value::Int(1), Vec::new()).unwrap();
    let put = state::HostStore::put(s, borrowed, b"bob".to_vec(), value)
        .await
        .unwrap();
    assert!(put.as_ref().is_err_and(refused), "{put:?}");
    let borrowed = Resource::new_borrow(store.rep());
    let removed = state::HostStore::remove(s, borrowed, b"ada".to_vec())
        .await
        .unwrap();
    assert!(removed.as_ref().is_err_and(refused), "{removed:?}");

    // Holds, refused before the hold is looked at.
    let holding = || Resource::<HoldingRef>::new_borrow(u32::MAX);
    let token = || Resource::<TokenRef>::new_own(u32::MAX);
    let r = hold::HostHolding::acquire(s, holding()).await.unwrap();
    assert!(matches!(&r, Err(e) if refused(e)), "acquire");
    let r = hold::HostHolding::try_acquire(s, holding()).await.unwrap();
    assert!(matches!(r, Err(hold::Refusal::GivesWay)), "try-acquire");
    let r = hold::HostHolding::release(s, holding(), token())
        .await
        .unwrap();
    assert!(r.as_ref().is_err_and(refused), "{r:?}");
    let r = hold::HostHolding::handover(s, holding(), token())
        .await
        .unwrap();
    assert!(r.as_ref().is_err_and(refused), "{r:?}");

    // A callable, even the component's own.
    let own = types::HostCallable::new(s, 5).await.unwrap();
    let args = payload(s);
    let r = types::HostCallable::call(s, own, args).await.unwrap();
    assert!(r.as_ref().is_err_and(refused), "{r:?}");

    // Calls by `peer`. One of a function that is not read-only is refused,
    // and one of a function that reads is not refused for this reason.
    let args = payload(s);
    let r = peer::Host::call_any(s, "greet.greeter".into(), args)
        .await
        .unwrap();
    assert!(r.as_ref().is_err_and(refused), "{r:?}");
    let args = payload(s);
    let r = peer::Host::call_any(s, "greet.echo".into(), args)
        .await
        .unwrap();
    assert!(!r.as_ref().is_err_and(refused), "{r:?}");
    let args = payload(s);
    for (_, r) in peer::Host::broadcast(s, "greet.greeter".into(), args)
        .await
        .unwrap()
    {
        assert!(r.as_ref().is_err_and(refused), "{r:?}");
    }

    // Calls by `call`, through a gather.
    let gather = calling::HostGather::new(s).await.unwrap();
    let args = s.give_value(&Value::List(Vec::new()), Vec::new()).unwrap();
    let added = calling::HostGather::add(
        s,
        Resource::new_borrow(gather.rep()),
        calling::Route::Any,
        "greet.greeter".into(),
        args,
        None,
    )
    .await
    .unwrap();
    assert!(
        matches!(&added, Err(CallFailure::Refused(why)) if why.contains("is read-only")),
        "{added:?}"
    );

    // Outside any call the host knows, nothing is refused for its law.
    s.set_outside(tasks::Context::default());
    let value = s.give(&Value::Int(1), Vec::new()).unwrap();
    let put = state::HostStore::put(s, store, b"bob".to_vec(), value)
        .await
        .unwrap();
    assert!(put.is_ok(), "{put:?}");
    w.stop().await.unwrap();
}

#[tokio::test]
async fn a_read_only_call_cannot_write_to_its_spaces() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let assets = tempfile::tempdir().unwrap();
    let text = FILES_MANIFEST
        .replace("#fill\" = \"once\"", "#fill\" = \"read-only\"")
        .replace("#write-raw\" = \"once\"", "#write-raw\" = \"read-only\"");
    let mut w = spawn_component(
        dir.path(),
        crate::testdata::files(),
        Manifest::parse(&text).unwrap(),
        None,
        Some(assets.path().into()),
    )
    .await
    .unwrap();
    w.start(&mut None).await.unwrap().unwrap();
    w.know_laws();

    // Through `std::fs`, whose open asks to create and write.
    let args = [Value::Text("/data/a".into()), Value::Int(10)];
    let filled = w.call_as("files.fill", &args).await.unwrap();
    assert!(words(&filled.value).contains("ReadOnly"), "{filled:?}");

    // Through `wasi:filesystem` itself.
    let args = [
        Value::Text("/data".into()),
        Value::Text("b".into()),
        Value::Int(0),
        Value::Int(10),
        Value::Bool(false),
    ];
    let raw = w.call_as("files.write-raw", &args).await.unwrap();
    assert!(words(&raw.value).contains("read-only"), "{raw:?}");

    // Nothing was written, and a read still reads.
    for name in ["a", "b"] {
        let path = format!("/data/{name}");
        let size = w.call_as("files.size", &[Value::Text(path)]).await.unwrap();
        assert!(words(&size.value).contains("NotFound"), "{size:?}");
    }
    w.stop().await.unwrap();
}
