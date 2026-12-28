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

/// Whether `e` is the host's refusal of a change in a read-only call,
/// which is definite at level 1, `invalid` and never sent again.
fn refused(e: &WitError) -> bool {
    matches!(e, WitError::Invalid(m) if m.starts_with(crate::wire::READ_ONLY))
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
    assert!(words(&opened.value).contains("read-only: "), "{opened:?}");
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
    assert!(words(&relayed.value).contains("read-only: "), "{relayed:?}");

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
        reads: true,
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

    // A callable runs under the law of the call that minted it, which its
    // id carries. One minted in a call that changes something is refused,
    // even the component's own, and one minted here, in a call that reads,
    // is not, since the host hands it to a component of level 1, which
    // runs it in place.
    s.set_level_two(false);
    s.set_outside(tasks::Context::default());
    let own = types::HostCallable::new(s, 5).await.unwrap();
    s.set_outside(tasks::Context {
        path: vec!["greet.relay".into()],
        reads: true,
        ..Default::default()
    });
    let args = payload(s);
    let r = types::HostCallable::call(s, own, args).await.unwrap();
    assert!(r.as_ref().is_err_and(refused), "{r:?}");
    let reader = types::HostCallable::new(s, 6).await.unwrap();
    let rep = reader.rep();
    let args = payload(s);
    let r = types::HostCallable::call(s, reader, args).await.unwrap();
    assert!(
        matches!(&r, Err(WitError::Invalid(m)) if m.starts_with(OWN_CALLABLE)),
        "{r:?}"
    );
    // The component would run it in place, under the law of the call that
    // runs then, so in a call that changes something the host does not hand it
    // over. Another worker would run it as a call that reads.
    s.set_outside(tasks::Context {
        path: vec!["greet.remember".into()],
        ..Default::default()
    });
    let args = payload(s);
    let r = types::HostCallable::call(s, Resource::new_borrow(rep), args)
        .await
        .unwrap();
    assert!(
        matches!(&r, Err(WitError::Invalid(m)) if !m.starts_with(OWN_CALLABLE)
            && m.contains("minted in a call that reads")),
        "{r:?}"
    );
    s.set_level_two(true);
    s.set_outside(tasks::Context {
        path: vec!["greet.relay".into()],
        reads: true,
        ..Default::default()
    });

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
        matches!(&added, Err(CallFailure::ReadOnly(why)) if why.starts_with(crate::wire::READ_ONLY)),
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

/// What each platform import is to the host rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// It changes something, so a call that reads is refused it.
    Changes,
    /// It calls a function or a callable, so a call that reads is refused
    /// it unless what it calls reads too.
    Calls,
    /// It reads, so every call may make it.
    Reads,
    /// It is logging, which repeats harmlessly.
    Neither,
}

/// Every function of the platform's own imports, at every API level, has
/// a class here. A function added to the interfaces without a class fails
/// this test, and so does a class for a function that no longer exists.
/// The test checks the list only. That the host refuses each function of
/// the classes that change or call, in a call that reads, is checked by
/// `a_read_only_call_cannot_write` and the tests beside it. The imports of
/// WASI are not listed, and the storage spaces are covered by
/// `a_read_only_call_cannot_write_to_its_spaces`.
#[test]
fn every_import_has_a_class() {
    use std::collections::BTreeMap;
    use wit_parser::{Resolve, WorldItem};

    const CLASSES: &[(&str, Class)] = &[
        ("call.[constructor]gather", Class::Reads),
        ("call.[method]gather.add", Class::Calls),
        ("call.[method]gather.add-all", Class::Calls),
        ("call.[method]gather.next", Class::Reads),
        ("call.call", Class::Calls),
        ("call.invoke", Class::Calls),
        ("dynamic.[method]session.call", Class::Calls),
        ("dynamic.[static]session.open", Class::Calls),
        ("dynamic.call", Class::Calls),
        ("dynamic.describe", Class::Reads),
        ("dynamic.services", Class::Reads),
        ("group.my-id", Class::Reads),
        ("group.peers", Class::Reads),
        ("hold.[method]holding.acquire", Class::Changes),
        ("hold.[method]holding.confirm", Class::Reads),
        ("hold.[method]holding.handover", Class::Changes),
        ("hold.[method]holding.held", Class::Reads),
        ("hold.[method]holding.release", Class::Changes),
        ("hold.[method]holding.try-acquire", Class::Changes),
        ("hold.[method]holding.voters", Class::Reads),
        ("hold.[method]token.certificate", Class::Reads),
        ("hold.[method]token.holder", Class::Reads),
        ("hold.[method]token.stamp", Class::Reads),
        ("hold.[static]holding.open", Class::Reads),
        ("log.write", Class::Neither),
        ("manage.apply", Class::Changes),
        ("manage.logs", Class::Reads),
        ("manage.rollback", Class::Changes),
        ("manage.start", Class::Changes),
        ("manage.status", Class::Reads),
        ("manage.stop", Class::Changes),
        ("peer.broadcast", Class::Calls),
        ("peer.broadcast-within", Class::Calls),
        ("peer.call-any", Class::Calls),
        ("peer.call-any-within", Class::Calls),
        ("peer.call-key", Class::Calls),
        ("peer.call-key-within", Class::Calls),
        ("peer.caller", Class::Reads),
        ("state.[method]store.get", Class::Reads),
        ("state.[method]store.put", Class::Changes),
        ("state.[method]store.remove", Class::Changes),
        ("state.[static]store.open", Class::Reads),
        ("types.[constructor]callable", Class::Reads),
        ("types.[method]callable.call", Class::Calls),
    ];

    let wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit");
    let mut resolve = Resolve::default();
    let (first, _) = resolve.push_dir(&wit).unwrap();
    let (second, _) = resolve.push_dir(wit.join("level-2")).unwrap();
    let mut imported = BTreeMap::new();
    for pkg in [first, second] {
        let world = resolve.select_world(&[pkg], Some("kernel-worker")).unwrap();
        for item in resolve.worlds[world].imports.values() {
            match item {
                WorldItem::Interface { id, .. } => {
                    let interface = &resolve.interfaces[*id];
                    let name = interface.name.clone().unwrap_or_default();
                    for f in interface.functions.values() {
                        imported.insert(format!("{name}.{}", f.name), ());
                    }
                }
                WorldItem::Function(f) => {
                    imported.insert(f.name.clone(), ());
                }
                WorldItem::Type { .. } => {}
            }
        }
    }
    assert!(imported.len() > 30, "{} imports", imported.len());
    let classed: Vec<&str> = CLASSES.iter().map(|(f, _)| *f).collect();
    let imported: Vec<&str> = imported.keys().map(String::as_str).collect();
    assert_eq!(
        imported, classed,
        "the platform's imports, each with a class"
    );
    for (f, class) in CLASSES {
        assert!(
            *class != Class::Neither || f.starts_with("log."),
            "only logging is neither a read nor a change: {f}"
        );
    }
}

/// The host's refusal of a change in a call that reads is definite,
/// since every run of the call would be refused alike. It is `read-only` at level 2 and
/// `invalid` at level 1, and a function that passes it up answers
/// `invalid` on the wire, so no caller sends the call again. A settled
/// outcome, which an effect record keeps, is not sent again either.
#[test]
fn a_read_only_refusal_is_not_sent_again() {
    use crate::wire::READ_ONLY;
    let f = Failure::read_only("`p.f` reads, and a write to declared state changes something");
    assert!(!f.is_retryable());
    assert!(
        matches!(CallError::from(f.clone()), CallError::Invalid(m) if m.starts_with(READ_ONLY))
    );
    assert!(matches!(
        CallFailure::from(f.clone()),
        CallFailure::ReadOnly(_)
    ));
    let passed = Failure::from(CallFailure::from(f));
    assert_eq!(passed.kind, FailureKind::Invalid);
    assert!(!passed.is_retryable());
    // A worker at its limit refuses a call that another worker may run.
    let limit = Failure::from(CallFailure::Refused("worker at its limit".into()));
    assert!(limit.is_retryable());
    let settled = Failure::new(FailureKind::Unavailable, "unknown").settled();
    assert!(!settled.is_retryable());
}
