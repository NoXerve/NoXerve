//! The close of a link over real QUIC: a live peer acknowledges what it
//! was sent whether its program reads or not, so a leave's end that wrote
//! everything closes the link without cutting it; a peer that stopped is
//! cut within two rounds of membership; and a refused peer reads why.
//!
//! QUIC runs on the real clock, and so do these tests. Each peer runs in a
//! runtime of its own, so that a test can stop it whole.

// The tests act as programs do: they start tasks and wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::future::Future;

use noxerve_net::{Link as _, QuicLink};

use super::super::tests::alone;
use super::*;

/// Fails a test instead of hanging it, well before QUIC's own idle limit
/// of 30 seconds could end a wait.
async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("timed out")
}

/// A worker alone in its group, started, so that membership counts its
/// rounds.
fn started() -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
    let (mesh, jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    mesh.start(
        vec![],
        "quic://127.0.0.1:1".into(),
        (vec![], None),
        None,
        Default::default(),
    );
    (mesh, jobs)
}

/// A runtime for one peer, which the test can stop at once.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap()
}

/// A QUIC link from `mesh` to a peer that `peer` runs: the mesh's end,
/// adopted, and the peer's end, whose program reads nothing until the
/// test does.
async fn linked(
    mesh: &Arc<Mesh>,
    peer: &tokio::runtime::Runtime,
) -> (Arc<Link>, Arc<dyn Connection>) {
    let (at, listening) = oneshot::channel();
    let (end, accepted) = oneshot::channel();
    peer.spawn(async move {
        let link = QuicLink::new(&PeerKey::generate().unwrap()).unwrap();
        let listener = link
            .listen(&"quic://127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let _ = at.send(listener.local_addr());
        let conn: Arc<dyn Connection> = Arc::from(listener.accept().await.unwrap());
        let _ = end.send(conn);
        // The endpoint lives as long as the peer's runtime.
        std::future::pending::<()>().await;
        drop((link, listener));
    });
    let at = within(listening).await.unwrap();
    let mine = QuicLink::new(&mesh.key).unwrap();
    let conn = within(mine.connect(&at, None)).await.unwrap();
    let theirs = within(accepted).await.unwrap();
    (mesh.adopt(conn), theirs)
}

/// A frame for a link to carry.
fn frame(id: u64) -> Frame {
    Frame::Join(wire::Join { id, holds: false })
}

/// Takes every frame from `end` until the link closes normally.
async fn take_all(end: &dyn Connection) -> Vec<Frame> {
    let mut frames = Vec::new();
    while let Some(bytes) = end.recv().await.unwrap() {
        frames.push(wire::decode(&bytes).unwrap());
    }
    frames
}

/// Leaves `mesh` from the start of a round, and returns how many rounds
/// of membership began until the leave ended.
async fn leave_counting_rounds(mesh: &Arc<Mesh>) -> u64 {
    let mut rounds = mesh.leaving.rounds.subscribe();
    within(rounds.changed()).await.unwrap();
    let before = *rounds.borrow_and_update();
    within(mesh.leave()).await;
    *mesh.leaving.rounds.borrow() - before
}

/// A peer whose program reads nothing still acknowledges what fit in the
/// credit it gave: the leave's end closes the link once the frames are
/// written, without the cut that a whole round without progress brings,
/// and the peer reads them all and then the end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_that_reads_nothing_has_every_frame_at_the_end() {
    let (mesh, _jobs) = started();
    let peer = runtime();
    let (link, theirs) = linked(&mesh, &peer).await;
    for id in 1..=32 {
        link.post(&frame(id)).unwrap();
    }
    within(link.written()).await;
    let rounds = leave_counting_rounds(&mesh).await;
    assert!(rounds < 2, "the link was cut after {rounds} rounds");
    let frames = within(take_all(&*theirs)).await;
    assert!(matches!(frames[0], Frame::Hello(_)), "{frames:?}");
    assert_eq!(frames[1..], (1..=32).map(frame).collect::<Vec<_>>());
    peer.shutdown_background();
}

/// A peer that stopped acknowledges nothing: its runtime ended with its
/// endpoint, and sent no close. The leave's end cuts its link within two
/// rounds of membership, where a close would wait for QUIC's idle limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_that_stopped_is_cut_within_two_rounds() {
    let (mesh, _jobs) = started();
    let peer = runtime();
    let (link, _theirs) = linked(&mesh, &peer).await;
    for id in 1..=32 {
        link.post(&frame(id)).unwrap();
    }
    within(link.written()).await;
    peer.shutdown_background();
    let rounds = leave_counting_rounds(&mesh).await;
    assert!(rounds <= 2, "the link was cut after {rounds} rounds");
    assert!(link.is_closed());
}

/// A refused peer reads the refusal, and then the end, also when it reads
/// only once this worker has closed the link.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_peer_reads_the_refusal_over_quic() {
    let (mesh, _jobs) = started();
    let peer = runtime();
    let (link, theirs) = linked(&mesh, &peer).await;
    let mut hello = Mesh::hello_from("org.example.refused", "", "", 7, &[], &Detail::default());
    hello.version = wire::VERSION + 1;
    let hello = wire::encode(&Frame::Hello(hello)).unwrap();
    within(theirs.send(hello)).await.unwrap();
    within(link.gone()).await;
    let frames = within(take_all(&*theirs)).await;
    assert!(matches!(frames[0], Frame::Hello(_)), "{frames:?}");
    assert!(
        matches!(&frames[1..], [Frame::Refused(r)] if r.reason == RefusedReason::Denied),
        "{frames:?}"
    );
    peer.shutdown_background();
}
