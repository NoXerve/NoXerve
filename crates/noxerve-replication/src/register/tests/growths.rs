//! Growths of a set, step by step.

use super::*;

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
    assert_eq!(r.grown_from(), [1], "the set it completed on grew from 1");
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
    assert!(w.grown_from().is_empty());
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
            if let Some(reply) = ws.get_mut(&to).unwrap().handle(client, &set, request) {
                out.extend(g.handle(to, reply));
            }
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
    match r.handle(9, &[1, 2], freeze).expect("an answer").answer {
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
    assert_eq!(
        r.handle(1, &[1, 2], again).expect("an answer").answer,
        Answer::Stored
    );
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
            let reply = replica.handle(1, &three, request).expect("an answer");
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
    .handle(1, &[1, 2], g.resend()[0].1.clone())
    .expect("an answer");
    assert!(g.handle(1, reply).is_empty());
    let out = g.retarget(Config::majority(three).unwrap(), 1);
    assert!(out.is_empty(), "{out:?}");
    assert!(matches!(g.outcome(), Some(Outcome::Pinned { set }) if set == &three));
}
