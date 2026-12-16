//! Membership as a program sees it: the advertised member address, the
//! signal that the view is complete, rejoining with the same key after a
//! restart, and draining.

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

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_listens_on_any_address_and_advertises_a_reachable_one() {
    // Bound to every interface, which nobody can dial: refused without an
    // advertised address.
    let refused = Worker::builder("org.example.advertise")
        .listen("quic://0.0.0.0:0")
        .start()
        .await
        .unwrap_err();
    assert!(matches!(refused, WorkerError::Invalid(_)), "{refused}");

    // Port 0 in the advertised address stands for the bound port.
    let a = Worker::builder("org.example.advertise")
        .listen("quic://0.0.0.0:0")
        .advertise("quic://127.0.0.1:0")
        .start()
        .await
        .unwrap();
    let member = a.addrs()[0].clone();
    assert!(member.starts_with("quic://127.0.0.1:"), "{member}");
    assert!(!member.ends_with(":0"), "{member}");

    let b = Worker::builder("org.example.advertise")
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
    let a = Worker::builder(service).start().await.unwrap();
    // A worker that starts a group has nothing to wait for.
    let view = tokio::time::timeout(Duration::from_secs(2), a.view_complete())
        .await
        .expect("a founder's view is complete at once");
    assert_eq!(view.members(), &[a.id()]);

    let at = a.addrs()[0].clone();
    let b = Worker::builder(service).join(&at).start().await.unwrap();
    b.view_complete().await;
    let c = Worker::builder(service).join(&at).start().await.unwrap();
    let mut events = c.events();
    assert!(!c.is_view_complete());
    let view = tokio::time::timeout(Duration::from_secs(10), c.view_complete())
        .await
        .expect("the view completes");
    let mut all = vec![a.id(), b.id(), c.id()];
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
