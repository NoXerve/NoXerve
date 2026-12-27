//! The waits of a worker that leaves end on events, never on a time: its
//! goodbye is queued on the link that opens for it, and each link closes
//! once its frames are written, or it closed, or membership declared its
//! peer dead. A link that refuses its peer closes the same way, once the
//! refusal is written.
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
/// takes; closing it ends the other end's frames, and aborting it also
/// fails a send that waits and ends its own.
struct End {
    peer: PeerId,
    out: Mutex<Option<mpsc::Sender<Bytes>>>,
    into: tokio::sync::Mutex<mpsc::Receiver<Bytes>>,
    took: Arc<AtomicUsize>,
    cut: Arc<tokio::sync::watch::Sender<bool>>,
}

impl End {
    /// The frames this end took so far.
    fn took(&self) -> Arc<AtomicUsize> {
        self.took.clone()
    }

    /// Whether this end was aborted.
    fn cut(&self) -> Arc<tokio::sync::watch::Sender<bool>> {
        self.cut.clone()
    }

    async fn until_cut(&self) {
        let _ = self.cut.subscribe().wait_for(|&cut| cut).await;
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
        cut: Arc::default(),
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
        tokio::select! {
            sent = out.send(frame) => sent.map_err(|_| LinkError::Closed),
            () = self.until_cut() => Err(LinkError::Closed),
        }
    }
    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        let frame = tokio::select! {
            frame = async { self.into.lock().await.recv().await } => frame,
            () = self.until_cut() => None,
        };
        if frame.is_some() {
            self.took.fetch_add(1, Ordering::Relaxed);
        }
        Ok(frame)
    }
    async fn close(&self) {
        self.out.lock().unwrap().take();
    }
    fn abort(&self) {
        self.out.lock().unwrap().take();
        self.cut.send_replace(true);
    }
    fn export(&self, _: &[u8]) -> Result<[u8; 32], LinkError> {
        Ok([0; 32])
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

/// A refused peer reads the refusal, behind every frame queued before
/// it, however long it takes to read: the link closes once they are
/// written, never after a time.
#[tokio::test(start_paused = true)]
async fn a_refused_peer_reads_the_refusal() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    let peer = PeerKey::generate().unwrap().peer_id();
    let (mine, theirs) = pair(mesh.key.peer_id(), peer, 1);
    let link = mesh.adopt(Box::new(mine));
    for id in 1..=2 {
        link.post(&frame(id)).unwrap();
    }
    let mut hello = Mesh::hello_from("org.example.refused", "", "", 7, &[], &Detail::default());
    hello.version = wire::VERSION + 1;
    let hello = wire::encode(&Frame::Hello(hello)).unwrap();
    theirs.send(hello).await.unwrap();
    ticks(&mesh, 1_000).await;
    // The peer reads: the hello, the two frames and the refusal, then the
    // end.
    let frames = take_all(&theirs).await;
    assert_eq!(frames.len(), 4, "{frames:?}");
    assert!(matches!(frames[0], Frame::Hello(_)), "{frames:?}");
    assert_eq!(frames[1..3], [frame(1), frame(2)]);
    assert!(
        matches!(&frames[3..], [Frame::Refused(r)] if r.reason == RefusedReason::Denied),
        "{frames:?}"
    );
}

/// A start of the group that writes before it reads its refusal still reads
/// it: the peer closed the link, so the send fails, and what came before the
/// close is read all the same (protocol.md, section 9.7).
#[tokio::test(start_paused = true)]
async fn a_start_that_writes_before_it_reads_its_refusal_still_reads_it() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
    let peer = PeerKey::generate().unwrap().peer_id();
    let (mine, theirs) = pair(mesh.key.peer_id(), peer, 4);
    let listen = "quic://127.0.0.1:9";
    let hello = Mesh::hello_from(
        "org.example.starts",
        "",
        listen,
        3 << 32,
        &[],
        &Detail::default(),
    );
    let refused = Refused {
        id: 0,
        reason: RefusedReason::Superseded,
        message: String::new(),
        incarnation: Some(((mesh.incarnation >> 32) + 1) << 32),
    };
    for sent in [Frame::Hello(hello), Frame::Refused(refused)] {
        theirs.send(wire::encode(&sent).unwrap()).await.unwrap();
    }
    drop(theirs);
    let link = mesh.adopt(Box::new(mine));
    let _ = link.post(&frame(1));
    ticks(&mesh, 1_000).await;
    assert!(mesh.is_passed(), "the refusal is read");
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
        (vec![], None),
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
    mesh.start(vec![], at.into(), (vec![], None), None, Default::default());
    let peer = PeerKey::generate().unwrap().peer_id();
    let member = worker_id(&peer);
    let there = "quic://127.0.0.1:2";
    let (mine, theirs) = pair(mesh.key.peer_id(), peer, 1);
    let cut = mine.cut();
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
    // The link was cut: its send no longer waits, and the member's end
    // ends once it reads what came.
    assert!(*cut.borrow(), "the link was not cut");
    take_all(&theirs).await;
}

/// Started alone, with a link from a client of `room` frames each way.
fn started_with_a_client(
    room: usize,
) -> (
    Arc<Mesh>,
    Arc<Link>,
    End,
    Arc<tokio::sync::watch::Sender<bool>>,
) {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    mesh.start(
        vec![],
        "quic://127.0.0.1:1".into(),
        (vec![], None),
        None,
        Default::default(),
    );
    let client = PeerKey::generate().unwrap().peer_id();
    let (mine, theirs) = pair(mesh.key.peer_id(), client, room);
    let cut = mine.cut();
    let link = mesh.adopt(Box::new(mine));
    (mesh, link, theirs, cut)
}

/// A peer that reads slowly, one frame in two rounds of membership, gets
/// every frame while the leave waits for it: before the start is over,
/// no count of rounds gives a peer up.
#[tokio::test(start_paused = true)]
async fn a_slow_peer_gets_every_frame_of_a_leave() {
    let (mesh, link, theirs, cut) = started_with_a_client(1);
    for id in 1..=6 {
        link.post(&frame(id)).unwrap();
    }
    let mut rounds = mesh.leaving.rounds.subscribe();
    let leaving = leave(&mesh);
    let mut frames = Vec::new();
    for read in 0..7 {
        for _ in 0..2 {
            rounds.changed().await.unwrap();
        }
        // Until the last frame is in the link's room.
        if read < 6 {
            assert!(!mesh.is_over(), "the leave did not wait for the peer");
        }
        let bytes = theirs.recv().await.unwrap().unwrap();
        frames.push(wire::decode(&bytes).unwrap());
    }
    assert!(matches!(frames[0], Frame::Hello(_)), "{frames:?}");
    assert_eq!(
        frames[1..],
        [frame(1), frame(2), frame(3), frame(4), frame(5), frame(6)]
    );
    assert_eq!(leaving.await.unwrap(), Handover::Complete);
    assert!(!*cut.borrow(), "the link was cut, not closed");
    assert!(theirs.recv().await.unwrap().is_none());
}

/// Once the start is over, a link that writes no frame for a whole round
/// of membership is cut: its peer may have stopped, and no verdict comes
/// any more. So the end of a start ends whatever the peer does, also for a
/// start that a later one passed, which answers no probe.
#[tokio::test(start_paused = true)]
async fn the_end_cuts_a_link_that_writes_nothing_for_a_round() {
    let (mesh, link, theirs, cut) = started_with_a_client(1);
    for id in 1..=3 {
        link.post(&frame(id)).unwrap();
    }
    mesh.halt();
    let before = *mesh.leaving.rounds.borrow();
    mesh.end().await;
    let rounds = *mesh.leaving.rounds.borrow() - before;
    assert!(rounds <= 2, "cut after {rounds} rounds");
    assert!(*cut.borrow(), "the link was not cut");
    // The peer took the hello at most: it read nothing.
    assert!(link.queues.written.load(Ordering::Relaxed) <= 1);
    take_all(&theirs).await;
}

/// A catch-up after a loss of state asks every listed worker, and waits
/// for one that membership declared dead, which may come back with its
/// state; it waits no more for one that answers that it lost its state.
#[tokio::test(start_paused = true)]
async fn a_catch_up_waits_for_a_worker_declared_dead_until_it_says_its_state_is_lost() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    mesh.start(
        vec![],
        "quic://127.0.0.1:1".into(),
        (vec![], None),
        None,
        Default::default(),
    );
    let member = worker_id(&PeerKey::generate().unwrap().peer_id());
    let news = |status| Update {
        id: member,
        incarnation: 3,
        status,
        addr: "quic://127.0.0.1:2".into(),
        meta: Default::default(),
        accuser: None,
    };
    let tell = |status| {
        mesh.step_view(view::Input::Receive {
            from: member,
            link: 0,
            message: Message::Gossip {
                heartbeat: 0,
                gossip: vec![news(status)],
            },
        })
    };
    tell(Status::Alive);
    mesh.state.lost_state().unwrap();
    crate::replicas::Replicas::catch_up(&mesh, &[member]);
    ticks(&mesh, 3 * crate::replicas::RESEND_TICKS).await;
    assert!(mesh.state.is_catching_up(), "it waits for the member");
    tell(Status::Dead);
    ticks(&mesh, 3 * crate::replicas::RESEND_TICKS).await;
    assert!(
        mesh.state.is_catching_up(),
        "it waits for a member declared dead"
    );
    mesh.state.answer_catch_ups(member, &[], false);
    // The clock stands still once nothing else is left to happen.
    let caught = tokio::time::timeout(Duration::from_secs(3_600), mesh.state.caught_up()).await;
    assert_eq!(
        caught,
        Ok(true),
        "the catch-up waits for no worker that lost its state"
    );
}

/// A worker that lost its state and has not caught up may hold a replica
/// it recovered since, which a later write quorum counted: a catch-up
/// takes the keys it lists, though its list is not complete.
#[tokio::test(start_paused = true)]
async fn a_catch_up_takes_the_keys_of_a_worker_that_lost_its_state_too() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    mesh.start(
        vec![],
        "quic://127.0.0.1:1".into(),
        (vec![], None),
        None,
        Default::default(),
    );
    let (lost, kept) = (
        worker_id(&PeerKey::generate().unwrap().peer_id()),
        worker_id(&PeerKey::generate().unwrap().peer_id()),
    );
    mesh.state.lost_state().unwrap();
    crate::replicas::Replicas::catch_up(&mesh, &[lost, kept]);
    ticks(&mesh, 1).await;
    assert!(mesh.state.is_catching_up(), "it waits for both");
    mesh.state.answer_catch_ups(lost, &[b"k"], false);
    mesh.state.answer_catch_ups(kept, &[], true);
    let caught = tokio::time::timeout(Duration::from_secs(3_600), mesh.state.caught_up()).await;
    assert_eq!(caught, Ok(true), "both answered");
    assert!(
        mesh.state.recovers(b"k"),
        "the key that only the worker that lost its state listed is recovered"
    );
}

/// A connection whose reader never ends. No frame comes, and closing it
/// does not end the wait for one.
struct Unending(PeerId);

#[async_trait::async_trait]
impl Connection for Unending {
    fn peer_id(&self) -> PeerId {
        self.0
    }
    async fn send(&self, _: Bytes) -> Result<(), LinkError> {
        Ok(())
    }
    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        std::future::pending().await
    }
    async fn close(&self) {}
    fn abort(&self) {}
    fn export(&self, _: &[u8]) -> Result<[u8; 32], LinkError> {
        Ok([0; 32])
    }
}

/// A connection that greets as a member of the group once, and whose
/// reader then never ends, as [`Unending`]'s.
struct Greeting(PeerId, Mutex<Option<Bytes>>);

#[async_trait::async_trait]
impl Connection for Greeting {
    fn peer_id(&self) -> PeerId {
        self.0
    }
    async fn send(&self, _: Bytes) -> Result<(), LinkError> {
        Ok(())
    }
    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        let hello = self.1.lock().expect("hello lock").take();
        match hello {
            Some(hello) => Ok(Some(hello)),
            None => std::future::pending().await,
        }
    }
    async fn close(&self) {}
    fn abort(&self) {}
    fn export(&self, _: &[u8]) -> Result<[u8; 32], LinkError> {
        Ok([0; 32])
    }
}

/// A start keeps no link and no pooled link once its shutdown has
/// returned, also one whose reader has not ended.
#[tokio::test(flavor = "current_thread")]
async fn a_start_that_has_left_keeps_no_link_whose_reader_goes_on() {
    let worker = crate::Worker::builder("org.example.starts")
        .admit_any()
        .start()
        .await
        .unwrap();
    let mesh = worker.mesh().clone();
    let peer = PeerKey::generate().unwrap().peer_id();
    mesh.adopt(Box::new(Unending(peer)));
    // A member's link, pooled once its hello is taken.
    let member = PeerKey::generate().unwrap().peer_id();
    let hello = wire::encode(&Frame::Hello(super::super::tests::hello_of(7 << 32))).unwrap();
    let pooled = mesh.adopt(Box::new(Greeting(member, Mutex::new(Some(hello)))));
    let mut greeted = pooled.greeted.subscribe();
    let decided = *greeted.wait_for(Option::is_some).await.unwrap();
    assert_eq!(decided, Some(true), "the member's hello was refused");
    let pool = || mesh.pool.lock().expect("pool lock").len();
    assert_eq!(mesh.table_sizes().0, 2, "links before the shutdown");
    assert_eq!(pool(), 1, "pooled links before the shutdown");
    worker.shutdown().await;
    assert_eq!(mesh.table_sizes().0, 0, "links after the shutdown");
    assert_eq!(pool(), 0, "pooled links after the shutdown");
}
