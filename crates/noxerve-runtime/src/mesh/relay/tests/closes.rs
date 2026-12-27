//! Closes that must not be lost. The close of a stream that ends as soon
//! as it opened, which comes before whoever opened the stream takes it, is
//! kept for then and ends it there, and data for a stream nobody holds is
//! answered with a close.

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

/// `relay-data` for a stream the receiver does not hold, as from a hop
/// bridged onto a stream whose close was lost, is answered with
/// `relay-close` once per stream, and counted. No frame goes in silence,
/// and its sender always hears that the stream ended.
#[tokio::test(flavor = "multi_thread")]
async fn data_for_a_stream_nobody_holds_is_answered_with_one_close() {
    let [ka, kb] = keys();
    let a = start(ka, None).await;
    let b = start(kb, Some(&a.worker)).await;
    all_see(&[&a, &b]).await;
    whoami(&a, &b).await.unwrap();
    let link = pooled(&a, &b).expect("a pooled link to b");
    let data = |stream| {
        Frame::RelayData(RelayData {
            stream,
            opener: true,
            data: vec![1, 2, 3],
        })
    };
    for _ in 0..3 {
        link.post(&data(999)).unwrap();
    }
    link.post(&data(1000)).unwrap();
    // B reads the call after the frames, and answers it on the same link
    // after their closes, so by its answer A has heard them.
    whoami(&a, &b).await.unwrap();
    let mesh = a.worker.mesh();
    for stream in [999, 1000] {
        let closes = mesh.closes_of((link.id, stream, true));
        assert_eq!(
            closes, 1,
            "stream {stream}: b answered its data with {closes} closes"
        );
    }
    assert_eq!(
        b.worker.mesh().stray_frames(),
        4,
        "b did not count each frame"
    );
    for m in [b, a] {
        m.worker.shutdown().await;
    }
}
