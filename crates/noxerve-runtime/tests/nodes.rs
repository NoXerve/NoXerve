//! Where workers run and how they leave: the node each worker's host names,
//! a client finding the worker on its own node, and a worker draining
//! before it leaves.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::time::Duration;

use noxerve_runtime::client::{Client, Connect, Options};
use noxerve_runtime::{Decision, Functions, Handover, Health, Law, Reply, Value, Worker};

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting until {what}");
}

/// `who` answers the worker id that ran it; `slow` does the same after a
/// second and a half.
fn functions() -> Functions {
    Functions::new()
        .add_with("w.who", Law::ReadOnly, |req| async move {
            Ok(Reply::new(Value::Int(req.worker.id() as i64)))
        })
        .add("w.slow", |req| async move {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            Ok(Reply::new(Value::Int(req.worker.id() as i64)))
        })
}

async fn three(service: &str) -> [Worker; 3] {
    let start = |node: &str, join: Option<String>| {
        let mut b = Worker::builder(service)
            .node(node)
            .admit(|_| Decision::Allow)
            .functions(functions());
        if let Some(j) = join {
            b = b.join(j);
        }
        b.start()
    };
    let a = start("node-1", None).await.unwrap();
    let at = a.addrs()[0].clone();
    let b = start("node-2", Some(at.clone())).await.unwrap();
    let c = start("node-3", Some(at)).await.unwrap();
    let all = [a, b, c];
    until("the group forms", || {
        all.iter().all(|w| w.peers().len() == 3)
    })
    .await;
    for w in &all {
        w.view_complete().await;
    }
    all
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_finds_the_worker_on_its_own_node() {
    let [a, b, c] = three("org.example.per-node").await;
    assert_eq!(a.node().as_deref(), Some("node-1"));
    until("nodes are known", || {
        a.on_node("node-3").is_some_and(|p| p.worker == c.id())
    })
    .await;
    assert!(a.on_node("node-9").is_none());

    // A client on node-2 asks any worker who runs where, and calls the
    // worker on its own node.
    let mut any = Client::connect(&a.addrs()[0], &Connect::default())
        .await
        .unwrap();
    let members = any.members().await.unwrap();
    assert_eq!(members.len(), 3);
    let mine = members
        .iter()
        .find(|m| m.node.as_deref() == Some("node-2"))
        .expect("a worker on node-2");
    assert_eq!(mine.worker, b.id());
    assert_eq!(mine.health, Health::Serving);
    let mut local = Client::connect(&mine.addrs[0], &Connect::default())
        .await
        .unwrap();
    let got = local.call("w.who", vec![]).await.unwrap();
    assert_eq!(got.value, Value::Int(b.id() as i64));

    for w in [a, b, c] {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_draining_worker_finishes_its_calls_and_gets_no_new_keyed_work() {
    let [a, b, c] = three("org.example.drain").await;

    // Keys that placement gives to c.
    let keys: Vec<Vec<u8>> = (0..1000u32)
        .map(|i| format!("k{i}").into_bytes())
        .filter(|k| a.place(k, 1) == [c.id()])
        .take(5)
        .collect();
    assert!(!keys.is_empty());

    // A call runs on c when it starts draining.
    let mut direct = Client::connect(&c.addrs()[0], &Connect::default())
        .await
        .unwrap();
    let running = tokio::spawn(async move { direct.call("w.slow", vec![]).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let gone = c.id();
    let drained = tokio::spawn(c.drain(Duration::from_secs(10)));

    until("the group hears c drains", || {
        [&a, &b]
            .iter()
            .all(|w| w.peer(gone).is_some_and(|p| p.health == Health::Draining))
    })
    .await;

    // Keyed work goes elsewhere while c still is a member.
    assert!(a.peers().contains(&gone));
    let mut client = Client::connect(&a.addrs()[0], &Connect::default())
        .await
        .unwrap();
    for key in &keys {
        let options = Options {
            key: Some(key.clone()),
            ..Options::default()
        };
        let got = client
            .call_with("w.who", vec![], &[], &options)
            .await
            .unwrap();
        assert_ne!(got.value, Value::Int(gone as i64), "c got new keyed work");
    }

    // So does work without a key that a worker chooses by load.
    let any = Options {
        any: true,
        ..Options::default()
    };
    for _ in 0..20 {
        let got = client.call_with("w.who", vec![], &[], &any).await.unwrap();
        assert_ne!(got.value, Value::Int(gone as i64), "c got new work by load");
        let got = b.call_any("w.who", vec![], vec![]).await.unwrap();
        assert_ne!(
            got.value,
            Value::Int(gone as i64),
            "c got a peer's work by load"
        );
    }

    // The call it ran finished, and then it left.
    let answer = running.await.unwrap().unwrap();
    assert_eq!(answer.value, Value::Int(gone as i64));
    let drained = drained.await.unwrap();
    assert_eq!(drained.running, 0);
    assert_eq!(drained.handover, Handover::Complete);
    until("c leaves", || !a.peers().contains(&gone)).await;

    for w in [a, b] {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_degraded_worker_gets_keyed_work_after_serving_ones() {
    let [a, b, c] = three("org.example.health").await;
    let key = (0..1000u32)
        .map(|i| format!("k{i}").into_bytes())
        .find(|k| a.place(k, 1) == [b.id()])
        .unwrap();
    b.set_health(Health::Degraded);
    assert_eq!(b.health(), Health::Degraded);
    until("a hears b is degraded", || {
        a.peer(b.id()).is_some_and(|p| p.health == Health::Degraded)
    })
    .await;
    let mut client = Client::connect(&a.addrs()[0], &Connect::default())
        .await
        .unwrap();
    let options = Options {
        key: Some(key),
        ..Options::default()
    };
    let got = client
        .call_with("w.who", vec![], &[], &options)
        .await
        .unwrap();
    assert_ne!(got.value, Value::Int(b.id() as i64));

    b.set_health(Health::Serving);
    until("a hears b serves again", || {
        a.peer(b.id()).is_some_and(|p| p.health == Health::Serving)
    })
    .await;
    let got = client
        .call_with("w.who", vec![], &[], &options)
        .await
        .unwrap();
    assert_eq!(got.value, Value::Int(b.id() as i64));
    for w in [a, b, c] {
        w.shutdown().await;
    }
}
