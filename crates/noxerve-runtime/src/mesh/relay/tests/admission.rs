//! What a link tells before its ends are admitted: a peer that the end of
//! a relayed link does not admit learns nothing of it, as the end says
//! hello only once it has admitted the peer's; and the opener of a link
//! gives up on a peer that never says hello.

use super::*;
use crate::mesh::greet::{GREETED, RELAYED};
use crate::worker::Decision;
use noxerve_net::Link as _;

/// Whether `at` holds (the worker of `me`, the worker of `peer`).
fn holds(at: &Seen, me: &Member, peer: &Member) -> bool {
    let pair = (
        me.worker.mesh().key.peer_id(),
        peer.worker.mesh().key.peer_id(),
    );
    at.lock().unwrap().contains(&pair)
}

type Seen = std::sync::Mutex<Vec<(PeerId, PeerId)>>;

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_a_relayed_link_greets_only_a_peer_it_admits() {
    let [ka, kb, kc] = keys();
    let shunned = ka.peer_id();
    forbid_direct(ka.peer_id(), kc.peer_id());
    let a = start(ka, None).await;
    let b = start(kb, Some(&a.worker)).await;
    // C admits every peer but A.
    let counts = Arc::new(Counts::default());
    let worker = Worker::builder("org.test.relay")
        .admit(move |p| match p.peer == shunned {
            true => Decision::Deny("not this one".into()),
            false => Decision::Allow,
        })
        .key(kc)
        .functions(functions(counts.clone()))
        .join(b.worker.addrs()[0].clone())
        .start()
        .await
        .unwrap();
    let c = Member { worker, counts };
    sees(&c.worker, |n| n == 3).await;

    // A reaches C only through B, and C refuses it there.
    until("C takes a link from A through B", async || {
        let got = whoami(&a, &c).await;
        assert!(got.is_err(), "{got:?}");
        holds(&RELAYED, &c, &a)
    })
    .await;
    assert!(
        !holds(&GREETED, &c, &a),
        "C said hello to a peer it refused"
    );
    // B, which admits C, greeted it on the link C opened to join: hellos
    // on accepted links are seen.
    assert!(holds(&GREETED, &b, &c), "B's hello to C was not seen");

    for m in [c, b, a] {
        m.worker.shutdown().await;
    }
}

/// A peer that takes a link and never says hello is one that did not
/// answer: the opener gives up once a whole round of membership passes
/// without a frame, as for a refused link.
#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_never_says_hello_did_not_answer() {
    let [ka, silent, _] = keys();
    let a = start(ka, None).await;
    let quic = noxerve_net::QuicLink::new(&silent).unwrap();
    let listener = quic.listen(&"quic://127.0.0.1:0".parse().unwrap()).await;
    let listener = listener.unwrap();
    let at = listener.local_addr().to_string();
    let held = tokio::spawn(async move {
        let conn = listener.accept().await.unwrap();
        while let Ok(Some(_)) = conn.recv().await {}
    });

    let dialed = tokio::time::timeout(Duration::from_secs(20), a.worker.mesh().dial(&at)).await;
    let failure = dialed.expect("the dial waits for ever").err().unwrap();
    assert_eq!(failure.kind, FailureKind::Timeout, "{failure:?}");
    held.abort();
    a.worker.shutdown().await;
}
