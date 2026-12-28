//! Releases that a voter missed, or that found no way to it, and go
//! again.

use super::*;

/// A voter that was down when a holder let go keeps the epoch for it. When
/// that member asks again and a better-ranked member claims the hold, named
/// that epoch by that voter, it makes way: it releases the epoch once more,
/// so that the voter can name the better one.
#[test]
fn a_waiting_candidate_releases_again_an_epoch_a_voter_missed() {
    let mut w = World::new(&[(20, 1)]);
    w.rounds(3);
    let (_, held) = w.holders()[0];
    w.down.insert(3);
    let out = w.cands.get_mut(&20).unwrap().release();
    w.run(20, out);
    w.down.clear();
    assert_eq!(w.voters[&3].holding(), Some(lifetime(20)));
    // 20 asks again, and before any answer comes, 10 claims the hold.
    let c = w.cands.get_mut(&20).unwrap();
    c.set_wish(Wish::Hold);
    assert!(!c.resume().is_empty());
    let back = PeerMessage::Back {
        rank: 0,
        version: 0,
        incarnation: 1,
        token: held,
        claims: true,
    };
    let out = c.handle_peer(10, back);
    assert!(out.iter().any(|o| matches!(
        o,
        Output::Request(3, HoldRequest::Release { token, .. }) if *token == held
    )));
    // With 10 absent here, 20 asks again and holds a newer epoch, which
    // voter 3 granted too.
    w.run(20, out);
    assert!(w.voters[&3].durable().highest > held);
    assert_eq!(w.holders().len(), 1);
}

/// A voter answers 20's new attempt that it keeps an epoch for 20, which
/// 20 let go already: it missed the release, or took a handover of that
/// epoch after the release came. 20 releases it there once more, and asks
/// anew: otherwise that voter would give nobody else the hold.
#[test]
fn a_candidate_releases_again_its_own_epoch_a_voter_kept() {
    let mut w = World::new(&[(20, 1)]);
    w.rounds(3);
    let (_, held) = w.holders()[0];
    let out = w.cands.get_mut(&20).unwrap().release();
    w.run(20, out);
    let c = w.cands.get_mut(&20).unwrap();
    c.set_wish(Wish::Hold);
    let Some(Output::Request(_, HoldRequest::PreVote { round, .. })) = c.resume().first().cloned()
    else {
        panic!("20 asks");
    };
    let answer = |refusal| HoldReply::PreVote {
        round,
        refusal,
        highest: held,
    };
    assert!(c.handle(1, sign(1, 20, answer(None))).is_empty());
    let kept = Some(Refusal::Held { holder: 20 });
    let out = c.handle(3, sign(3, 20, answer(kept)));
    assert!(
        out.iter().any(|o| matches!(
            o,
            Output::Request(3, HoldRequest::Release { token, .. }) if *token == held
        )),
        "{out:?}"
    );
}

/// A voter that missed 20's release names 20 to 30 as holder. 30 ranks
/// after 20, which asks for the hold again: 20 releases that epoch there
/// once more all the same, as that voter would otherwise give nobody the
/// hold.
#[test]
fn a_waiting_candidate_releases_again_its_epoch_named_to_a_later_one() {
    let mut w = World::new(&[(20, 1)]);
    w.rounds(3);
    let (_, held) = w.holders()[0];
    w.down.insert(3);
    let out = w.cands.get_mut(&20).unwrap().release();
    w.run(20, out);
    w.down.clear();
    let c = w.cands.get_mut(&20).unwrap();
    c.set_wish(Wish::Hold);
    assert!(!c.resume().is_empty());
    let back = PeerMessage::Back {
        rank: 2,
        version: 0,
        incarnation: 1,
        token: held,
        claims: true,
    };
    let out = c.handle_peer(30, back);
    assert!(
        out.iter().any(|o| matches!(
            o,
            Output::Request(3, HoldRequest::Release { token, .. }) if *token == held
        )),
        "{out:?}"
    );
}

/// 20 releases, and a quorum takes the release before its request to voter
/// 3 is lost with its link: voter 3 keeps the epoch for 20. When the voter
/// is back, 20 sends it the release again, as any request lost with its
/// link. Otherwise voter 3 would give nobody else the hold, unless a
/// waiter there claimed it from 20 after that, which one that claimed
/// before does not do again.
#[test]
fn a_release_lost_after_its_quorum_goes_again_when_the_voter_is_back() {
    let mut w = World::new(&[(20, 1)]);
    w.rounds(3);
    let (_, held) = w.holders()[0];
    w.down.insert(3);
    let out = w.cands.get_mut(&20).unwrap().release();
    let round = out
        .iter()
        .find_map(|o| match o {
            Output::Request(3, HoldRequest::Release { round, .. }) => Some(*round),
            _ => None,
        })
        .expect("a release to voter 3");
    w.run(20, out);
    w.down.clear();
    assert_eq!(w.voters[&3].holding(), Some(lifetime(20)));
    let c = w.cands.get_mut(&20).unwrap();
    assert!(c.is_idle(), "a quorum took the release");
    assert!(c.unreachable(3, round).is_empty());
    let out = c.voter_back(3);
    assert!(
        out.iter().any(|o| matches!(
            o,
            Output::Request(3, HoldRequest::Release { token, .. }) if *token == held
        )),
        "{out:?}"
    );
    w.run(20, out);
    assert_eq!(w.voters[&3].holding(), None);
    assert!(
        w.cands.get_mut(&20).unwrap().voter_back(3).is_empty(),
        "once"
    );
}

/// As [`a_release_lost_after_its_quorum_goes_again_when_the_voter_is_back`],
/// but 20 asks for the hold again before it hears that the release found
/// no way: the release goes again all the same.
#[test]
fn a_release_lost_while_the_member_asks_again_goes_again() {
    let mut w = World::new(&[(20, 1)]);
    w.rounds(3);
    let (_, held) = w.holders()[0];
    w.down.insert(3);
    let out = w.cands.get_mut(&20).unwrap().release();
    let round = out
        .iter()
        .find_map(|o| match o {
            Output::Request(3, HoldRequest::Release { round, .. }) => Some(*round),
            _ => None,
        })
        .expect("a release to voter 3");
    w.run(20, out);
    w.down.clear();
    let c = w.cands.get_mut(&20).unwrap();
    c.set_wish(Wish::Hold);
    assert!(!c.resume().is_empty(), "20 asks again");
    assert!(c.unreachable(3, round).is_empty());
    let out = c.voter_back(3);
    assert!(
        out.iter().any(|o| matches!(
            o,
            Output::Request(3, HoldRequest::Release { token, .. }) if *token == held
        )),
        "{out:?}"
    );
}
