//! What a worker in limbo does with the answers of its watches.

use super::super::tests::alone;
use super::*;
use crate::Founding;

/// A worker in limbo admitted by start `admitter` of worker 9, joining
/// through two addresses, with a watch under way through each.
fn in_limbo(mesh: &Arc<Mesh>, admitter: wire::Start) -> Task {
    let addrs = vec![
        "quic://127.0.0.1:1".to_string(),
        "quic://127.0.0.1:2".to_string(),
    ];
    let me = wire::Start {
        worker: mesh.me,
        incarnation: mesh.incarnation,
    };
    let join = Join::new(
        join::Config {
            me,
            founding: Founding::Wait,
            stored: false,
            record: Vec::new(),
            given: usize::MAX,
            seed: Vec::new(),
            bound: crate::wire::MAX_REPORTS,
            attempts: join::ATTEMPTS,
            rule: join::model::Rule::Closed,
        },
        vec![0, 1],
    );
    let config = joining::Config {
        driver: mesh.driver.clone(),
        hello: Mesh::hello_from(
            "s",
            "",
            &addrs[0],
            mesh.incarnation,
            &[],
            &Detail::default(),
        ),
        peer: mesh.key.peer_id(),
        admit: Arc::new(|_| Decision::Allow),
        secret: None,
        credentials: None,
        founding: Founding::Wait,
        stored: None,
        addrs: addrs.clone(),
        remembered: 0,
        seed: Vec::new(),
        founder: Default::default(),
        draw: 0,
        starts: mesh.starts.clone(),
    };
    let mut task = Task {
        join,
        config: Arc::new(config),
        admitter: (addrs[0].clone(), Some(admitter)),
        fresh: false,
        heard: mpsc::unbounded_channel().0,
        askers: BTreeMap::new(),
        asks: BTreeMap::new(),
        pauses: BTreeMap::new(),
        admitted: BTreeMap::new(),
        refusals: BTreeMap::new(),
        turns: Turns::new(0..2),
        watches: BTreeMap::new(),
        next: 0,
        over: false,
    };
    for at in task.turns.ask() {
        task.watches.insert(at, mesh.driver.run(async {}));
    }
    task
}

/// A watch that names a later start of the admitter that this worker
/// cannot take in, as it knows a later one still, leaves no address under
/// watch without a watch: it watches anew.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_start_that_cannot_be_heard_leaves_no_address_asked_without_a_watch() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    let at = |count: u64| count << 32 | 1;
    let admitter = wire::Start {
        worker: 9,
        incarnation: at(3),
    };
    mesh.hear(9, at(5)).unwrap();
    let mut task = in_limbo(&mesh, admitter);
    assert_eq!(task.turns.under_way(), 2);
    assert!(mesh.hear(9, at(4)).is_err());
    let gone = Answer::Gone(Some(at(4)));
    task.take(&mesh, Heard::Watched(0, admitter, gone));
    assert_eq!(task.turns.under_way(), task.watches.len());
}
