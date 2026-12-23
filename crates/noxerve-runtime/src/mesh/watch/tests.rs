//! A member answers a watch once the start watched leaves its view, and
//! not before.

use noxerve_membership::{Message, Status, Update};

use super::super::tests::{alone, link_from, until};
use super::*;
use crate::serve::worker_id;

/// Runs the membership of `mesh`, through `seeds`: with none, a group of
/// its own.
fn membership(mesh: &Arc<Mesh>, seeds: Vec<String>) {
    let membership = Membership::new(
        mesh.me,
        "quic://127.0.0.1:1".to_string(),
        mesh.meta(),
        MembershipConfig::default(),
        NodeDraws::new(mesh.draw_key.clone(), mesh.me, mesh.incarnation),
    );
    let mut machine = ViewMachine::new(membership, Some(Vec::new()));
    machine.step(view::Input::Join(seeds), &mut Vec::new());
    mesh.core.lock().unwrap().view = Some(machine);
    mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
}

/// Tells `mesh` of `id` with `status`, as gossip from `from`.
fn tell(mesh: &Arc<Mesh>, from: WorkerId, id: WorkerId, status: Status) {
    let news = Update {
        id,
        incarnation: 3,
        status,
        addr: "quic://127.0.0.1:2".into(),
        meta: Default::default(),
        accuser: None,
    };
    mesh.step_view(view::Input::Receive {
        from,
        link: 0,
        message: Message::Gossip {
            heartbeat: 0,
            gossip: vec![news],
        },
    });
}

fn watch(id: u64, worker: WorkerId, incarnation: u64) -> Bytes {
    let start = wire::Start {
        worker,
        incarnation,
    };
    wire::encode(&Frame::WatchStart(wire::WatchStart { id, start })).unwrap()
}

/// A frame that a worker reads on any link of a member, and that asks for
/// nothing: gossip with no news.
fn gossip() -> Bytes {
    let gossip = Message::Gossip {
        heartbeat: 0,
        gossip: Vec::new(),
    };
    wire::encode(&Frame::Membership(gossip)).unwrap()
}

/// The frames that the link `id` of `mesh` has read.
fn read_on(mesh: &Arc<Mesh>, id: Option<u64>) -> u64 {
    let links = mesh.links.lock().unwrap();
    let link = links.values().find(|l| Some(l.id) == id);
    link.map_or(0, |l| l.queues.read.load(Ordering::Relaxed))
}

/// The answers to watches sent on a link: their ids, and the later starts.
fn gone(sent: &Mutex<Vec<Frame>>) -> Vec<(u64, Option<u64>)> {
    let sent = sent.lock().unwrap();
    let gone = sent.iter().filter_map(|f| match f {
        Frame::StartGone(g) => Some((g.id, g.later)),
        _ => None,
    });
    gone.collect()
}

fn peer() -> WorkerId {
    worker_id(&PeerKey::generate().unwrap().peer_id())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_answers_a_watch_once_the_start_is_declared_dead() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, Vec::new());
    let admitter = peer();
    tell(&mesh, admitter, admitter, Status::Alive);
    let (asker, tx) = link_from(&mesh, PeerKey::generate().unwrap().peer_id(), 1);
    tx.send(watch(5, admitter, 8 << 32)).unwrap();
    until("the watch is kept", || {
        mesh.watches.lock().unwrap().len() == 1
    })
    .await;
    // A while, in which it could answer.
    mesh.driver.until(mesh.driver.after(20)).await;
    assert_eq!(gone(&asker.sent), []);
    tell(&mesh, admitter, admitter, Status::Dead);
    until("the asker hears that the start is gone", || {
        gone(&asker.sent) == [(5, None)]
    })
    .await;
    assert!(mesh.watches.lock().unwrap().len() == 0);
    mesh.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_answers_at_once_a_watch_on_a_start_a_later_one_passed() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, Vec::new());
    let admitter = peer();
    tell(&mesh, admitter, admitter, Status::Alive);
    assert_eq!(mesh.hear(admitter, 9 << 32), Ok(()));
    let (asker, tx) = link_from(&mesh, PeerKey::generate().unwrap().peer_id(), 1);
    tx.send(watch(6, admitter, 8 << 32)).unwrap();
    until("the asker hears of the later start", || {
        gone(&asker.sent) == [(6, Some(9 << 32))]
    })
    .await;
    mesh.leave().await;
}

/// A worker that is not in its group yet, as one in limbo, keeps the watch
/// until it is, and then answers it.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_not_in_its_group_yet_answers_a_watch_once_it_is() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, vec!["quic://127.0.0.1:7".into()]);
    let (asker, tx) = link_from(&mesh, PeerKey::generate().unwrap().peer_id(), 1);
    tx.send(watch(7, peer(), 8 << 32)).unwrap();
    until("the watch is kept", || {
        mesh.watches.lock().unwrap().len() == 1
    })
    .await;
    mesh.driver.until(mesh.driver.after(20)).await;
    assert_eq!(gone(&asker.sent), []);
    let seed = peer();
    let list = Update {
        id: seed,
        incarnation: 1,
        status: Status::Alive,
        addr: "quic://127.0.0.1:7".into(),
        meta: Default::default(),
        accuser: None,
    };
    mesh.step_view(view::Input::Receive {
        from: seed,
        link: 0,
        message: Message::Sync {
            heartbeat: 1,
            members: vec![list],
            reply: false,
        },
    });
    assert_eq!(mesh.with_membership(|m| m.is_joined()), Some(true));
    until("the asker hears that the start is gone", || {
        gone(&asker.sent) == [(7, None)]
    })
    .await;
    mesh.leave().await;
}

/// A watch asked on a link that closes is dropped.
#[tokio::test(flavor = "multi_thread")]
async fn a_watch_is_dropped_with_its_link() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, Vec::new());
    let admitter = peer();
    tell(&mesh, admitter, admitter, Status::Alive);
    let (_asker, tx) = link_from(&mesh, PeerKey::generate().unwrap().peer_id(), 1);
    tx.send(watch(8, admitter, 8 << 32)).unwrap();
    until("the watch is kept", || {
        mesh.watches.lock().unwrap().len() == 1
    })
    .await;
    drop(tx);
    until("the watch is dropped", || {
        mesh.watches.lock().unwrap().len() == 0
    })
    .await;
    mesh.leave().await;
}

/// An event about a worker visits only the watches on its starts: one
/// about a worker nobody watches visits none.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_about_a_worker_nobody_watches_visits_no_watch() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, Vec::new());
    let (watched, other) = (peer(), peer());
    tell(&mesh, watched, watched, Status::Alive);
    tell(&mesh, other, other, Status::Alive);
    let mut askers = Vec::new();
    for id in 1..=3 {
        let (asker, tx) = link_from(&mesh, PeerKey::generate().unwrap().peer_id(), id);
        tx.send(watch(id, watched, 8 << 32)).unwrap();
        askers.push((asker, tx));
    }
    until("the watches are kept", || {
        mesh.watches.lock().unwrap().len() == 3
    })
    .await;
    let visits = || mesh.watches.lock().unwrap().visits;
    let before = visits();
    tell(&mesh, other, other, Status::Dead);
    assert_eq!(mesh.hear(other, 9 << 32), Ok(()));
    assert_eq!(visits(), before);
    tell(&mesh, watched, watched, Status::Dead);
    until("the askers hear that the start is gone", || {
        askers.iter().all(|(asker, _)| gone(&asker.sent).len() == 1)
    })
    .await;
    assert_eq!(visits(), before + 3);
    assert_eq!(mesh.watches.lock().unwrap().len(), 0);
    mesh.leave().await;
}

/// A worker asked to watch its own start, which runs, refuses the watch,
/// and the links watches come on do not take the place of the asker's own;
/// asked to watch a start of its own that it ties with, it says nothing
/// either: neither is shown to come after the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_says_nothing_of_itself_or_of_one_it_ties_with() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, Vec::new());
    let peer = PeerKey::generate().unwrap().peer_id();
    let (asker, tx) = link_from(&mesh, peer, 1);
    tx.send(watch(1, mesh.me, mesh.incarnation)).unwrap();
    let other_peer = PeerKey::generate().unwrap().peer_id();
    let (other, more) = link_from(&mesh, other_peer, 1);
    more.send(watch(2, mesh.me, mesh.incarnation ^ 2)).unwrap();
    until("the watch on itself is refused", || {
        let sent = asker.sent.lock().unwrap();
        sent.iter()
            .any(|f| matches!(f, Frame::Refused(r) if r.id == 1))
    })
    .await;
    until("the watch on a start it ties with is kept", || {
        mesh.watches.lock().unwrap().len() == 1
    })
    .await;
    assert_eq!(gone(&other.sent), []);
    let pooled = |p: PeerId| mesh.pool.lock().unwrap().values().any(|l| l.peer == p);
    assert!(!pooled(peer) && !pooled(other_peer));
    mesh.leave().await;
}

/// A worker's watches, each on a link of its own, of this worker's start
/// or of another's, leave the link that serves that worker as it was.
#[tokio::test(flavor = "multi_thread")]
async fn watches_leave_the_link_that_serves_their_worker() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, Vec::new());
    let peer = PeerKey::generate().unwrap().peer_id();
    let worker = worker_id(&peer);
    let (_own, _tx) = link_from(&mesh, peer, 1);
    let serving = || mesh.pool.lock().unwrap().get(&worker).map(|l| l.id);
    until("the worker's own link serves it", || serving().is_some()).await;
    let first = serving();
    let mut links = Vec::new();
    for id in 1..=4 {
        let (asker, tx) = link_from(&mesh, peer, 1);
        let start = match id % 2 {
            0 => (mesh.me, mesh.incarnation),
            _ => (7, 1),
        };
        tx.send(watch(id, start.0, start.1)).unwrap();
        until("the watch is answered", || {
            let sent = asker.sent.lock().unwrap();
            sent.iter()
                .any(|f| matches!(f, Frame::Refused(_) | Frame::StartGone(_)))
        })
        .await;
        assert_eq!(serving(), first, "after watch {id}");
        links.push((asker, tx));
    }
    mesh.leave().await;
}

/// A worker that opens a link again, with the same start, while its old one
/// is half open, is served by the new one from its hello on: nothing posted
/// to it after that goes to the old link.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_opened_again_by_the_same_start_serves_it_at_once() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, Vec::new());
    let peer = PeerKey::generate().unwrap().peer_id();
    let worker = worker_id(&peer);
    let serving = || mesh.pool.lock().unwrap().get(&worker).map(|l| l.id);
    let (old, _old_tx) = link_from(&mesh, peer, 1);
    until("the first link serves the worker", || serving().is_some()).await;
    let first = serving();
    let (new, _new_tx) = link_from(&mesh, peer, 1);
    until("the new link serves the worker", || {
        serving().is_some_and(|id| Some(id) != first)
    })
    .await;
    let start = wire::Start {
        worker,
        incarnation: 1,
    };
    let posted = Frame::StartGone(wire::StartGone {
        id: 99,
        start,
        later: None,
    });
    mesh.send_frame(worker, posted);
    until("the new link has what was posted", || {
        gone(&new.sent) == [(99, None)]
    })
    .await;
    assert_eq!(gone(&old.sent), []);
    mesh.leave().await;
}

/// A link that took the place of another of the same start at hello, and
/// then closes, gives the place back to that one if the peer has written on
/// it since: the old link serves the worker again.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_closes_gives_back_the_place_it_took_at_hello() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, Vec::new());
    let peer = PeerKey::generate().unwrap().peer_id();
    let worker = worker_id(&peer);
    let serving = || mesh.pool.lock().unwrap().get(&worker).map(|l| l.id);
    let (_old, old_tx) = link_from(&mesh, peer, 1);
    until("the first link serves the worker", || serving().is_some()).await;
    let first = serving();
    let (_new, new_tx) = link_from(&mesh, peer, 1);
    until("the new link serves the worker", || {
        serving().is_some_and(|id| Some(id) != first)
    })
    .await;
    // The peer writes on the first link after that: it leads somewhere.
    let before = read_on(&mesh, first);
    old_tx.send(gossip()).unwrap();
    until("the first link has read it", || {
        read_on(&mesh, first) > before
    })
    .await;
    drop(new_tx);
    until("the first link serves the worker again", || {
        serving() == first
    })
    .await;
    mesh.leave().await;
}

/// The same, but the peer writes nothing on the old link after the new one
/// took its place: it may be half open, which is why the worker opened
/// another, so it does not serve the worker again.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_closes_gives_no_place_back_to_a_silent_link() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, Vec::new());
    let peer = PeerKey::generate().unwrap().peer_id();
    let worker = worker_id(&peer);
    let serving = || mesh.pool.lock().unwrap().get(&worker).map(|l| l.id);
    let (_old, _old_tx) = link_from(&mesh, peer, 1);
    until("the first link serves the worker", || serving().is_some()).await;
    let first = serving();
    let (_new, new_tx) = link_from(&mesh, peer, 1);
    until("the new link serves the worker", || {
        serving().is_some_and(|id| Some(id) != first)
    })
    .await;
    drop(new_tx);
    until("no link serves the worker", || serving().is_none()).await;
    mesh.leave().await;
}

/// A link that carries a watch is not given the place back once a later
/// link of the same start that took it closes: the asker reads nothing else
/// on it, so it would take frames for the worker that nobody reads.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_carries_a_watch_gets_no_place_back() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, Vec::new());
    let peer = PeerKey::generate().unwrap().peer_id();
    let worker = worker_id(&peer);
    let serving = || mesh.pool.lock().unwrap().get(&worker).map(|l| l.id);
    let (_watching, watching_tx) = link_from(&mesh, peer, 1);
    until("the first link serves the worker", || serving().is_some()).await;
    let first = serving();
    let (_new, new_tx) = link_from(&mesh, peer, 1);
    until("the new link serves the worker", || {
        serving().is_some_and(|id| Some(id) != first)
    })
    .await;
    // The first link carries a watch, which the peer writes after the new
    // link took its place.
    let before = read_on(&mesh, first);
    watching_tx.send(watch(1, worker, 1)).unwrap();
    until("the first link has read it", || {
        read_on(&mesh, first) > before
    })
    .await;
    drop(new_tx);
    until("no link serves the worker", || serving().is_none()).await;
    mesh.leave().await;
}

/// A link that asks to join serves its worker no more: the asker reads
/// only the answers there.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_asks_to_join_serves_its_worker_no_more() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    membership(&mesh, Vec::new());
    let peer = PeerKey::generate().unwrap().peer_id();
    let worker = worker_id(&peer);
    let serving = || mesh.pool.lock().unwrap().get(&worker).map(|l| l.id);
    let (_link, tx) = link_from(&mesh, peer, 1);
    until("the link serves the worker", || serving().is_some()).await;
    let join = wire::encode(&Frame::Join(wire::Join { id: 1 })).unwrap();
    tx.send(join).unwrap();
    until("no link serves the worker", || serving().is_none()).await;
    mesh.leave().await;
}
