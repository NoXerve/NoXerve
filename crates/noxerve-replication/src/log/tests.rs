//! Tests of the log: merges, digests, compaction and catching up.

use super::*;
use proptest::prelude::*;

/// A fold that keeps every entry in order, so any change of order or
/// content shows.
fn concat(state: &mut Vec<u8>, e: &Entry) {
    state.extend(e.writer.to_le_bytes());
    state.extend(e.seq.to_le_bytes());
    state.extend((e.payload.len() as u64).to_le_bytes());
    state.extend(&e.payload);
}

/// The same, but in reverse byte order: a fold no replica agrees with.
fn other(state: &mut Vec<u8>, e: &Entry) {
    state.extend(e.seq.to_be_bytes());
}

fn replica(id: WorkerId) -> LogReplica {
    LogReplica::new(id, concat)
}

fn token(sequence: u64) -> Stamp {
    Stamp { epoch: 1, sequence }
}

fn payloads(log: &Log) -> Vec<(WorkerId, u64)> {
    log.fold().iter().map(|e| (e.writer, e.seq)).collect()
}

fn delta(r: &mut LogReplica, payload: &[u8]) -> LogMessage {
    r.append(payload.to_vec()).expect("append")
}

/// Exchanges digests between every pair until nothing changes.
fn settle(rs: &mut [LogReplica]) {
    loop {
        let before: Vec<Digest> = rs.iter().map(|r| r.log().digest()).collect();
        for i in 0..rs.len() {
            for j in (0..rs.len()).filter(|&j| j != i) {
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
}

/// Runs one compaction with `rs[holder]` as the holder, every message
/// delivered. Returns the cut message, if any.
fn compact(rs: &mut [LogReplica], holder: usize, t: Stamp) -> Option<LogMessage> {
    let ids: Vec<WorkerId> = rs.iter().map(|r| r.id()).collect();
    let mut c = Compactor::new(ids.clone(), t).unwrap();
    for (i, r) in rs.iter_mut().enumerate() {
        if let Some(LogMessage::Ack(a)) = r.handle(c.query()) {
            c.handle(ids[i], a);
        }
    }
    assert!(c.missing().is_empty());
    let cut = rs[holder].compact(&c).unwrap()?;
    for i in (0..rs.len()).filter(|&i| i != holder) {
        let mut flight = vec![(i, holder, cut.clone())];
        while let Some((to, from, msg)) = flight.pop() {
            if let Some(reply) = rs[to].handle(msg) {
                flight.push((from, to, reply));
            }
        }
    }
    Some(cut)
}

#[test]
fn writers_append_to_their_own_logs() {
    let mut a = replica(1);
    let mut b = replica(2);
    let LogMessage::Delta(da) = delta(&mut a, b"a1") else {
        panic!()
    };
    let LogMessage::Delta(db) = delta(&mut b, b"b1") else {
        panic!()
    };
    assert_eq!((da[0].writer, da[0].seq), (1, 1));
    assert_eq!((db[0].writer, db[0].seq), (2, 1));
    delta(&mut a, b"a2");
    assert_eq!(a.log().mark(1), 2);
    assert_eq!(a.log().mark(2), 0);
}

#[test]
fn fold_orders_by_counter_writer_and_sequence() {
    let mut a = replica(1);
    let mut b = replica(2);
    let d1 = delta(&mut a, b"x");
    let d2 = delta(&mut b, b"y");
    let d3 = delta(&mut b, b"z");
    for d in [d2.clone(), d3.clone()] {
        assert_eq!(a.handle(d), None);
    }
    assert_eq!(b.handle(d1), None);
    assert_eq!(payloads(a.log()), vec![(1, 1), (2, 1), (2, 2)]);
    assert_eq!(a.log().fold(), b.log().fold());
}

#[test]
fn an_append_after_reading_sorts_after_what_was_read() {
    let mut a = replica(1);
    let mut b = replica(2);
    for _ in 0..9 {
        delta(&mut a, b"earlier");
    }
    let d = delta(&mut a, b"first");
    b.handle(d);
    // b has appended nothing, but it has seen a's entry. Its first
    // entry sorts after it, though a's earlier entries never came.
    let LogMessage::Delta(reply) = delta(&mut b, b"reply") else {
        panic!()
    };
    assert_eq!(reply[0].counter, 11);
    assert_eq!(b.log().len(), 2);
}

#[test]
fn a_gap_is_pulled_and_hides_later_entries() {
    let mut a = replica(1);
    let mut b = replica(2);
    let first = delta(&mut a, b"1");
    let second = delta(&mut a, b"2");
    drop(first); // lost
    let pull = b.handle(second).expect("a pull for the gap");
    assert_eq!(
        pull,
        LogMessage::Pull(vec![Range {
            writer: 1,
            from: 1,
            to: 1
        }])
    );
    assert!(b.log().fold().is_empty(), "entry 2 waits for entry 1");
    assert_eq!(b.log().len(), 1);
    let delta = a.handle(pull).expect("the missing entry");
    assert_eq!(b.handle(delta), None);
    assert_eq!(payloads(b.log()), vec![(1, 1), (1, 2)]);
}

#[test]
fn anti_entropy_exchanges_both_ways() {
    let mut a = replica(1);
    let mut b = replica(2);
    delta(&mut a, b"a");
    delta(&mut b, b"b");
    let repair = b.handle(a.sync()).expect("b has what a lacks");
    let back = a.handle(repair).expect("a has what b lacks");
    assert_eq!(b.handle(back), None);
    assert_eq!(a.log().fold(), b.log().fold());
    assert_eq!(a.log().digest(), b.log().digest());
    assert_eq!(b.handle(a.sync()), None, "nothing left to exchange");
}

#[test]
fn duplicates_change_nothing() {
    let mut a = replica(1);
    let mut b = replica(2);
    let d = delta(&mut a, b"once");
    b.handle(d.clone());
    let before = b.log().clone();
    b.handle(d);
    assert_eq!(b.log(), &before);
    let mut log = Log::new();
    let zero = Entry {
        writer: 1,
        seq: 0,
        counter: 0,
        payload: vec![],
    };
    assert!(!log.insert(&zero), "sequence 0 is not valid");
}

#[test]
fn compaction_keeps_the_state_and_frees_entries() {
    let mut rs: Vec<LogReplica> = (1..=3).map(replica).collect();
    for i in [0, 1, 2, 0, 1] {
        delta(&mut rs[i], b"x");
    }
    settle(&mut rs);
    let before = rs[0].state();
    assert_eq!(rs[0].log().len(), 5);
    let Some(LogMessage::Cut(cut)) = compact(&mut rs, 1, token(1)) else {
        panic!("a cut")
    };
    assert_eq!(cut.token, token(1));
    assert_eq!(cut.marks, BTreeMap::from([(1, 2), (2, 2), (3, 1)]));
    for r in &rs {
        assert_eq!(r.log().cut(), Some(&cut));
        assert!(r.log().is_empty(), "everything is in the snapshot");
        assert_eq!(r.state(), before);
        assert_eq!(r.log().digest().mark(1), 2, "marks count the snapshot");
    }
    // Appends go on above the cut, and anything at or below it is
    // refused.
    let d = delta(&mut rs[2], b"after");
    let LogMessage::Delta(ref e) = d else {
        panic!()
    };
    assert_eq!(e[0].seq, 2);
    assert!(e[0].order() > cut.key);
    let mut late = e[0].clone();
    late.seq = 3;
    late.counter = cut.key.0;
    assert!(!rs[0].log.insert(&late), "below the cut");
    rs[0].handle(d);
    assert_eq!(rs[0].log().len(), 1);
    // Nothing new acknowledged: nothing to cut.
    assert_eq!(compact(&mut rs, 1, token(2)), None);
}

#[test]
fn an_entry_not_everywhere_holds_the_cut_back() {
    let mut rs: Vec<LogReplica> = (1..=3).map(replica).collect();
    let d1 = delta(&mut rs[0], b"a");
    rs[1].handle(d1.clone());
    rs[2].handle(d1);
    // Writer 3's entry reaches nobody.
    let lost = delta(&mut rs[2], b"early");
    let d2 = delta(&mut rs[1], b"b");
    rs[0].handle(d2.clone());
    rs[2].handle(d2);
    assert_eq!(compact(&mut rs, 0, token(1)), None, "writer 3 blocks it");
    rs[0].handle(lost.clone());
    // Everyone except replica 2 has it: still blocked.
    assert_eq!(compact(&mut rs, 0, token(2)), None);
    rs[1].handle(lost);
    let Some(LogMessage::Cut(cut)) = compact(&mut rs, 0, token(3)) else {
        panic!("a cut")
    };
    assert_eq!(cut.marks, BTreeMap::from([(1, 1), (2, 1), (3, 1)]));
}

#[test]
fn the_cut_stays_below_entries_not_everywhere() {
    let mut rs: Vec<LogReplica> = (1..=3).map(replica).collect();
    for i in 0..3 {
        delta(&mut rs[i], b"x");
        settle(&mut rs);
    }
    // Writer 1 appends twice more; only its own replica has them.
    delta(&mut rs[0], b"y");
    delta(&mut rs[0], b"z");
    let Some(LogMessage::Cut(cut)) = compact(&mut rs, 0, token(1)) else {
        panic!("a cut")
    };
    assert_eq!(cut.key.0, 1, "bounded by writer 1's entry 1");
    assert_eq!(cut.marks, BTreeMap::from([(1, 1)]));
    settle(&mut rs);
    let full = rs[0].state();
    for r in &rs {
        assert_eq!(r.state(), full);
    }
}

#[test]
fn a_writer_that_appended_nothing_appends_above_the_cut() {
    let mut rs: Vec<LogReplica> = (1..=2).map(replica).collect();
    for _ in 0..50 {
        delta(&mut rs[0], b"x");
    }
    settle(&mut rs);
    compact(&mut rs, 0, token(1)).expect("a cut");
    let key = rs[1].log().cut().unwrap().key;
    let LogMessage::Delta(e) = delta(&mut rs[1], b"y") else {
        panic!()
    };
    assert!(e[0].order() > key);
}

#[test]
fn a_replica_behind_the_cut_installs_the_snapshot() {
    let mut rs: Vec<LogReplica> = (1..=3).map(replica).collect();
    for i in 0..9 {
        delta(&mut rs[i % 3], &[i as u8]);
    }
    settle(&mut rs);
    compact(&mut rs, 2, token(1)).expect("a cut");
    delta(&mut rs[0], b"after");
    // A new replica outside the set, holding nothing.
    let mut fresh = replica(9);
    let Some(LogMessage::Install { snapshot, entries }) = rs[0].handle(fresh.sync()) else {
        panic!("an install")
    };
    assert_eq!(entries.len(), 1, "the entry after the cut");
    fresh.handle(LogMessage::Install { snapshot, entries });
    assert_eq!(fresh.state(), rs[0].state());
    assert_eq!(fresh.log().digest(), rs[0].log().digest());
    // A pull below the cut cannot be served from entries.
    assert_eq!(
        rs[0].handle(LogMessage::Pull(vec![Range {
            writer: 1,
            from: 1,
            to: 2
        }])),
        None
    );
}

#[test]
fn a_corrupt_snapshot_is_refused() {
    let mut rs: Vec<LogReplica> = (1..=2).map(replica).collect();
    delta(&mut rs[0], b"x");
    settle(&mut rs);
    compact(&mut rs, 0, token(1)).expect("a cut");
    let mut snapshot = rs[0].log().snapshot().unwrap().clone();
    snapshot.state.push(0);
    let mut fresh = Log::new();
    assert_eq!(fresh.install(snapshot), Err(Error::SnapshotMismatch));
    assert_eq!(fresh, Log::new());
}

#[test]
fn a_replica_whose_fold_disagrees_takes_the_snapshot() {
    let mut rs = vec![replica(1), LogReplica::new(2, other)];
    delta(&mut rs[0], b"x");
    delta(&mut rs[1], b"y");
    settle(&mut rs);
    let ids = [1, 2];
    let mut c = Compactor::new(ids, token(1)).unwrap();
    for (i, r) in rs.iter_mut().enumerate() {
        let Some(LogMessage::Ack(a)) = r.handle(c.query()) else {
            panic!()
        };
        c.handle(ids[i], a);
    }
    let cut = rs[0].compact(&c).unwrap().expect("a cut");
    let fetch = rs[1].handle(cut).expect("cannot compact: fetches");
    assert!(matches!(fetch, LogMessage::Fetch(_)));
    let install = rs[0].handle(fetch).expect("install");
    assert_eq!(rs[1].handle(install), None);
    assert_eq!(rs[1].log().snapshot(), rs[0].log().snapshot());
}

#[test]
fn an_older_token_is_fenced() {
    let mut rs: Vec<LogReplica> = (1..=2).map(replica).collect();
    delta(&mut rs[0], b"x");
    settle(&mut rs);
    // Replica 2 has answered a newer holder.
    assert!(rs[1].handle(LogMessage::Query(token(5))).is_some());
    assert_eq!(rs[1].handle(LogMessage::Query(token(4))), None);
    let mut old = Compactor::new([1, 2], token(4)).unwrap();
    old.handle(1, rs[0].ack(token(4)));
    old.handle(2, rs[1].ack(token(4)));
    old.handle(3, rs[1].ack(token(4))); // not a replica: ignored
    let cut = rs[0]
        .compact(&old)
        .unwrap()
        .expect("replica 1 saw no newer token");
    assert_eq!(rs[1].handle(cut), None);
    assert_eq!(rs[1].log().cut(), None, "fenced");
    assert_eq!(
        rs[1].compact(&old),
        Err(Error::Stale {
            got: token(4),
            current: token(5)
        })
    );
    // A compactor needs every replica's ack.
    let mut partial = Compactor::new([1, 2], token(6)).unwrap();
    partial.handle(1, rs[0].ack(token(6)));
    assert_eq!(partial.missing(), vec![2]);
    assert_eq!(partial.choose(rs[0].log()), None);
    assert_eq!(Compactor::new([], token(1)), Err(Error::NoReplicas));
}

#[derive(Clone, Debug)]
enum Step {
    Append { writer: usize },
    Deliver { pick: usize, duplicate: bool },
    Drop { pick: usize },
    Sync { from: usize, to: usize },
    Query { holder: usize },
    Compact { holder: usize },
    Round { holder: usize },
}

fn step(replicas: usize) -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => (0..replicas).prop_map(|writer| Step::Append { writer }),
        12 => (any::<usize>(), any::<bool>())
            .prop_map(|(pick, duplicate)| Step::Deliver { pick, duplicate }),
        1 => any::<usize>().prop_map(|pick| Step::Drop { pick }),
        1 => (0..replicas + 1, 0..replicas + 1).prop_map(|(from, to)| Step::Sync { from, to }),
        1 => (0..replicas).prop_map(|holder| Step::Query { holder }),
        3 => (0..replicas).prop_map(|holder| Step::Compact { holder }),
        1 => (0..replicas).prop_map(|holder| Step::Round { holder }),
    ]
}

/// The full log, never compacted: every entry ever appended.
#[derive(Default)]
struct Oracle {
    entries: BTreeMap<(WorkerId, u64), Entry>,
}

impl Oracle {
    /// The fold of the entries `1..=mark` of every writer, as the
    /// uncompacted log with `digest`'s marks folds them.
    fn state(&self, digest: &Digest) -> Vec<u8> {
        let mut held: Vec<&Entry> = self
            .entries
            .values()
            .filter(|e| e.seq <= digest.mark(e.writer))
            .collect();
        held.sort_unstable_by_key(|e| e.order());
        let mut state = Vec::new();
        for e in held {
            concat(&mut state, e);
        }
        state
    }
}

struct Run {
    rs: Vec<LogReplica>,
    appended: usize,
    cuts: usize,
}

/// Runs random appends, deliveries (in any order, lost or duplicated)
/// and compactions by changing holders, then reliable anti-entropy
/// between every pair. Replica `n` is outside the set: it never appends
/// and is never asked; it only syncs, so it falls behind the cut. After
/// every step, every replica's state must equal the fold of the full,
/// uncompacted log up to its marks.
fn run(n: usize, steps: &[Step]) -> Run {
    let mut rs: Vec<LogReplica> = (0..=n).map(|i| replica(i as u64 + 1)).collect();
    let set: Vec<WorkerId> = (1..=n as u64).collect();
    let mut compactors: BTreeMap<usize, Compactor> = BTreeMap::new();
    let mut oracle = Oracle::default();
    let mut tokens = 0;
    let mut cuts = 0;
    // In flight: (to, from, message).
    let mut net: Vec<(usize, usize, LogMessage)> = Vec::new();
    let mut appended = 0;
    for s in steps {
        match *s {
            Step::Append { writer } => {
                appended += 1;
                let d = rs[writer].append(vec![appended as u8]).unwrap();
                let LogMessage::Delta(ref e) = d else {
                    unreachable!()
                };
                oracle.entries.insert((e[0].writer, e[0].seq), e[0].clone());
                for to in (0..n).filter(|&t| t != writer) {
                    net.push((to, writer, d.clone()));
                }
            }
            Step::Deliver { pick, duplicate } if !net.is_empty() => {
                let i = pick % net.len();
                let (to, from, msg) = if duplicate {
                    net[i].clone()
                } else {
                    net.swap_remove(i)
                };
                if let LogMessage::Ack(a) = msg {
                    if let Some(c) = compactors.get_mut(&to) {
                        c.handle(from as u64 + 1, a);
                    }
                } else if let Some(reply) = rs[to].handle(msg) {
                    net.push((from, to, reply));
                }
            }
            Step::Drop { pick } if !net.is_empty() => {
                net.swap_remove(pick % net.len());
            }
            Step::Sync { from, to } if from != to => {
                net.push((to, from, rs[from].sync()));
            }
            Step::Query { holder } => {
                tokens += 1;
                let c = Compactor::new(set.clone(), token(tokens)).unwrap();
                for to in 0..n {
                    net.push((to, holder, c.query()));
                }
                compactors.insert(holder, c);
            }
            Step::Compact { holder } => {
                let Some(c) = compactors.get(&holder) else {
                    continue;
                };
                // Not every replica has answered: ask them again.
                let missing = c.missing();
                if !missing.is_empty() {
                    for to in missing {
                        net.push((to as usize - 1, holder, c.query()));
                    }
                    continue;
                }
                match rs[holder].compact(c) {
                    Ok(Some(cut)) => {
                        cuts += 1;
                        for to in (0..n).filter(|&t| t != holder) {
                            net.push((to, holder, cut.clone()));
                        }
                    }
                    Ok(None) | Err(Error::Stale { .. }) => {}
                    Err(e) => panic!("the holder could not compact: {e}"),
                }
            }
            Step::Round { holder } => {
                // A round whose queries and acks all get through at
                // once; the cut goes out over the lossy network.
                tokens += 1;
                let mut c = Compactor::new(set.clone(), token(tokens)).unwrap();
                for (i, r) in rs[..n].iter_mut().enumerate() {
                    if let Some(LogMessage::Ack(a)) = r.handle(c.query()) {
                        c.handle(i as u64 + 1, a);
                    }
                }
                match rs[holder].compact(&c) {
                    Ok(Some(cut)) => {
                        cuts += 1;
                        for to in (0..n).filter(|&t| t != holder) {
                            net.push((to, holder, cut.clone()));
                        }
                    }
                    Ok(None) | Err(Error::Stale { .. }) => {}
                    Err(e) => panic!("the holder could not compact: {e}"),
                }
            }
            _ => {}
        }
        for r in &rs {
            assert_eq!(r.state(), oracle.state(&r.log().digest()));
        }
    }
    // Replicas with the same digest fold the same, even mid-way.
    for a in &rs {
        for b in &rs {
            if a.log().digest() == b.log().digest() {
                assert_eq!(a.log().fold(), b.log().fold());
            }
        }
    }
    settle(&mut rs);
    let full = oracle.state(&rs[0].log().digest());
    for r in &rs {
        assert_eq!(r.state(), full);
    }
    Run { rs, appended, cuts }
}

proptest! {
    #[test]
    fn replicas_converge_to_one_fold(
        n in 2usize..5,
        steps in prop::collection::vec(step(4), 0..200),
    ) {
        let steps: Vec<Step> = steps
            .into_iter()
            .map(|s| match s {
                Step::Append { writer } => Step::Append { writer: writer % n },
                Step::Sync { from, to } => Step::Sync { from: from % (n + 1), to: to % (n + 1) },
                Step::Query { holder } => Step::Query { holder: holder % n },
                Step::Compact { holder } => Step::Compact { holder: holder % n },
                Step::Round { holder } => Step::Round { holder: holder % n },
                s => s,
            })
            .collect();
        let Run { rs, appended, .. } = run(n, &steps);
        // Every entry is in every replica, held or in the snapshot.
        for r in &rs {
            let total: u64 = r.log().digest().marks().map(|(_, m)| m).sum();
            prop_assert_eq!(total, appended as u64);
        }
        let first = rs[0].log().fold();
        for r in &rs[1..] {
            prop_assert_eq!(r.log().fold(), first.clone());
        }
        // The fold is sorted, above the cut, and keeps each writer's
        // own order.
        prop_assert!(first.windows(2).all(|w| w[0].order() < w[1].order()));
        let cut = rs[0].log().cut();
        prop_assert!(first.iter().all(|e| cut.is_none_or(|c| e.order() > c.key)));
        let mut next = BTreeMap::new();
        for e in &first {
            let seq = next.entry(e.writer).or_insert(cut.map_or(0, |c| c.mark(e.writer)) + 1);
            prop_assert_eq!(e.seq, *seq);
            *seq += 1;
        }
    }
}

/// The property test above must actually compact: with a fixed mix of
/// steps, cuts happen and entries are dropped.
#[test]
fn the_simulation_compacts() {
    let mut steps = Vec::new();
    for round in 0..20u64 {
        for w in 0..3 {
            steps.push(Step::Append { writer: w });
        }
        for pick in 0..12 {
            steps.push(Step::Deliver {
                pick,
                duplicate: false,
            });
        }
        steps.push(Step::Query {
            holder: round as usize % 3,
        });
        for pick in 0..6 {
            steps.push(Step::Deliver {
                pick,
                duplicate: false,
            });
        }
        steps.push(Step::Compact {
            holder: round as usize % 3,
        });
        steps.push(Step::Sync { from: 0, to: 3 });
    }
    let run = run(3, &steps);
    assert!(run.cuts > 0, "no cut was made");
    assert!(run.rs[0].log().len() < run.appended);
}
