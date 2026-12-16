//! Clients on the worker's node, over a Unix socket: the worker learns who
//! they are from the kernel, admits them by it, and lends them a hold
//! that follows their connection.
#![cfg(unix)]

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noxerve_runtime::client::{
    Client, ClientError, Connect, FailureKind, HoldToken, LocalHoldAnswer, LocalHoldNews,
    LocalHoldOp, RefusedReason,
};
use noxerve_runtime::{Decision, Functions, HoldOptions, LocalPeer, Reply, Value, Worker};

const SERVICE: &str = "org.example.local";
const HOLD: &str = "leader";

/// The effective user id of this process: the owner of a directory it
/// creates.
fn my_uid(dir: &Path) -> u32 {
    std::fs::metadata(dir).unwrap().uid()
}

fn socket(dir: &Path) -> String {
    format!("unix://{}", dir.join("w.sock").display())
}

async fn connect(addr: &str) -> Client {
    Client::connect(addr, &Connect::default()).await.unwrap()
}

fn whoami() -> Functions {
    Functions::new().add("id.whoami", |req| async move {
        let local = req.local.map(|l| {
            Value::Map(
                [
                    ("uid".to_string(), Value::Int(l.uid.into())),
                    ("gid".to_string(), Value::Int(l.gid.into())),
                    (
                        "pid".to_string(),
                        l.pid.map_or(Value::Null, |p| Value::Int(p.into())),
                    ),
                ]
                .into(),
            )
        });
        Ok(Reply::new(local.unwrap_or(Value::Null)))
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn local_admission_sees_the_callers_uid_and_pid() {
    let dir = tempfile::tempdir().unwrap();
    let uid = my_uid(dir.path());
    let seen: Arc<Mutex<Vec<Option<LocalPeer>>>> = Arc::default();
    let log = seen.clone();
    let worker = Worker::builder(SERVICE)
        .listen(socket(dir.path()))
        .admit(move |p| {
            log.lock().unwrap().push(p.local);
            match p.local {
                Some(l) if l.uid == uid => Decision::Allow,
                _ => Decision::Deny("not this account".into()),
            }
        })
        .functions(whoami())
        .start()
        .await
        .unwrap();

    let mut c = connect(&socket(dir.path())).await;
    let me = c.call("id.whoami", vec![]).await.unwrap().value;
    let Value::Map(me) = me else { panic!("{me:?}") };
    assert_eq!(me["uid"], Value::Int(uid.into()));
    assert_eq!(me["pid"], Value::Int(i64::from(std::process::id())));
    let admitted = seen.lock().unwrap()[0].expect("the kernel named the client");
    assert_eq!(admitted.uid, uid);
    assert_eq!(admitted.pid, Some(std::process::id() as i32));
    c.close().await;
    worker.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_non_matching_uid_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let other = my_uid(dir.path()).wrapping_add(1);
    let worker = Worker::builder(SERVICE)
        .listen(socket(dir.path()))
        .admit(move |p| match p.local {
            Some(l) if l.uid == other => Decision::Allow,
            Some(l) => Decision::Deny(format!("uid {} may not call", l.uid)),
            None => Decision::Deny("not on this node".into()),
        })
        .functions(whoami())
        .start()
        .await
        .unwrap();

    let mut c = connect(&socket(dir.path())).await;
    match c.call("id.whoami", vec![]).await {
        Err(ClientError::Refused { reason, message }) => {
            assert_eq!(reason, RefusedReason::Denied);
            assert!(message.contains("may not call"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    worker.shutdown().await;
}

fn held(answer: LocalHoldAnswer) -> HoldToken {
    match answer {
        LocalHoldAnswer::Held { token } => token,
        other => panic!("not held: {other:?}"),
    }
}

fn key(t: HoldToken) -> (u64, u64) {
    (t.epoch, t.sequence)
}

const ACQUIRE: LocalHoldOp = LocalHoldOp::Acquire;

#[tokio::test(flavor = "multi_thread")]
async fn a_lent_hold_follows_its_client() {
    let dir = tempfile::tempdir().unwrap();
    // A lessee that asks nothing for 10 of the worker's rounds loses the
    // hold.
    let options = HoldOptions::new()
        .pace(Duration::from_millis(20))
        .confirm_every(5)
        .stop_after(10);
    let worker = Worker::builder(SERVICE)
        .admit_any()
        .listen(socket(dir.path()))
        .listen("quic://127.0.0.1:0")
        .data_dir(dir.path().join("data"))
        .hold_with(HOLD, options)
        .lend(HOLD)
        .start()
        .await
        .unwrap();
    let addr = socket(dir.path());

    // A client over QUIC has no local identity, and may not hold it.
    let mut remote = connect(&worker.addrs()[1]).await;
    match remote.hold(HOLD, ACQUIRE).await {
        Err(ClientError::Failed(f)) => assert_eq!(f.kind, FailureKind::Denied),
        other => panic!("{other:?}"),
    }
    remote.close().await;

    // A watcher hears who holds it.
    let mut watcher = connect(&addr).await;
    assert_eq!(
        watcher.hold(HOLD, LocalHoldOp::Watch).await.unwrap(),
        LocalHoldAnswer::Done
    );

    // A holds it, and a majority of the voters confirms its token.
    let mut a = connect(&addr).await;
    let t1 = held(a.hold(HOLD, ACQUIRE).await.unwrap());
    assert_eq!(t1.sequence, 0);
    assert_eq!(held(a.hold(HOLD, LocalHoldOp::Confirm).await.unwrap()), t1);
    let event = watcher.hold_event().await.unwrap();
    assert_eq!(
        event.event,
        LocalHoldNews::Holder {
            worker: worker.id(),
            token: t1
        }
    );

    // B waits while A holds it and keeps asking.
    let mut b = connect(&addr).await;
    assert_eq!(
        b.hold(HOLD, LocalHoldOp::Watch).await.unwrap(),
        LocalHoldAnswer::Done
    );
    assert_eq!(
        b.hold(HOLD, LocalHoldOp::Held).await.unwrap(),
        LocalHoldAnswer::NotHeld
    );
    let waiting = tokio::spawn(async move {
        let answer = b.hold(HOLD, ACQUIRE).await;
        (b, answer)
    });
    // A asks after each round of the worker, for many rounds.
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(held(a.hold(HOLD, LocalHoldOp::Held).await.unwrap()), t1);
    }
    assert!(!waiting.is_finished(), "B got the hold while A held it");
    match a.hold(HOLD, LocalHoldOp::Holder).await.unwrap() {
        LocalHoldAnswer::Holder(Some(h)) => {
            assert_eq!((h.worker, h.token, h.yours), (worker.id(), t1, true));
        }
        other => panic!("{other:?}"),
    }

    // A's connection closes: the worker releases at once, and B holds it
    // under a newer epoch.
    a.close().await;
    let (mut b, answer) = waiting.await.unwrap();
    let t2 = held(answer.unwrap());
    assert!(key(t2) > key(t1), "{t2:?} after {t1:?}");
    let held_event = b.hold_event().await.unwrap();
    assert_eq!(held_event.event, LocalHoldNews::Held(t2));

    // B stops asking: once 10 of the worker's rounds pass without a
    // question from B, the worker releases the hold, and C gets it.
    let mut c = connect(&addr).await;
    let t3 = held(c.hold(HOLD, ACQUIRE).await.unwrap());
    assert!(key(t3) > key(t2), "{t3:?} after {t2:?}");
    let lost = b.hold_event().await.unwrap();
    assert_eq!(lost.event, LocalHoldNews::Lost(t2));
    assert_eq!(
        b.hold(HOLD, LocalHoldOp::Held).await.unwrap(),
        LocalHoldAnswer::NotHeld
    );
    assert_eq!(
        b.hold(HOLD, LocalHoldOp::Release).await.unwrap(),
        LocalHoldAnswer::NotHeld
    );

    // C releases it; then nobody holds it.
    assert_eq!(
        c.hold(HOLD, LocalHoldOp::Release).await.unwrap(),
        LocalHoldAnswer::Done
    );
    assert_eq!(
        c.hold(HOLD, LocalHoldOp::Held).await.unwrap(),
        LocalHoldAnswer::NotHeld
    );
    assert!(worker.hold(HOLD).unwrap().held().is_none());

    // One attempt: a free hold is granted at once.
    let t4 = held(c.hold(HOLD, LocalHoldOp::Try).await.unwrap());
    assert!(key(t4) > key(t3));
    c.close().await;
    b.close().await;
    watcher.close().await;
    worker.shutdown().await;
}
