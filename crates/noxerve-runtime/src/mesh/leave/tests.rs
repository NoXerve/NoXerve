//! The waits of a worker that leaves end on events, never on a time: its
//! goodbye is queued on the link that opens for it, and each link closes
//! once its frames are written, or it closed, or membership declared its
//! peer dead.
//!
//! The pacer runs on tokio's paused clock, so a test waits as many ticks as
//! it says, at once and the same in every run.

// The tests act as programs do: they start tasks and wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::sync::atomic::AtomicUsize;

use noxerve_membership::{Message, Status, Update};

use super::super::tests::{alone, alone_on};
use super::*;
use crate::driver::{BoxFuture, Link as Links, OsPlatform, Tokio};
use crate::serve::ServeError;

/// One end of an in-memory link that holds `room` frames each way: a send
/// waits while the other end has not taken them. It counts the frames it
/// takes, and closing it ends the other end's frames.
struct End {
    peer: PeerId,
    out: Mutex<Option<mpsc::Sender<Bytes>>>,
    into: tokio::sync::Mutex<mpsc::Receiver<Bytes>>,
    took: Arc<AtomicUsize>,
}

impl End {
    /// The frames this end took so far.
    fn took(&self) -> Arc<AtomicUsize> {
        self.took.clone()
    }
}

/// Two ends of a link between `a` and `b`, each end named by its peer.
fn pair(a: PeerId, b: PeerId, room: usize) -> (End, End) {
    let (to_b, from_a) = mpsc::channel(room);
    let (to_a, from_b) = mpsc::channel(room);
    let end = |peer, out, into| End {
        peer,
        out: Mutex::new(Some(out)),
        into: tokio::sync::Mutex::new(into),
        took: Arc::default(),
    };
    (end(b, to_b, from_b), end(a, to_a, from_a))
}

#[async_trait::async_trait]
impl Connection for End {
    fn peer_id(&self) -> PeerId {
        self.peer
    }
    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        let out = self.out.lock().unwrap().clone();
        let out = out.ok_or(LinkError::Closed)?;
        out.send(frame).await.map_err(|_| LinkError::Closed)
    }
    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        let frame = self.into.lock().await.recv().await;
        if frame.is_some() {
            self.took.fetch_add(1, Ordering::Relaxed);
        }
        Ok(frame)
    }
    async fn close(&self) {
        self.out.lock().unwrap().take();
    }
}

/// Waits `n` ticks of `mesh`'s pacer, also once it stopped.
async fn ticks(mesh: &Arc<Mesh>, n: u64) {
    mesh.driver.until(mesh.driver.after(n)).await;
}

/// Leaves, in a task of its own.
fn leave(mesh: &Arc<Mesh>) -> tokio::task::JoinHandle<Handover> {
    let mesh = mesh.clone();
    tokio::spawn(async move { mesh.leave().await })
}

/// A frame for a link to carry.
fn frame(id: u64) -> Frame {
    Frame::Join(wire::Join { id })
}

/// Takes every frame from `end` until the link closes.
async fn take_all(end: &End) -> Vec<Frame> {
    let mut frames = Vec::new();
    while let Ok(Some(bytes)) = end.recv().await {
        frames.push(wire::decode(&bytes).unwrap());
    }
    frames
}

/// A worker closes a link once the link took every frame queued on it,
/// however many ticks that takes: a peer that is slow to read loses
/// nothing.
#[tokio::test(start_paused = true)]
async fn a_link_closes_once_its_frames_are_written() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    let peer = PeerKey::generate().unwrap().peer_id();
    let (mine, theirs) = pair(mesh.key.peer_id(), peer, 1);
    let link = mesh.adopt(Box::new(mine));
    for id in 1..=3 {
        link.post(&frame(id)).unwrap();
    }
    let leaving = leave(&mesh);
    ticks(&mesh, 2_000).await;
    assert!(mesh.driver.stopped());
    assert!(
        !leaving.is_finished(),
        "the worker closed a link whose frames were not written"
    );
    // The peer reads: the hello and the three frames, then the end.
    let frames = take_all(&theirs).await;
    assert!(matches!(frames[0], Frame::Hello(_)), "{frames:?}");
    assert_eq!(frames[1..], [frame(1), frame(2), frame(3)]);
    assert_eq!(leaving.await.unwrap(), Handover::Complete);
}

/// A link that takes no frame ends the wait once it closes: the worker
/// does not wait for frames that can no longer go out.
#[tokio::test(start_paused = true)]
async fn a_link_that_takes_no_frame_ends_the_wait_once_it_closes() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    let peer = PeerKey::generate().unwrap().peer_id();
    let (mine, theirs) = pair(mesh.key.peer_id(), peer, 1);
    let link = mesh.adopt(Box::new(mine));
    for id in 1..=3 {
        link.post(&frame(id)).unwrap();
    }
    let leaving = leave(&mesh);
    ticks(&mesh, 2_000).await;
    assert!(!leaving.is_finished(), "the worker gave a link up");
    // The peer's end goes away, with the frames it held.
    drop(theirs);
    assert_eq!(leaving.await.unwrap(), Handover::Complete);
    assert!(link.is_closed());
}

/// Two starts that end at once, each with frames for the other that its
/// link cannot hold yet, write them all and close: a start that is over
/// still reads, though it acts on nothing.
#[tokio::test(start_paused = true)]
async fn two_starts_that_end_at_once_write_each_other_everything() {
    let (a, _a_jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    let (b, _b_jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    let (at_a, at_b) = pair(a.key.peer_id(), b.key.peer_id(), 1);
    let (a_took, b_took) = (at_a.took(), at_b.took());
    let (to_b, to_a) = (a.adopt(Box::new(at_a)), b.adopt(Box::new(at_b)));
    for id in 1..=4 {
        to_b.post(&frame(id)).unwrap();
        to_a.post(&frame(id)).unwrap();
    }
    // Both are over before either link carries a frame.
    tokio::join!(a.end(), b.end());
    // Each took the other's hello and four frames.
    assert_eq!(a_took.load(Ordering::Relaxed), 5);
    assert_eq!(b_took.load(Ordering::Relaxed), 5);
}

/// Links whose dials the test answers.
struct Dialed {
    dials: mpsc::UnboundedSender<oneshot::Sender<Result<Box<dyn Connection>, LinkError>>>,
}

impl Links for Dialed {
    fn listen<'a>(
        &'a self,
        addr: &'a LinkAddr,
    ) -> BoxFuture<'a, Result<Box<dyn Listener>, ServeError>> {
        Box::pin(async move { Err(ServeError::Invalid(format!("{addr}: no listener here"))) })
    }

    fn connect<'a>(
        &'a self,
        _addr: &'a LinkAddr,
    ) -> BoxFuture<'a, Result<Box<dyn Connection>, LinkError>> {
        let (answer, answered) = oneshot::channel();
        let asked = self.dials.send(answer);
        Box::pin(async move {
            asked.map_err(|_| LinkError::Closed)?;
            answered.await.map_err(|_| LinkError::Closed)?
        })
    }
}

/// The goodbye to a member without a link waits for the link that opens
/// for it: the worker closes its links once the goodbye is queued on it,
/// and the member hears that the worker left.
#[tokio::test(start_paused = true)]
async fn the_goodbye_waits_for_the_link_that_opens_for_it() {
    let key = Arc::new(PeerKey::generate().unwrap());
    let (dials, mut dialed) = mpsc::unbounded_channel();
    let driver = Driver::new(
        Arc::new(OsPlatform),
        Arc::new(Dialed { dials }),
        Arc::new(Tokio),
    );
    let (mesh, _jobs) = alone_on(key.clone(), BTreeMap::new(), driver);
    mesh.start(
        vec![],
        "quic://127.0.0.1:1".into(),
        vec![],
        None,
        Default::default(),
    );
    // A member that this worker has heard of, and has no link to.
    let peer = PeerKey::generate().unwrap().peer_id();
    let member = worker_id(&peer);
    let at = "quic://127.0.0.1:2";
    let news = Update {
        id: member,
        incarnation: 3,
        status: Status::Alive,
        addr: at.into(),
        meta: Default::default(),
        accuser: None,
    };
    mesh.step_view(view::Input::Receive {
        from: member,
        link: 0,
        message: Message::Gossip {
            heartbeat: 1,
            gossip: vec![news],
        },
    });
    assert!(mesh.view().contains(member));
    let leaving = leave(&mesh);
    // The goodbye's link is being opened: the worker waits for it.
    let answer = dialed.recv().await.unwrap();
    ticks(&mesh, 100).await;
    assert!(
        !mesh.is_over(),
        "the links closed before the goodbye was queued"
    );
    let (mine, theirs) = pair(key.peer_id(), peer, 64);
    let hello = Mesh::hello_from("org.example.starts", "", at, 3, &[], &Detail::default());
    theirs
        .send(wire::encode(&Frame::Hello(hello)).unwrap())
        .await
        .unwrap();
    answer.send(Ok(Box::new(mine))).ok().unwrap();
    let frames = take_all(&theirs).await;
    let goodbye = frames.iter().any(|f| match f {
        Frame::Membership(Message::Gossip { gossip, .. }) => gossip
            .iter()
            .any(|u| u.id == mesh.me() && u.status == Status::Left),
        _ => false,
    });
    assert!(goodbye, "no goodbye among {frames:?}");
    assert_eq!(leaving.await.unwrap(), Handover::Complete);
}

/// A member that stopped, but did not die, takes no frame: its link stays
/// full. The worker that leaves keeps detecting that member's failure, and
/// only its, and ends its leave on the verdict.
#[tokio::test(start_paused = true)]
async fn a_leave_ends_on_the_verdict_on_a_member_that_stopped() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    let at = "quic://127.0.0.1:1";
    mesh.start(vec![], at.into(), vec![], None, Default::default());
    let peer = PeerKey::generate().unwrap().peer_id();
    let member = worker_id(&peer);
    let there = "quic://127.0.0.1:2";
    let (mine, theirs) = pair(mesh.key.peer_id(), peer, 1);
    let link = mesh.adopt(Box::new(mine));
    let hello = Mesh::hello_from("org.example.starts", "", there, 3, &[], &Detail::default());
    theirs
        .send(wire::encode(&Frame::Hello(hello)).unwrap())
        .await
        .unwrap();
    for _ in 0..100 {
        if link.is_member() {
            break;
        }
        ticks(&mesh, 1).await;
    }
    assert!(link.is_member());
    let news = Update {
        id: member,
        incarnation: 3,
        status: Status::Alive,
        addr: there.into(),
        meta: Default::default(),
        accuser: None,
    };
    mesh.step_view(view::Input::Receive {
        from: member,
        link: link.id,
        message: Message::Gossip {
            heartbeat: 1,
            gossip: vec![news],
        },
    });
    // From now on the member reads nothing, and its end stays open.
    for id in 1..=3 {
        link.post(&frame(id)).unwrap();
    }
    let leaving = leave(&mesh);
    ticks(&mesh, 100).await;
    assert!(!leaving.is_finished(), "the leave ended before the verdict");
    let left = tokio::time::timeout(Duration::from_secs(3_600), leaving).await;
    assert_eq!(left.expect("no verdict").unwrap(), Handover::Complete);
    let status = mesh.with_membership(|m| m.status(member)).flatten();
    assert_eq!(status, Some(Status::Dead));
    assert!(
        link.queues.main.load(Ordering::Relaxed) > 0,
        "the frames went out"
    );
    drop(theirs);
}
