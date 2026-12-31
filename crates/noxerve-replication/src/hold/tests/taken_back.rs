//! A yes that a voter takes back, as it named a member and then came to hold
//! for another, and tells the member so once, whatever its rank.

use super::waits::{ask, held};
use super::*;

/// A voter names 20, which counts the voter's yes, and then grants the
/// hold to 10. It tells 20 so once, by a `held` answer naming 10, and 20
/// counts that yes no more. Counting it, 20 would ask for a grant that
/// cannot win while 10 holds.
#[test]
fn a_member_named_hears_once_that_another_came_to_hold() {
    let mut v = held(None);
    ask(&mut v, &[20]);
    v.verdict(9, Verdict::Dead);
    assert_eq!(v.due().map(|(n, _)| n), Some(20));
    v.handle(10, &grant(1, 2));
    let (told, reply) = v.due().expect("20 is told");
    assert_eq!(told, 20);
    assert!(
        matches!(
            reply,
            HoldReply::PreVote {
                refusal: Some(Refusal::Held { holder: 10 }),
                ..
            }
        ),
        "{reply:?}"
    );
    assert_eq!(v.due(), None, "once");
}

/// A free voter names 30, and then names 15, which ranks before it, in
/// its place. Then it grants the hold to 10, which ranks before both. 15,
/// the best-ranked waiter, hears of the holder as ever, and so does 30,
/// although it ranks after the holder and is not the best-ranked waiter,
/// as the yes it had counts no more.
#[test]
fn a_member_named_hears_that_another_came_to_hold_whatever_its_rank() {
    let mut v = held(None);
    v.verdict(9, Verdict::Dead);
    ask(&mut v, &[30]);
    assert_eq!(v.named(), Some(30));
    let yes = |r: &HoldReply| matches!(r, HoldReply::PreVote { refusal: None, .. });
    assert!(yes(&ask(&mut v, &[15])[0]));
    assert_eq!(v.named(), Some(15));
    assert_eq!(v.due(), None, "30 waits again, and hears nothing yet");
    v.handle(10, &grant(1, 2));
    let mut told = Vec::new();
    while let Some((to, reply)) = v.due() {
        told.push((to, refusal(&reply)));
    }
    let held = || Some(Refusal::Held { holder: 10 });
    assert_eq!(told, [(15, held()), (30, held())], "each once");
}

/// A voter that said yes to a waiting member's pre-vote, and then names
/// another holder to it, came to hold for that one since. Its yes counts
/// no more, and with one other yes the member does not ask for a grant
/// that cannot win.
#[test]
fn a_yes_that_a_voter_takes_back_counts_no_more() {
    let mut c = HoldCandidate::new(10, 2, config(), 0);
    let told = PeerMessage::Back {
        rank: 1,
        version: 0,
        incarnation: 1,
        token: token(1),
        claims: true,
    };
    let out = c.handle_peer(11, told);
    let round = match requests(out).get(&1) {
        Some(HoldRequest::PreVote { round, .. }) => *round,
        other => panic!("the member asks, not {other:?}"),
    };
    let answer = |refusal, epoch| HoldReply::PreVote {
        round,
        refusal,
        highest: token(epoch),
    };
    let held = || Some(Refusal::Held { holder: 11 });
    c.handle(1, sign(1, 10, answer(None, 1)));
    c.handle(2, sign(2, 10, answer(held(), 1)));
    // Voter 1 granted epoch 2 to another member since its yes.
    c.handle(1, sign(1, 10, answer(held(), 2)));
    let out = c.handle(3, sign(3, 10, answer(None, 1)));
    assert!(
        !(out.iter()).any(|o| matches!(o, Output::Request(_, HoldRequest::Grant { .. }))),
        "no grant on one yes in {out:?}"
    );
    let waits = c.waits_at().map(|(_, w)| w.clone()).unwrap_or_default();
    assert!(
        waits.contains(&1) && waits.contains(&2),
        "waits at {waits:?}"
    );
}

/// A voter that refused because another member held, and said yes once
/// that member released, may have its refusal come after the yes. It then
/// names this member and would answer it no more. A `held` answer of no
/// newer epoch than the yes voids it all the same, as a holder taken for
/// dead and alive again keeps its epoch, and the voter is asked once more.
#[test]
fn a_held_answer_of_no_newer_epoch_than_a_yes_asks_that_voter_again() {
    let mut c = HoldCandidate::new(10, 2, config(), 0);
    let told = PeerMessage::Back {
        rank: 1,
        version: 0,
        incarnation: 1,
        token: token(1),
        claims: true,
    };
    let out = c.handle_peer(11, told);
    let round = match requests(out).get(&1) {
        Some(HoldRequest::PreVote { round, .. }) => *round,
        other => panic!("the member asks, not {other:?}"),
    };
    let answer = |refusal| HoldReply::PreVote {
        round,
        refusal,
        highest: token(1),
    };
    let held = Some(Refusal::Held { holder: 11 });
    c.handle(1, sign(1, 10, answer(None)));
    let out = c.handle(1, sign(1, 10, answer(held)));
    assert!(
        matches!(requests(out).get(&1), Some(HoldRequest::PreVote { round: r, .. }) if *r == round),
        "voter 1 is asked again"
    );
    let out = c.handle(3, sign(3, 10, answer(None)));
    assert!(
        !(out.iter()).any(|o| matches!(o, Output::Request(_, HoldRequest::Grant { .. }))),
        "no grant on one yes in {out:?}"
    );
    let out = c.handle(1, sign(1, 10, answer(None)));
    assert!(
        (out.iter()).any(|o| matches!(o, Output::Request(_, HoldRequest::Grant { .. }))),
        "a grant on two yes answers in {out:?}"
    );
}

/// 10 asks, on the claim of 20, with 30 a third member. Voter 1 says yes,
/// then names 10 itself as holder, of the same epoch, by a handover whose
/// take-over has not come. That takes back no yes, and 10 asks voter 1
/// nothing again, as it would after a yes taken back; with voter 2's yes
/// 10 asks for a grant.
#[test]
fn a_voter_that_comes_to_hold_for_the_member_itself_keeps_its_yes() {
    let mut c = HoldCandidate::new(10, 2, config(), 0);
    let round = ask_on_a_claim(&mut c, 20);
    let answer = |refusal, epoch| HoldReply::PreVote {
        round,
        refusal,
        highest: token(epoch),
    };
    c.handle(
        3,
        sign(3, 10, answer(Some(Refusal::Held { holder: 30 }), 1)),
    );
    c.handle(1, sign(1, 10, answer(None, 1)));
    let out = c.handle(
        1,
        sign(1, 10, answer(Some(Refusal::Held { holder: 10 }), 1)),
    );
    assert!(
        !(out.iter()).any(|o| matches!(o, Output::Request(1, HoldRequest::PreVote { .. }))),
        "voter 1 is asked nothing again in {out:?}"
    );
    let out = c.handle(2, sign(2, 10, answer(None, 1)));
    assert!(
        (out.iter()).any(|o| matches!(o, Output::Request(_, HoldRequest::Grant { .. }))),
        "a grant on two yes answers in {out:?}"
    );
}

/// 10, the best-ranked, asks on the claim of 20; voter 2 names 20 as
/// holder, voter 1 says yes. Voter 1 then comes to hold for 30, and only
/// it names 30. Its yes counts no more, and 30 hears that 10 is back, as
/// from any voter that names it. Else 30 would hold on, and 10 would wait
/// at voter 1 for a release that nobody asks of 30.
#[test]
fn a_holder_named_only_by_a_voter_that_said_yes_hears_that_the_member_is_back() {
    let mut c = HoldCandidate::new(10, 2, config(), 0);
    let round = ask_on_a_claim(&mut c, 20);
    let answer = |refusal, epoch| HoldReply::PreVote {
        round,
        refusal,
        highest: token(epoch),
    };
    c.handle(
        2,
        sign(2, 10, answer(Some(Refusal::Held { holder: 20 }), 1)),
    );
    c.handle(1, sign(1, 10, answer(None, 1)));
    let out = c.handle(
        1,
        sign(1, 10, answer(Some(Refusal::Held { holder: 30 }), 2)),
    );
    assert!(
        (out.iter()).any(|o| matches!(o, Output::Peer(30, PeerMessage::Back { .. }))),
        "30 hears that 10 is back in {out:?}"
    );
    let waits = c.waits_at().map(|(_, w)| w.clone()).unwrap_or_default();
    assert!(
        waits.contains(&1) && waits.contains(&2),
        "waits at {waits:?}"
    );
}

/// Voter 1 said yes, then came to hold for 20 at a newer epoch and said
/// so; the link brings the `held` answer first. The yes, of an older epoch
/// than that answer, left the voter before it and counts for nothing, as
/// every such answer does.
#[test]
fn a_yes_older_than_a_held_answer_heard_already_counts_for_nothing() {
    let mut c = HoldCandidate::new(10, 2, config(), 0);
    let round = ask_on_a_claim(&mut c, 30);
    let answer = |refusal, epoch| HoldReply::PreVote {
        round,
        refusal,
        highest: token(epoch),
    };
    c.handle(
        1,
        sign(1, 10, answer(Some(Refusal::Held { holder: 20 }), 2)),
    );
    c.handle(1, sign(1, 10, answer(None, 1)));
    let out = c.handle(3, sign(3, 10, answer(None, 2)));
    assert!(
        !(out.iter()).any(|o| matches!(o, Output::Request(_, HoldRequest::Grant { .. }))),
        "no grant on one yes in {out:?}"
    );
    let waits = c.waits_at().map(|(_, w)| w.clone()).unwrap_or_default();
    assert!(waits.contains(&1), "waits at {waits:?}");
}

/// Voter 1 says yes at epoch 2, then names 30 as holder at epoch 3. A
/// `held` answer naming 20 at epoch 2 comes last: it left the voter
/// before the one naming 30, and counts for nothing. Taken in, it would
/// move the voter's naming back to 20, tell 20 that 10 is back, and take
/// 30 for having let go while it still holds.
#[test]
fn a_held_answer_older_than_one_heard_already_counts_for_nothing() {
    let mut c = HoldCandidate::new(10, 2, config(), 0);
    let round = ask_on_a_claim(&mut c, 40);
    let answer = |refusal, epoch| HoldReply::PreVote {
        round,
        refusal,
        highest: token(epoch),
    };
    c.handle(1, sign(1, 10, answer(None, 2)));
    c.handle(
        1,
        sign(1, 10, answer(Some(Refusal::Held { holder: 30 }), 3)),
    );
    let out = c.handle(
        1,
        sign(1, 10, answer(Some(Refusal::Held { holder: 20 }), 2)),
    );
    assert!(out.is_empty(), "a stale answer says nothing, not {out:?}");
    let waits = c.waits_at().map(|(_, w)| w.clone()).unwrap_or_default();
    assert!(waits.contains(&1), "waits at {waits:?}");
    // Voter 2 names 30 at the same epoch. 30 heard that 10 is back
    // already, and is told nothing more, as no voter saw it let go.
    let out = c.handle(
        2,
        sign(2, 10, answer(Some(Refusal::Held { holder: 30 }), 3)),
    );
    assert!(
        !(out.iter()).any(|o| matches!(o, Output::Peer(20 | 30, _))),
        "neither 20 nor 30 hears more in {out:?}"
    );
}

/// Voter 1 names 30 at epoch 3, then loses its state, and recovers
/// without epoch 3, which no quorum kept. Its next answer, from its new
/// incarnation, names 20 at epoch 2: older by its epoch, newer by its
/// incarnation. What a voter keeps grows only within one incarnation, so
/// the answer counts, and 20 hears that 10 is back.
#[test]
fn an_answer_from_a_voter_that_lost_its_state_is_not_stale() {
    let mut c = HoldCandidate::new(10, 2, config(), 0);
    let round = ask_on_a_claim(&mut c, 40);
    let answer = |refusal, epoch| HoldReply::PreVote {
        round,
        refusal,
        highest: token(epoch),
    };
    c.lifetime_of(1, 1, &[]);
    c.handle(
        1,
        sign(1, 10, answer(Some(Refusal::Held { holder: 30 }), 3)),
    );
    c.lifetime_of(1, 2, &[]);
    let out = c.handle(
        1,
        sign(1, 10, answer(Some(Refusal::Held { holder: 20 }), 2)),
    );
    assert!(
        (out.iter()).any(|o| matches!(o, Output::Peer(20, _))),
        "20 hears that 10 is back in {out:?}"
    );
}

/// Starts an attempt of `c` on the claim of `claimer`, with an older epoch,
/// and returns the round of its pre-vote.
fn ask_on_a_claim(c: &mut HoldCandidate, claimer: WorkerId) -> RoundId {
    let told = PeerMessage::Back {
        rank: 1,
        version: 0,
        incarnation: 1,
        token: token(1),
        claims: true,
    };
    let out = c.handle_peer(claimer, told);
    match requests(out).get(&1) {
        Some(HoldRequest::PreVote { round, .. }) => *round,
        other => panic!("the member asks, not {other:?}"),
    }
}
