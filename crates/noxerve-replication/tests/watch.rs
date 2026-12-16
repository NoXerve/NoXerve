//! Watches over a lossy network: a watcher that moves between replicas
//! mid-stream, with batches lost, repeated and reordered, ends with the same
//! projection as the replicas, and what it reported adds up to it.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::log::{self, Compactor, LogMessage, LogReplica};
use noxerve_replication::map::{MapMessage, MapReplica};
use noxerve_replication::watch::{
    self, LogBatch, LogChange, LogWatch, MapBatch, MapChange, MapWatch,
};
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum Step {
    /// A write on a replica: a put of `value`, or a removal.
    Write {
        at: usize,
        key: u8,
        value: Option<u8>,
    },
    /// Delivers a message between replicas, maybe keeping a copy.
    Deliver { pick: usize, duplicate: bool },
    /// Delivers a batch to the watcher, maybe keeping a copy.
    Batch { pick: usize, duplicate: bool },
    /// Loses a message or a batch.
    Drop { pick: usize, batch: bool },
    /// Anti-entropy between two replicas.
    Sync { from: usize, to: usize },
    /// The watcher sends its cursor to its replica again.
    Resume,
    /// The watcher's replica is gone: it moves to another.
    Failover { to: usize },
    /// A compaction round on a log (ignored for maps).
    Compact { holder: usize },
}

fn step(n: usize) -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => (0..n, 0u8..6, prop::option::of(any::<u8>()))
            .prop_map(|(at, key, value)| Step::Write { at, key, value }),
        6 => (any::<usize>(), any::<bool>()).prop_map(|(pick, duplicate)| Step::Deliver { pick, duplicate }),
        6 => (any::<usize>(), any::<bool>()).prop_map(|(pick, duplicate)| Step::Batch { pick, duplicate }),
        2 => (any::<usize>(), any::<bool>()).prop_map(|(pick, batch)| Step::Drop { pick, batch }),
        1 => (0..n, 0..n).prop_map(|(from, to)| Step::Sync { from, to }),
        1 => Just(Step::Resume),
        1 => (0..n).prop_map(|to| Step::Failover { to }),
        1 => (0..n).prop_map(|holder| Step::Compact { holder }),
    ]
}

fn take<T: Clone>(net: &mut Vec<T>, pick: usize, duplicate: bool) -> Option<T> {
    if net.is_empty() {
        return None;
    }
    let i = pick % net.len();
    Some(if duplicate {
        net[i].clone()
    } else {
        net.swap_remove(i)
    })
}

// ---------------------------------------------------------------------------
// map
// ---------------------------------------------------------------------------

const PREFIX: &[u8] = b"k";

fn key(k: u8) -> Vec<u8> {
    // Keys 0 and 1 lie outside the watched prefix.
    if k < 2 { vec![b'x', k] } else { vec![b'k', k] }
}

struct MapRun {
    rs: Vec<MapReplica>,
    watcher: MapWatch,
    /// What the watcher's changes add up to.
    seen: BTreeMap<Vec<u8>, Vec<u8>>,
}

fn run_map(n: usize, steps: &[Step]) -> MapRun {
    let mut rs: Vec<MapReplica> = (1..=n as WorkerId).map(|w| MapReplica::new(w, 1)).collect();
    let mut net: Vec<(usize, usize, MapMessage)> = Vec::new();
    // Batches to the watcher: (from replica, batch).
    let mut batches: Vec<(usize, MapBatch)> = Vec::new();
    let mut watcher = MapWatch::new(PREFIX.to_vec());
    let mut seen = BTreeMap::new();
    let mut serving = 0;
    let apply = |w: &mut MapWatch, seen: &mut BTreeMap<Vec<u8>, Vec<u8>>, b: &MapBatch| {
        for c in w.apply(b) {
            match c {
                MapChange::Put { key, value } => {
                    seen.insert(key, value);
                }
                MapChange::Removed { key } => {
                    assert!(seen.remove(&key).is_some(), "removed what it never saw");
                }
            }
        }
    };
    for s in steps {
        // The replica changed by this step, and its state before.
        let mut touched: Option<(usize, _)> = None;
        match *s {
            Step::Write { at, key: k, value } => {
                touched = Some((at, rs[at].map().clone()));
                let d = match value {
                    Some(v) => rs[at].put(key(k), vec![v]),
                    None => rs[at].remove(key(k)),
                };
                for to in (0..n).filter(|&t| t != at) {
                    net.push((to, at, d.clone()));
                }
            }
            Step::Deliver { pick, duplicate } => {
                if let Some((to, from, msg)) = take(&mut net, pick, duplicate) {
                    touched = Some((to, rs[to].map().clone()));
                    let (reply, changed) = rs[to].receive(msg);
                    // The inflation filter is the optimal delta.
                    let before = &touched.as_ref().expect("set").1;
                    assert_eq!(changed, rs[to].map().delta(before));
                    if let Some(reply) = reply {
                        net.push((from, to, reply));
                    }
                }
            }
            Step::Batch { pick, duplicate } => {
                if let Some((from, b)) = take(&mut batches, pick, duplicate) {
                    // A batch from a replica the watcher left still counts:
                    // any replica's batch is part of the state.
                    let _ = from;
                    apply(&mut watcher, &mut seen, &b);
                }
            }
            Step::Drop { pick, batch } => {
                if batch {
                    take(&mut batches, pick, false);
                } else {
                    take(&mut net, pick, false);
                }
            }
            Step::Sync { from, to } if from != to => {
                net.push((to, from, rs[from].sync()));
            }
            Step::Resume => {
                batches.push((
                    serving,
                    watch::serve_map(rs[serving].map(), PREFIX, &watcher.digest()),
                ));
            }
            Step::Failover { to } => {
                serving = to;
                batches.push((
                    serving,
                    watch::serve_map(rs[serving].map(), PREFIX, &watcher.digest()),
                ));
            }
            _ => {}
        }
        if let Some((at, before)) = touched
            && at == serving
        {
            let changed = rs[at].map().delta(&before);
            batches.push((at, watch::map_live(&changed, PREFIX)));
        }
    }
    // Reliable anti-entropy between every pair, then the batches in flight
    // and one last resume.
    for _ in 0..2 {
        for i in 0..n {
            for j in (0..n).filter(|&j| j != i) {
                let mut flight = vec![(j, i, rs[i].sync())];
                while let Some((to, from, msg)) = flight.pop() {
                    if let Some(reply) = rs[to].handle(msg) {
                        flight.push((from, to, reply));
                    }
                }
            }
        }
    }
    for (_, b) in std::mem::take(&mut batches) {
        apply(&mut watcher, &mut seen, &b);
    }
    let last = watch::serve_map(rs[serving].map(), PREFIX, &watcher.digest());
    apply(&mut watcher, &mut seen, &last);
    MapRun { rs, watcher, seen }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// A map watcher that moves between replicas mid-stream, under loss,
    /// duplication and reordering, ends with the replicas' projection, and
    /// its puts and removals add up to it.
    #[test]
    fn a_map_watcher_ends_with_the_projection(n in 2usize..4, steps in prop::collection::vec(step(3), 0..150)) {
        let steps: Vec<Step> = steps.into_iter().map(|s| clamp(s, n)).collect();
        let MapRun { rs, watcher, seen } = run_map(n, &steps);
        let projection = rs[0].map().project(PREFIX);
        for r in &rs {
            prop_assert_eq!(r.map().project(PREFIX), projection.clone());
        }
        prop_assert_eq!(watcher.view(), &projection);
        let live: BTreeMap<Vec<u8>, Vec<u8>> =
            projection.iter().map(|(k, v)| (k.to_vec(), v.to_vec())).collect();
        prop_assert_eq!(seen, live);
    }
}

fn clamp(s: Step, n: usize) -> Step {
    match s {
        Step::Write { at, key, value } => Step::Write {
            at: at % n,
            key,
            value,
        },
        Step::Sync { from, to } => Step::Sync {
            from: from % n,
            to: to % n,
        },
        Step::Failover { to } => Step::Failover { to: to % n },
        Step::Compact { holder } => Step::Compact { holder: holder % n },
        s => s,
    }
}

// ---------------------------------------------------------------------------
// log
// ---------------------------------------------------------------------------

/// A fold that keeps every entry, in order.
fn concat(state: &mut Vec<u8>, e: &log::Entry) {
    state.extend(e.writer.to_le_bytes());
    state.extend(e.seq.to_le_bytes());
    state.extend((e.payload.len() as u64).to_le_bytes());
    state.extend(&e.payload);
}

/// What a log watcher's handler keeps: the state its changes fold to.
#[derive(Default)]
struct Handler {
    state: Vec<u8>,
    resets: usize,
    /// Per writer, the last sequence number seen since the last reset.
    last: BTreeMap<WorkerId, u64>,
}

impl Handler {
    fn take(&mut self, changes: Vec<LogChange>) {
        for c in changes {
            match c {
                LogChange::Reset(s) => {
                    self.state = s.state.clone();
                    self.last = s.cut.marks.clone();
                    self.resets += 1;
                }
                LogChange::Appended(e) => {
                    let last = self.last.entry(e.writer).or_default();
                    assert_eq!(e.seq, *last + 1, "each writer's entries in sequence");
                    *last = e.seq;
                    concat(&mut self.state, &e);
                }
            }
        }
    }
}

struct LogRun {
    rs: Vec<LogReplica>,
    watcher: LogWatch,
    handler: Handler,
    cuts: usize,
}

fn compact(rs: &mut [LogReplica], holder: usize, token: u64) -> Option<LogMessage> {
    let ids: Vec<WorkerId> = rs.iter().map(|r| r.id()).collect();
    let t = Stamp {
        epoch: 1,
        sequence: token,
    };
    let mut c = Compactor::new(ids.clone(), t).unwrap();
    for (i, r) in rs.iter_mut().enumerate() {
        if let Some(LogMessage::Ack(a)) = r.handle(c.query()) {
            c.handle(ids[i], a);
        }
    }
    rs[holder].compact(&c).ok().flatten()
}

fn run_log(n: usize, steps: &[Step]) -> LogRun {
    let mut rs: Vec<LogReplica> = (1..=n as WorkerId)
        .map(|i| LogReplica::new(i, concat))
        .collect();
    let mut net: Vec<(usize, usize, LogMessage)> = Vec::new();
    let mut batches: Vec<LogBatch> = Vec::new();
    let mut watcher = LogWatch::new();
    let mut handler = Handler::default();
    let mut serving = 0;
    let mut tokens = 0;
    let mut cuts = 0;
    let mut appended = 0u8;
    for s in steps {
        let mut touched: Option<(usize, log::Log)> = None;
        match *s {
            Step::Write { at, .. } => {
                touched = Some((at, rs[at].log().clone()));
                appended = appended.wrapping_add(1);
                let d = rs[at].append(vec![appended]).unwrap();
                for to in (0..n).filter(|&t| t != at) {
                    net.push((to, at, d.clone()));
                }
            }
            Step::Deliver { pick, duplicate } => {
                if let Some((to, from, msg)) = take(&mut net, pick, duplicate) {
                    touched = Some((to, rs[to].log().clone()));
                    if let Some(reply) = rs[to].handle(msg) {
                        net.push((from, to, reply));
                    }
                }
            }
            Step::Batch { pick, duplicate } => {
                if let Some(b) = take(&mut batches, pick, duplicate) {
                    handler.take(watcher.apply(&b));
                }
            }
            Step::Drop { pick, batch } => {
                if batch {
                    take(&mut batches, pick, false);
                } else {
                    take(&mut net, pick, false);
                }
            }
            Step::Sync { from, to } if from != to => {
                net.push((to, from, rs[from].sync()));
            }
            Step::Resume => {
                if let Some(b) = watch::serve_log(rs[serving].log(), &watcher.cursor()) {
                    batches.push(b);
                }
            }
            Step::Failover { to } => {
                serving = to;
                if let Some(b) = watch::serve_log(rs[serving].log(), &watcher.cursor()) {
                    batches.push(b);
                }
            }
            Step::Compact { holder } => {
                tokens += 1;
                if let Some(cut) = compact(&mut rs, holder, tokens) {
                    cuts += 1;
                    for to in (0..n).filter(|&t| t != holder) {
                        net.push((to, holder, cut.clone()));
                    }
                }
            }
            _ => {}
        }
        if let Some((at, before)) = touched
            && at == serving
        {
            let changed = rs[at].log().delta(&before);
            if !changed.is_empty() {
                batches.push(watch::log_live(&changed));
            }
        }
    }
    // Reliable anti-entropy until every replica holds the same, then the
    // batches in flight and resumes until the watcher is served.
    loop {
        let before: Vec<log::Digest> = rs.iter().map(|r| r.log().digest()).collect();
        for i in 0..n {
            for j in (0..n).filter(|&j| j != i) {
                let mut flight = vec![(j, i, rs[i].sync())];
                while let Some((to, from, msg)) = flight.pop() {
                    if let Some(reply) = rs[to].handle(msg) {
                        flight.push((from, to, reply));
                    }
                }
            }
        }
        if rs.iter().map(|r| r.log().digest()).collect::<Vec<_>>() == before {
            break;
        }
    }
    for b in std::mem::take(&mut batches) {
        handler.take(watcher.apply(&b));
    }
    let last = watch::serve_log(rs[serving].log(), &watcher.cursor())
        .expect("a replica that holds everything serves any cursor");
    handler.take(watcher.apply(&last));
    LogRun {
        rs,
        watcher,
        handler,
        cuts,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// A log watcher that moves between replicas mid-stream, under loss,
    /// duplication, reordering and compaction, sees each writer's entries in
    /// sequence, and what it reported folds to the replicas' state.
    #[test]
    fn a_log_watcher_ends_with_the_state(n in 2usize..4, steps in prop::collection::vec(step(3), 0..150)) {
        let steps: Vec<Step> = steps.into_iter().map(|s| clamp(s, n)).collect();
        let LogRun { rs, watcher, handler, .. } = run_log(n, &steps);
        let state = rs[0].state();
        for r in &rs {
            prop_assert_eq!(r.state(), state.clone());
        }
        prop_assert_eq!(watcher.cursor().marks().collect::<Vec<_>>(), rs[0].log().digest().marks().collect::<Vec<_>>());
        // The handler appends in arrival order, the fold in (time, writer,
        // sequence) order: compare per writer.
        prop_assert_eq!(per_writer(&handler.state), per_writer(&state));
    }
}

/// A `concat` state split per writer, keeping each writer's own order.
fn per_writer(mut state: &[u8]) -> BTreeMap<u64, Vec<Vec<u8>>> {
    let mut out: BTreeMap<u64, Vec<Vec<u8>>> = BTreeMap::new();
    while !state.is_empty() {
        let writer = u64::from_le_bytes(state[..8].try_into().unwrap());
        let len = u64::from_le_bytes(state[16..24].try_into().unwrap()) as usize;
        out.entry(writer)
            .or_default()
            .push(state[..24 + len].to_vec());
        state = &state[24 + len..];
    }
    out
}

/// A watcher whose cursor falls below a compaction cut gets a reset with
/// the snapshot, then every entry above the cut; one that kept up does not.
#[test]
fn a_log_watcher_below_the_cut_gets_a_reset() {
    let mut rs: Vec<LogReplica> = (1..=3).map(|i| LogReplica::new(i, concat)).collect();
    let mut behind = LogWatch::new();
    let mut current = LogWatch::new();
    let mut all = Vec::new();
    for i in 0..6u64 {
        let LogMessage::Delta(e) = rs[(i % 3) as usize].append(vec![i as u8]).unwrap() else {
            panic!()
        };
        for r in rs.iter_mut() {
            r.handle(LogMessage::Delta(e.clone()));
        }
        all.extend(e);
        if i == 1 {
            // The behind watcher saw the first two entries only.
            behind.apply(&watch::serve_log(rs[0].log(), &behind.cursor()).unwrap());
        }
    }
    let first = current.apply(&watch::serve_log(rs[0].log(), &current.cursor()).unwrap());
    assert_eq!(first.len(), 6);
    let LogMessage::Cut(cut) = compact(&mut rs, 0, 1).expect("a cut") else {
        panic!()
    };
    for r in &mut rs[1..] {
        r.handle(LogMessage::Cut(cut.clone()));
    }
    let LogMessage::Delta(after) = rs[1].append(b"after".to_vec()).unwrap() else {
        panic!()
    };
    rs[0].handle(LogMessage::Delta(after.clone()));
    rs[2].handle(LogMessage::Delta(after.clone()));

    // Served by another replica than before: still a reset.
    let batch = watch::serve_log(rs[2].log(), &behind.cursor()).unwrap();
    assert!(batch.synced);
    assert_eq!(batch.stable.as_ref(), Some(&cut.marks));
    let changes = behind.apply(&batch);
    assert!(
        matches!(&changes[0], LogChange::Reset(s) if s.cut == cut),
        "{changes:?}"
    );
    assert_eq!(changes[1..], [LogChange::Appended(after[0].clone())]);
    assert_eq!(behind.cursor(), rs[2].log().digest());
    assert_eq!(behind.stable(), &cut.marks);
    assert!(
        behind.apply(&batch).is_empty(),
        "a repeated reset changes nothing"
    );

    // The watcher that kept up gets the new entry only.
    let changes = current.apply(&watch::serve_log(rs[1].log(), &current.cursor()).unwrap());
    assert_eq!(changes, [LogChange::Appended(after[0].clone())]);
}

/// A replica behind a watcher in one writer and past its cursor's cut in
/// another cannot serve it without moving its cursor back: it declines.
#[test]
fn a_replica_behind_the_watcher_declines_a_reset() {
    let mut a = LogReplica::new(1, concat);
    let mut b = LogReplica::new(2, concat);
    let mut c = LogReplica::new(3, concat);
    let d1 = a.append(b"a1".to_vec()).unwrap();
    b.handle(d1.clone());
    // Only a and c have a's second entry, and c's entry comes after it.
    let d2 = a.append(b"a2".to_vec()).unwrap();
    c.handle(d1);
    c.handle(d2);
    let LogMessage::Delta(from_c) = c.append(b"c1".to_vec()).unwrap() else {
        panic!()
    };
    b.handle(LogMessage::Delta(from_c.clone()));
    let mut w = LogWatch::new();
    // The watcher sees b's entry from a replica that has it.
    let LogMessage::Delta(mut e) = b.append(b"b1".to_vec()).unwrap() else {
        panic!()
    };
    e.extend(from_c);
    w.apply(&watch::serve_log(b.log(), &w.cursor()).unwrap());
    // Replica a compacts alone (as the only replica of its set) without
    // b's entry.
    let mut c = Compactor::new(
        [1],
        Stamp {
            epoch: 1,
            sequence: 1,
        },
    )
    .unwrap();
    c.handle(1, a.ack(c.token()));
    a.compact(&c).unwrap().expect("a cut");
    let w2 = LogWatch::new();
    assert!(watch::serve_log(a.log(), &w.cursor()).is_none());
    assert!(watch::serve_log(a.log(), &w2.cursor()).is_some());
    a.handle(LogMessage::Delta(e));
    assert!(watch::serve_log(a.log(), &w.cursor()).is_some());
}

/// The property runs must actually compact and reset.
#[test]
fn the_log_simulation_compacts_and_resets() {
    let mut steps = Vec::new();
    for round in 0..15u64 {
        for at in 0..3 {
            steps.push(Step::Write {
                at,
                key: 0,
                value: None,
            });
        }
        for pick in 0..8 {
            steps.push(Step::Deliver {
                pick,
                duplicate: false,
            });
        }
        // The watcher loses its batches for a while.
        if round % 5 == 0 {
            for _ in 0..4 {
                steps.push(Step::Drop {
                    pick: 0,
                    batch: true,
                });
            }
        } else {
            steps.push(Step::Batch {
                pick: 0,
                duplicate: false,
            });
        }
        steps.push(Step::Compact {
            holder: round as usize % 3,
        });
        steps.push(Step::Failover {
            to: (round as usize + 1) % 3,
        });
    }
    let run = run_log(3, &steps);
    assert!(run.cuts > 0, "no cut was made");
    assert!(run.handler.resets > 0, "no reset was sent");
    assert_eq!(
        per_writer(&run.handler.state),
        per_writer(&run.rs[0].state())
    );
}
