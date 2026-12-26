//! The same calls, from a guest built with the SDK (tests/sdk-guest): its
//! spreads and joins run their calls at once, an error or a satisfied
//! gather drops the calls still running, which cancels them, and a call
//! ends by the deadline of the call it runs for, or sooner when it says
//! so. The guest waits on the test through `park`, as the calls guest does.
//!
//! The tests run when `NOXERVE_SDK_GUEST` names the guest component,
//! which CI builds: `cargo test -p noxerve-runtime --lib calls::sdk --
//! --ignored`.

use super::*;

/// The guest's manifest, with the laws its code states.
const MANIFEST: &str = r#"
[service]
id = "org.noxerve.test.calls"
name = "SDK calls"
version = "0.1.0"
min-level = 2
world = "test:sdk/guest@0.1.0"

[interfaces]
exports = ["test:sdk/probe@0.1.0"]
imports = []

[laws]
"test:sdk/probe@0.1.0#wait" = "read-only"
"test:sdk/probe@0.1.0#fail" = "read-only"
"test:sdk/probe@0.1.0#fan" = "read-only"
"test:sdk/probe@0.1.0#first" = "read-only"
"test:sdk/probe@0.1.0#failfast" = "read-only"
"test:sdk/probe@0.1.0#ask" = "read-only"
"test:sdk/probe@0.1.0#within" = "read-only"
"test:sdk/probe@0.1.0#forever" = "read-only"
"test:sdk/probe@0.1.0#inherited" = "read-only"
"test:sdk/probe@0.1.0#nests" = "read-only"
"#;

/// `n` workers of the SDK guest in one group.
async fn sdk_group(park: &Arc<Park>, dir: &Path, n: usize) -> Vec<Worker> {
    let path = std::env::var("NOXERVE_SDK_GUEST").expect("NOXERVE_SDK_GUEST names the guest");
    let wasm = std::fs::read(path).unwrap();
    group_of(&host(park), dir, n, MANIFEST, &wasm, false).await
}

/// The `ok` of a result, or its `err` as text.
fn answer(got: Result<Value, Failure>) -> Result<Value, String> {
    let Value::Map(mut m) = got.expect("the guest's function answers") else {
        panic!("a result is a map");
    };
    match (m.remove("ok"), m.remove("err")) {
        (Some(ok), None) => Ok(ok),
        (None, Some(err)) => Err(format!("{err:?}")),
        _ => panic!("ok or err: {m:?}"),
    }
}

/// The text of a value.
fn text(v: &Value) -> String {
    match v {
        Value::Text(t) => t.clone(),
        other => panic!("a text: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the SDK guest, named by NOXERVE_SDK_GUEST"]
async fn a_spread_has_its_calls_in_flight_at_once() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = sdk_group(&park, dir.path(), 2).await;
    let a = workers[0].clone();
    let tags = ["s1", "s2", "s3"].map(|t| Value::Text(t.into()));
    let fan =
        tokio::spawn(async move { call(&a, "probe.fan", vec![Value::List(tags.into())]).await });
    // Each call waits for the test, and none is released: all three are in
    // flight before any answers.
    park.until(|s| s.parked.len() == 3).await;
    let at = park.parked();
    for tag in ["s3", "s1", "s2"] {
        park.release(tag, tag);
    }
    let Value::List(got) = answer(fan.await.unwrap()).unwrap() else {
        panic!("a list");
    };
    let expected: Vec<String> = ["s1", "s2", "s3"]
        .iter()
        .map(|t| format!("{}:{t}", at[*t]))
        .collect();
    assert_eq!(got.iter().map(text).collect::<Vec<_>>(), expected);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the SDK guest, named by NOXERVE_SDK_GUEST"]
async fn an_error_cancels_the_siblings() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = sdk_group(&park, dir.path(), 1).await;
    let a = workers[0].clone();
    let tags = Value::List(vec![Value::Text("slow".into())]);
    let failfast = tokio::spawn(async move { call(&a, "probe.failfast", vec![tags]).await });
    // `fail` fails only once `slow` waits, so both are in flight.
    park.until(|s| s.parked.contains_key("gate") && s.parked.contains_key("slow"))
        .await;
    park.release("gate", "go");
    // `slow` is never released: the failure ends the join all the same,
    // and the join drops the wait, which runs in place and so hears it.
    let failed = answer(failfast.await.unwrap()).unwrap_err();
    assert!(failed.contains("failed on purpose"), "{failed}");
    park.until(|s| s.dropped.contains("slow")).await;
    assert!(park.parked().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the SDK guest, named by NOXERVE_SDK_GUEST"]
async fn a_gather_cancels_what_it_no_longer_needs() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = sdk_group(&park, dir.path(), 1).await;
    let a = workers[0].clone();
    let me = a.id();
    let tags = Value::List(vec![Value::Text("t1".into()), Value::Text("t2".into())]);
    let first = tokio::spawn(async move { call(&a, "probe.first", vec![tags]).await });
    park.until(|s| s.parked.len() == 2).await;
    park.release("t1", "one");
    let got = answer(first.await.unwrap()).unwrap();
    assert_eq!(text(&got), format!("{me}:one"));
    // `first` no longer needs the other call: it drops it, and the wait,
    // in place, hears that its caller went away.
    park.until(|s| s.dropped.contains("t2")).await;
    assert!(park.parked().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the SDK guest, named by NOXERVE_SDK_GUEST"]
async fn a_call_ends_by_the_deadline_of_the_call_it_runs_for() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = sdk_group(&park, dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let to_b = key_of(&workers, b.id());
    // The deadline passes only once `b` waits.
    hold(&workers, true);
    let args = vec![Value::Bytes(to_b), Value::Text("inherited".into())];
    let asking = {
        let a = a.clone();
        tokio::spawn(
            async move { call_within(&a, "probe.ask", args, Duration::from_millis(300)).await },
        )
    };
    park.until(|s| s.parked.contains_key("inherited")).await;
    hold(&workers, false);
    // `a` hears its deadline pass, or the failure of the call it made.
    match asking.await.unwrap() {
        Err(late) => assert_eq!(late.kind, FailureKind::Timeout, "{late}"),
        Ok(got) => {
            let failed = answer(Ok(got)).unwrap_err();
            assert!(failed.contains("ancelled"), "{failed}");
        }
    }
    park.until(|s| s.dropped.contains("inherited")).await;
    assert!(park.parked().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the SDK guest, named by NOXERVE_SDK_GUEST"]
async fn within_ends_a_call_sooner_and_never_extends_it() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = sdk_group(&park, dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let to_b = key_of(&workers, b.id());
    // Sooner: the call ends by its own bound, and the guest hears that it
    // was cancelled. The bound passes only once `b` waits.
    hold(&workers, true);
    let soon = Duration::from_millis(200).as_nanos() as i64;
    let args = vec![
        Value::Bytes(to_b.clone()),
        Value::Text("sooner".into()),
        Value::Int(soon),
    ];
    let sooner = {
        let a = a.clone();
        tokio::spawn(async move { call(&a, "probe.within", args).await })
    };
    park.until(|s| s.parked.contains_key("sooner")).await;
    hold(&workers, false);
    let failed = answer(sooner.await.unwrap()).unwrap_err();
    assert!(failed.contains("ancelled"), "{failed}");
    park.until(|s| s.dropped.contains("sooner")).await;
    // Never later: a bound of an hour does not outlive the call it runs
    // for, which ends soon.
    hold(&workers, true);
    let hour = Duration::from_secs(3600).as_nanos() as i64;
    let args = vec![
        Value::Bytes(to_b),
        Value::Text("later".into()),
        Value::Int(hour),
    ];
    let later = {
        let a = a.clone();
        tokio::spawn(async move {
            call_within(&a, "probe.within", args, Duration::from_millis(300)).await
        })
    };
    park.until(|s| s.parked.contains_key("later")).await;
    hold(&workers, false);
    match later.await.unwrap() {
        Err(late) => assert_eq!(late.kind, FailureKind::Timeout, "{late}"),
        Ok(got) => {
            let failed = answer(Ok(got)).unwrap_err();
            assert!(failed.contains("ancelled"), "{failed}");
        }
    }
    park.until(|s| s.dropped.contains("later")).await;
    assert!(park.parked().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the SDK guest, named by NOXERVE_SDK_GUEST"]
async fn a_bound_past_the_hosts_limit_leaves_the_inherited_deadline() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = sdk_group(&park, dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let to_b = key_of(&workers, b.id());
    // `.within(Duration::MAX)` is longer than the host takes, and says
    // nothing the call it runs for does not: the call goes out, and ends
    // by the deadline it inherits, which passes only once `b` waits.
    hold(&workers, true);
    let args = vec![Value::Bytes(to_b), Value::Text("forever".into())];
    let forever = {
        let a = a.clone();
        tokio::spawn(async move {
            call_within(&a, "probe.forever", args, Duration::from_millis(300)).await
        })
    };
    park.until(|s| s.parked.contains_key("forever")).await;
    hold(&workers, false);
    match forever.await.unwrap() {
        Err(late) => assert_eq!(late.kind, FailureKind::Timeout, "{late}"),
        Ok(got) => {
            let failed = answer(Ok(got)).unwrap_err();
            assert!(failed.contains("ancelled"), "{failed}");
        }
    }
    park.until(|s| s.dropped.contains("forever")).await;
    assert!(park.parked().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the SDK guest, named by NOXERVE_SDK_GUEST"]
async fn a_nested_call_has_the_deadline_of_its_call_or_a_sooner_one() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = sdk_group(&park, dir.path(), 1).await;
    let a = &workers[0];
    // No tick counts meanwhile, so the deadlines compare as the host
    // gives them.
    hold(&workers, true);
    let ticks = |shorten: Value| async move {
        let got = call_within(a, "probe.nests", vec![shorten], Duration::from_secs(60)).await;
        let tick = |v: &Value| match v {
            Value::Int(t) => *t as u64,
            other => panic!("a deadline: {other:?}"),
        };
        match answer(got).unwrap() {
            Value::List(both) if both.len() == 2 => (tick(&both[0]), tick(&both[1])),
            other => panic!("two deadlines: {other:?}"),
        }
    };
    let (outer, inner) = ticks(Value::Null).await;
    assert_eq!(inner, outer);
    let hour = Duration::from_secs(3600).as_nanos() as i64;
    let (outer, inner) = ticks(Value::Int(hour)).await;
    assert_eq!(inner, outer);
    let second = Duration::from_secs(1).as_nanos() as i64;
    let (outer, inner) = ticks(Value::Int(second)).await;
    assert!(inner < outer, "{inner} {outer}");
    hold(&workers, false);
}
