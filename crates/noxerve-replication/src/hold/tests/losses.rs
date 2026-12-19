//! Voters that lose their state around a move of the hold's set.

use super::moves::{Moves, ballot};
use super::*;

/// What voter `v` of `w` answers to a recovery read.
fn answer(w: &Moves, v: WorkerId) -> RecoveryAnswer {
    let (voter, set) = &w.voters[&v];
    RecoveryAnswer {
        resolved: true,
        durable: voter.durable(),
        moving: voter.moving().clone(),
        set: set.clone(),
        awaits: Vec::new(),
        recorded: Vec::new(),
    }
}

/// The recovery of `me`, which was told `set`, while it reaches the voters
/// `up` of `w`.
fn recover(w: &Moves, me: WorkerId, set: &[WorkerId], up: &[WorkerId]) -> Option<Recovered> {
    let (mut r, ask) = VoterRecovery::start(me, set.to_vec(), set, Faults::Crash, 1);
    let mut asks = ask;
    for _ in 0..10 {
        let asked = r.set().to_vec();
        for v in std::mem::take(&mut asks) {
            if up.contains(&v) {
                let more = r.handle(v, &asked, answer(w, v), &w.instance, scheme());
                asks.extend(more);
            }
        }
        if let Some(done) = r.done() {
            return Some(done);
        }
        asks.extend(r.tick());
    }
    None
}

/// F1. A worker that lost its state, and that the hold's set does not hold,
/// recovers from that set: a move may then take it in.
#[test]
fn a_voter_outside_the_set_recovers_from_it() {
    let mut w = Moves::new(&[1, 2, 3], &[1], &[1]);
    w.rounds(10);
    let held = w.cands[&1].holding().expect("1 holds");
    let found = recover(&w, 2, &[1], &[1, 3]).expect("2 recovers");
    assert_eq!(found.set, [1]);
    // It votes for nothing that the set it read granted.
    assert!(found.durable.released && found.durable.highest >= held);
    assert_eq!((found.moving.frozen(), found.moving.sealed), (false, None));
    assert_eq!(recover(&w, 2, &[1], &[3]), None);
}

/// F1, with the move sealed and nobody installed: the voter reads the new
/// set too. Nobody is installed there, so it answered for nothing on it.
#[test]
fn a_voter_outside_the_set_reads_the_set_it_moves_to() {
    let mut w = Moves::new(&[1, 2, 3], &[1], &[1]);
    w.rounds(10);
    let (mut m, out) = w.mover(ballot(1, 1), &[1], &[1, 2, 3]);
    w.deliver(&mut m, out, |_, r| {
        !matches!(r, MoveRequest::Install { .. })
    });
    assert!(w.voters[&1].0.moving().sealed.is_some());
    assert_eq!(recover(&w, 2, &[1], &[1]), None);
    let found = recover(&w, 2, &[1], &[1, 3]).expect("2 recovers");
    assert_eq!(found.set, [1]);

    // Once one is installed there, it belongs to the new set.
    let out = m.tick().into_iter().chain(m.tick()).collect();
    w.deliver(&mut m, out, |to, _| to == 1);
    let found = recover(&w, 2, &[1], &[1, 3]).expect("2 recovers");
    assert_eq!(found.set, [1, 2, 3]);
    assert_eq!(found.moving.moves.len(), 1);
}

/// F7. Both workers that join the set lost their state and have not
/// recovered: the old set is not frozen for a new one that cannot vote. The
/// hold goes on meanwhile, and giving the move up leaves nothing behind.
#[test]
fn a_move_waits_for_the_new_set_before_it_freezes_the_old_one() {
    let mut w = Moves::new(&[1, 2, 3], &[1], &[1]);
    w.rounds(10);
    let held = w.cands[&1].holding().expect("1 holds");
    let before = w.voters.clone();
    let (mut m, mut out) = w.mover(ballot(1, 1), &[1], &[1, 2, 3]);
    while m.outcome().is_none() {
        w.deliver(&mut m, std::mem::take(&mut out), |to, _| to == 1);
        w.events.clear();
        let confirm = w.cands.get_mut(&1).unwrap().confirm();
        w.run(1, confirm);
        let confirmed = |e: &HoldEvent| matches!(e, HoldEvent::Confirmed { .. });
        assert!(w.events.iter().any(|(_, e)| confirmed(e)));
        out = m.tick();
    }
    assert_eq!(m.outcome(), Some(MoveOutcome::GaveUp));
    assert_eq!(w.cands[&1].holding(), Some(held));
    assert_eq!(w.voters[&1].0.moving(), before[&1].0.moving());

    // One of them recovered: that makes a quorum, and the move goes on.
    let (mut m, out) = w.mover(ballot(2, 1), &[1], &[1, 2, 3]);
    w.deliver(&mut m, out, |to, _| to != 3);
    assert!(matches!(m.outcome(), Some(MoveOutcome::Moved { .. })));
}
