//! The embedding API in one process: native workers that admit each other
//! with a shared secret, join, call each other both ways, lend callables,
//! share a map and a register, announce updates and leave; and a client
//! that calls them.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use noxerve_runtime::client::{Client, ClientError, Connect};
use noxerve_runtime::{
    Decision, Event, FailureKind, Functions, Gone, Grants, JoinError, RefusedReason, Reply, Role,
    SharedSecret, Value, Worker, WorkerError,
};
use tokio::sync::broadcast;

const SECRET: &[u8] = b"open sesame, the shared secret";

fn functions() -> Functions {
    let count = Arc::new(AtomicI64::new(0));
    Functions::new()
        .add("pair.hello", |req| async move {
            let name = req.text(0)?;
            Ok(Reply::new(Value::Text(format!(
                "hello, {name}, from worker {}",
                req.worker.id()
            ))))
        })
        .add("pair.counter", move |req| {
            let count = count.clone();
            async move {
                let callable = req.worker.callable(move |_| {
                    let count = count.clone();
                    async move {
                        Ok(Reply::new(Value::Int(
                            count.fetch_add(1, Ordering::SeqCst) + 1,
                        )))
                    }
                })?;
                Ok(Reply::callable(callable))
            }
        })
        // Invokes the callable it is given, wherever its owner is.
        .add("pair.apply", |req| async move {
            let callable = req.callable(0)?;
            req.worker.invoke(&callable, Value::Null, vec![]).await
        })
        .add("pair.whoami", |req| async move {
            Ok(Reply::new(Value::Int(req.worker.id() as i64)))
        })
}

async fn worker(name: &str, secret: &[u8], join: Option<&str>) -> Result<Worker, WorkerError> {
    let mut b = Worker::builder("org.example.pair")
        .shared_secret(
            SharedSecret::new(secret).unwrap(),
            Grants::ADMIT_AND_CONNECT,
        )
        .detail("name", name)
        .map("notes")
        .register("topic")
        .admit(|p| {
            if p.shared_secret == Some(true) {
                Decision::Allow
            } else {
                Decision::Deny(format!(
                    "{} needs the shared secret",
                    match p.role {
                        Role::Client => "a client",
                        Role::Worker { .. } => "a worker",
                    }
                ))
            }
        })
        .functions(functions());
    if let Some(addr) = join {
        b = b.join(addr);
    }
    b.start().await
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    for _ in 0..200 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting until {what}");
}

async fn next(
    events: &mut broadcast::Receiver<Event>,
    what: &str,
    pick: impl Fn(&Event) -> bool,
) -> Event {
    let wait = async {
        loop {
            let e = events.recv().await.expect("events flow");
            if pick(&e) {
                return e;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), wait)
        .await
        .unwrap_or_else(|_| panic!("no event: {what}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn native_workers_pair_call_lend_share_and_leave() {
    let a = worker("a", SECRET, None).await.unwrap();
    let at = a.addrs()[0].clone();
    let mut events = a.events();

    // A wrong secret is refused, with the reason.
    let refused = worker("intruder", b"a wrong guess of the secret", Some(&at))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &refused,
            WorkerError::Join(JoinError::Refused {
                reason: RefusedReason::Denied,
                message,
                ..
            }) if message == "a worker needs the shared secret"
        ),
        "{refused}"
    );

    let b = worker("b", SECRET, Some(&at)).await.unwrap();
    let admitted = b.admitted().expect("b joined through a");
    assert_eq!(admitted.worker, b.id());
    assert_eq!(admitted.members, vec![a.id()]);
    let joined = next(&mut events, "b joins", |e| matches!(e, Event::Joined(_))).await;
    let Event::Joined(info) = joined else {
        unreachable!()
    };
    assert_eq!(info.worker, b.id());
    assert_eq!(info.detail["name"], "b");
    assert_eq!(info.addrs, b.addrs());
    until("both see both", async || {
        a.peers().len() == 2 && b.peers().len() == 2
    })
    .await;

    // Calls, both ways.
    let hi = a
        .call(b.id(), "pair.hello", vec![Value::Text("a".into())], vec![])
        .await
        .unwrap();
    assert_eq!(
        hi.value,
        Value::Text(format!("hello, a, from worker {}", b.id()))
    );
    let hi = b
        .call(a.id(), "pair.hello", vec![Value::Text("b".into())], vec![])
        .await
        .unwrap();
    assert_eq!(
        hi.value,
        Value::Text(format!("hello, b, from worker {}", a.id()))
    );
    let missing = b
        .call(a.id(), "pair.nope", vec![], vec![])
        .await
        .unwrap_err();
    assert_eq!(missing.kind, FailureKind::NotFound);

    // A lends B a callable; B invokes it, and A frees it when B drops it.
    let counter = b
        .call(a.id(), "pair.counter", vec![], vec![])
        .await
        .unwrap()
        .into_callable()
        .unwrap();
    assert_eq!(counter.name().owner, a.id());
    for n in 1..=2 {
        let got = b.invoke(&counter, Value::Null, vec![]).await.unwrap();
        assert_eq!(got.value, Value::Int(n));
    }
    // B passes it back to A in an argument; A invokes its own callable.
    let got = b
        .call(
            a.id(),
            "pair.apply",
            vec![Value::Callable(noxerve_runtime::datatype::CallableIndex(0))],
            vec![counter.clone()],
        )
        .await
        .unwrap();
    assert_eq!(got.value, Value::Int(3));
    // A native callable of B's, applied by A.
    let mine = b
        .callable(|req| async move {
            Ok(Reply::new(Value::Text(format!(
                "b's own, on {}",
                req.worker.id()
            ))))
        })
        .unwrap();
    let got = b
        .call(
            a.id(),
            "pair.apply",
            vec![Value::Callable(noxerve_runtime::datatype::CallableIndex(0))],
            vec![mine.clone()],
        )
        .await
        .unwrap();
    assert_eq!(got.value, Value::Text(format!("b's own, on {}", b.id())));
    drop((counter, mine));
    until("the tables are empty", async || {
        a.table_sizes().1 == 0 && b.table_sizes().1 == 0
    })
    .await;

    // Routing by key, and broadcast.
    let key = (0..)
        .map(|i| format!("key-{i}").into_bytes())
        .find(|k| a.place(k, 1) == [b.id()])
        .unwrap();
    assert_eq!(b.place(&key, 1), [b.id()]);
    let routed = a
        .call_key(&key, "pair.whoami", vec![], vec![])
        .await
        .unwrap();
    assert_eq!(routed.value, Value::Int(b.id() as i64));
    let all = a.broadcast("pair.whoami", vec![], vec![]).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].0, b.id());
    assert_eq!(all[0].1.as_ref().unwrap().value, Value::Int(b.id() as i64));

    // A map written on A is read on B; a register written on B is read on
    // A. A callable kept in the map can be invoked by B.
    let note = Value::Text("from a".into());
    a.map("notes")
        .unwrap()
        .put(b"k", &note, vec![])
        .await
        .unwrap();
    let greeter = a
        .callable(|_| async { Ok(Reply::new(Value::Text("kept in state".into()))) })
        .unwrap();
    a.map("notes")
        .unwrap()
        .put(
            b"greeter",
            &Value::Callable(noxerve_runtime::datatype::CallableIndex(0)),
            vec![greeter],
        )
        .await
        .unwrap();
    // Each put sends a delta of its own, and deltas arrive when they do
    // (replication.md, map): B holding "k" says nothing of "greeter",
    // written after it, so B waits for both.
    let notes = b.map("notes").unwrap();
    until("b reads the note and the greeter", async || {
        notes.get(b"k").await.unwrap().map(|r| r.value) == Some(note.clone())
            && notes.get(b"greeter").await.unwrap().is_some()
    })
    .await;
    let kept = notes
        .get(b"greeter")
        .await
        .unwrap()
        .unwrap()
        .into_callable()
        .unwrap();
    let got = b.invoke(&kept, Value::Null, vec![]).await.unwrap();
    assert_eq!(got.value, Value::Text("kept in state".into()));
    b.register("topic")
        .unwrap()
        .put(b"now", &Value::Text("pairing".into()), vec![])
        .await
        .unwrap();
    let topic = a
        .register("topic")
        .unwrap()
        .get(b"now")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(topic.value, Value::Text("pairing".into()));
    assert!(a.map("topic").is_err());
    assert_eq!(
        a.register("nope").err().unwrap().kind,
        FailureKind::NotFound
    );

    // A client needs the secret too.
    let refused = Client::connect(&at, &Connect::default())
        .await
        .unwrap()
        .call("pair.whoami", vec![])
        .await
        .unwrap_err();
    assert!(
        matches!(
            refused,
            ClientError::Refused {
                reason: RefusedReason::Denied,
                ..
            }
        ),
        "{refused}"
    );
    let mut client = Client::connect(
        &at,
        &Connect::new().with_secret(SharedSecret::new(SECRET).unwrap()),
    )
    .await
    .unwrap();
    let got = client.call("pair.whoami", vec![]).await.unwrap();
    assert_eq!(got.value, Value::Int(a.id() as i64));
    client.close().await;

    // B announces a new detail; A sees it.
    b.update(
        vec![],
        [("name".to_string(), "b, ready".to_string())].into(),
    );
    let updated = next(&mut events, "b updates", |e| matches!(e, Event::Updated(_))).await;
    let Event::Updated(info) = updated else {
        unreachable!()
    };
    assert_eq!(info.detail["name"], "b, ready");
    assert_eq!(a.peer(b.id()).unwrap().detail["name"], "b, ready");

    // B leaves; A sees it go.
    let gone = b.id();
    b.shutdown().await;
    let left = next(&mut events, "b leaves", |e| matches!(e, Event::Left { .. })).await;
    assert_eq!(
        left,
        Event::Left {
            worker: gone,
            how: Gone::Left
        }
    );
    until("a is alone", async || a.peers() == [a.id()]).await;
    a.shutdown().await;
}
