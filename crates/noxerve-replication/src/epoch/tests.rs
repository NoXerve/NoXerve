//! Tests of the epoch counter over lossy deliveries, restarts and
//! recoveries.

use super::*;
use crate::register::Config;

/// Replicas 1, 2, 3 at incarnation 1, and whether each is up.
type Replicas = Vec<(WorkerId, EpochReplica, bool)>;

fn replicas(up: &[bool]) -> Replicas {
    up.iter()
        .enumerate()
        .map(|(i, &up)| (i as WorkerId + 1, EpochReplica::new(1), up))
        .collect()
}

/// Delivers every request at once to the live replicas and every reply
/// back, until the operation is done or stuck.
fn run(op: &mut EpochOp, mut out: Outgoing, rs: &mut Replicas) -> Option<EpochOutcome> {
    while !out.is_empty() {
        let mut next = Vec::new();
        for (to, req) in out {
            if let Some((_, r, true)) = rs.iter_mut().find(|(id, _, _)| *id == to) {
                let reply = r.handle(99, req);
                next.extend(op.handle(to, reply));
            }
        }
        out = next;
    }
    op.outcome()
}

fn config() -> Config {
    Config::majority([1, 2, 3]).unwrap()
}

fn store(r: &mut EpochReplica, epoch: Epoch) {
    r.handle(
        99,
        EpochRequest::Store {
            id: RequestId::default(),
            epoch,
            ballot: epoch,
        },
    );
}

#[test]
fn increments_count_up_and_reads_see_them() {
    let mut rs = replicas(&[true, true, false]);
    let mut a = EpochClient::new(10, 1, config());
    let mut b = EpochClient::new(20, 4, config());
    let (mut op, out) = a.increment();
    let Some(EpochOutcome::Incremented(e1)) = run(&mut op, out, &mut rs) else {
        panic!()
    };
    assert_eq!(
        e1,
        Epoch {
            number: 1,
            maker: 10,
            incarnation: 1
        }
    );
    let (mut op, out) = b.increment();
    let Some(EpochOutcome::Incremented(e2)) = run(&mut op, out, &mut rs) else {
        panic!()
    };
    assert_eq!((e2.number, e2.maker, e2.incarnation), (2, 20, 4));
    let (mut op, out) = a.read();
    assert_eq!(run(&mut op, out, &mut rs), Some(EpochOutcome::Read(e2)));
}

#[test]
fn no_quorum_no_increment() {
    let mut rs = replicas(&[true, false, false]);
    let (mut op, out) = EpochClient::new(10, 1, config()).increment();
    assert_eq!(run(&mut op, out, &mut rs), None);
    let (mut op, out) = EpochClient::new(10, 1, config()).read();
    assert_eq!(run(&mut op, out, &mut rs), None);
}

#[test]
fn a_read_writes_back_an_epoch_a_minority_holds() {
    let mut rs = replicas(&[true, true, true]);
    let e = Epoch::ZERO.next(10, 1);
    store(&mut rs[0].1, e);
    let (mut op, out) = EpochClient::new(20, 1, config()).read();
    assert_eq!(run(&mut op, out, &mut rs), Some(EpochOutcome::Read(e)));
    assert!(rs.iter().filter(|(_, r, _)| r.epoch() == e).count() >= 2);
}

#[test]
fn advance_if_swaps_only_from_the_expected_epoch() {
    let mut rs = replicas(&[true, true, false]);
    let mut a = EpochClient::new(10, 1, config());
    let mut b = EpochClient::new(20, 1, config());
    let (mut op, out) = a.advance_if(Epoch::ZERO);
    let Some(EpochOutcome::Swapped(e1)) = run(&mut op, out, &mut rs) else {
        panic!()
    };
    assert_eq!(e1.number, 1);
    // Two from the same epoch: the first swaps, the second finds it.
    let (mut first, out1) = a.advance_if(e1);
    let (mut second, out2) = b.advance_if(e1);
    let Some(EpochOutcome::Swapped(e2)) = run(&mut first, out1, &mut rs) else {
        panic!()
    };
    assert!(e2 > e1);
    assert_eq!(
        run(&mut second, out2, &mut rs),
        Some(EpochOutcome::Mismatch(e2))
    );
    let (mut op, out) = b.read();
    assert_eq!(run(&mut op, out, &mut rs), Some(EpochOutcome::Read(e2)));
}

#[test]
fn a_mismatch_writes_back_the_epoch_it_found() {
    let mut rs = replicas(&[true, true, true]);
    let e = Epoch::ZERO.next(30, 1);
    store(&mut rs[2].1, e);
    // Replica 3 alone holds `e`; the compare-and-set's quorum is
    // replicas 2 and 3, and it stores `e` again under its ballot before
    // reporting it.
    rs[0].2 = false;
    let (mut op, out) = EpochClient::new(10, 1, config()).advance_if(Epoch::ZERO);
    assert_eq!(run(&mut op, out, &mut rs), Some(EpochOutcome::Mismatch(e)));
    assert!(rs.iter().filter(|(_, r, _)| r.epoch() == e).count() >= 2);
}

#[test]
fn a_promise_refuses_older_stores() {
    let mut r = EpochReplica::new(1);
    let low = Epoch::ZERO.next(10, 1);
    let ballot = Epoch {
        number: 5,
        maker: 20,
        incarnation: 1,
    };
    let id = RequestId::default();
    let answer = |r: &mut EpochReplica, req| r.handle(99, req).answer;
    assert!(matches!(
        answer(&mut r, EpochRequest::Prepare { id, ballot }),
        EpochAnswer::Promise { .. }
    ));
    let older = EpochRequest::Store {
        id,
        epoch: low,
        ballot: low,
    };
    assert_eq!(
        answer(&mut r, older),
        EpochAnswer::Rejected { above: ballot }
    );
    // The promised proposer writes back what it found, under its ballot.
    let back = EpochRequest::Store {
        id,
        epoch: low,
        ballot,
    };
    assert_eq!(answer(&mut r, back), EpochAnswer::Stored);
    assert_eq!(r.epoch(), low);
    assert_eq!(r.accepted(), ballot);
}

#[test]
fn a_replica_that_lost_its_state_recovers_before_answering() {
    let mut rs = replicas(&[true, true, false]);
    let mut a = EpochClient::new(10, 1, config());
    let (mut op, out) = a.increment();
    let Some(EpochOutcome::Incremented(e)) = run(&mut op, out, &mut rs) else {
        panic!()
    };
    // Replica 1 loses its state and restarts at incarnation 2.
    rs[0].1 = EpochReplica::recovering(2);
    rs[2].2 = true;
    let id = RequestId::default();
    assert_eq!(
        rs[0].1.handle(99, EpochRequest::Query { id }).answer,
        EpochAnswer::Recovering
    );
    // A read from replicas 1 and 3 alone cannot complete.
    rs[1].2 = false;
    let (mut op, out) = a.read();
    assert_eq!(run(&mut op, out, &mut rs), None);
    // Replica 1 needs 2 of the others: with replica 2 back, it
    // recovers.
    rs[1].2 = true;
    let (mut rec, out) = EpochClient::new(1, 2, config()).recover();
    assert_eq!(rec.need(), 2);
    for (to, req) in out {
        let reply = rs[to as usize - 1].1.handle(1, req);
        rec.handle(to, reply);
    }
    let found = rec.done().expect("recovered").clone();
    rs[0].1.recover(&found);
    assert_eq!(rs[0].1.epoch(), e);
    rs[1].2 = false;
    let (mut op, out) = a.read();
    assert_eq!(run(&mut op, out, &mut rs), Some(EpochOutcome::Read(e)));
}

/// Delivers the requests of `out` addressed to the replicas in `to`,
/// from worker `from`, and returns what the operation sends next.
fn send(
    op: &mut EpochOp,
    rs: &mut Replicas,
    from: WorkerId,
    out: &Outgoing,
    to: &[WorkerId],
) -> Outgoing {
    let mut next = Vec::new();
    for &(r, req) in out.iter().filter(|(r, _)| to.contains(r)) {
        let reply = rs[r as usize - 1].1.handle(from, req);
        next.extend(op.handle(r, reply));
    }
    next
}

/// An epoch a replica adopted when it recovered does not count as held
/// by that replica. Before it lost its state, the replica promised a
/// round that it had accepted nothing; the round goes on and swaps. Had
/// a read counted the adopted epoch, it would have returned an epoch
/// that was never the value.
#[test]
fn an_adopted_epoch_does_not_count_as_held() {
    let mut rs = replicas(&[true, true, true]);
    // Worker 20's swap from zero stores (1, 20) on replica 2 only.
    let (mut lost, out) = EpochClient::new(20, 1, config()).advance_if(Epoch::ZERO);
    let stores = send(&mut lost, &mut rs, 20, &out, &[1, 2]);
    send(&mut lost, &mut rs, 20, &stores, &[2]);
    let theirs = rs[1].1.epoch();
    // Worker 30's swap from zero is promised by replicas 1 and 3, which
    // have accepted nothing.
    let (mut swap, out) = EpochClient::new(30, 1, config()).advance_if(Epoch::ZERO);
    let stores = send(&mut swap, &mut rs, 30, &out, &[1, 3]);
    // Replica 3 loses its state and recovers from replicas 1 and 2: it
    // adopts (1, 20) and the promise to worker 30.
    rs[2].1 = EpochReplica::recovering(2);
    let (mut rec, out) = EpochClient::new(3, 2, config()).recover();
    for (to, req) in out {
        let reply = rs[to as usize - 1].1.handle(3, req);
        rec.handle(to, reply);
    }
    rs[2].1.recover(&rec.done().unwrap().clone());
    assert_eq!(rs[2].1.epoch(), theirs);
    // A read from replicas 2 and 3 sees (1, 20) twice, once adopted: it
    // is not held by a write quorum, and the read goes on.
    let (mut read, out) = EpochClient::new(10, 1, config()).read();
    let next = send(&mut read, &mut rs, 10, &out, &[2, 3]);
    assert_eq!(read.outcome(), None);
    // The swap completes on replicas 1 and 3.
    send(&mut swap, &mut rs, 30, &stores, &[1, 3]);
    let Some(EpochOutcome::Swapped(swapped)) = swap.outcome() else {
        panic!("{:?}", swap.outcome())
    };
    assert!(theirs < swapped);
    let read = run(&mut read, next, &mut rs);
    assert_eq!(read, Some(EpochOutcome::Read(swapped)));
}

/// The value is the epoch accepted under the largest ballot, not the
/// largest epoch: an epoch of its own that a round finds on a replica,
/// under a smaller ballot than another epoch, did not take.
#[test]
fn a_passed_round_does_not_swap() {
    let mut rs = replicas(&[true, true, true]);
    let a = Epoch::ZERO.next(5, 1);
    for (_, r, _) in rs.iter_mut() {
        store(r, a);
    }
    // Worker 20 ranks first.
    let mut p = EpochClient::new(20, 1, config()).with_ranking(vec![20, 10]);
    let mut q = EpochClient::new(10, 1, config()).with_ranking(vec![20, 10]);
    // Worker 20 prepares (2, 20) on replicas 1 and 3, and stores its
    // epoch on replica 1 only.
    let (mut slow, out) = p.advance_if(a);
    let p_stores = send(&mut slow, &mut rs, 20, &out, &[1, 3]);
    send(&mut slow, &mut rs, 20, &p_stores, &[1]);
    // Worker 10 is refused by replica 3, and waits for worker 20's
    // round, which replicas 2 and 3 show unresolved for as many polls
    // as it waits. It then prepares (3, 10) on replicas 2 and 3, finds
    // `a`, and stores its epoch on replica 2 only.
    let (mut fast, out) = q.advance_if(a);
    let mut out = send(&mut fast, &mut rs, 10, &out, &[3]);
    assert!(fast.is_waiting());
    while fast.is_waiting() {
        send(&mut fast, &mut rs, 10, &out, &[2, 3]);
        out = fast.tick();
    }
    assert_eq!(fast.bids(), 2);
    let q_stores = send(&mut fast, &mut rs, 10, &out, &[2, 3]);
    let theirs = rs[1].1.epoch();
    send(&mut fast, &mut rs, 10, &q_stores, &[2]);
    assert_eq!(
        rs[1].1.epoch(),
        Epoch::ZERO.next(5, 1).next(10, 1).next(10, 1)
    );
    // Worker 20's store is refused by replica 3; it prepares (4, 20) on
    // replicas 1 and 3, finds its own epoch and stores it again: the
    // swap takes.
    let out = send(&mut slow, &mut rs, 20, &p_stores, &[3]);
    let out = send(&mut slow, &mut rs, 20, &out, &[1, 3]);
    send(&mut slow, &mut rs, 20, &out, &[1, 3]);
    let Some(EpochOutcome::Swapped(swapped)) = slow.outcome() else {
        panic!("{:?}", slow.outcome())
    };
    // Replica 2 holds worker 10's epoch, larger than the value but
    // under a smaller ballot. Worker 10's next round must find the
    // value, and not swap from `a` too.
    assert_ne!(theirs, swapped);
    assert!(rs[1].1.epoch() > swapped);
    let out = send(&mut fast, &mut rs, 10, &q_stores, &[3]);
    let outcome = run(&mut fast, out, &mut rs);
    assert_eq!(outcome, Some(EpochOutcome::Conflict));
    let (mut op, out) = q.read();
    assert_eq!(
        run(&mut op, out, &mut rs),
        Some(EpochOutcome::Read(swapped))
    );
}

/// An increment stored on replica 1, which then loses its state, and on
/// replica 2 only after replica 2 answered replica 1's recovery: the
/// increment must not count replica 1's lost answer.
#[test]
fn an_answer_lost_in_a_recovery_does_not_count() {
    let mut rs = replicas(&[true, true, true]);
    let mut a = EpochClient::new(10, 1, config());
    let (mut op, out) = a.increment();
    // The query and the prepare reach replicas 1 and 2.
    let mut out = out;
    let mut stores = Vec::new();
    for _ in 0..2 {
        stores.clear();
        for (to, req) in out.into_iter().filter(|(to, _)| *to != 3) {
            let reply = rs[to as usize - 1].1.handle(10, req);
            stores.extend(op.handle(to, reply));
        }
        out = stores.clone();
    }
    assert!(
        stores
            .iter()
            .all(|(_, r)| matches!(r, EpochRequest::Store { .. }))
    );
    // The store reaches replica 1, which answers and loses its state.
    let (_, s1) = stores.iter().find(|(to, _)| *to == 1).unwrap();
    let ack1 = rs[0].1.handle(10, *s1);
    assert!(op.handle(1, ack1).is_empty());
    rs[0].1 = EpochReplica::recovering(2);
    // Replica 1 recovers from replicas 2 and 3, before they hold it.
    let (mut rec, out) = EpochClient::new(1, 2, config()).recover();
    for (to, req) in out {
        let reply = rs[to as usize - 1].1.handle(1, req);
        rec.handle(to, reply);
    }
    let found = rec.done().unwrap().clone();
    rs[0].1.recover(&found);
    assert_eq!(rs[0].1.epoch(), Epoch::ZERO);
    // Now the store reaches replica 2: its answer names the recovery,
    // which voids replica 1's.
    let (_, s2) = stores.iter().find(|(to, _)| *to == 2).unwrap();
    let ack2 = rs[1].1.handle(10, *s2);
    assert_eq!(ack2.recovered, vec![(1, 2)]);
    assert!(op.handle(2, ack2).is_empty());
    assert_eq!(op.outcome(), None, "replica 1's lost answer must not count");
    let resend = op.resend();
    assert!(resend.iter().any(|(to, _)| *to == 1));
    let Some(EpochOutcome::Incremented(e)) = run(&mut op, resend, &mut rs) else {
        panic!()
    };
    // Any read now sees it.
    rs[1].2 = false;
    let (mut read, out) = a.read();
    assert_eq!(run(&mut read, out, &mut rs), Some(EpochOutcome::Read(e)));
}
