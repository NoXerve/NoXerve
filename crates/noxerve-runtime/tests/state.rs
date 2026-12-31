//! Declared state as a program sees it: listing a map's keys, and a
//! register's compare-and-set and durability.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::time::Duration;

use noxerve_runtime::{FailureKind, Reply, Swap, Value, Worker};

async fn pair(
    service: &str,
    build: impl Fn(noxerve_runtime::WorkerBuilder) -> noxerve_runtime::WorkerBuilder,
) -> (Worker, Worker) {
    let a = build(Worker::builder(service).admit_any())
        .start()
        .await
        .unwrap();
    let b = build(Worker::builder(service).admit_any())
        .join(a.addrs()[0].clone())
        .start()
        .await
        .unwrap();
    b.view_complete().await;
    (a, b)
}

fn text(keys: &[Vec<u8>]) -> Vec<String> {
    keys.iter()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_map_lists_its_keys_by_prefix_in_pages() {
    let (a, b) = pair("org.example.keys", |w| w.map("users").register("one")).await;
    let users = a.map("users").unwrap();
    for k in ["user/3", "user/1", "group/1", "user/2", "user/4"] {
        users
            .put(k.as_bytes(), &Value::Int(1), vec![])
            .await
            .unwrap();
    }
    users.remove(b"user/2").await.unwrap();

    // The writer lists its own keys at once.
    let page = users.keys(b"user/", None, 2).await.unwrap();
    assert_eq!(text(&page.keys), ["user/1", "user/3"]);
    let page = users.keys(b"user/", page.next.as_deref(), 2).await.unwrap();
    assert_eq!(text(&page.keys), ["user/4"]);
    assert_eq!(page.next, None);

    // Another worker lists them once anti-entropy brings them.
    let other = b.map("users").unwrap();
    let mut listed = Vec::new();
    for _ in 0..100 {
        listed = Vec::new();
        let mut after = None;
        loop {
            let page = other.keys(b"user/", after.as_deref(), 1).await.unwrap();
            listed.extend(page.keys);
            match page.next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        // Anti-entropy may bring the puts before the removal.
        if text(&listed) == ["user/1", "user/3", "user/4"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(text(&listed), ["user/1", "user/3", "user/4"]);

    // A register lists no keys.
    let failure = a
        .register("one")
        .unwrap()
        .keys(b"", None, 10)
        .await
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::Invalid);
    b.shutdown().await;
    a.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_register_compares_and_sets() {
    let (a, b) = pair("org.example.cas", |w| w.register("deploy").map("m")).await;
    let ra = a.register("deploy").unwrap();
    let rb = b.register("deploy").unwrap();
    let int = |r: &Reply| match r.value {
        Value::Int(i) => i,
        ref v => panic!("{v:?}"),
    };

    // Nothing there yet: only a compare-and-set that expects nothing swaps.
    assert!(matches!(
        ra.compare_and_set(b"current", None, Some(&Value::Int(1)), vec![])
            .await
            .unwrap(),
        Swap::Done
    ));
    match rb
        .compare_and_set(b"current", None, Some(&Value::Int(2)), vec![])
        .await
        .unwrap()
    {
        Swap::Found(Some(r)) => assert_eq!(int(&r), 1),
        other => panic!("{other:?}"),
    }

    // Two at once from the same value: never both.
    let one = Value::Int(1);
    let (x, y) = tokio::join!(
        ra.compare_and_set(b"current", Some(&one), Some(&Value::Int(10)), vec![]),
        rb.compare_and_set(b"current", Some(&one), Some(&Value::Int(20)), vec![]),
    );
    let done: Vec<i64> = [(x, 10), (y, 20)]
        .into_iter()
        .filter_map(|(r, v)| matches!(r, Ok(Swap::Done)).then_some(v))
        .collect();
    assert!(done.len() <= 1, "both swapped");
    let now = int(&ra.get(b"current").await.unwrap().unwrap());
    if let [v] = done[..] {
        assert_eq!(now, v);
    }

    // A removed register holds nothing, as one never written.
    ra.remove(b"current").await.unwrap();
    assert!(matches!(
        rb.compare_and_set(b"current", None, Some(&Value::Int(3)), vec![])
            .await
            .unwrap(),
        Swap::Done
    ));
    assert_eq!(int(&ra.get(b"current").await.unwrap().unwrap()), 3);

    // A map does not compare and set.
    let failure = a
        .map("m")
        .unwrap()
        .compare_and_set(b"k", None, Some(&one), vec![])
        .await
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::Invalid);
    b.shutdown().await;
    a.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_register_survives_a_restart_of_every_worker_with_its_data() {
    let dir = tempfile::tempdir().unwrap();
    let service = "org.example.durable";
    let start = |i: usize, join: Option<String>| {
        let d = dir.path().join(format!("w{i}"));
        let mut b = Worker::builder(service)
            .admit_any()
            .key_file(d.join("key"))
            .data_dir(d.join("data"))
            .register("deploy");
        if let Some(j) = join {
            b = b.join(j);
        }
        b.start()
    };
    let group = async || {
        let a = start(0, None).await.unwrap();
        let at = a.addrs()[0].clone();
        let b = start(1, Some(at.clone())).await.unwrap();
        let c = start(2, Some(at)).await.unwrap();
        for w in [&a, &b, &c] {
            w.view_complete().await;
        }
        until_three(&a).await;
        [a, b, c]
    };

    let workers = group().await;
    let r = workers[1].register("deploy").unwrap();
    r.put(b"current", &Value::Text("generation 7".into()), vec![])
        .await
        .unwrap();
    for w in workers {
        w.shutdown().await;
    }

    // Every replica lost its memory; each reads its state back from disk.
    let workers = group().await;
    let got = workers[2]
        .register("deploy")
        .unwrap()
        .get(b"current")
        .await
        .unwrap()
        .expect("the value survived");
    assert_eq!(got.value, Value::Text("generation 7".into()));
    for w in workers {
        w.shutdown().await;
    }
}

/// A program may keep a handle on a worker after its shutdown. That start
/// opens no link any more: the group would take the link for one to the
/// start that follows with the same key, and its old replicas would answer.
/// It refuses the call itself, as nothing of it ran.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_has_left_reaches_nobody() {
    let (a, b) = pair("org.example.left", |b| b.register("r")).await;
    let rb = b.register("r").unwrap();
    rb.put(b"k", &Value::Int(1), vec![]).await.unwrap();
    let left = b.clone();
    b.shutdown().await;
    assert_eq!(left.table_sizes().0, 0, "links after the shutdown");
    let refused = left
        .call(a.id(), "f", vec![], vec![])
        .await
        .expect_err("it has left");
    assert_eq!(refused.kind, FailureKind::Refused, "{refused:?}");
    assert!(rb.get(b"k").await.is_err());
    assert_eq!(left.table_sizes().0, 0, "links after it was used");
    a.shutdown().await;
}

async fn until_three(w: &Worker) {
    for _ in 0..200 {
        if w.peers().len() == 3 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the group did not form");
}

/// A key that one worker used alone is pinned to that worker. Two workers
/// that join afterwards learn the pin before they answer, so an operation
/// that places the key over all three grows the set from the one worker
/// first, and never completes on the two joiners alone: every read sees
/// the write that completed before it.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_used_alone_stays_linearizable_as_workers_join() {
    let start = |join: Option<String>| {
        let mut b = Worker::builder("org.example.pin").admit_any().register("r");
        if let Some(j) = join {
            b = b.join(j);
        }
        b.start()
    };
    for round in 0..5 {
        let a = start(None).await.unwrap();
        a.view_complete().await;
        let ra = a.register("r").unwrap();
        assert!(ra.get(b"k").await.unwrap().is_none());
        let at = a.addrs()[0].clone();
        let b = start(Some(at.clone())).await.unwrap();
        let c = start(Some(at)).await.unwrap();
        for w in [&a, &b, &c] {
            w.view_complete().await;
            until_three(w).await;
        }
        let rb = b.register("r").unwrap();
        assert!(matches!(
            rb.compare_and_set(b"k", None, Some(&Value::Int(round)), vec![])
                .await
                .unwrap(),
            Swap::Done
        ));
        for (w, r) in [("a", &ra), ("c", &c.register("r").unwrap())] {
            let got = r.get(b"k").await.unwrap().map(|r| r.value);
            assert_eq!(
                got,
                Some(Value::Int(round)),
                "round {round}: {w} missed the write"
            );
        }
        c.shutdown().await;
        b.shutdown().await;
        a.shutdown().await;
    }
}

/// A worker that joins without state answers nothing until it has caught
/// up, and the worker it joined places a key's first set over both of them
/// meanwhile. Once caught up, the joiner learns that set as the key's
/// first, which no growth reached: it is pinned to it and answers as a
/// replica that missed every request, so operations of both workers
/// complete, instead of waiting for an install that no growth sends.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_set_that_names_a_worker_catching_up_completes() {
    for round in 0..5 {
        let a = Worker::builder("org.example.first")
            .admit_any()
            .register("r")
            .start()
            .await
            .unwrap();
        a.view_complete().await;
        let b = Worker::builder("org.example.first")
            .admit_any()
            .register("r")
            .join(a.addrs()[0].clone())
            .start()
            .await
            .unwrap();
        // The first set of each key is placed with both in view.
        for _ in 0..200 {
            if a.peers().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (ra, rb) = (a.register("r").unwrap(), b.register("r").unwrap());
        let value = Value::Int(round);
        let (put_a, put_b) =
            tokio::join!(ra.put(b"a", &value, vec![]), rb.put(b"b", &value, vec![]),);
        put_a.unwrap();
        put_b.unwrap();
        for r in [&ra, &rb] {
            for key in [b"a", b"b"] {
                let got = r.get(key).await.unwrap().map(|r| r.value);
                assert_eq!(got, Some(Value::Int(round)), "round {round}");
            }
        }
        b.shutdown().await;
        a.shutdown().await;
    }
}
