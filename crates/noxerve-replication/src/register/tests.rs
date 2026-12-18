use std::collections::VecDeque;

use super::*;

mod losses;
mod moves;

/// Replicas 1, 2, 3 at incarnation 1, and whether each is up.
type Replicas = Vec<(WorkerId, RegisterReplica<u32>, bool)>;

fn replicas(up: &[bool]) -> Replicas {
    up.iter()
        .enumerate()
        .map(|(i, &up)| (i as WorkerId + 1, RegisterReplica::new(1), up))
        .collect()
}

fn config() -> Config {
    Config::majority([1, 2, 3]).unwrap()
}

fn tag(sequence: u64, writer: WorkerId) -> Tag {
    Tag {
        stamp: Stamp { epoch: 1, sequence },
        writer,
        ..Tag::default()
    }
}

/// The answer of `r` to `request`, sent for the set of [`config`].
fn ask(r: &mut RegisterReplica<u32>, request: Request<u32>) -> Answer<u32> {
    r.handle(99, &[1, 2, 3], request).answer
}

fn store(r: &mut RegisterReplica<u32>, tag: Tag, value: u32) {
    ask(
        r,
        Request::Store {
            id: RequestId::default(),
            epoch: 1,
            tag,
            value: Some(value),
            lineage: vec![tag],
        },
    );
}

/// Delivers every request at once to the live replicas and every reply
/// back, until the operation is done or stuck.
fn run(op: &mut Operation<u32>, mut out: Outgoing<u32>, rs: &mut Replicas) {
    while !out.is_empty() {
        let mut next = Vec::new();
        for (to, req) in out {
            if let Some((_, r, true)) = rs.iter_mut().find(|(id, _, _)| *id == to) {
                let reply = r.handle(99, &[1, 2, 3], req);
                next.extend(op.handle(to, reply));
            }
        }
        out = next;
    }
}

/// Delivers the requests of `out` addressed to the replicas in `to`, and
/// returns what the operation sends next.
fn send(
    op: &mut Operation<u32>,
    rs: &mut Replicas,
    out: &Outgoing<u32>,
    to: &[WorkerId],
) -> Outgoing<u32> {
    let mut next = Vec::new();
    for (r, req) in out.iter().filter(|(r, _)| to.contains(r)) {
        let reply = rs[*r as usize - 1].1.handle(99, &[1, 2, 3], req.clone());
        next.extend(op.handle(*r, reply));
    }
    next
}

/// Sends to the replicas in `to` until the operation sends nothing more.
fn drive(op: &mut Operation<u32>, rs: &mut Replicas, mut out: Outgoing<u32>, to: &[WorkerId]) {
    while !out.is_empty() {
        out = send(op, rs, &out, to);
    }
}

/// Sends to the replicas in `to` until the operation's next requests are
/// stores, and returns them.
fn until_store(
    op: &mut Operation<u32>,
    rs: &mut Replicas,
    mut out: Outgoing<u32>,
    to: &[WorkerId],
) -> Outgoing<u32> {
    while out.iter().any(|(_, r)| !matches!(r, Request::Store { .. })) {
        out = send(op, rs, &out, to);
    }
    out
}

#[test]
fn write_then_read_with_one_replica_down() {
    let mut rs = replicas(&[true, true, false]);
    let mut a = RegisterClient::new(10, 1, config(), 1);
    let mut b = RegisterClient::new(20, 1, config(), 1);

    let (mut w, out) = a.write(7);
    run(&mut w, out, &mut rs);
    let Some(Outcome::Written { tag }) = w.outcome().cloned() else {
        panic!("write did not finish")
    };
    assert_eq!(tag.writer, 10);
    assert_eq!(tag.stamp.sequence, 1);

    let (mut r, out) = b.read::<u32>();
    run(&mut r, out, &mut rs);
    assert_eq!(
        r.outcome(),
        Some(&Outcome::Read {
            tag,
            value: Some(7)
        })
    );
}

#[test]
fn compare_and_set_swaps_only_the_expected_value() {
    let mut rs = replicas(&[true, true, false]);
    let mut a = RegisterClient::new(10, 1, config(), 1);
    let mut b = RegisterClient::new(20, 1, config(), 1);

    // Never written: `None` is expected.
    let (mut c, out) = a.compare_and_set(None, 1);
    run(&mut c, out, &mut rs);
    assert!(matches!(c.outcome(), Some(Outcome::Swapped { .. })));
    // Two from the same value: the first swaps, the second finds it.
    let (mut c1, out1) = a.compare_and_set(Some(1), 2);
    let (mut c2, out2) = b.compare_and_set(Some(1), 3);
    run(&mut c1, out1, &mut rs);
    run(&mut c2, out2, &mut rs);
    assert!(matches!(c1.outcome(), Some(Outcome::Swapped { .. })));
    assert!(matches!(
        c2.outcome(),
        Some(Outcome::Mismatch { value: Some(2), .. })
    ));
    let (mut r, out) = b.read::<u32>();
    run(&mut r, out, &mut rs);
    assert!(matches!(
        r.outcome(),
        Some(Outcome::Read { value: Some(2), .. })
    ));
}

#[test]
fn a_promise_refuses_older_stores_and_reads_go_on() {
    let mut rs = replicas(&[true, true, true]);
    let mut a = RegisterClient::new(10, 1, config(), 1);
    let mut b = RegisterClient::new(20, 1, config(), 1);
    let (mut w, out) = a.write(5);
    run(&mut w, out, &mut rs);
    // A compare-and-set promises a large ballot and stops there.
    let ballot = tag(9, 20);
    for (_, r, _) in &mut rs {
        let answer = ask(
            r,
            Request::Prepare {
                id: RequestId::default(),
                epoch: 1,
                ballot,
            },
        );
        assert!(matches!(answer, Answer::Promise { .. }));
    }
    // A store under it is refused.
    let answer = ask(
        &mut rs[0].1,
        Request::Store {
            id: RequestId::default(),
            epoch: 1,
            tag: tag(3, 10),
            value: Some(6),
            lineage: Vec::new(),
        },
    );
    assert_eq!(answer, Answer::Rejected { above: ballot });
    // A write queries the promise and stores above it.
    let (mut w, out) = b.write(7);
    run(&mut w, out, &mut rs);
    assert!(matches!(w.outcome(), Some(Outcome::Written { tag }) if *tag > ballot));
    let (mut r, out) = a.read::<u32>();
    run(&mut r, out, &mut rs);
    assert!(matches!(
        r.outcome(),
        Some(Outcome::Read { value: Some(7), .. })
    ));
}

/// A resent or duplicated prepare gets the promise again, so a slow link
/// does not make an operation start over.
#[test]
fn a_repeated_prepare_is_promised_again() {
    let mut r = RegisterReplica::<u32>::new(1);
    let prepare = Request::Prepare {
        id: RequestId::default(),
        epoch: 1,
        ballot: tag(1, 5),
    };
    assert!(matches!(
        ask(&mut r, prepare.clone()),
        Answer::Promise { .. }
    ));
    assert!(matches!(ask(&mut r, prepare), Answer::Promise { .. }));
    // A smaller ballot is still refused.
    let older = Request::Prepare {
        id: RequestId::default(),
        epoch: 1,
        ballot: tag(1, 4),
    };
    assert_eq!(ask(&mut r, older), Answer::Rejected { above: tag(1, 5) });
    // And once the ballot's value is stored, the same ballot is refused:
    // it no longer lies above the tag held.
    store(&mut r, tag(1, 5), 3);
    let again = Request::Prepare {
        id: RequestId::default(),
        epoch: 1,
        ballot: tag(1, 5),
    };
    assert!(matches!(ask(&mut r, again), Answer::Rejected { .. }));
}

#[test]
fn no_majority_no_progress() {
    let mut rs = replicas(&[true, false, false]);
    let mut c = RegisterClient::new(10, 1, config(), 1);
    let (mut w, out) = c.write(7);
    run(&mut w, out, &mut rs);
    assert_eq!(w.outcome(), None);
}

#[test]
fn read_writes_back_a_value_held_by_a_minority() {
    let mut rs = replicas(&[true, true, true]);
    // Only replica 1 got the value.
    let t = tag(1, 10);
    store(&mut rs[0].1, t, 5);
    let mut c = RegisterClient::new(20, 1, config(), 1);
    let (mut r, out) = c.read::<u32>();
    run(&mut r, out, &mut rs);
    assert_eq!(
        r.outcome(),
        Some(&Outcome::Read {
            tag: t,
            value: Some(5)
        })
    );
    let holding = rs.iter().filter(|(_, r, _)| r.tag() == t).count();
    assert!(holding >= 2, "the read wrote the value back to a majority");
}

#[test]
fn concurrent_writers_are_ordered_by_writer_id() {
    let mut r = RegisterReplica::new(1);
    store(&mut r, tag(1, 20), 2);
    store(&mut r, tag(1, 10), 1);
    assert_eq!(r.value(), Some(&2));
}

#[test]
fn a_restarted_writer_never_reuses_a_tag() {
    let config = config();
    let mut rs = replicas(&[true, true, true]);
    let (mut w, out) = RegisterClient::new(20, 7, config.clone(), 1).write(1);
    run(&mut w, out, &mut rs);
    // Writer 102 writes 149 and crashes once replica 1 alone took the
    // store.
    let mut before = RegisterClient::new(102, 0x5eed, config.clone(), 1);
    let (mut w, out) = before.write(149);
    let stores = send(&mut w, &mut rs, &out, &[1, 2, 3]);
    let (to, store) = stores.into_iter().find(|(to, _)| *to == 1).unwrap();
    let Request::Store { tag: first, .. } = store else {
        panic!("{store:?}")
    };
    ask(&mut rs[0].1, store);
    assert_eq!(to, 1);
    // It restarts under the same worker id, at a new incarnation, with no
    // memory of that store. Its query reaches replicas 2 and 3, which
    // missed it, so it picks the same stamp, and its operation number
    // starts over too; the incarnation keeps the tags apart.
    rs[0].2 = false;
    let mut after = RegisterClient::new(102, 0xb007, config.clone(), 1);
    let (mut w, out) = after.write(150);
    run(&mut w, out, &mut rs);
    let Some(Outcome::Written { tag: second }) = w.outcome().cloned() else {
        panic!("{:?}", w.outcome())
    };
    assert_eq!(
        (first.stamp, first.writer, first.op),
        (second.stamp, second.writer, second.op)
    );
    assert_ne!(first, second);
    // Every read returns the value of the larger tag, whichever replica
    // answers first, and every later read the same.
    rs[0].2 = true;
    let newest = if first > second { 149 } else { 150 };
    for order in [[1, 2, 3], [2, 1, 3], [3, 1, 2], [1, 3, 2]] {
        let mut copy = rs.clone();
        copy.sort_by_key(|(id, _, _)| order.iter().position(|o| o == id));
        let mut c = RegisterClient::new(30, 1, config.clone(), 1);
        for _ in 0..2 {
            let (mut r, out) = c.read::<u32>();
            run(&mut r, out, &mut copy);
            assert!(
                matches!(r.outcome(), Some(Outcome::Read { value: Some(v), .. }) if *v == newest),
                "{order:?}: {:?}",
                r.outcome()
            );
        }
    }
}

#[test]
fn a_reply_to_an_earlier_incarnation_is_ignored() {
    let config = config();
    let mut rs = replicas(&[true, true, true]);
    // Worker 10 stores at replica 1 as its first operation, and restarts
    // before the reply arrives.
    let (mut w, out) = RegisterClient::new(10, 0xa, config.clone(), 1).write(5);
    let stores = send(&mut w, &mut rs, &out, &[1, 2, 3]);
    let late = rs[0].1.handle(99, &[1, 2, 3], stores[0].1.clone());
    assert_eq!(late.answer, Answer::Stored);
    // Its first operation after the restart reaches its store phase and
    // takes the late reply as nothing; it needs a majority of its own.
    let (mut w, out) = RegisterClient::new(10, 0xb, config, 1).write(6);
    let stores = send(&mut w, &mut rs, &out, &[1, 2, 3]);
    assert!(!stores.is_empty());
    assert!(w.handle(1, late).is_empty());
    send(&mut w, &mut rs, &stores, &[2]);
    assert_eq!(w.outcome(), None, "one replica holds the write");
}

#[test]
fn stale_epoch_is_fenced_and_the_operation_starts_over() {
    let mut rs = replicas(&[true, true, true]);
    // A client with a newer epoch writes first; the replicas learn epoch 2.
    let mut new = RegisterClient::new(10, 1, config(), 2);
    let (mut w, out) = new.write(1);
    run(&mut w, out, &mut rs);
    assert!(rs.iter().all(|(_, r, _)| r.epoch() == 2));

    let mut old = RegisterClient::new(20, 1, config(), 1);
    let (mut w, out) = old.write(2);
    assert_eq!(
        ask(&mut rs[0].1, out[0].1.clone()),
        Answer::Fenced { epoch: 2 }
    );
    run(&mut w, out, &mut rs);
    assert_eq!(w.epoch(), 2);
    assert_eq!(w.id().attempt, 1);
    let Some(Outcome::Written { tag }) = w.outcome() else {
        panic!("write did not finish")
    };
    assert_eq!(tag.stamp.epoch, 2);
    old.observe_epoch(w.epoch());
    assert_eq!(old.epoch(), 2);
}

#[test]
fn a_store_fenced_midway_keeps_its_tag() {
    let mut c = RegisterClient::new(10, 1, config(), 1);
    let (mut w, out) = c.write(9u32);
    let mut rs = replicas(&[true, true, true]);
    // Query phase at epoch 1.
    let stores = send(&mut w, &mut rs, &out, &[1, 2, 3]);
    let tag = match &stores[0].1 {
        Request::Store { tag, .. } => *tag,
        other => panic!("expected a store, got {other:?}"),
    };
    // Replica 1 stores the value; then replicas 2 and 3 move to epoch 2.
    assert!(send(&mut w, &mut rs, &stores, &[1]).is_empty());
    for r in &mut rs[1..] {
        ask(
            &mut r.1,
            Request::Query {
                id: RequestId::default(),
                epoch: 2,
            },
        );
    }
    let again = send(&mut w, &mut rs, &stores, &[2]);
    assert!(!again.is_empty());
    for (_, req) in &again {
        let Request::Store { tag: t, epoch, .. } = req else {
            panic!("expected a store, got {req:?}")
        };
        assert_eq!((*t, *epoch), (tag, 2));
    }
    run(&mut w, again, &mut rs);
    assert_eq!(w.outcome(), Some(&Outcome::Written { tag }));
}

#[test]
fn config_checks_sizes() {
    assert_eq!(
        Config::new([1, 2, 3], Quorum::majority(5).unwrap()),
        Err(Error::WrongSize { replicas: 3, n: 5 })
    );
    assert_eq!(config().tolerated_failures(), 1);
    assert_eq!(Config::majority(1..=5).unwrap().tolerated_failures(), 2);
    assert_eq!(Config::majority(1..=4).unwrap().tolerated_failures(), 1);
}

// ---------------------------------------------------------------------------
// Outcomes under contention.
// ---------------------------------------------------------------------------

/// A compare-and-set stores its value on one replica, then finds an older
/// value chosen on the others and reports a mismatch: its own store must
/// never surface after that report.
#[test]
fn a_mismatch_never_lets_its_own_earlier_store_surface() {
    let mut rs = replicas(&[true, true, true]);
    // 5 is chosen on replicas 2 and 3; 1, newer, is on replica 1 only.
    let (t5, t1) = (tag(1, 50), tag(2, 50));
    store(&mut rs[1].1, t5, 5);
    store(&mut rs[2].1, t5, 5);
    store(&mut rs[0].1, t1, 1);
    // A: 1 -> 2, prepared on replicas 1 and 2; its store reaches replica 1.
    let (mut cas, out) = RegisterClient::new(10, 1, config(), 1).compare_and_set(Some(1), 2);
    let stores = until_store(&mut cas, &mut rs, out, &[1, 2]);
    send(&mut cas, &mut rs, &stores, &[1]);
    assert_eq!(rs[0].1.value(), Some(&2));
    // A read prepares above it on replicas 2 and 3.
    for i in [1, 2] {
        ask(
            &mut rs[i].1,
            Request::Prepare {
                id: RequestId::default(),
                epoch: 1,
                ballot: tag(9, 30),
            },
        );
    }
    // A's store is refused at replica 2; it goes on with replicas 2 and 3.
    let out = send(&mut cas, &mut rs, &stores, &[2]);
    drive(&mut cas, &mut rs, out, &[2, 3]);
    let reported = cas.outcome().cloned();
    assert!(
        matches!(reported, Some(Outcome::Mismatch { value: Some(5), .. })),
        "{reported:?}"
    );
    // Any read now, from replicas 1 and 2 included, returns 5.
    let (mut read, out) = RegisterClient::new(20, 1, config(), 1).read::<u32>();
    drive(&mut read, &mut rs, out, &[1, 2]);
    assert!(
        matches!(read.outcome(), Some(Outcome::Read { value: Some(5), .. })),
        "the compare-and-set reported {reported:?}; read {:?}",
        read.outcome()
    );
}

/// A compare-and-set overtaken by another that never saw its value learns
/// that it did not take effect, and reports what it found.
#[test]
fn an_overtaken_compare_and_set_is_decided() {
    let mut rs = replicas(&[true, true, true]);
    let (mut w, out) = RegisterClient::new(5, 1, config(), 1).write(1);
    run(&mut w, out, &mut rs);
    // A: 1 -> 2 prepared on 1 and 2, stored on 1 only.
    let (mut a, out) = RegisterClient::new(10, 1, config(), 1).compare_and_set(Some(1), 2);
    let a_stores = until_store(&mut a, &mut rs, out, &[1, 2]);
    send(&mut a, &mut rs, &a_stores, &[1]);
    // B: 1 -> 3 on replicas 2 and 3, finds 1 and swaps.
    let (mut b, out) = RegisterClient::new(20, 1, config(), 1).compare_and_set(Some(1), 3);
    drive(&mut b, &mut rs, out, &[2, 3]);
    assert!(
        matches!(b.outcome(), Some(Outcome::Swapped { .. })),
        "{:?}",
        b.outcome()
    );
    // A's store is refused at replica 2; A goes on, on replicas 2 and 3.
    let mut out = send(&mut a, &mut rs, &a_stores, &[2]);
    while a.outcome().is_none() {
        if out.is_empty() {
            out = a.tick();
        }
        out = send(&mut a, &mut rs, &out, &[2, 3]);
    }
    assert!(
        matches!(a.outcome(), Some(Outcome::Mismatch { value: Some(3), .. })),
        "{:?}",
        a.outcome()
    );
    // A's value can never surface now.
    let (mut read, out) = RegisterClient::new(30, 1, config(), 1).read::<u32>();
    drive(&mut read, &mut rs, out, &[1, 2]);
    assert!(matches!(
        read.outcome(),
        Some(Outcome::Read { value: Some(3), .. })
    ));
}

/// A compare-and-set whose value another round found and replaced took
/// effect, and says so.
#[test]
fn a_compare_and_set_replaced_after_it_took_effect_reports_it() {
    let mut rs = replicas(&[true, true, true]);
    let (mut w, out) = RegisterClient::new(5, 1, config(), 1).write(1);
    run(&mut w, out, &mut rs);
    // A: 1 -> 2 prepared on 1 and 2, stored on 2 only.
    let (mut a, out) = RegisterClient::new(10, 1, config(), 1).compare_and_set(Some(1), 2);
    let a_stores = until_store(&mut a, &mut rs, out, &[1, 2]);
    send(&mut a, &mut rs, &a_stores, &[2]);
    // B: 2 -> 3 on replicas 2 and 3, finds A's 2 and swaps.
    let (mut b, out) = RegisterClient::new(20, 1, config(), 1).compare_and_set(Some(2), 3);
    drive(&mut b, &mut rs, out, &[2, 3]);
    assert!(
        matches!(b.outcome(), Some(Outcome::Swapped { .. })),
        "{:?}",
        b.outcome()
    );
    // A's store is refused at replica 3; A goes on and learns it took
    // effect.
    let mut out = send(&mut a, &mut rs, &a_stores, &[3]);
    while a.outcome().is_none() {
        if out.is_empty() {
            out = a.tick();
        }
        out = send(&mut a, &mut rs, &out, &[1, 3]);
    }
    assert!(
        matches!(a.outcome(), Some(Outcome::Swapped { .. })),
        "{:?}",
        a.outcome()
    );
}

/// A compare-and-set whose value two later rounds built on, one after the
/// other, learns from the lineage that it took effect.
#[test]
fn a_compare_and_set_two_rounds_built_on_reports_it() {
    let mut rs = replicas(&[true, true, true]);
    let (mut w, out) = RegisterClient::new(5, 1, config(), 1).write(1);
    run(&mut w, out, &mut rs);
    // X: 1 -> 2, prepared on 1 and 2, stored on 1 only.
    let (mut x, out) = RegisterClient::new(10, 1, config(), 1).compare_and_set(Some(1), 2);
    let x_stores = until_store(&mut x, &mut rs, out, &[1, 2]);
    send(&mut x, &mut rs, &x_stores, &[1]);
    // Y: 2 -> 3 finds X's value on 1 and 2, and stores on 2 only.
    let (mut y, out) = RegisterClient::new(20, 1, config(), 1).compare_and_set(Some(2), 3);
    let y_stores = until_store(&mut y, &mut rs, out, &[1, 2]);
    send(&mut y, &mut rs, &y_stores, &[2]);
    // Z: 3 -> 4 finds Y's value on 2 and 3, and swaps.
    let (mut z, out) = RegisterClient::new(30, 1, config(), 1).compare_and_set(Some(3), 4);
    drive(&mut z, &mut rs, out, &[2, 3]);
    assert!(
        matches!(z.outcome(), Some(Outcome::Swapped { .. })),
        "{:?}",
        z.outcome()
    );
    let lineage = rs[2].1.durable().lineage.clone();
    assert_eq!(
        lineage.len(),
        4,
        "Z's, Y's, X's and the write's origins: {lineage:?}"
    );
    // X's store is refused at replica 2; it goes on, on replicas 2 and 3.
    let mut out = send(&mut x, &mut rs, &x_stores, &[2]);
    while x.outcome().is_none() {
        if out.is_empty() {
            out = x.tick();
        }
        out = send(&mut x, &mut rs, &out, &[2, 3]);
    }
    assert!(
        matches!(x.outcome(), Some(Outcome::Swapped { .. })),
        "{:?}",
        x.outcome()
    );
}

/// Messages of several operations, delivered one at a time.
struct Schedule {
    ops: Vec<Operation<u32>>,
    pending: VecDeque<(usize, WorkerId, Request<u32>)>,
}

impl Schedule {
    fn new(started: Vec<(Operation<u32>, Outgoing<u32>)>) -> Self {
        let mut pending = VecDeque::new();
        let mut ops = Vec::new();
        for (i, (op, out)) in started.into_iter().enumerate() {
            pending.extend(out.into_iter().map(|(to, r)| (i, to, r)));
            ops.push(op);
        }
        Self { ops, pending }
    }

    /// Runs until every operation is done or `steps` deliveries were made,
    /// delivering prepares before anything else: the schedule under which
    /// proposers that bid again at once outbid each other for ever.
    fn run(&mut self, rs: &mut Replicas, steps: usize) -> usize {
        for step in 0..steps {
            if self.ops.iter().all(|op| op.outcome().is_some()) {
                return step;
            }
            if self.pending.is_empty() {
                for (i, op) in self.ops.iter_mut().enumerate() {
                    let out = op.tick();
                    self.pending
                        .extend(out.into_iter().map(|(to, r)| (i, to, r)));
                }
                continue;
            }
            let at = self
                .pending
                .iter()
                .position(|(_, _, r)| matches!(r, Request::Prepare { .. }))
                .unwrap_or(0);
            let (i, to, request) = self.pending.remove(at).unwrap();
            let reply = rs[to as usize - 1].1.handle(99, &[1, 2, 3], request);
            let out = self.ops[i].handle(to, reply);
            self.pending
                .extend(out.into_iter().map(|(to, r)| (i, to, r)));
        }
        steps
    }
}

/// Two compare-and-sets that would outbid each other for ever: the
/// lower-ranked one waits for the other's round, both complete, exactly
/// one swaps, and the other finds its value.
#[test]
fn contending_compare_and_sets_do_not_duel() {
    let mut rs = replicas(&[true, true, true]);
    let (mut w, out) = RegisterClient::new(5, 1, config(), 1).write(1);
    run(&mut w, out, &mut rs);
    let ranking = vec![20, 10];
    let a = RegisterClient::new(10, 1, config(), 1)
        .with_ranking(ranking.clone())
        .compare_and_set(Some(1), 2);
    let b = RegisterClient::new(20, 1, config(), 1)
        .with_ranking(ranking)
        .compare_and_set(Some(1), 3);
    let mut s = Schedule::new(vec![a, b]);
    let steps = s.run(&mut rs, 500);
    assert!(steps < 500, "the operations did not complete");
    let outcomes: Vec<_> = s
        .ops
        .iter()
        .map(|op| op.outcome().cloned().unwrap())
        .collect();
    let swapped = outcomes
        .iter()
        .filter(|o| matches!(o, Outcome::Swapped { .. }))
        .count();
    assert_eq!(swapped, 1, "{outcomes:?}");
    assert!(
        outcomes.iter().all(|o| !matches!(o, Outcome::Conflict)),
        "{outcomes:?}"
    );
}

/// An operation waiting for a round whose proposer stopped goes on after
/// [`PATIENCE`] polls.
#[test]
fn a_waiting_operation_goes_on_when_the_other_round_stalls() {
    let mut rs = replicas(&[true, true, true]);
    // Worker 5, ranked first, promised a ballot everywhere and stopped.
    let stalled = Tag {
        stamp: Stamp {
            epoch: 1,
            sequence: 5,
        },
        writer: 5,
        incarnation: 1,
        op: 1,
    };
    let (mut a, out) = RegisterClient::new(10, 1, config(), 1)
        .with_ranking(vec![5, 10])
        .compare_and_set(None, 2);
    for (_, r, _) in &mut rs {
        ask(
            r,
            Request::Prepare {
                id: RequestId::default(),
                epoch: 1,
                ballot: stalled,
            },
        );
    }
    // A's first ballot is no larger than the stalled one: it waits.
    let mut out = send(&mut a, &mut rs, &out, &[1, 2, 3]);
    assert!(a.is_waiting());
    let mut ticks = 0;
    while a.outcome().is_none() {
        if out.is_empty() {
            out = a.tick();
            ticks += 1;
        }
        out = send(&mut a, &mut rs, &out, &[1, 2, 3]);
        assert!(ticks <= PATIENCE + 1, "waits for ever");
    }
    assert!(matches!(a.outcome(), Some(Outcome::Swapped { .. })));
}

// ---------------------------------------------------------------------------
// The pinned replica set.
// ---------------------------------------------------------------------------

/// A replica keeps the set of the first request it answers, and answers a
/// request for another set with it, changing nothing.
#[test]
fn a_replica_pinned_to_a_set_refuses_another() {
    let mut r = RegisterReplica::<u32>::new(1);
    let query = Request::Query {
        id: RequestId::default(),
        epoch: 1,
    };
    assert!(matches!(
        r.handle(10, &[1, 2, 3], query.clone()).answer,
        Answer::Query { .. }
    ));
    assert_eq!(r.set(), &[1, 2, 3]);
    let before = r.durable().clone();
    let reply = r.handle(
        10,
        &[1],
        Request::Store {
            id: RequestId::default(),
            epoch: 1,
            tag: tag(1, 10),
            value: Some(9),
            lineage: Vec::new(),
        },
    );
    assert_eq!(reply.answer, Answer::Pinned { set: vec![1, 2, 3] });
    assert_eq!(r.durable(), &before);
}

/// A worker whose own view shrank to itself computes a replica set of one;
/// the key's replica, pinned to all three, tells it so, and it cannot swap
/// alone.
#[test]
fn a_minority_view_cannot_swap() {
    let all = config();
    let mut rs = replicas(&[true, true, true]);
    let deliver =
        |rs: &mut Replicas, op: &mut Operation<u32>, out: Outgoing<u32>, to: &[WorkerId]| {
            let set = op.config().replicas().to_vec();
            let mut out = out;
            while !out.is_empty() {
                let mut next = Vec::new();
                for (r, req) in out.into_iter().filter(|(r, _)| to.contains(r)) {
                    let reply = rs[r as usize - 1].1.handle(99, &set, req);
                    next.extend(op.handle(r, reply));
                }
                out = next;
            }
        };
    let (mut w, out) = RegisterClient::new(1, 1, all.clone(), 1).write(1);
    deliver(&mut rs, &mut w, out, &[1, 2, 3]);
    // Worker 1 is cut off and computes {1} from its view.
    let alone = Config::majority([1]).unwrap();
    let (mut cas, out) = RegisterClient::new(1, 1, alone, 1).compare_and_set(Some(1), 10);
    deliver(&mut rs, &mut cas, out, &[1]);
    assert_eq!(cas.outcome(), Some(&Outcome::Pinned { set: vec![1, 2, 3] }));
    // On the pinned set it has no majority.
    let (mut cas, out) = RegisterClient::new(1, 1, all.clone(), 1).compare_and_set(Some(1), 10);
    deliver(&mut rs, &mut cas, out, &[1]);
    assert_eq!(cas.outcome(), None);
    // The majority side swaps.
    let (mut cas, out) = RegisterClient::new(2, 1, all, 1).compare_and_set(Some(1), 20);
    deliver(&mut rs, &mut cas, out, &[2, 3]);
    assert!(matches!(cas.outcome(), Some(Outcome::Swapped { .. })));
}

// ---------------------------------------------------------------------------
// Replicas that lose their state.
// ---------------------------------------------------------------------------

/// Recovers replica `i` (1-based) from the replicas in `from`.
fn recover(rs: &mut Replicas, i: WorkerId, incarnation: Incarnation, from: &[WorkerId]) {
    let mine = RegisterReplica::learned(i, &[1, 2, 3], &[], true, incarnation);
    let (mut rec, out) = Recovery::<u32>::start(i, &mine, 1);
    rs[i as usize - 1].1 = mine;
    for (to, req) in out.into_iter().filter(|(to, _)| from.contains(to)) {
        let reply = rs[to as usize - 1].1.handle(i, &[1, 2, 3], req);
        rec.handle(to, reply);
    }
    let found = rec.done().expect("recovered");
    rs[i as usize - 1].1.recover(&found);
}

/// A replica restarted without its state answers nothing until it has read
/// the others; a replica that missed a write and one that lost it cannot
/// bring an old value back.
#[test]
fn a_replica_that_lost_its_state_recovers_before_answering() {
    let mut rs = replicas(&[true, true, true]);
    let mut a = RegisterClient::new(10, 1, config(), 1);
    let (mut w, out) = a.write(1);
    run(&mut w, out, &mut rs);
    // Replica 1 misses the write of 2.
    rs[0].2 = false;
    let (mut w, out) = a.write(2);
    run(&mut w, out, &mut rs);
    rs[0].2 = true;
    // Replica 3 loses its state.
    rs[2].1 = RegisterReplica::recovering(2);
    let id = RequestId::default();
    assert_eq!(
        ask(&mut rs[2].1, Request::Query { id, epoch: 1 }),
        Answer::Recovering
    );
    // A read from replicas 1 and 3 alone cannot complete.
    rs[1].2 = false;
    let (mut r, out) = a.read::<u32>();
    run(&mut r, out, &mut rs);
    assert_eq!(r.outcome(), None);
    // Replica 3 needs both others; with replica 2 back it recovers, and
    // the read from replicas 1 and 3 returns 2.
    rs[1].2 = true;
    recover(&mut rs, 3, 2, &[1, 2]);
    assert_eq!(rs[2].1.value(), Some(&2));
    rs[1].2 = false;
    let (mut r, out) = a.read::<u32>();
    run(&mut r, out, &mut rs);
    assert!(matches!(
        r.outcome(),
        Some(Outcome::Read { value: Some(2), .. })
    ));
}

/// A value a replica adopted when it recovered does not count as held by
/// that replica: a read that sees it twice, once adopted, writes it back.
#[test]
fn an_adopted_value_does_not_count_as_held() {
    let mut rs = replicas(&[true, true, true]);
    store(&mut rs[1].1, tag(1, 10), 7);
    recover(&mut rs, 3, 2, &[1, 2]);
    assert_eq!(rs[2].1.value(), Some(&7));
    let (mut read, out) = RegisterClient::new(20, 1, config(), 1).read::<u32>();
    let next = send(&mut read, &mut rs, &out, &[2, 3]);
    assert_eq!(read.outcome(), None, "the read writes the value back");
    assert!(next.iter().all(|(_, r)| matches!(r, Request::Store { .. })));
    drive(&mut read, &mut rs, next, &[2, 3]);
    assert!(matches!(
        read.outcome(),
        Some(Outcome::Read { value: Some(7), .. })
    ));
}

/// Found by the register model: replica 1 promises a compare-and-set's
/// ballot, loses its state, and recovers a write's tag from replica 2 and
/// the promise from replica 3. The write's store must not be acknowledged
/// by replica 1's adopted copy: the promised round did not see the write,
/// and a write that completed on that answer would come before a
/// compare-and-set that found the register empty.
#[test]
fn an_adopted_tag_below_the_promise_is_not_stored_again() {
    let mut rs = replicas(&[true, true, true]);
    let ballot = tag(1, 20);
    for i in [0, 2] {
        let promise = ask(
            &mut rs[i].1,
            Request::Prepare {
                id: RequestId::default(),
                epoch: 1,
                ballot,
            },
        );
        assert!(matches!(promise, Answer::Promise { .. }));
    }
    store(&mut rs[1].1, tag(1, 10), 11);
    recover(&mut rs, 1, 2, &[2, 3]);
    assert_eq!(rs[0].1.value(), Some(&11));
    assert_eq!(rs[0].1.promised(), ballot);
    let again = ask(
        &mut rs[0].1,
        Request::Store {
            id: RequestId::default(),
            epoch: 1,
            tag: tag(1, 10),
            value: Some(11),
            lineage: vec![tag(1, 10)],
        },
    );
    assert_eq!(again, Answer::Rejected { above: ballot });
    // A copy stored here before the promise is acknowledged again.
    let mut r = RegisterReplica::new(1);
    store(&mut r, tag(1, 10), 11);
    ask(
        &mut r,
        Request::Prepare {
            id: RequestId::default(),
            epoch: 1,
            ballot,
        },
    );
    let again = ask(
        &mut r,
        Request::Store {
            id: RequestId::default(),
            epoch: 1,
            tag: tag(1, 10),
            value: Some(11),
            lineage: vec![tag(1, 10)],
        },
    );
    assert_eq!(again, Answer::Stored);
}

/// A store acknowledged by replica 1, which then loses its state and
/// recovers before replica 2 holds the store: the operation must not count
/// replica 1's lost answer.
#[test]
fn an_answer_lost_in_a_recovery_does_not_count() {
    let mut rs = replicas(&[true, true, true]);
    let (mut w, out) = RegisterClient::new(10, 1, config(), 1).write(5);
    let stores = send(&mut w, &mut rs, &out, &[1, 2]);
    assert!(send(&mut w, &mut rs, &stores, &[1]).is_empty());
    recover(&mut rs, 1, 2, &[2, 3]);
    assert_eq!(rs[0].1.value(), None);
    let (_, s2) = stores.iter().find(|(to, _)| *to == 2).unwrap();
    let ack2 = rs[1].1.handle(99, &[1, 2, 3], s2.clone());
    assert_eq!(ack2.recovered, vec![(1, 2)]);
    assert!(w.handle(2, ack2).is_empty());
    assert_eq!(w.outcome(), None, "replica 1's lost answer must not count");
    let resend = w.resend();
    assert!(resend.iter().any(|(to, _)| *to == 1));
    run(&mut w, resend, &mut rs);
    assert!(matches!(w.outcome(), Some(Outcome::Written { .. })));
    rs[1].2 = false;
    let (mut r, out) = RegisterClient::new(20, 1, config(), 1).read::<u32>();
    run(&mut r, out, &mut rs);
    assert!(matches!(
        r.outcome(),
        Some(Outcome::Read { value: Some(5), .. })
    ));
}

/// Replicas by worker, each served with the replica set its request names.
type Workers = BTreeMap<WorkerId, RegisterReplica<u32>>;

/// Delivers `out`, for `op`'s set, to the workers in `to` and every reply
/// back, until the operation sends nothing more.
fn deliver(op: &mut Operation<u32>, ws: &mut Workers, out: Outgoing<u32>, to: &[WorkerId]) {
    deliver_if(op, ws, out, |r, _| to.contains(&r));
}

/// Delivers `out` and what follows from it, but for the installs: a growth
/// seals on `to` and dies.
fn deliver_seals(op: &mut Operation<u32>, ws: &mut Workers, out: Outgoing<u32>, to: &[WorkerId]) {
    deliver_if(op, ws, out, |r, req| {
        to.contains(&r) && !matches!(req, Request::Install { .. })
    });
}

/// Whether `request` is a growth's look at a worker it adds. The helpers
/// deliver those always: the tests choose who takes part in what follows.
fn asks_a_joiner(op: &Operation<u32>, to: WorkerId, request: &Request<u32>) -> bool {
    let look = matches!(request, Request::Freeze { ballot, .. } if *ballot == Tag::default());
    look && !op.config().replicas().contains(&to)
}

fn deliver_if(
    op: &mut Operation<u32>,
    ws: &mut Workers,
    mut out: Outgoing<u32>,
    reaches: impl Fn(WorkerId, &Request<u32>) -> bool,
) {
    while !out.is_empty() {
        let set = op.config().replicas().to_vec();
        let mut next = Vec::new();
        for (r, req) in out {
            if !reaches(r, &req) && !asks_a_joiner(op, r, &req) {
                continue;
            }
            if let Some(replica) = ws.get_mut(&r) {
                let reply = replica.handle(99, &set, req);
                next.extend(op.handle(r, reply));
            }
        }
        out = next;
    }
}

/// Runs `op` on its set, and while it ends naming another set: grows that
/// set to every worker if it is smaller, as placement would with that many
/// replicas declared, then runs the operation on the set reached.
fn settle(op: &mut Operation<u32>, out: Outgoing<u32>, ws: &mut Workers, to: &[WorkerId]) {
    deliver(op, ws, out, to);
    for hop in 0..8 {
        let set = match op.outcome() {
            Some(Outcome::Pinned { set } | Outcome::Moving { to: set }) => set.clone(),
            _ => return,
        };
        let config = Config::majority(set.iter().copied()).unwrap();
        let goal: Vec<WorkerId> = ws.keys().copied().collect();
        if set.len() < goal.len() {
            let (mut grow, out) = Operation::grow((99, 1), config, 1, 100 + hop, goal);
            deliver(&mut grow, ws, out, to);
            match grow.outcome() {
                Some(Outcome::Grown { set }) => {
                    let config = Config::majority(set.iter().copied()).unwrap();
                    let out = op.retarget(config, 1);
                    deliver(op, ws, out, to);
                }
                other => panic!("the growth ended {other:?}"),
            }
        } else {
            let out = op.retarget(config, 1);
            deliver(op, ws, out, to);
        }
    }
}

fn pinned(set: &[WorkerId]) -> RegisterReplica<u32> {
    RegisterReplica::from_durable(
        RegisterDurable {
            set: set.to_vec(),
            ..RegisterDurable::default()
        },
        1,
    )
}

/// The bug this design removes: worker 1 alone used the key, workers 2 and
/// 3 joined. A client that places the key over all three must not complete
/// on 2 and 3 alone. The joiners learned the pin as they caught up, so
/// they name it; the client grows the set from 1 and then reads the value.
#[test]
fn a_key_used_alone_grows_before_joiners_answer() {
    let mut ws = Workers::new();
    ws.insert(1, RegisterReplica::new(1));
    let (mut w, out) = Operation::write((10, 1), Config::majority([1]).unwrap(), 1, 1, 7);
    deliver(&mut w, &mut ws, out, &[1]);
    assert!(matches!(w.outcome(), Some(Outcome::Written { .. })));
    ws.insert(2, pinned(&[1]));
    ws.insert(3, pinned(&[1]));

    let all = Config::majority([1, 2, 3]).unwrap();
    let (mut r, out) = Operation::read((11, 1), all, 1, 1);
    settle(&mut r, out, &mut ws, &[1, 2, 3]);
    assert!(matches!(
        r.outcome(),
        Some(Outcome::Read { value: Some(7), .. })
    ));
    for w in [1, 2, 3] {
        assert_eq!(ws[&w].set(), [1, 2, 3]);
    }
    // Now 2 and 3 alone are a quorum of the key's set, and hold the value.
    let (mut r, out) = Operation::read((12, 1), Config::majority([1, 2, 3]).unwrap(), 1, 1);
    deliver(&mut r, &mut ws, out, &[2, 3]);
    assert!(matches!(
        r.outcome(),
        Some(Outcome::Read { value: Some(7), .. })
    ));
}

/// A growth sealed on 1 to five workers; three joiners were catching up
/// and missed the install, and await it. A read on the five must not take
/// their empty answers for a quorum: it goes back to the old set, where the
/// growth completes, and then reads the value.
#[test]
fn joiners_that_await_an_install_answer_no_read() {
    let five = [1, 2, 3, 4, 5];
    let mut ws = Workers::new();
    ws.insert(1, RegisterReplica::new(1));
    let (mut w, out) = Operation::write((10, 1), Config::majority([1]).unwrap(), 1, 1, 7);
    deliver(&mut w, &mut ws, out, &[1]);
    for j in 2..=5 {
        ws.insert(j, RegisterReplica::new(1));
    }
    // The growth seals on 1 and its installs are lost.
    let (mut g, out) =
        Operation::grow((10, 1), Config::majority([1]).unwrap(), 1, 2, five.to_vec());
    deliver_seals(&mut g, &mut ws, out, &[1]);
    assert_eq!(ws[&1].set(), [1]);
    assert!(ws[&1].durable().sealed.is_some());
    for j in 2..=4 {
        ws.insert(j, RegisterReplica::learned(j, &five, &[1], false, 1));
    }

    let (mut r, out) = Operation::read((11, 1), Config::majority(five).unwrap(), 1, 1);
    deliver(&mut r, &mut ws, out, &[1, 2, 3, 4]);
    // Worker 5 may have been installed; after a round it is taken for down.
    assert!(r.outcome().is_none());
    assert!(r.tick().is_empty());
    match r.outcome() {
        Some(Outcome::Pinned { set }) => assert_eq!(set, &[1]),
        other => panic!("the read ended {other:?}"),
    }
    settle(&mut r, Vec::new(), &mut ws, &[1, 2, 3, 4]);
    assert!(matches!(
        r.outcome(),
        Some(Outcome::Read { value: Some(7), .. })
    ));
    for j in 2..=4 {
        assert_eq!(ws[&j].set(), five);
        assert_eq!(ws[&j].durable().value, Some(7));
    }
    // The installed replicas know that a growth reached the set, which a
    // worker catching up learns from them.
    for j in 1..=4 {
        assert_eq!(ws[&j].durable().from, [1], "{j}");
    }
}

/// A key's first set is not grown: the replicas an operation's requests
/// pin do not mark it, so a worker catching up that it names is pinned to
/// it and awaits no install.
#[test]
fn a_first_set_is_not_grown() {
    let mut ws = Workers::new();
    for w in 1..=3 {
        ws.insert(w, RegisterReplica::new(1));
    }
    let (mut w, out) = Operation::write((10, 1), Config::majority([1, 2, 3]).unwrap(), 1, 1, 7);
    deliver(&mut w, &mut ws, out, &[1, 2]);
    assert!(matches!(w.outcome(), Some(Outcome::Written { .. })));
    for w in [1, 2] {
        assert_eq!(ws[&w].set(), [1, 2, 3]);
        assert!(ws[&w].durable().from.is_empty());
    }
}

/// A growth that reached a write quorum of the old set with its seal but
/// stopped there is completed by the next one, with the value it sealed,
/// even if the old set's replicas that missed the seal hold a newer tag
/// that no quorum stored.
#[test]
fn a_growth_completes_a_seal_left_halfway() {
    let three = [1, 2, 3];
    let mut ws = Workers::new();
    for w in three {
        ws.insert(w, RegisterReplica::new(1));
    }
    let (mut w, out) = Operation::write((10, 1), Config::majority(three).unwrap(), 1, 1, 7);
    deliver(&mut w, &mut ws, out, &[1, 2, 3]);
    // A write that reached only 3.
    store(ws.get_mut(&3).unwrap(), tag(9, 30), 9);
    for j in [4, 5] {
        ws.insert(j, pinned(&three));
    }
    let five = vec![1, 2, 3, 4, 5];
    let (mut g, out) = Operation::grow(
        (10, 1),
        Config::majority(three).unwrap(),
        1,
        2,
        five.clone(),
    );
    deliver_seals(&mut g, &mut ws, out, &[1, 2]);
    for w in three {
        assert_eq!(ws[&w].set(), three);
        assert_eq!(ws[&w].durable().sealed.is_some(), w < 3);
    }

    let (mut g, out) = Operation::grow(
        (20, 1),
        Config::majority(three).unwrap(),
        1,
        1,
        five.clone(),
    );
    deliver(&mut g, &mut ws, out, &[1, 2, 3, 4, 5]);
    match g.outcome() {
        Some(Outcome::Grown { set }) => assert_eq!(set, &five),
        other => panic!("the growth ended {other:?}"),
    }
    let (mut r, out) = Operation::read((11, 1), Config::majority(five.clone()).unwrap(), 1, 1);
    deliver(&mut r, &mut ws, out, &[3, 4, 5]);
    assert!(matches!(
        r.outcome(),
        Some(Outcome::Read { value: Some(7), .. })
    ));
}

/// The set of two, frozen and sealed by a growth that then says nothing.
fn sealed_by_two() -> Workers {
    let two = || Config::majority([1, 2]).unwrap();
    let mut ws = Workers::new();
    for w in [1, 2] {
        ws.insert(w, pinned(&[1, 2]));
    }
    ws.insert(3, pinned(&[1, 2]));
    let (mut g, out) = Operation::grow((1, 1), two(), 1, 1, vec![1, 2, 3]);
    deliver_seals(&mut g, &mut ws, out, &[1, 2]);
    for w in [1, 2] {
        assert_eq!(ws[&w].set(), [1, 2]);
        assert!(ws[&w].durable().sealed.is_some());
    }
    ws
}

/// A growth that a write quorum of the old set sealed under one ballot is
/// decided. A later growth that looks and finds it, whatever its rank,
/// installs it: it bids not once, and changes no replica of the old set.
#[test]
fn a_decided_growth_is_installed_without_another_ballot() {
    let ranking = vec![9, 1, 2];
    for client in [9, 2] {
        let mut ws = sealed_by_two();
        let mut freezes = Vec::new();
        let two = Config::majority([1, 2]).unwrap();
        let (mut g, mut out) = Operation::grow((client, 1), two, 1, 1, vec![1, 2, 3]);
        g.set_ranking(ranking.clone());
        while let Some((to, request)) = out.pop() {
            if let Request::Freeze { ballot, .. } = &request
                && *ballot > Tag::default()
                && !freezes.contains(ballot)
            {
                freezes.push(*ballot);
            }
            let set = g.config().replicas().to_vec();
            let reply = ws.get_mut(&to).unwrap().handle(client, &set, request);
            out.extend(g.handle(to, reply));
        }
        assert!(freezes.is_empty(), "client {client}: {freezes:?}");
        assert!(matches!(g.outcome(), Some(Outcome::Grown { set }) if set == &[1, 2, 3]));
        assert_eq!(ws[&3].set(), [1, 2, 3]);
    }
}

/// A seal sent again is acknowledged again, also after a freeze with a
/// larger ballot: the replica holds it.
#[test]
fn a_seal_sent_again_is_stored() {
    let mut ws = sealed_by_two();
    let r = ws.get_mut(&1).unwrap();
    let seal = r.durable().sealed.clone().unwrap();
    let higher = tag(seal.ballot.stamp.sequence + 5, 9);
    let id = RequestId::default();
    let freeze = Request::Freeze {
        id,
        epoch: 1,
        ballot: higher,
        to: vec![1, 2, 3],
    };
    match r.handle(9, &[1, 2], freeze).answer {
        Answer::Sealed {
            ballot, promised, ..
        } => assert_eq!((ballot, promised), (seal.ballot, higher)),
        other => panic!("{other:?}"),
    }
    let again = Request::Seal {
        id,
        epoch: 1,
        ballot: seal.ballot,
        to: seal.to,
        tag: seal.tag,
        value: seal.value,
        lineage: seal.lineage,
    };
    assert_eq!(r.handle(1, &[1, 2], again).answer, Answer::Stored);
}

/// A growth that waits looks at the old set, which promises it nothing, and
/// counts only the looks that show no change: a round whose stores are slow
/// is not outbid while it moves on, and one that stopped is.
#[test]
fn a_waiting_growth_outbids_only_a_round_that_stopped() {
    let three = [1, 2, 3];
    let five = vec![1, 2, 3, 4, 5];
    let mut ws = Workers::new();
    for w in 1..=5 {
        ws.insert(w, pinned(&three));
    }
    let ask = |ws: &mut Workers, to: WorkerId, ballot, seal| {
        let id = RequestId::default();
        let request = if seal {
            Request::Seal {
                id,
                epoch: 1,
                ballot,
                to: vec![1, 2, 3, 4, 5],
                tag: Tag::default(),
                value: None,
                lineage: Vec::new(),
            }
        } else {
            Request::Freeze {
                id,
                epoch: 1,
                ballot,
                to: vec![1, 2, 3, 4, 5],
            }
        };
        ws.get_mut(&to).unwrap().handle(1, &three, request)
    };
    let first = tag(9, 1);
    ask(&mut ws, 1, first, false);
    ask(&mut ws, 2, first, false);
    let (mut g, out) = Operation::grow((2, 1), Config::majority(three).unwrap(), 1, 1, five);
    g.set_ranking(vec![1, 2]);
    deliver(&mut g, &mut ws, out, &[1, 2]);
    assert!(g.is_waiting());
    let look = |g: &mut Operation<u32>, ws: &mut Workers, rounds: u32| {
        for _ in 0..rounds {
            let out = g.tick();
            deliver(g, ws, out, &[1, 2]);
        }
    };
    // The first-ranked round seals on one replica, slowly: the wait starts
    // over.
    look(&mut g, &mut ws, crate::contention::PATIENCE - 2);
    assert!(g.is_waiting());
    ask(&mut ws, 1, first, true);
    look(&mut g, &mut ws, crate::contention::PATIENCE);
    assert!(g.is_waiting());
    assert_eq!(ws[&2].promised(), first, "a look changes nothing");
    // It stops there: the waiting growth bids, and completes its move.
    look(&mut g, &mut ws, 1);
    assert!(!g.is_waiting());
    assert_eq!(ws[&2].set(), [1, 2, 3, 4, 5]);
}

/// Looks answered by other replicas than the look before, or by more of
/// them, show no change of the round: each replica is compared with what it
/// showed itself. The wait for a proposer that died ends all the same.
#[test]
fn looks_answered_by_different_replicas_show_no_progress() {
    let three = [1, 2, 3];
    let mut ws = Workers::new();
    for w in 1..=5 {
        ws.insert(w, pinned(&three));
    }
    // The first-ranked proposer froze one replica, and died.
    let dead = tag(9, 1);
    let freeze = Request::Freeze {
        id: RequestId::default(),
        epoch: 1,
        ballot: dead,
        to: vec![1, 2, 3, 4, 5],
    };
    ws.get_mut(&2).unwrap().handle(1, &three, freeze);
    let (mut g, out) = Operation::grow(
        (2, 1),
        Config::majority(three).unwrap(),
        1,
        1,
        vec![1, 2, 3, 4, 5],
    );
    g.set_ranking(vec![1, 2]);
    deliver(&mut g, &mut ws, out, &[1, 2, 3]);
    assert!(g.is_waiting());
    let answering: [&[WorkerId]; 3] = [&[1, 2], &[1, 2, 3], &[2, 3]];
    let mut looks = 0;
    while g.is_waiting() {
        let out = g.tick();
        deliver(&mut g, &mut ws, out, answering[looks % 3]);
        looks += 1;
        assert!(looks <= crate::contention::PATIENCE as usize + 1);
    }
    assert_eq!(ws[&2].set(), [1, 2, 3, 4, 5]);
}

/// Nothing moves a key to the set it has: a growth there ends at once, and
/// a replica neither freezes nor seals for one.
#[test]
fn no_growth_goes_from_a_set_to_itself() {
    let three = [1, 2, 3];
    for to in [vec![1, 2, 3], vec![1, 2], vec![1, 2, 4]] {
        let (g, out) =
            Operation::<u32>::grow((1, 1), Config::majority(three).unwrap(), 1, 1, to.clone());
        assert!(out.is_empty());
        assert!(matches!(g.outcome(), Some(Outcome::Pinned { set }) if set == &three));
        let mut replica = pinned(&three);
        let id = RequestId::default();
        let (epoch, ballot) = (1, tag(9, 1));
        let freeze = Request::Freeze {
            id,
            epoch,
            ballot,
            to: to.clone(),
        };
        let seal = Request::Seal {
            id,
            epoch,
            ballot,
            to,
            tag: Tag::default(),
            value: None,
            lineage: Vec::new(),
        };
        for request in [freeze, seal] {
            let reply = replica.handle(1, &three, request);
            assert_eq!(
                reply.answer,
                Answer::Pinned {
                    set: three.to_vec()
                }
            );
        }
        assert_eq!(replica.durable(), pinned(&three).durable());
    }
    // One that moves goes the same way if its set turns out to be the new
    // one already.
    let (mut g, _) = Operation::<u32>::grow(
        (1, 1),
        Config::majority([1, 2]).unwrap(),
        1,
        1,
        three.to_vec(),
    );
    let reply = RegisterReplica::from_durable(
        RegisterDurable {
            set: three.to_vec(),
            from: vec![1, 2],
            ..RegisterDurable::default()
        },
        1,
    )
    .handle(1, &[1, 2], g.resend()[0].1.clone());
    assert!(g.handle(1, reply).is_empty());
    let out = g.retarget(Config::majority(three).unwrap(), 1);
    assert!(out.is_empty(), "{out:?}");
    assert!(matches!(g.outcome(), Some(Outcome::Pinned { set }) if set == &three));
}
