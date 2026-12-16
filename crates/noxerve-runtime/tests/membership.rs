//! Membership as a program sees it: the advertised member address, the
//! signal that the view is complete, rejoining with the same key after a
//! restart, and draining.

use std::time::Duration;

use noxerve_runtime::{Worker, WorkerError};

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
