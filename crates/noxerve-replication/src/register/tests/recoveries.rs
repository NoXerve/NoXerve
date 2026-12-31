//! Replicas that lost their state and recover it from the others.

use super::*;

/// Recovers replica `i` (1-based) from the replicas in `from`.
fn recover(rs: &mut Replicas, i: WorkerId, incarnation: Incarnation, from: &[WorkerId]) {
    let mine = RegisterReplica::learned(i, &[1, 2, 3], &[], true, incarnation);
    let (mut rec, out) = Recovery::<u32>::start(i, &mine, &[1, 2, 3], 1);
    rs[i as usize - 1].1 = mine;
    for (to, req) in out.into_iter().filter(|(to, _)| from.contains(to)) {
        let reply = rs[to as usize - 1].1.handle(i, &[1, 2, 3], req).unwrap();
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
    let ack2 = rs[1].1.handle(99, &[1, 2, 3], s2.clone()).unwrap();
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

/// A recovery that was told of the first set alone goes on to the set that
/// a growth decided, once it hears of it, and a first set named later does
/// not bring it back.
#[test]
fn a_recovery_goes_on_to_a_growth_heard_of_later() {
    let (first, grown) = (vec![1, 2, 3], vec![1, 2, 3, 4, 5]);
    let mut replica = RegisterReplica::<u8>::learned(1, &first, &[], true, 2);
    let (mut recovery, out) = Recovery::start(1, &replica, &first, 1);
    assert_eq!(out.iter().map(|(w, _)| *w).collect::<Vec<_>>(), [2, 3]);
    assert!(replica.name(&grown, &first));
    assert!(!replica.name(&grown, &first));
    assert!(!replica.name(&[1, 2, 3, 4], &first));
    assert_eq!(replica.set(), grown);
    let out = recovery.name(&grown, &first, &first);
    assert_eq!(recovery.set(), grown);
    assert_eq!(
        out.iter().map(|(w, _)| *w).collect::<Vec<_>>(),
        [2, 3, 4, 5]
    );
    recovery.name(&[1, 2, 4], &[], &first);
    assert_eq!(recovery.set(), grown);

    let mut settled = RegisterReplica::<u8>::learned(1, &first, &[], false, 2);
    assert!(!settled.name(&grown, &first));
    assert_eq!(settled.set(), first);
}

/// A replica on a first set may go over to another while all it did there
/// was promise a ballot or answer a first phase: no operation completes on a
/// set before a quorum stores, and a quorum of another set already belongs
/// to the one it goes to. Once it stored a value, it stays, also after a
/// restart from its stored state.
#[test]
fn a_replica_that_stored_a_value_does_not_go_over() {
    let mut r = pinned(&[1, 2, 3]);
    assert!(r.may_go_over());
    ask(
        &mut r,
        Request::Prepare {
            id: RequestId::default(),
            epoch: 1,
            ballot: tag(4, 7),
        },
    );
    assert!(r.may_go_over(), "a promise alone");
    store(&mut r, tag(5, 7), 9);
    assert!(!r.may_go_over());
    let restarted = RegisterReplica::from_durable(r.durable().clone(), 2);
    assert!(!restarted.may_go_over());
}
