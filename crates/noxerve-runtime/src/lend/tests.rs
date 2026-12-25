use std::future::Future;
use std::sync::Mutex;
use std::task::{Context, Waker};

use noxerve_net::PeerKey;

use super::*;
use crate::driver::{BoxFuture, Driver, Executor, OsLinks, OsPlatform, Task};
use crate::hold::HoldOptions;
use crate::mesh::{Events, MeshConfig};

/// An executor that keeps every task it is given and never runs one, so
/// that a test drops a task as an executor that stops does.
#[derive(Default)]
struct Kept(Mutex<Vec<BoxFuture<'static, ()>>>);

impl Kept {
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    fn last(&self) -> Option<BoxFuture<'static, ()>> {
        self.0.lock().unwrap().pop()
    }
}

impl Executor for Kept {
    fn spawn(&self, task: BoxFuture<'static, ()>) -> Task {
        self.0.lock().unwrap().push(task);
        Task::new(|| {})
    }

    fn block(&self, work: Box<dyn FnOnce() + Send>) {
        work();
    }
}

/// A worker alone, whose tasks `kept` keeps, and a hold it lends.
fn lending(kept: &Arc<Kept>) -> (Arc<Mesh>, Arc<Lending>) {
    let key = Arc::new(PeerKey::generate().unwrap());
    let me = crate::serve::worker_id(&key.peer_id());
    let driver = Driver::new(
        Arc::new(OsPlatform),
        Arc::new(OsLinks::new(key.clone())),
        kept.clone(),
    );
    let (mesh, _jobs) = Mesh::new(MeshConfig {
        key,
        service: "org.example.lend".into(),
        digest: String::new(),
        seed: b"test".to_vec(),
        replicas: 1,
        loads: Default::default(),
        state: Default::default(),
        holds: Default::default(),
        blobs: Default::default(),
        lending: Default::default(),
        credential: Vec::new(),
        secret: None,
        detail: Default::default(),
        announced: Default::default(),
        admit: Arc::new(|_| crate::Decision::Allow),
        credentials: None,
        relay_limits: Default::default(),
        events: Events {
            channel: tokio::sync::broadcast::channel(16).0,
            callback: None,
        },
        incarnation: 1,
        starts: Arc::default(),
        driver,
    });
    let rt = HoldRt::new("lent", HoldOptions::default(), (me, 1), None, Vec::new()).unwrap();
    (mesh, Arc::new(Lending::new(rt)))
}

/// Client 1 has the hold and client 2 waits for its turn. The lending is
/// released, as when client 1 goes away, and the executor drops the task
/// of the release before it ends, as one that stops does. Client 2 may take
/// its turn all the same, and is woken to take it.
#[test]
fn a_release_whose_task_is_dropped_still_gives_the_next_client_its_turn() {
    let kept = Arc::new(Kept::default());
    let (mesh, lending) = lending(&kept);
    {
        let mut st = lending.lock();
        st.lessee = Some(1);
        st.queue.push_back(2);
    }
    let changed = lending.changed.notified();
    let mut changed = std::pin::pin!(changed);
    changed.as_mut().enable();

    let before = kept.len();
    lending.release(&mesh, lending.lock());
    assert!(
        !Lending::may_take_turn(&lending.lock(), 2),
        "client 2 took its turn while the release was under way"
    );
    assert_eq!(kept.len(), before + 1, "the release started no task");
    drop(kept.last());

    assert!(
        Lending::may_take_turn(&lending.lock(), 2),
        "the release's task was dropped, and client 2 never gets its turn"
    );
    let mut cx = Context::from_waker(Waker::noop());
    assert!(
        changed.as_mut().poll(&mut cx).is_ready(),
        "client 2, waiting for its turn, is never woken"
    );
}

/// Client 1 has the hold and client 2 waits for its turn. Client 1 gives
/// the hold up, then stops waiting for the answer, and the executor drops
/// the task of the release before it ends, as one that stops does. Client 2
/// may take its turn all the same, and is woken to take it.
#[test]
fn a_give_up_whose_task_is_dropped_still_gives_the_next_client_its_turn() {
    let kept = Arc::new(Kept::default());
    let (mesh, lending) = lending(&kept);
    {
        let mut st = lending.lock();
        st.lessee = Some(1);
        st.lent = Some(Token::default());
        st.queue.push_back(2);
    }
    let changed = lending.changed.notified();
    let mut changed = std::pin::pin!(changed);
    changed.as_mut().enable();

    let before = kept.len();
    let mut cx = Context::from_waker(Waker::noop());
    let mut given_up = Box::pin(lending.give_up(&mesh, 1, false));
    assert!(
        given_up.as_mut().poll(&mut cx).is_pending(),
        "the give-up answered before its release ran"
    );
    drop(given_up);
    assert!(
        !Lending::may_take_turn(&lending.lock(), 2),
        "client 2 took its turn while the release was under way"
    );
    assert_eq!(kept.len(), before + 1, "the give-up started no task");
    drop(kept.last());

    assert!(
        Lending::may_take_turn(&lending.lock(), 2),
        "the give-up's task was dropped, and client 2 never gets its turn"
    );
    assert!(
        changed.as_mut().poll(&mut cx).is_ready(),
        "client 2, waiting for its turn, is never woken"
    );
}

#[test]
fn a_try_refused_for_a_worker_named_gives_way() {
    assert_eq!(
        refused(Refusal::Named { holder: 7 }),
        LocalHoldAnswer::GivesWay
    );
    assert!(matches!(
        refused(Refusal::Stale),
        LocalHoldAnswer::Refused(_)
    ));
}
