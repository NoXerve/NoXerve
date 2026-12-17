//! Membership as a program sees it: the advertised member address, the
//! signal that the view is complete, rejoining with the same key after a
//! restart, and draining.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::time::Duration;

use noxerve_runtime::{Event, Worker, WorkerError};

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting until {what}");
}

#[tokio::test]
async fn a_worker_without_an_admission_decision_does_not_start() {
    let refused = Worker::builder("org.example.closed")
        .start()
        .await
        .unwrap_err();
    assert!(
        matches!(&refused, WorkerError::Invalid(why) if why.contains("admission decision")),
        "{refused}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_listens_on_any_address_and_advertises_a_reachable_one() {
    // Bound to every interface, which nobody can dial: refused without an
    // advertised address.
    let refused = Worker::builder("org.example.advertise")
        .admit_any()
        .listen("quic://0.0.0.0:0")
        .start()
        .await
        .unwrap_err();
    assert!(matches!(refused, WorkerError::Invalid(_)), "{refused}");

    // Port 0 in the advertised address stands for the bound port.
    let a = Worker::builder("org.example.advertise")
        .admit_any()
        .listen("quic://0.0.0.0:0")
        .advertise("quic://127.0.0.1:0")
        .start()
        .await
        .unwrap();
    let member = a.addrs()[0].clone();
    assert!(member.starts_with("quic://127.0.0.1:"), "{member}");
    assert!(!member.ends_with(":0"), "{member}");

    let b = Worker::builder("org.example.advertise")
        .admit_any()
        .join(&member)
        .start()
        .await
        .unwrap();
    until("both see each other", || {
        a.peers().len() == 2 && b.peers().len() == 2
    })
    .await;
    assert_eq!(b.peer(a.id()).unwrap().addrs[0], member);
    b.shutdown().await;
    a.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_view_completes_once_gossip_settles() {
    let service = "org.example.complete";
    let a = Worker::builder(service).admit_any().start().await.unwrap();
    // A worker that starts a group has nothing to wait for.
    let view = tokio::time::timeout(Duration::from_secs(2), a.view_complete())
        .await
        .expect("a founder's view is complete at once");
    assert_eq!(view.members(), &[a.id()]);

    let at = a.addrs()[0].clone();
    let b = Worker::builder(service)
        .admit_any()
        .join(&at)
        .start()
        .await
        .unwrap();
    b.view_complete().await;
    let c = Worker::builder(service)
        .admit_any()
        .join(&at)
        .start()
        .await
        .unwrap();
    let mut events = c.events();
    assert!(!c.is_view_complete());
    let view = tokio::time::timeout(Duration::from_secs(10), c.view_complete())
        .await
        .expect("the view completes");
    let mut all = [a.id(), b.id(), c.id()];
    all.sort_unstable();
    assert_eq!(view.members(), &all[..]);
    assert!(c.is_view_complete());
    // The event came too, with the same view.
    let event = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Ok(Event::ViewComplete(v)) = events.recv().await {
                return v;
            }
        }
    })
    .await
    .expect("the event came");
    assert_eq!(event.members(), &all[..]);
    for w in [c, b, a] {
        w.shutdown().await;
    }
}

/// Run by [`a_worker_that_restarts_with_its_key_is_admitted_again`] in a
/// process of its own, which it kills: a worker with the key in
/// `NOXERVE_TEST_KEY` that joins `NOXERVE_TEST_JOIN` and runs until killed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run as a child process by the restart test"]
async fn restarting_child() {
    let (Ok(key), Ok(join)) = (
        std::env::var("NOXERVE_TEST_KEY"),
        std::env::var("NOXERVE_TEST_JOIN"),
    ) else {
        return;
    };
    let _worker = Worker::builder(RESTART_SERVICE)
        .admit_any()
        .key_file(key)
        .join(join)
        .start()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(600)).await;
}

const RESTART_SERVICE: &str = "org.example.restart";

fn spawn_child(key: &std::path::Path, join: &str) -> std::process::Child {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["restarting_child", "--exact", "--ignored", "--nocapture"])
        .env("NOXERVE_TEST_KEY", key)
        .env("NOXERVE_TEST_JOIN", join)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_restarts_with_its_key_is_admitted_again() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("child.key");
    let key = noxerve_runtime::PeerKey::generate().unwrap();
    key.save(&key_path).unwrap();
    let child_id = noxerve_runtime::worker_id(&key.peer_id());

    let a = Worker::builder(RESTART_SERVICE)
        .admit_any()
        .start()
        .await
        .unwrap();
    let at = a.addrs()[0].clone();
    let mut events = a.events();
    let alive = |a: &Worker| a.peers().contains(&child_id);
    let answers = async |a: &Worker| a.call(child_id, "functions", vec![], vec![]).await.is_ok();

    // It crashes and restarts before the group notices.
    let mut child = spawn_child(&key_path, &at);
    until("the child joins", || alive(&a)).await;
    child.kill().unwrap();
    child.wait().unwrap();
    let mut child = spawn_child(&key_path, &at);
    for _ in 0..200 {
        if answers(&a).await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(answers(&a).await, "the restarted child answers");
    // It stays: nobody declares the earlier process failed and takes the
    // restarted one with it.
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert!(alive(&a), "the restarted child is still in the view");
    assert!(answers(&a).await);
    while let Ok(e) = events.try_recv() {
        assert!(
            !matches!(e, Event::Left { worker, .. } if worker == child_id),
            "the group did not lose the restarted child"
        );
    }

    // It crashes, the group declares it failed, and it comes back.
    child.kill().unwrap();
    child.wait().unwrap();
    until("the group declares the child failed", || !alive(&a)).await;
    let mut child = spawn_child(&key_path, &at);
    until("the child is back", || alive(&a)).await;
    assert!(answers(&a).await);
    child.kill().unwrap();
    child.wait().unwrap();
    a.shutdown().await;
}
