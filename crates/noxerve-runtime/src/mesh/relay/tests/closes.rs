//! A stream that ends as soon as it opened: the close that comes before
//! whoever opened the stream takes it is kept for then, and ends it there.

use super::*;

/// The end closes a stream as soon as it opened it, and the close comes
/// to the relay between the end's answer and the bridge, every time:
/// the relay keeps the close for then, refuses the stream and holds no
/// half of it, so its opener hears the refusal and waits on no stream
/// that is gone. No answered open is left behind.
#[tokio::test(flavor = "multi_thread")]
async fn a_close_that_comes_before_the_bridge_ends_the_stream() {
    let [ka, kb, kc] = keys();
    forbid_direct(ka.peer_id(), kc.peer_id());
    let a = start(ka, None).await;
    let b = start(kb, Some(&a.worker)).await;
    let c = start(kc, Some(&b.worker)).await;
    all_see(&[&a, &b, &c]).await;
    c.worker.mesh().close_next_end();
    let over = b.worker.mesh().hold_next_gap(c.worker.mesh().key.peer_id());
    let (mesh, to) = (a.worker.mesh().clone(), c.worker.id());
    let opened = tokio::spawn(async move { mesh.relay_to(to).await.map(|l| l.via) });
    let (key, next_key) = over.await.expect("b passed on no stream to c");
    for half in [key, next_key] {
        assert!(
            !b.worker.mesh().holds_stream(half),
            "b bridged a stream its next hop had closed: {half:?}"
        );
    }
    let failure = opened.await.unwrap().unwrap_err();
    assert!(failure.message.contains("closed the stream"), "{failure:?}");
    for m in [&a, &b, &c] {
        assert_eq!(
            m.worker.mesh().relay_answered(),
            0,
            "an answered open is left"
        );
    }
    for m in [c, b, a] {
        m.worker.shutdown().await;
    }
}
