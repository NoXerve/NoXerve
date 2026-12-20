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
            incarnation: 1,
            op: 1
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
    let e = Epoch::ZERO.next(10, 1, 1);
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
    let e = Epoch::ZERO.next(30, 1, 1);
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
    let low = Epoch::ZERO.next(10, 1, 1);
    let ballot = Epoch {
        number: 5,
        maker: 20,
        incarnation: 1,
        op: 1,
    };
    let id = RequestId::default();
    let answer = |r: &mut EpochReplica, req| r.handle(99, req).answer;
    assert!(matches!(
        answer(
            &mut r,
            EpochRequest::Prepare {
                id,
                ballot,
                since: 4,
                bids: 2,
            }
        ),
        EpochAnswer::Promise { .. }
    ));
    let claim = Claim {
        ballot,
        since: 4,
        bids: 2,
    };
    let older = EpochRequest::Store {
        id,
        epoch: low,
        ballot: low,
    };
    assert_eq!(
        answer(&mut r, older),
        EpochAnswer::Rejected {
            above: ballot,
            claim: Some(claim),
        }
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
    // The promise is still its round's, which other replicas may not have
    // stored yet.
    let EpochAnswer::Query {
        promised,
        claim: named,
        ..
    } = answer(&mut r, EpochRequest::Query { id })
    else {
        panic!()
    };
    assert_eq!((promised, named), (ballot, Some(claim)));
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
    let a = Epoch::ZERO.next(5, 1, 1);
    for (_, r, _) in rs.iter_mut() {
        store(r, a);
    }
    let mut p = EpochClient::new(20, 1, config());
    let mut q = EpochClient::new(10, 1, config());
    // Worker 20 prepares (2, 20) on replicas 1 and 3, and stores its
    // epoch on replica 1 only.
    let (mut slow, out) = p.advance_if(a);
    let p_stores = send(&mut slow, &mut rs, 20, &out, &[1, 3]);
    send(&mut slow, &mut rs, 20, &p_stores, &[1]);
    // Worker 10 is refused by replica 3. Its second ballot is four above
    // the one it saw: it prepares (6, 10) on replicas 2 and 3, finds
    // `a`, and stores its epoch on replica 2 only.
    let (mut fast, out) = q.advance_if(a);
    let out = send(&mut fast, &mut rs, 10, &out, &[3]);
    assert_eq!(fast.bids(), 2);
    let q_stores = send(&mut fast, &mut rs, 10, &out, &[2, 3]);
    let theirs = rs[1].1.epoch();
    send(&mut fast, &mut rs, 10, &q_stores, &[2]);
    assert_eq!((theirs, rs[1].1.epoch().number), (a, 6));
    // Worker 20's store is refused by replica 3; it prepares (10, 20) on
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

/// Runs increments of `client` until `n` completed.
fn pass(client: &mut EpochClient, rs: &mut Replicas, n: u32) {
    for _ in 0..n {
        let (mut op, out) = client.increment();
        assert!(run(&mut op, out, rs).is_some());
    }
}

/// An increment of worker 90 that two increments of `other` passed, so that
/// its second round is promised by every replica: the operation, and the
/// stores it sends next.
fn passed(other: &mut EpochClient, rs: &mut Replicas) -> (EpochOp, Outgoing) {
    let (mut op, out) = EpochClient::new(90, 1, config()).increment();
    let late = send(&mut op, rs, 90, &out, &[1, 2, 3]);
    pass(other, rs, 2);
    let again = send(&mut op, rs, 90, &late, &[1]);
    let stores = send(&mut op, rs, 90, &again, &[1, 2, 3]);
    assert_eq!(op.bids(), 2);
    (op, stores)
}

/// An operation that was passed goes before every one that begins later,
/// whatever the workers' ids: the later one finds its claim, starts no round
/// that could pass it, and goes on once it stored.
#[test]
fn the_operation_that_contends_for_longer_goes_first() {
    let mut rs = replicas(&[true, true, true]);
    let mut other = EpochClient::new(10, 1, config());
    let (mut first, stores) = passed(&mut other, &mut rs);
    let (mut second, out) = other.increment();
    assert!(send(&mut second, &mut rs, 10, &out, &[1, 2, 3]).is_empty());
    assert!(second.is_waiting());
    let out = second.tick();
    assert!(send(&mut second, &mut rs, 10, &out, &[1, 2, 3]).is_empty());
    assert!(second.is_waiting(), "the claim stands");
    assert_eq!(second.bids(), 0, "it starts no round");
    send(&mut first, &mut rs, 90, &stores, &[1, 2, 3]);
    let Some(EpochOutcome::Incremented(e1)) = first.outcome() else {
        panic!("{:?}", first.outcome())
    };
    let out = second.tick();
    let Some(EpochOutcome::Incremented(e2)) = run(&mut second, out, &mut rs) else {
        panic!("{:?}", second.outcome())
    };
    assert!(e1 < e2);
}

/// A claim whose worker stopped holds an operation up for the claim's
/// patience, and the operations after it not at all.
#[test]
fn a_claim_whose_worker_stopped_is_waited_for_once() {
    let mut rs = replicas(&[true, true, true]);
    let mut other = EpochClient::new(10, 1, config());
    passed(&mut other, &mut rs);
    let patience = rs[0].1.claim().expect("a claim").patience();
    let (mut op, mut out) = other.increment();
    let mut ticks = 0;
    while run(&mut op, out, &mut rs).is_none() {
        out = op.tick();
        ticks += 1;
        assert!(ticks <= patience, "it waits for ever");
    }
    assert_eq!(ticks, patience);
    pass(&mut other, &mut rs, 1);
}

/// A claim of more rounds than fit under its ballot is false: one prepare
/// of a worker that breaks the rules holds nobody up.
#[test]
fn a_false_claim_is_not_waited_for() {
    let claim = |number, since, bids| Claim {
        ballot: Epoch {
            number,
            ..Epoch::ZERO
        },
        since,
        bids,
    };
    assert!(claim(9, 0, 3).is_possible() && claim(9, 5, 2).is_possible());
    assert!(!claim(8, 0, 3).is_possible() && !claim(9, 6, 2).is_possible());
    assert!(!claim(u64::MAX, u64::MAX, u64::MAX).is_possible());

    let mut rs = replicas(&[true, true, true]);
    for (_, r, _) in rs.iter_mut() {
        let (id, ballot) = (RequestId::default(), Epoch::ZERO.next(66, 1, 1));
        let (since, bids) = (0, u64::MAX);
        let prepare = EpochRequest::Prepare {
            id,
            ballot,
            since,
            bids,
        };
        r.handle(66, prepare);
        assert_eq!(r.claim().map(|c| c.bids), Some(bids));
    }
    pass(&mut EpochClient::new(10, 1, config()), &mut rs, 2);
}

/// An operation that gave up one claim still waits for the next that goes
/// before it: replica 1 names an older operation's, replica 2 another's.
#[test]
fn an_operation_waits_for_every_claim_before_its_own() {
    let mut rs = replicas(&[true, true, false]);
    for (r, number, since) in [(0, 10, 1), (1, 20, 2)] {
        let claims = EpochRequest::Prepare {
            id: RequestId::default(),
            ballot: Epoch {
                number,
                maker: 60 + since,
                incarnation: 1,
                op: 1,
            },
            since,
            bids: 2,
        };
        rs[r].1.handle(60 + since, claims);
    }
    let (mut op, mut out) = EpochClient::new(10, 1, config()).increment();
    let mut ticks = 0;
    while run(&mut op, out, &mut rs).is_none() {
        assert_eq!(op.bids(), 0, "it passed a claim after {ticks} ticks");
        out = op.tick();
        ticks += 1;
        assert!(ticks <= 2 * u64::from(PATIENCE), "it waits for ever");
    }
    assert_eq!(ticks, 2 * u64::from(PATIENCE));
}

/// An operation waits longer for a claim that was made more often: it is a
/// slow worker's, not one that stopped.
#[test]
fn patience_grows_with_every_claim() {
    let claim = |bids| Claim {
        ballot: Epoch::ZERO.next(10, 1, 1),
        since: 0,
        bids,
    };
    assert_eq!(claim(2).patience(), u64::from(PATIENCE));
    assert_eq!(claim(9).patience(), u64::from(PATIENCE) + 7);
}

/// A claim that one replica still names, because the store that ended it
/// was lost, holds nobody up once the others show a larger ballot accepted.
#[test]
fn a_claim_that_a_lost_store_left_is_passed_at_once() {
    let mut rs = replicas(&[true, true, true]);
    let mut other = EpochClient::new(10, 1, config());
    let (mut first, stores) = passed(&mut other, &mut rs);
    send(&mut first, &mut rs, 90, &stores, &[2, 3]);
    assert!(first.outcome().is_some());
    assert!(rs[0].1.claim().is_some());
    pass(&mut other, &mut rs, 1);
}

/// A claim stands while less than a write quorum accepted its round: an
/// operation whose store one of those replicas refuses waits, and starts no
/// round that would pass it.
#[test]
fn a_claim_stands_until_a_write_quorum_accepted_its_round() {
    let mut rs = replicas(&[true, true, true]);
    let mut other = EpochClient::new(10, 1, config());
    let (mut first, out) = EpochClient::new(90, 1, config()).increment();
    let late = send(&mut first, &mut rs, 90, &out, &[1, 2, 3]);
    pass(&mut other, &mut rs, 2);
    let (mut second, out) = other.increment();
    let prepares = send(&mut second, &mut rs, 10, &out, &[1, 2, 3]);
    let older = send(&mut second, &mut rs, 10, &prepares, &[1, 2, 3]);
    let again = send(&mut first, &mut rs, 90, &late, &[1]);
    let stores = send(&mut first, &mut rs, 90, &again, &[1, 2, 3]);
    send(&mut first, &mut rs, 90, &stores, &[1]);
    let polls = send(&mut second, &mut rs, 10, &older, &[1]);
    assert!(second.is_waiting());
    send(&mut second, &mut rs, 10, &polls, &[1, 2, 3]);
    assert!(
        second.is_waiting(),
        "one replica's acceptance is not enough"
    );
    assert_eq!(second.bids(), 1);
    send(&mut first, &mut rs, 90, &stores, &[2]);
    assert!(first.outcome().is_some());
    let out = second.tick();
    assert!(run(&mut second, out, &mut rs).is_some());
}

/// An operation that contended and changes nothing in the end still sends
/// its store, so that its claim is done and holds nobody up.
#[test]
fn a_mismatch_leaves_no_open_claim() {
    let mut rs = replicas(&[true, true, true]);
    let mut other = EpochClient::new(10, 1, config());
    pass(&mut other, &mut rs, 2);
    let (mut op, out) = EpochClient::new(90, 1, config()).advance_if(Epoch::ZERO);
    let outcome = run(&mut op, out, &mut rs);
    assert!(matches!(outcome, Some(EpochOutcome::Mismatch(_))));
    assert_eq!(op.bids(), 2);
    assert!(
        rs.iter()
            .all(|(_, r, _)| r.claim().is_some_and(|c| c.ballot == r.accepted()))
    );
    pass(&mut other, &mut rs, 1);
}

/// Two operations of one worker can arrive at one number: a read writes an
/// epoch back under a round of its own, and the compare-and-set after it
/// takes its first ballot from the epoch that the read returned. The ballots
/// still differ, so the second round goes over the first.
#[test]
fn operations_of_one_worker_never_share_a_ballot() {
    let mut rs = replicas(&[true, true, true]);
    let mut a = EpochClient::new(10, 1, config());
    let e = Epoch::ZERO.next(30, 1, 1);
    store(&mut rs[0].1, e);
    // Another worker's promise of number 1 has the read store `e` again
    // under a ballot of its own.
    let (_, out) = EpochClient::new(40, 1, config()).advance_if(Epoch::ZERO);
    for (to, request) in out {
        rs[to as usize - 1].1.handle(40, request);
    }
    let (mut read, out) = a.read();
    assert_eq!(run(&mut read, out, &mut rs), Some(EpochOutcome::Read(e)));
    let under = rs[0].1.accepted();
    assert_eq!((under.number, under.maker), (2, 10));
    let (mut swap, out) = a.advance_if(e);
    let Some(EpochOutcome::Swapped(made)) = run(&mut swap, out, &mut rs) else {
        panic!("{:?}", swap.outcome())
    };
    assert_eq!(made.number, 2);
    assert!(made > under);
}

/// A prepare that arrives twice is promised twice, also after its round
/// stored, and after the replica restarted.
#[test]
fn a_round_may_ask_again() {
    let mut r = EpochReplica::new(1);
    let ballot = Epoch::ZERO.next(10, 1, 1);
    let ask = |r: &mut EpochReplica| {
        let request = EpochRequest::Prepare {
            id: RequestId::default(),
            ballot,
            since: 0,
            bids: 1,
        };
        matches!(r.handle(10, request).answer, EpochAnswer::Promise { .. })
    };
    assert!(ask(&mut r) && ask(&mut r));
    store(&mut r, ballot);
    assert!(ask(&mut r));
    let mut r = EpochReplica::from_durable(r.durable().clone(), 2);
    assert!(ask(&mut r));
    assert_eq!(r.epoch(), ballot);
}

/// An increment that nobody contends with takes its query and one round.
#[test]
fn an_increment_alone_sends_three_requests_to_each_replica() {
    let mut rs = replicas(&[true, true, true]);
    let mut a = EpochClient::new(10, 1, config());
    for _ in 0..3 {
        let (mut op, mut out) = a.increment();
        let mut sent = 0;
        while !out.is_empty() {
            sent += out.len();
            out = send(&mut op, &mut rs, 10, &out, &[1, 2, 3]);
        }
        assert!(op.outcome().is_some());
        assert_eq!((sent, op.bids()), (9, 1));
    }
}
