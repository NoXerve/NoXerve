//! The pool: which link serves each worker, and when a link it replaced
//! serves again.

use super::super::tests::{Fed, alone, link_asking, link_from, until};
use super::*;
use crate::serve::worker_id;

type Sender = mpsc::UnboundedSender<Bytes>;

/// A mesh that takes members' links, and a member's peer and worker.
fn member() -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>, PeerId, WorkerId) {
    let (mesh, jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
    let peer = PeerKey::generate().unwrap().peer_id();
    (mesh, jobs, peer, worker_id(&peer))
}

fn serving(mesh: &Mesh, worker: WorkerId) -> Option<u64> {
    mesh.pool.lock().unwrap().get(&worker).map(|l| l.id)
}

/// Opens a link from `peer`'s start 1 that serves it, and waits until it
/// does: its id, its end and its sender.
async fn served(mesh: &Arc<Mesh>, peer: PeerId) -> (u64, Arc<Fed>, Sender) {
    let worker = worker_id(&peer);
    let before = serving(mesh, worker);
    let (fed, tx) = link_from(mesh, peer, 1);
    until("the link serves the worker", || {
        serving(mesh, worker).is_some_and(|id| Some(id) != before)
    })
    .await;
    (serving(mesh, worker).unwrap(), fed, tx)
}

/// The id of each echo `mesh` asked on `fed`.
fn asked(fed: &Fed) -> Vec<u64> {
    let sent = fed.sent.lock().unwrap();
    let echo = |f: &Frame| match f {
        Frame::Echo(e) => Some(e.id),
        _ => None,
    };
    sent.iter().filter_map(echo).collect()
}

/// Whether `mesh` answered the peer's echo `id` on `fed`: then it has read
/// every frame the peer sent before it.
fn answered(fed: &Fed, id: u64) -> bool {
    let sent = fed.sent.lock().unwrap();
    sent.iter()
        .any(|f| matches!(f, Frame::Echoed(e) if e.id == id))
}

fn echo(frame: fn(Echo) -> Frame, id: u64) -> Bytes {
    wire::encode(&frame(Echo { id })).unwrap()
}

/// Sends the peer's echo `id` on `tx`, and waits for its answer on `fed`.
async fn round_trip(fed: &Fed, tx: &Sender, id: u64) {
    tx.send(echo(Frame::Echo, id)).unwrap();
    until("the echo is answered", || answered(fed, id)).await;
}

fn link_closed(mesh: &Mesh, id: u64) -> bool {
    !mesh.links.lock().unwrap().contains_key(&id)
}

fn start_gone(id: u64, worker: WorkerId) -> Frame {
    let start = wire::Start {
        worker,
        incarnation: 1,
    };
    Frame::StartGone(wire::StartGone {
        id,
        start,
        later: None,
    })
}

fn has(fed: &Fed, id: u64) -> bool {
    let sent = fed.sent.lock().unwrap();
    sent.iter()
        .any(|f| matches!(f, Frame::StartGone(g) if g.id == id))
}

/// A link opened to watch a start or to ask to join never serves its
/// worker, even as the newest link of its start: what is posted to the
/// worker goes to the link that serves it.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_opened_to_ask_never_serves_its_worker() {
    let (mesh, _jobs, peer, worker) = member();
    let (first, fed, _tx) = served(&mesh, peer).await;
    let mut askers = Vec::new();
    for asks in [wire::Asks::Watch, wire::Asks::Join] {
        let (asker, tx) = link_asking(&mesh, peer, 1, Some(asks));
        until("the asker is admitted", || {
            let links = mesh.links.lock().unwrap();
            links
                .values()
                .any(|l| l.asks() == Some(asks) && l.is_admitted())
        })
        .await;
        askers.push((asker, tx));
    }
    assert_eq!(serving(&mesh, worker), Some(first));
    mesh.send_frame(worker, start_gone(99, worker));
    until("the serving link has it", || has(&fed, 99)).await;
    for (asker, _) in &askers {
        assert!(!has(asker, 99));
    }
    mesh.leave().await;
}

/// A watch or a join asked on a link that serves is refused, and the link
/// goes on serving: it is not cut, nor taken out of the pool.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_on_a_link_that_serves_is_refused_and_it_serves_on() {
    let (mesh, _jobs, peer, worker) = member();
    let (first, fed, tx) = served(&mesh, peer).await;
    let watch = wire::WatchStart {
        id: 1,
        start: wire::Start {
            worker: 7,
            incarnation: 1,
        },
    };
    tx.send(wire::encode(&Frame::WatchStart(watch)).unwrap())
        .unwrap();
    tx.send(wire::encode(&Frame::Join(wire::Join { id: 2 })).unwrap())
        .unwrap();
    round_trip(&fed, &tx, 3).await;
    let refused = |id| {
        let sent = fed.sent.lock().unwrap();
        sent.iter().any(
            |f| matches!(f, Frame::Refused(r) if r.id == id && r.reason == RefusedReason::Denied),
        )
    };
    assert!(refused(1) && refused(2));
    assert_eq!(serving(&mesh, worker), Some(first));
    assert!(!fed.closed.load(Ordering::Relaxed));
    mesh.leave().await;
}

/// A worker that opens a link again, with the same start, while its old one
/// is half open, is served by the new one from its hello on: nothing posted
/// to it after that goes to the old link.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_opened_again_by_the_same_start_serves_it_at_once() {
    let (mesh, _jobs, peer, worker) = member();
    let (_, old, _old_tx) = served(&mesh, peer).await;
    let (_, new, _new_tx) = served(&mesh, peer).await;
    mesh.send_frame(worker, start_gone(99, worker));
    until("the new link has it", || has(&new, 99)).await;
    assert!(!has(&old, 99));
    mesh.leave().await;
}

/// A link that took the place of another of its start, and then closes,
/// asks that one to echo: it serves again on the answer, and not before.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_link_serves_again_once_it_echoes() {
    let (mesh, _jobs, peer, worker) = member();
    let (first, old, old_tx) = served(&mesh, peer).await;
    let (_, _new, new_tx) = served(&mesh, peer).await;
    drop(new_tx);
    until("the old link is asked to echo", || !asked(&old).is_empty()).await;
    assert_eq!(serving(&mesh, worker), None);
    let id = asked(&old)[0];
    old_tx.send(echo(Frame::Echoed, id)).unwrap();
    until("the old link serves again", || {
        serving(&mesh, worker) == Some(first)
    })
    .await;
    mesh.leave().await;
}

/// Frames that a replaced link carries before or after the close, even
/// answers, show nothing: only the echo asked after the close does. One
/// that answers another echo serves no more.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_link_that_reads_but_answers_no_echo_serves_no_more() {
    let (mesh, _jobs, peer, worker) = member();
    let (_, old, old_tx) = served(&mesh, peer).await;
    let (_, _new, new_tx) = served(&mesh, peer).await;
    round_trip(&old, &old_tx, 70).await;
    drop(new_tx);
    until("the old link is asked to echo", || !asked(&old).is_empty()).await;
    let id = asked(&old)[0];
    round_trip(&old, &old_tx, 71).await;
    old_tx.send(echo(Frame::Echoed, id + 1)).unwrap();
    round_trip(&old, &old_tx, 72).await;
    assert_eq!(serving(&mesh, worker), None);
    mesh.leave().await;
}

/// A replaced link that closes first gives no place back: neither when the
/// link that replaced it closes after, nor when its answer to an echo
/// arrives just before its close. A closed link never serves.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_has_closed_never_serves_again() {
    let (mesh, _jobs, peer, worker) = member();
    // It closes first.
    let (first, old, old_tx) = served(&mesh, peer).await;
    let (second, _new, new_tx) = served(&mesh, peer).await;
    drop(old_tx);
    until("the old link closes", || link_closed(&mesh, first)).await;
    drop(new_tx);
    until("the new link closes", || link_closed(&mesh, second)).await;
    assert_eq!(serving(&mesh, worker), None);
    assert!(asked(&old).is_empty());
    // Its answer comes, then its close.
    let (first, old, old_tx) = served(&mesh, peer).await;
    let (_, _new, new_tx) = served(&mesh, peer).await;
    drop(new_tx);
    until("the old link is asked to echo", || !asked(&old).is_empty()).await;
    old_tx.send(echo(Frame::Echoed, asked(&old)[0])).unwrap();
    drop(old_tx);
    until("the old link closes", || link_closed(&mesh, first)).await;
    assert_eq!(serving(&mesh, worker), None);
    // Its close, replayed step by step in the order `closed()` takes them,
    // with the new link's close in between: it is shut as its close
    // begins, and leaves the pool after.
    let (first, old, _old_tx) = served(&mesh, peer).await;
    let (second, _new, new_tx) = served(&mesh, peer).await;
    let link = mesh.links.lock().unwrap()[&first].clone();
    mesh.links.lock().unwrap().remove(&first);
    link.shut();
    drop(new_tx);
    until("the new link closes", || link_closed(&mesh, second)).await;
    assert_eq!(serving(&mesh, worker), None);
    assert!(asked(&old).is_empty());
    mesh.unpool(&link);
    assert_eq!(serving(&mesh, worker), None);
    // Both close at once, many times.
    for _ in 0..20 {
        let (first, _old, old_tx) = served(&mesh, peer).await;
        let (second, _new, new_tx) = served(&mesh, peer).await;
        drop((old_tx, new_tx));
        until("both links close", || {
            link_closed(&mesh, first) && link_closed(&mesh, second)
        })
        .await;
        assert_eq!(serving(&mesh, worker), None);
    }
    mesh.leave().await;
}

/// A link opened to watch, of the same start as the one that serves, takes
/// no part in the pool: when the serving link closes, nothing is asked of
/// the watch link, and nothing serves the worker.
#[tokio::test(flavor = "multi_thread")]
async fn a_watch_link_is_never_a_replaced_one() {
    let (mesh, _jobs, peer, worker) = member();
    let (watching, watch_tx) = link_asking(&mesh, peer, 1, Some(wire::Asks::Watch));
    until("the watch link is admitted", || {
        let links = mesh.links.lock().unwrap();
        links
            .values()
            .any(|l| l.asks().is_some() && l.is_admitted())
    })
    .await;
    let (id, _fed, tx) = served(&mesh, peer).await;
    // The watch comes after the later link took the place.
    let watch = wire::WatchStart {
        id: 1,
        start: wire::Start {
            worker: 7,
            incarnation: 1,
        },
    };
    watch_tx
        .send(wire::encode(&Frame::WatchStart(watch)).unwrap())
        .unwrap();
    round_trip(&watching, &watch_tx, 2).await;
    drop(tx);
    until("the serving link closes", || link_closed(&mesh, id)).await;
    assert_eq!(serving(&mesh, worker), None);
    assert!(asked(&watching).is_empty());
    mesh.leave().await;
}

/// A worker's start that is gone takes its links along, but not those of
/// a later start of the worker, which may be joining already.
#[tokio::test(flavor = "multi_thread")]
async fn a_gone_start_ends_its_own_links_only() {
    let (mesh, _jobs, peer, worker) = member();
    // The gone start's link first: a link of a start that a later one
    // passed is refused at its hello.
    let (gone, _gone_tx) = link_from(&mesh, peer, 8 << 32);
    until("the gone start's link is admitted", || {
        mesh.links.lock().unwrap().values().any(|l| l.is_admitted())
    })
    .await;
    let (later, later_tx) = link_asking(&mesh, peer, 9 << 32, Some(wire::Asks::Join));
    until("both are admitted", || {
        let links = mesh.links.lock().unwrap();
        links.values().filter(|l| l.is_admitted()).count() == 2
    })
    .await;
    let membership = Membership::new(
        mesh.me,
        "quic://127.0.0.1:1".to_string(),
        mesh.meta(),
        MembershipConfig::default(),
        NodeDraws::new(mesh.draw_key.clone(), mesh.me, mesh.incarnation),
    );
    let mut machine = ViewMachine::new(membership, Some(Vec::new()));
    machine.step(view::Input::Join(Vec::new()), &mut Vec::new());
    mesh.core.lock().unwrap().view = Some(machine);
    let tell = |status| {
        use noxerve_membership::{Message, Update};
        let meta = [(wire::META_START.to_string(), (8u64 << 32).to_string())];
        let news = Update {
            id: worker,
            incarnation: 3,
            status,
            addr: "quic://127.0.0.1:9".into(),
            meta: meta.into(),
            accuser: None,
        };
        let message = Message::Gossip {
            heartbeat: 0,
            gossip: vec![news],
        };
        mesh.step_view(view::Input::Receive {
            from: worker,
            link: 0,
            message,
        });
    };
    tell(noxerve_membership::Status::Alive);
    tell(noxerve_membership::Status::Dead);
    until("the gone start's link is cut", || {
        gone.closed.load(Ordering::Relaxed)
    })
    .await;
    // The later start's link carries an echo after the cut.
    round_trip(&later, &later_tx, 1).await;
    mesh.leave().await;
}
