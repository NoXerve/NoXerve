//! A member that lets go of the hold, or of a claim, tells those that
//! wait on it.

use super::*;

/// The take-overs without a certificate that `out` sends, by member and
/// epoch: each tells a member that no handover of that epoch comes.
fn no_handovers(out: &[Output]) -> Vec<(WorkerId, Stamp)> {
    (out.iter())
        .filter_map(|o| match o {
            Output::Peer(
                w,
                PeerMessage::TakeOver {
                    token,
                    certificate: None,
                    back: true,
                    ..
                },
            ) => Some((*w, *token)),
            _ => None,
        })
        .collect()
}

/// The voters that `out` asks to release `token`.
fn releases(out: &[Output], token: Stamp) -> Vec<WorkerId> {
    (out.iter())
        .filter_map(|o| match o {
            Output::Request(v, HoldRequest::Release { token: t, .. }) if *t == token => Some(*v),
            _ => None,
        })
        .collect()
}

/// A `back` from a member of rank `rank` that claims the hold, saying
/// that a voter keeps `token` for the member it goes to.
fn claim(rank: u32, token: Stamp) -> PeerMessage {
    PeerMessage::Back {
        rank,
        version: 0,
        incarnation: 1,
        token,
        claims: true,
    }
}

/// 10 holds epoch 1, and 30, ranking after it, claims the hold: 30 may
/// keep the next epoch at a voter for the handover it waits for. 10 lets
/// go without a successor, and tells 30 that no handover comes.
#[test]
fn a_holder_that_lets_go_tells_each_member_whose_claim_it_kept() {
    let mut w = holder();
    let c = w.cands.get_mut(&10).unwrap();
    assert!(c.handle_peer(30, claim(2, token(1))).is_empty());
    let out = c.release();
    assert_eq!(no_handovers(&out), [(30, token(1))], "{out:?}");
}

/// A member that holds nothing and wants nothing hears a claim: it keeps
/// none, and tells the claimant that no handover comes.
#[test]
fn a_member_that_wants_nothing_answers_a_claim() {
    let mut c = HoldCandidate::new(10, 1, config(), 0);
    c.set_wish(Wish::Nothing);
    let out = c.handle_peer(30, claim(2, token(2)));
    assert_eq!(no_handovers(&out), [(30, token(2))], "{out:?}");
}

/// 30 asks, and 40, ranking after it, claims the hold from it, as voters
/// keep an epoch for 30. Then 30's program gives up asking: it tells 40
/// that no handover comes.
#[test]
fn a_member_that_gives_up_asking_tells_the_members_whose_claims_it_heard() {
    let mut c = HoldCandidate::new(30, 1, config(), 2);
    assert!(!c.resume().is_empty());
    c.handle_peer(40, claim(3, token(1)));
    c.set_wish(Wish::Nothing);
    let out = c.abandon();
    assert_eq!(no_handovers(&out).len(), 1, "{out:?}");
    assert_eq!(no_handovers(&out)[0].0, 40);
}

/// 10 lets go of epoch 1; the release finds no way to voter 1, and 2 and
/// 3 take it. Once voter 1 is back, the release goes to it again: the
/// waiters there never heard that 10 holds, and nobody else would tell
/// it.
#[test]
fn a_release_lost_during_its_round_goes_again_once_the_voter_is_back() {
    let mut w = holder();
    w.down.insert(1);
    let out = w.cands.get_mut(&10).unwrap().release();
    w.run(10, out);
    assert!(w.cands[&10].is_idle(), "a quorum took the release");
    w.down.clear();
    let out = w.cands.get_mut(&10).unwrap().voter_back(1);
    assert_eq!(releases(&out, token(1)), [1], "{out:?}");
}

/// 30 asks; voter 1 grants it, voters 2 and 3 refuse naming `holder` as
/// holder, and 30 keeps the epoch it asked for at voter 1, for the
/// handover it claims from `holder`. The epoch kept.
fn keeps_for(c: &mut HoldCandidate, holder: WorkerId) -> Stamp {
    let pre_votes = c.resume();
    let Some(Output::Request(_, HoldRequest::PreVote { round, .. })) = pre_votes.first().cloned()
    else {
        panic!("{pre_votes:?}");
    };
    let yes = HoldReply::PreVote {
        round,
        refusal: None,
        highest: token(1),
    };
    let mut out = c.handle(1, sign(1, 30, yes));
    out.extend(c.handle(2, sign(2, 30, yes)));
    let Some(Output::Request(
        _,
        HoldRequest::Grant {
            round, token: t, ..
        },
    )) = out.last().cloned()
    else {
        panic!("{out:?}");
    };
    let held = HoldReply::Refused {
        round,
        refusal: Refusal::Held { holder },
        highest: token(1),
    };
    let granted = HoldReply::Granted {
        round,
        token: t,
        holder: lifetime(30),
    };
    c.handle(1, sign(1, 30, granted));
    c.handle(2, sign(2, 30, held));
    let out = c.handle(3, sign(3, 30, held));
    assert!(releases(&out, t).is_empty(), "kept: {out:?}");
    t
}

/// 30 keeps an epoch for 20's handover, and 20 claims the hold from it:
/// 20 holds nothing to hand over, whatever the ranks in 30's view. 30
/// releases the epoch, and the voters that keep it grant whom their
/// order puts first.
#[test]
fn an_epoch_kept_for_a_member_that_claims_the_hold_itself_is_released() {
    let mut c = HoldCandidate::new(30, 1, config(), 1);
    let kept = keeps_for(&mut c, 20);
    let out = c.handle_peer(20, claim(2, kept));
    assert!(!releases(&out, kept).is_empty(), "{out:?}");
}

/// 30 keeps an epoch for 10's handover and asks again; 20, ranking after
/// it in its view, claims that epoch, and a voter where 30's pre-vote
/// waits names 20 in its place: the voters' order puts 20 first, and 30
/// makes way for it, releasing the epoch.
#[test]
fn a_claimant_that_a_voter_names_first_is_made_way_for() {
    let mut c = HoldCandidate::new(30, 1, config(), 1);
    let kept = keeps_for(&mut c, 10);
    let Some(round) = c.waits_at().map(|(r, _)| r).or_else(|| {
        let out = c.resume();
        out.iter().find_map(|o| match o {
            Output::Request(_, HoldRequest::PreVote { round, .. }) => Some(*round),
            _ => None,
        })
    }) else {
        panic!("30 asks again");
    };
    c.handle_peer(20, claim(3, kept));
    let named = HoldReply::PreVote {
        round,
        refusal: Some(Refusal::Named { holder: 20 }),
        highest: kept,
    };
    let out = c.handle(1, sign(1, 30, named));
    assert!(!releases(&out, kept).is_empty(), "{out:?}");
}

/// 20's pre-vote reached voter 1, which said yes and so names 20; then
/// the link that took it closes. The voter drops that pre-vote once it
/// learns of the close, so 20 sends it again over the next link, though
/// the voter answered it, and counts that yes no more: its answer to the
/// copy counts, and should the copy find no way, the voter is out of the
/// round.
#[test]
fn a_pre_vote_lost_with_its_link_goes_again() {
    let mut c = HoldCandidate::new(20, 1, config(), 1);
    let pre_votes = c.resume();
    let Some(Output::Request(_, HoldRequest::PreVote { round, .. })) = pre_votes.first().cloned()
    else {
        panic!("{pre_votes:?}");
    };
    let yes = HoldReply::PreVote {
        round,
        refusal: None,
        highest: token(1),
    };
    c.handle(1, sign(1, 20, yes));
    let out = c.link_closed(1);
    assert!(
        out.iter().any(|o| matches!(o,
            Output::Request(1, HoldRequest::PreVote { round: r, .. }) if *r == round)),
        "{out:?}"
    );
    let grants = |out: &[Output]| {
        (out.iter())
            .filter(|o| matches!(o, Output::Request(_, HoldRequest::Grant { .. })))
            .count()
    };
    let out = c.handle(2, sign(2, 20, yes));
    assert_eq!(grants(&out), 0, "one yes counts: {out:?}");
    let out = c.handle(1, sign(1, 20, yes));
    assert_eq!(grants(&out), 3, "the copy's answer counts: {out:?}");
}

/// 20 makes way at voter 1, which refused its grant `named`, and keeps
/// the epoch it asked for, as it claims the hold from 10. 10 lets go and
/// tells it that no handover comes, by a take-over of its own epoch
/// without a certificate: no voter voted to hand an epoch to 20, so its
/// release of the kept epoch goes past voter 1, where its pre-vote waits.
#[test]
fn a_word_that_no_handover_comes_hands_no_epoch() {
    let mut c = HoldCandidate::new(20, 1, config(), 1);
    let pre_votes = c.resume();
    let Some(Output::Request(_, HoldRequest::PreVote { round: asked, .. })) =
        pre_votes.first().cloned()
    else {
        panic!("{pre_votes:?}");
    };
    let yes = HoldReply::PreVote {
        round: asked,
        refusal: None,
        highest: token(0),
    };
    let mut out = c.handle(1, sign(1, 20, yes));
    out.extend(c.handle(2, sign(2, 20, yes)));
    let Some(Output::Request(
        _,
        HoldRequest::Grant {
            round, token: t, ..
        },
    )) = out.last().cloned()
    else {
        panic!("{out:?}");
    };
    let named = HoldReply::Refused {
        round,
        refusal: Refusal::Named { holder: 10 },
        highest: token(0),
    };
    let held = HoldReply::Refused {
        round,
        refusal: Refusal::Held { holder: 10 },
        highest: token(1),
    };
    c.handle(1, sign(1, 20, named));
    let out = c.handle(2, sign(2, 20, held));
    assert!(releases(&out, t).is_empty(), "the epoch is kept: {out:?}");
    assert_eq!(c.made_way_at(), &BTreeSet::from([1]));
    let word = PeerMessage::TakeOver {
        token: token(1),
        certificate: None,
        version: 0,
        back: true,
    };
    let out = c.handle_peer(10, word);
    assert_eq!(releases(&out, t), [2, 3], "not at 1: {out:?}");
}
