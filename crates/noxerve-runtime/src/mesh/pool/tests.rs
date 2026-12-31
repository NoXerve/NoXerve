//! The pool: which link serves each worker, and when a link it replaced
//! serves again.

// The tests act as programs do: they start tasks and wait on the clock.
#![allow(clippy::disallowed_methods)]

use super::super::tests::{Fed, alone, hello_of, link_asking, link_from, link_via, until};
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

/// Opens a link from `peer`'s start 1 that serves it: its id, its end and
/// its sender. The hello is pooled as it is read, so an echo answered
/// after it shows the pool has it.
async fn served(mesh: &Arc<Mesh>, peer: PeerId) -> (u64, Arc<Fed>, Sender) {
    let worker = worker_id(&peer);
    let before = serving(mesh, worker);
    let (fed, tx) = link_from(mesh, peer, 1);
    round_trip(&fed, &tx, u64::MAX).await;
    let id = serving(mesh, worker).filter(|&id| Some(id) != before);
    (id.expect("the link serves the worker"), fed, tx)
}

/// Waits until `done` holds, woken by each frame sent on `fed` and by its
/// close.
pub(in crate::mesh) async fn on(fed: &Fed, mut done: impl FnMut() -> bool) {
    loop {
        let news = fed.news.notified();
        tokio::pin!(news);
        news.as_mut().enable();
        if done() {
            return;
        }
        news.await;
    }
}

/// Waits until the link of `fed` closes: the number of frames sent before.
pub(in crate::mesh) async fn closes(fed: &Fed) -> usize {
    on(fed, || fed.closed_at.get().is_some()).await;
    *fed.closed_at.get().unwrap()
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

/// Sends the peer's echo `id` on `tx`, and waits for its answer on `fed`:
/// then `mesh` has read every frame sent before it.
async fn round_trip(fed: &Fed, tx: &Sender, id: u64) {
    tx.send(echo(Frame::Echo, id)).unwrap();
    on(fed, || answered(fed, id)).await;
}

/// Whether link `id` has closed and left the pool: its close takes it
/// out of the links first, and out of the pool after.
fn link_closed(mesh: &Mesh, id: u64) -> bool {
    !mesh.links.lock().unwrap().contains_key(&id)
        && !mesh.pool.lock().unwrap().values().any(|l| l.id == id)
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

/// Gives `mesh` a view of its own, with no member yet.
fn viewing(mesh: &Arc<Mesh>) {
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
}

/// Tells `mesh`'s view that `worker`, whose start is `start`, is `status`.
fn tell(mesh: &Arc<Mesh>, worker: WorkerId, start: u64, status: noxerve_membership::Status) {
    use noxerve_membership::{Message, Update};
    let meta = [(wire::META_START.to_string(), start.to_string())];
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
    // Its close, through `closed()` while the pool is held: the link is
    // shut before its close reaches the pool, so the pool takes it no more,
    // and the new link's close asks it nothing.
    let (first, old, _old_tx) = served(&mesh, peer).await;
    let (second, _new, new_tx) = served(&mesh, peer).await;
    let link = mesh.links.lock().unwrap()[&first].clone();
    let closing = {
        let mut pool = mesh.pool.lock().unwrap();
        let closing = {
            let (mesh, link) = (mesh.clone(), link.clone());
            let runtime = tokio::runtime::Handle::current();
            std::thread::spawn(move || {
                let _entered = runtime.enter();
                mesh.closed(&link);
            })
        };
        for _ in 0..200 {
            if link.is_closed() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            link.is_closed(),
            "the link is shut before its close reaches the pool"
        );
        assert!(pool.serve(&link).is_none());
        assert_eq!(pool.get(&worker).map(|l| l.id), Some(second));
        closing
    };
    closing.join().unwrap();
    drop(new_tx);
    until("the new link closes", || link_closed(&mesh, second)).await;
    assert_eq!(serving(&mesh, worker), None);
    assert!(asked(&old).is_empty());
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
    viewing(&mesh);
    tell(&mesh, worker, 8 << 32, noxerve_membership::Status::Alive);
    tell(&mesh, worker, 8 << 32, noxerve_membership::Status::Dead);
    until("the gone start's link is cut", || {
        gone.closed.load(Ordering::Relaxed)
    })
    .await;
    // The later start's link carries an echo after the cut.
    round_trip(&later, &later_tx, 1).await;
    mesh.leave().await;
}

/// While a replaced link is asked to echo, nothing serves the worker, and a
/// frame for it takes no other link of the worker's: not the replaced one,
/// nor one replaced before it. Once it echoes, frames take it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_frame_takes_no_replaced_link_while_its_echo_is_out() {
    let (mesh, _jobs, peer, worker) = member();
    let (_, first, _first_tx) = served(&mesh, peer).await;
    let (_, old, old_tx) = served(&mesh, peer).await;
    let (_, _new, new_tx) = served(&mesh, peer).await;
    drop(new_tx);
    until("the old link is asked to echo", || !asked(&old).is_empty()).await;
    assert!(mesh.held_link(worker).is_none());
    assert!(!mesh.direct_links().contains(&worker));
    if let Ok(link) = mesh.member_link(worker).await {
        let _ = link.post(&start_gone(99, worker));
    }
    round_trip(&old, &old_tx, 70).await;
    assert!(!has(&old, 99), "the frame went to the replaced link");
    assert!(!has(&first, 99), "the frame went to the first link");
    old_tx.send(echo(Frame::Echoed, asked(&old)[0])).unwrap();
    until("the old link serves again", || {
        serving(&mesh, worker).is_some()
    })
    .await;
    let link = mesh.member_link(worker).await.unwrap();
    link.post(&start_gone(100, worker)).unwrap();
    until("the old link has it", || has(&old, 100)).await;
    mesh.leave().await;
}

/// A relay passes a stream on over a link that may serve the end, never
/// over one that the end opened to ask a question.
#[tokio::test(flavor = "multi_thread")]
async fn a_relay_passes_no_stream_on_over_a_link_opened_to_ask() {
    let (mesh, _jobs, from, opener) = member();
    let to = PeerKey::generate().unwrap().peer_id();
    let (_, fed, tx) = served(&mesh, from).await;
    let (asker, _asker_tx) = link_asking(&mesh, to, 1, Some(wire::Asks::Watch));
    until("the asker is admitted", || {
        let links = mesh.links.lock().unwrap();
        links
            .values()
            .any(|l| l.asks().is_some() && l.is_admitted())
    })
    .await;
    viewing(&mesh);
    for worker in [opener, worker_id(&to)] {
        tell(&mesh, worker, 1, noxerve_membership::Status::Alive);
    }
    let open = wire::RelayOpen {
        stream: 1,
        to: to.as_bytes().to_vec(),
        from: from.as_bytes().to_vec(),
        hops: 1,
    };
    tx.send(wire::encode(&Frame::RelayOpen(open)).unwrap())
        .unwrap();
    let sent = |fed: &Fed, open: bool| {
        let sent = fed.sent.lock().unwrap();
        sent.iter().any(|f| match f {
            Frame::RelayOpen(_) => open,
            Frame::RelayRefused(r) => !open && r.stream == 1,
            _ => false,
        })
    };
    until("the stream is refused or passed on", || {
        sent(&fed, false) || sent(&asker, true)
    })
    .await;
    assert!(
        !sent(&asker, true),
        "the stream went on over the asking link"
    );
    mesh.leave().await;
}

/// A hello that asks a question of a later version is read, and refused
/// with the reason.
#[tokio::test(flavor = "multi_thread")]
async fn a_hello_that_asks_an_unknown_question_is_refused_with_why() {
    let (mesh, _jobs, peer, worker) = member();
    let (fed, _tx) = link_asking(&mesh, peer, 1, Some(wire::Asks::Unknown));
    until("the hello is refused", || {
        let sent = fed.sent.lock().unwrap();
        sent.iter().any(|f| {
            matches!(f, Frame::Refused(r) if r.reason == RefusedReason::Denied
                && r.message.contains("does not know"))
        })
    })
    .await;
    assert_eq!(serving(&mesh, worker), None);
    mesh.leave().await;
}

/// A replaced link that can no longer serve again drains, and closes once
/// the peer drains it too: once a newer link replaces the serving one
/// again, and once another link serves while its echo is out. The one
/// replaced last still serves again.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_link_that_can_serve_no_more_is_closed() {
    let (mesh, _jobs, peer, worker) = member();
    let (_, first_fed, first_tx) = served(&mesh, peer).await;
    let (_, old, old_tx) = served(&mesh, peer).await;
    let (_, _third, third_tx) = served(&mesh, peer).await;
    on(&first_fed, || drains(&first_fed)).await;
    first_tx.send(drain()).unwrap();
    closes(&first_fed).await;
    drop(third_tx);
    on(&old, || !asked(&old).is_empty()).await;
    round_trip(&old, &old_tx, 70).await;
    // Another link serves while the echo is out.
    let (fourth, _fourth, _fourth_tx) = served(&mesh, peer).await;
    on(&old, || drains(&old)).await;
    old_tx.send(drain()).unwrap();
    closes(&old).await;
    assert_eq!(serving(&mesh, worker), Some(fourth));
    mesh.leave().await;
}

/// An invocation of callable 1 of `worker`, between two workers.
fn invoke(id: u64, worker: WorkerId) -> Frame {
    Frame::Invoke(wire::Invoke {
        id,
        target: wire::Target::Named(1),
        args: Value::Null,
        callables: vec![],
        deadline_ms: 30_000,
        request: Some(vec![1; 16]),
        root: Some(wire::Root {
            worker,
            incarnation: 1,
            number: 0,
        }),
        mark: Some(0),
        reads: false,
    })
}

fn reply(id: u64) -> Bytes {
    let result = Ok(wire::Returned {
        value: Value::Null,
        callables: vec![],
    });
    wire::encode(&Frame::Reply(wire::Reply { id, result })).unwrap()
}

/// The id of the invocation `mesh` sent on `fed`, if any.
fn invoked(fed: &Fed) -> Option<u64> {
    let sent = fed.sent.lock().unwrap();
    sent.iter().find_map(|f| match f {
        Frame::Invoke(i) => Some(i.id),
        _ => None,
    })
}

fn drain() -> Bytes {
    wire::encode(&Frame::Drain(wire::Drain {})).unwrap()
}

/// Whether `mesh` drains the link of `fed`.
fn drains(fed: &Fed) -> bool {
    let sent = fed.sent.lock().unwrap();
    sent.iter().any(|f| matches!(f, Frame::Drain(_)))
}

/// Where `mesh` answered request `id` on `fed`, if it did.
fn reply_at(fed: &Fed, id: u64) -> Option<usize> {
    let sent = fed.sent.lock().unwrap();
    sent.iter()
        .position(|f| matches!(f, Frame::Reply(r) if r.id == id))
}

/// The answer to the first invocation the worker hands its program.
async fn job(jobs: &mut mpsc::UnboundedReceiver<Job>) -> oneshot::Sender<Answer> {
    loop {
        match jobs.recv().await {
            Some(Job::Invoke { reply, .. }) => return reply,
            Some(_) => {}
            None => panic!("the worker stopped"),
        }
    }
}

/// A request this worker sent on a link that then can serve no more is
/// answered on it, even when the peer drains the link before it answers:
/// the link closes only after.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_in_flight_on_a_link_that_ends_is_answered() {
    let (mesh, _jobs, peer, _) = member();
    let (first, old, old_tx) = served(&mesh, peer).await;
    let link = mesh.links.lock().unwrap()[&first].clone();
    let asking = {
        let (mesh, link) = (mesh.clone(), link.clone());
        tokio::spawn(async move {
            let deadline = mesh.driver.deadline(Duration::from_secs(30));
            let me = mesh.me;
            link.request(|id| invoke(id, me), None, deadline).await
        })
    };
    on(&old, || invoked(&old).is_some()).await;
    let _second = served(&mesh, peer).await;
    let _third = served(&mesh, peer).await;
    on(&old, || drains(&old)).await;
    old_tx.send(drain()).unwrap();
    round_trip(&old, &old_tx, 5).await;
    assert!(!link.drained(), "the drain ended with a request unanswered");
    old_tx.send(reply(invoked(&old).unwrap())).unwrap();
    let answer = asking.await.unwrap().map(|(value, _)| value);
    assert!(answer.is_ok(), "the request in flight failed: {answer:?}");
    closes(&old).await;
    mesh.leave().await;
}

/// A request of the peer's on a link that then can serve no more is
/// answered on it, even when the peer drains the link first: the link
/// closes only after the answer went out.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_of_the_peer_in_flight_on_a_link_that_ends_is_answered() {
    let (mesh, mut jobs, peer, worker) = member();
    let (first, old, old_tx) = served(&mesh, peer).await;
    let link = mesh.links.lock().unwrap()[&first].clone();
    old_tx
        .send(wire::encode(&invoke(9, worker)).unwrap())
        .unwrap();
    let answer = job(&mut jobs).await;
    let _second = served(&mesh, peer).await;
    let _third = served(&mesh, peer).await;
    on(&old, || drains(&old)).await;
    old_tx.send(drain()).unwrap();
    round_trip(&old, &old_tx, 5).await;
    assert!(!link.drained(), "the drain ended with a request unanswered");
    answer.send(Ok((Value::Null, vec![]))).unwrap();
    let closed = closes(&old).await;
    assert!(
        reply_at(&old, 9).is_some_and(|at| at < closed),
        "the link closed before the answer reached the peer"
    );
    mesh.leave().await;
}

/// A link that the peer drains serves no more: this worker drains it too,
/// takes no new request on it, and closes it once its own request there
/// is answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_the_peer_drains_serves_no_more_and_closes_once_answered() {
    let (mesh, _jobs, peer, worker) = member();
    let (first, old, old_tx) = served(&mesh, peer).await;
    let link = mesh.links.lock().unwrap()[&first].clone();
    let asking = {
        let (mesh, link) = (mesh.clone(), link.clone());
        tokio::spawn(async move {
            let deadline = mesh.driver.deadline(Duration::from_secs(30));
            let me = mesh.me;
            link.request(|id| invoke(id, me), None, deadline).await
        })
    };
    on(&old, || invoked(&old).is_some()).await;
    old_tx.send(drain()).unwrap();
    on(&old, || drains(&old)).await;
    assert_eq!(serving(&mesh, worker), None);
    assert!(mesh.held_link(worker).is_none());
    let deadline = mesh.driver.deadline(Duration::from_secs(30));
    let me = mesh.me;
    let refused = link.request(|id| invoke(id, me), None, deadline).await;
    assert!(refused.is_err(), "a draining link took a new request");
    old_tx.send(reply(invoked(&old).unwrap())).unwrap();
    let answer = asking.await.unwrap().map(|(value, _)| value);
    assert!(answer.is_ok(), "the request failed: {answer:?}");
    closes(&old).await;
    mesh.leave().await;
}

/// A request the peer sends on a link after this worker drained it, but
/// before the peer heard so, is answered: the peer could not have known.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_crosses_the_drain_is_answered() {
    let (mesh, mut jobs, peer, worker) = member();
    let (_, old, old_tx) = served(&mesh, peer).await;
    let _second = served(&mesh, peer).await;
    let _third = served(&mesh, peer).await;
    on(&old, || drains(&old)).await;
    // Sent before the peer reads that drain.
    old_tx
        .send(wire::encode(&invoke(9, worker)).unwrap())
        .unwrap();
    old_tx.send(drain()).unwrap();
    let answer = job(&mut jobs).await;
    answer.send(Ok((Value::Null, vec![]))).unwrap();
    let closed = closes(&old).await;
    assert!(
        reply_at(&old, 9).is_some_and(|at| at < closed),
        "the link closed with the request unanswered"
    );
    mesh.leave().await;
}

/// A request is queued in one step with the check that the link does not
/// drain: a drain that starts between the two goes out after the request,
/// so that the peer's `drain` follows every request of the peer's.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_checked_as_the_link_starts_to_drain_goes_before_its_drain() {
    let (mesh, _jobs, peer, _) = member();
    let (first, old, _old_tx) = served(&mesh, peer).await;
    let link = mesh.links.lock().unwrap()[&first].clone();
    let asking = {
        let (mesh, link) = (mesh.clone(), link.clone());
        tokio::spawn(async move {
            let deadline = mesh.driver.deadline(Duration::from_secs(30));
            let (me, runtime) = (mesh.me, tokio::runtime::Handle::current());
            let frame = |id| {
                // Checked: the link does not drain. It starts to now.
                let (mesh, link) = (mesh.clone(), link.clone());
                let draining = link.clone();
                std::thread::spawn(move || {
                    let _runtime = runtime.enter();
                    mesh.drain(&link);
                });
                while !draining.drain.sent() {
                    std::thread::yield_now();
                }
                invoke(id, me)
            };
            link.request(frame, None, deadline).await
        })
    };
    on(&old, || drains(&old)).await;
    let sent = old.sent.lock().unwrap().clone();
    let at = |is: fn(&Frame) -> bool| sent.iter().position(is);
    let request = at(|f| matches!(f, Frame::Invoke(_)));
    let drain = at(|f| matches!(f, Frame::Drain(_)));
    assert!(request < drain, "a request followed the drain: {sent:?}");
    assert!(request.is_some(), "the request was not sent");
    asking.abort();
    mesh.leave().await;
}

/// A relayed link of `peer`'s start 1, opened by this worker or the peer.
fn relayed(mesh: &Arc<Mesh>, peer: PeerId, opened: bool) -> (Arc<Fed>, Sender) {
    let hop = relay::Hop { via: 7, opened };
    link_via(mesh, peer, hello_of(1), (opened, Some(hop)))
}

/// A relayed link the peer opened, of a start that an open direct link
/// serves, takes the place, as the newest (a worker's own relayed link
/// never does: docs/protocol.md, section 9.8); the direct one is asked to
/// echo at once, and once
/// it answers, which shows it carries frames both ways, it takes the place
/// back. The relayed link is then the replaced one.
#[tokio::test(flavor = "multi_thread")]
async fn a_direct_link_that_echoes_takes_its_place_back_from_a_relayed_one() {
    let (mesh, _jobs, peer, worker) = member();
    let (direct, fed, tx) = served(&mesh, peer).await;
    let (relayed_fed, relayed_tx) = relayed(&mesh, peer, false);
    round_trip(&relayed_fed, &relayed_tx, 5).await;
    let relayed = serving(&mesh, worker).filter(|&id| id != direct);
    assert!(relayed.is_some(), "the relayed link took no place");
    // The ask was queued on the direct link before it reads this echo.
    round_trip(&fed, &tx, 6).await;
    let asked = asked(&fed);
    assert_eq!(asked.len(), 1, "the direct link was not asked to echo");
    tx.send(echo(Frame::Echoed, asked[0])).unwrap();
    round_trip(&fed, &tx, 7).await;
    assert_eq!(
        serving(&mesh, worker),
        Some(direct),
        "the direct link did not take its place back"
    );
    mesh.leave().await;
}

/// A relayed link that replaces a relayed one while the direct link's
/// echo is out leaves the direct link its way back: the relayed link
/// replaced drains, and the direct one serves once it echoes.
#[tokio::test(flavor = "multi_thread")]
async fn a_direct_link_keeps_its_way_back_when_relayed_links_replace_each_other() {
    // This worker has the smaller ID: its relayed link wins over the
    // peer's, which came first, as a worker's own relayed link takes no
    // open direct link's place.
    let (mesh, _jobs, peer, worker) = loop {
        let m = member();
        if m.0.key.peer_id() < m.2 {
            break m;
        }
    };
    let (direct, fed, tx) = served(&mesh, peer).await;
    let (first_fed, first_tx) = relayed(&mesh, peer, false);
    round_trip(&first_fed, &first_tx, 5).await;
    let first = serving(&mesh, worker).filter(|&id| id != direct);
    round_trip(&fed, &tx, 6).await;
    let asked = asked(&fed);
    assert_eq!(asked.len(), 1, "the direct link was not asked to echo");
    let (second_fed, second_tx) = relayed(&mesh, peer, true);
    round_trip(&second_fed, &second_tx, 7).await;
    let second = serving(&mesh, worker);
    assert!(
        second != first && second != Some(direct),
        "the second relayed link took no place"
    );
    round_trip(&first_fed, &first_tx, 8).await;
    assert!(
        drains(&first_fed),
        "the relayed link replaced does not drain"
    );
    assert!(!drains(&fed), "the direct link lost its way back");
    tx.send(echo(Frame::Echoed, asked[0])).unwrap();
    round_trip(&fed, &tx, 9).await;
    assert_eq!(
        serving(&mesh, worker),
        Some(direct),
        "the direct link did not take its place back"
    );
    mesh.leave().await;
}
