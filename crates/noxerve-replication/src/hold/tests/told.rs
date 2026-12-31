//! What a voter tells its waiters of a holder, and a naming that refuses
//! grants to members ranking after the one named.

use super::waits::{ask, held, pre_vote};
use super::*;

/// From the run of the waits model, voters 4 and 5 dead, that stalled:
/// 10 and 20 wait at a voter, and 30, which ranks after both, comes to
/// hold there, here by a handover. 10's claim may find no way to 30, as
/// it found none there; 20's does. Every waiter that ranks before 30
/// hears that 30 holds here, so 20 claims the hold from 30, and 30 makes
/// way.
#[test]
fn each_waiter_that_ranks_before_a_new_holder_hears_of_it() {
    let mut v = held(None);
    ask(&mut v, &[10, 20]);
    let handover = HoldRequest::Release {
        round: r(2),
        token: token(1),
        successor: Some(lifetime(30)),
        version: 0,
        waits: false,
    };
    let reply = v.handle(9, &handover);
    assert!(matches!(reply, HoldReply::Granted { .. }), "{reply:?}");
    assert_eq!(v.holding().map(|h| h.worker), Some(30));
    let mut told = Vec::new();
    while let Some((to, reply)) = v.due() {
        assert!(
            matches!(
                reply,
                HoldReply::PreVote {
                    refusal: Some(Refusal::Held { holder: 30 }),
                    ..
                }
            ),
            "{reply:?}"
        );
        told.push(to);
    }
    assert_eq!(told, [10, 20], "each once, the best-ranked first");
}

/// A voter that names 10 grants only 10: 20, which counted the yes it had
/// there before 10 was named, is refused naming 10, and its pre-vote
/// waits, for the voter's next word.
#[test]
fn a_voter_that_names_a_member_grants_only_that_one() {
    let mut v = held(None);
    ask(&mut v, &[20]);
    v.verdict(9, Verdict::Dead);
    assert_eq!(v.due().map(|(w, _)| w), Some(20), "20 named");
    ask(&mut v, &[10]);
    assert_eq!(v.named(), Some(10), "10 ranks before it");
    let reply = v.handle(20, &grant(2, 2));
    assert_eq!(refusal(&reply), Some(Refusal::Named { holder: 10 }));
    assert_eq!(v.holding(), None);
    assert_eq!(v.kept_round(20), Some(r(1)), "20 waits");
    // 20 releases the epoch it asked for: the voter keeps nothing for it,
    // and stores nothing, so that 10's grant of the same epoch goes on.
    let release = HoldRequest::Release {
        round: r(4),
        token: token(2),
        successor: None,
        version: 0,
        waits: false,
    };
    let reply = v.handle(20, &release);
    assert!(matches!(reply, HoldReply::Released { .. }), "{reply:?}");
    assert_eq!(v.durable().highest, token(1), "nothing stored");
    // A better-ranked member's grant is no lost yes: 10 is granted.
    let reply = v.handle(10, &grant(3, 2));
    assert!(matches!(reply, HoldReply::Granted { .. }), "{reply:?}");
}

/// A voter that names 10 takes no confirm of 20 as a grant, as it takes
/// no grant of 20: here a confirm of the epoch 20 held elsewhere comes
/// late, over a link that closed, after 20 released that epoch here, which
/// the voter took without storing it. Granted, 20 would hold that epoch
/// here again after it let it go.
#[test]
fn a_voter_that_names_a_member_takes_no_confirm_of_another_as_a_grant() {
    let mut v = held(None);
    ask(&mut v, &[20]);
    v.verdict(9, Verdict::Dead);
    assert_eq!(v.due().map(|(w, _)| w), Some(20), "20 named");
    ask(&mut v, &[10]);
    assert_eq!(v.named(), Some(10), "10 ranks before it");
    let release = HoldRequest::Release {
        round: r(4),
        token: token(2),
        successor: None,
        version: 0,
        waits: false,
    };
    let reply = v.handle(20, &release);
    assert!(matches!(reply, HoldReply::Released { .. }), "{reply:?}");
    let confirm = HoldRequest::Confirm {
        round: r(3),
        token: token(2),
        version: 0,
        certificate: None,
    };
    let reply = v.handle(20, &confirm);
    assert_eq!(refusal(&reply), Some(Refusal::Named { holder: 10 }));
    assert_eq!(v.holding(), None);
}

/// 20 counted the yeses of voters 1 and 2, but they named 10, which
/// ranks before it, meanwhile: they refuse its grant naming 10. 20 makes
/// way: it releases its epoch only where it may be stored, its pre-votes
/// stay at 1 and 2, and it asks again neither at once nor at the
/// heartbeat, only once voter 1 says more of its pre-vote.
#[test]
fn a_candidate_refused_by_a_better_naming_asks_again_only_once_the_voter_says_more() {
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
    let Some(Output::Request(_, HoldRequest::Grant { round, .. })) = out.last().cloned() else {
        panic!("{out:?}");
    };
    let named = HoldReply::Refused {
        round,
        refusal: Refusal::Named { holder: 10 },
        highest: token(0),
    };
    let mut out = c.handle(1, sign(1, 20, named));
    out.extend(c.handle(2, sign(2, 20, named)));
    // It releases the epoch it asked for at 3, which may have granted it,
    // and not at 1 and 2, which stored nothing: a release stored there
    // would void a grant of the same epoch to 10. The two make a quorum
    // that keeps nothing for it, so the release is over.
    let released: Vec<WorkerId> = (out.iter())
        .filter_map(|o| match o {
            Output::Request(v, HoldRequest::Release { .. }) => Some(*v),
            _ => None,
        })
        .collect();
    assert_eq!(released, [3], "{out:?}");
    assert!(
        !out.iter().any(|o| matches!(o, Output::Withdraw(1 | 2, _))),
        "its pre-votes stay at 1 and 2: {out:?}"
    );
    assert!(c.is_idle());
    let asks = |out: &[Output]| {
        out.iter()
            .any(|o| matches!(o, Output::Request(_, HoldRequest::PreVote { .. })))
    };
    assert!(!asks(&out), "no attempt at once: {out:?}");
    assert_eq!(c.made_way_at(), &BTreeSet::from([1, 2]));
    assert!(!asks(&c.heartbeat()), "nor at the heartbeat");
    let held = HoldReply::PreVote {
        round: asked,
        refusal: Some(Refusal::Held { holder: 10 }),
        highest: token(1),
    };
    let out = c.handle(1, sign(1, 20, held));
    assert!(asks(&out), "voter 1 said more: {out:?}");
    assert!(c.made_way_at().is_empty());
}

/// 20 counted the yeses of voters 1 and 2. Then 1 names 10, which ranks
/// before it, and refuses its grant naming 10, and 2 refuses it as 10
/// holds there. 20 makes way at 1, and keeps the epoch it asked for, as
/// it claims the hold from 10. Told that 10 ranks before it, it releases
/// that epoch, but not at 1: there its pre-vote waits for 1's next word,
/// which a release would end for good, and 20 would never ask again.
#[test]
fn a_kept_epoch_is_released_past_the_voters_where_its_member_made_way() {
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
    let Some(Output::Request(_, HoldRequest::Grant { round, .. })) = out.last().cloned() else {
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
    let mut out = c.handle(1, sign(1, 20, named));
    out.extend(c.handle(2, sign(2, 20, held)));
    let releases = |out: &[Output]| -> Vec<WorkerId> {
        (out.iter())
            .filter_map(|o| match o {
                Output::Request(v, HoldRequest::Release { .. }) => Some(*v),
                _ => None,
            })
            .collect()
    };
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Peer(10, PeerMessage::Back { claims: true, .. }))),
        "it claims the hold from 10: {out:?}"
    );
    assert!(releases(&out).is_empty(), "the epoch is kept: {out:?}");
    assert_eq!(c.made_way_at(), &BTreeSet::from([1]));
    let out = c.release_kept();
    assert_eq!(releases(&out), [2, 3], "not at 1: {out:?}");
    let release = (out.iter())
        .find_map(|o| match o {
            Output::Request(_, HoldRequest::Release { round, .. }) => Some(*round),
            _ => None,
        })
        .expect("a release");
    let superseded = HoldReply::Refused {
        round: release,
        refusal: Refusal::Superseded,
        highest: token(1),
    };
    let out = c.handle(2, sign(2, 20, superseded));
    let asks = |out: &[Output]| {
        out.iter()
            .any(|o| matches!(o, Output::Request(_, HoldRequest::PreVote { .. })))
    };
    assert!(c.is_idle(), "1 and 2 keep nothing for it: {out:?}");
    assert!(!asks(&out), "it waits for 1's word: {out:?}");
    let free = HoldReply::PreVote {
        round,
        refusal: None,
        highest: token(1),
    };
    let out = c.handle(1, sign(1, 20, free));
    assert!(asks(&out), "voter 1 said more: {out:?}");
}

/// 20 asks with yes from voters 1 and 2; 10, which ranks before it, comes
/// to wait at 1 and 3, which name 10. 20's grant is taken at 2 and refused
/// `named` at 1 and 3: it makes way there, where its pre-vote waits for its
/// turn, and releases its epoch at 2. Before that release comes, 10 asks
/// at 2, which names 20 as holder, and 10 tells 20 that it claims the
/// hold. 20 releases that epoch again, as it does not hold: past 1 and 3,
/// as any release of an epoch that they refused it. Taken there, it would
/// end the pre-votes that wait there, and once 10 held and let go, 20
/// would wait for ever.
#[test]
fn a_back_from_a_better_member_releases_past_the_voters_where_it_made_way() {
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
    let granted = HoldReply::Granted {
        round,
        token: t,
        holder: lifetime(20),
    };
    let mut out = c.handle(1, sign(1, 20, named));
    out.extend(c.handle(2, sign(2, 20, granted)));
    out.extend(c.handle(3, sign(3, 20, named)));
    let releases = |out: &[Output]| -> Vec<WorkerId> {
        (out.iter())
            .filter_map(|o| match o {
                Output::Request(v, HoldRequest::Release { .. }) => Some(*v),
                _ => None,
            })
            .collect()
    };
    assert_eq!(releases(&out), [2], "{out:?}");
    assert_eq!(c.made_way_at(), &BTreeSet::from([1, 3]));
    assert!(c.is_idle(), "{out:?}");
    let back = PeerMessage::Back {
        rank: 0,
        version: 0,
        incarnation: 1,
        token: t,
        claims: true,
    };
    let out = c.handle_peer(10, back);
    assert!(
        releases(&out).iter().all(|v| ![1, 3].contains(v)),
        "the pre-votes at 1 and 3 stay: {out:?}"
    );
    assert_eq!(c.made_way_at(), &BTreeSet::from([1, 3]));
    let free = HoldReply::PreVote {
        round: asked,
        refusal: None,
        highest: t,
    };
    let out = c.handle(3, sign(3, 20, free));
    assert!(
        (out.iter()).any(|o| matches!(o, Output::Request(_, HoldRequest::PreVote { .. })))
            || !c.is_idle(),
        "voter 3 said more: {out:?}"
    );
}

/// 20's grant is refused `named` at voter 1 and held by 10 at voter 2:
/// it makes way at 1, claims 10's hold, and keeps the epoch it asked for.
/// 10 hands it over with that very epoch, and voter 1 votes for the
/// handover: it now keeps that epoch for 20. 20 holds; when it lets go,
/// its release must reach voter 1, which would otherwise keep the epoch
/// for 20 and give nobody the hold.
#[test]
fn a_release_after_holding_reaches_a_voter_where_the_attempt_made_way() {
    let mut c = HoldCandidate::new(20, 1, config(), 1);
    let (round, t) = asks_for_a_grant(&mut c);
    let named = HoldReply::Refused {
        round,
        refusal: Refusal::Named { holder: 10 },
        highest: token(0),
    };
    let held = HoldReply::Refused {
        round,
        refusal: Refusal::Held { holder: 10 },
        highest: token(0),
    };
    c.handle(1, sign(1, 20, named));
    c.handle(2, sign(2, 20, held));
    assert_eq!(c.made_way_at(), &BTreeSet::from([1]));
    let take_over = PeerMessage::TakeOver {
        token: t,
        certificate: Some(handed(t, &[1, 2])),
        version: 0,
        back: true,
        failed: false,
    };
    c.handle_peer(10, take_over);
    assert_eq!(c.holding(), Some(t));
    assert_eq!(releases_of(&c.release(), t), [1, 2, 3]);
}

/// 20 asks for an epoch, which voters 2 and 3 grant and voter 1 refuses
/// `named`: 20 holds despite that refusal, and voter 1 may take 20's
/// confirm as the grant it missed. When 20 lets go, its release reaches
/// voter 1 too.
#[test]
fn a_member_that_holds_despite_a_naming_releases_at_that_voter() {
    let mut c = HoldCandidate::new(20, 1, config(), 1);
    let (round, t) = asks_for_a_grant(&mut c);
    let named = HoldReply::Refused {
        round,
        refusal: Refusal::Named { holder: 10 },
        highest: token(0),
    };
    let granted = HoldReply::Granted {
        round,
        token: t,
        holder: lifetime(20),
    };
    c.handle(1, sign(1, 20, named));
    c.handle(2, sign(2, 20, granted));
    c.handle(3, sign(3, 20, granted));
    assert_eq!(c.holding(), Some(t));
    assert_eq!(releases_of(&c.release(), t), [1, 2, 3]);
}

/// 20 makes way at voter 1 and keeps the epoch it asked for, claiming
/// 10's hold. 10 hands that epoch over, with voter 1's vote, but 20 is
/// behind 10's state version and cannot take it: it releases the epoch,
/// also at voter 1, which keeps it for 20 now.
#[test]
fn a_handover_that_a_member_cannot_take_is_released_where_it_made_way() {
    let mut c = HoldCandidate::new(20, 1, config(), 1);
    let (round, t) = asks_for_a_grant(&mut c);
    let named = HoldReply::Refused {
        round,
        refusal: Refusal::Named { holder: 10 },
        highest: token(0),
    };
    let held = HoldReply::Refused {
        round,
        refusal: Refusal::Held { holder: 10 },
        highest: token(0),
    };
    c.handle(1, sign(1, 20, named));
    c.handle(2, sign(2, 20, held));
    assert_eq!(c.made_way_at(), &BTreeSet::from([1]));
    let take_over = PeerMessage::TakeOver {
        token: t,
        certificate: Some(handed(t, &[1, 2])),
        version: 3,
        back: true,
        failed: false,
    };
    let out = c.handle_peer(10, take_over);
    assert_eq!(c.holding(), None);
    assert_eq!(releases_of(&out, t), [1, 2, 3], "{out:?}");
}

/// 20's grant is refused `named` at voter 1 and granted at voter 2; 10,
/// ranked before it, claims the hold, so 20 makes way and releases the
/// epoch it asked for, past voter 1. Then 30 hands that very epoch over to
/// 20, by the votes of voters 1 and 2: voter 1 keeps it for 20 now, so the
/// release goes to voter 1 as well, though 20 had let go of that epoch.
#[test]
fn a_handover_of_an_epoch_already_let_go_is_released_where_it_made_way() {
    let mut c = HoldCandidate::new(20, 1, config(), 1);
    let (round, t) = asks_for_a_grant(&mut c);
    let named = HoldReply::Refused {
        round,
        refusal: Refusal::Named { holder: 10 },
        highest: token(0),
    };
    let granted = HoldReply::Granted {
        round,
        token: t,
        holder: lifetime(20),
    };
    c.handle(1, sign(1, 20, named));
    c.handle(2, sign(2, 20, granted));
    let held = HoldReply::Refused {
        round,
        refusal: Refusal::Held { holder: 10 },
        highest: token(0),
    };
    c.handle(3, sign(3, 20, held));
    let claim = PeerMessage::Back {
        rank: 1,
        version: 0,
        incarnation: 1,
        token: t,
        claims: true,
    };
    let out = c.handle_peer(10, claim);
    assert_eq!(releases_of(&out, t), [2, 3], "not at 1: {out:?}");
    let Some(Output::Request(_, HoldRequest::Release { round: release, .. })) =
        out.first().cloned()
    else {
        panic!("{out:?}");
    };
    let take_over = PeerMessage::TakeOver {
        token: t,
        certificate: Some(handed(t, &[1, 2])),
        version: 0,
        back: true,
        failed: false,
    };
    assert_eq!(c.handle_peer(30, take_over), []);
    assert_eq!(c.holding(), None);
    // Voter 1 counts as one that took the first release: with voter 2's,
    // that round ends, and the epoch goes again to every voter.
    let released = HoldReply::Released { round: release };
    let out = c.handle(2, sign(2, 20, released));
    assert_eq!(releases_of(&out, t), [1, 2, 3], "{out:?}");
}

/// 30 hands epoch 2 to 20 at state version 1, by the votes of voters 1
/// and 2, and the take-over is lost. 20, behind that version, asks, and
/// voters 1 and 2 say that 20 itself holds there, so it asks for epoch 2.
/// They refuse the grant as behind, and voter 3, which took no handover,
/// refuses it naming 10, which ranks before 20. 20 makes way at voter 3,
/// and releases epoch 2 there too. Voter 3 may take the handover of that
/// epoch to 20 at any moment, and a release past it would leave it keeping
/// the epoch for 20 for good (seed 20818172706 of the bus).
#[test]
fn a_handover_that_voters_tell_is_released_where_the_member_made_way() {
    let mut voters: BTreeMap<WorkerId, HoldVoter> =
        [1, 2].into_iter().map(|v| (v, HoldVoter::new())).collect();
    let handover = HoldRequest::Release {
        round: r(2),
        token: token(1),
        successor: Some(lifetime(20)),
        version: 1,
        waits: false,
    };
    for v in voters.values_mut() {
        v.handle(30, &pre_vote(1));
        assert!(matches!(
            v.handle(30, &grant(1, 1)),
            HoldReply::Granted { .. }
        ));
        assert!(matches!(
            v.handle(30, &handover),
            HoldReply::Granted { holder, .. } if holder == lifetime(20)
        ));
    }
    let mut c = HoldCandidate::new(20, 1, config(), 1);
    let ask = |c: &mut HoldCandidate, voters: &mut BTreeMap<_, HoldVoter>, out: Vec<Output>| {
        let mut next = Vec::new();
        for o in out {
            if let Output::Request(v, request) = o
                && let Some(voter) = voters.get_mut(&v)
            {
                let reply = voter.handle(20, &request);
                next.extend(c.handle(v, sign(v, 20, reply)));
            }
        }
        next
    };
    let pre_votes = c.resume();
    let out = ask(&mut c, &mut voters, pre_votes);
    let grant = (out.iter()).find_map(|o| match o {
        Output::Request(3, HoldRequest::Grant { round, token, .. }) => Some((*round, *token)),
        _ => None,
    });
    let Some((round, t)) = grant else {
        panic!("{out:?}");
    };
    assert_eq!(t, token(2), "it asks for the epoch handed to it");
    let named = HoldReply::Refused {
        round,
        refusal: Refusal::Named { holder: 10 },
        highest: token(1),
    };
    let mut released = c.handle(3, sign(3, 20, named));
    assert_eq!(c.made_way_at(), &BTreeSet::from([3]));
    released.extend(ask(&mut c, &mut voters, out));
    assert_eq!(c.holding(), None, "{released:?}");
    assert!(releases_of(&released, t).contains(&3), "{released:?}");
}

/// Starts an attempt of `c`, which voters 1 and 2 pre-vote for: the round
/// of its grant, and the epoch it asks for.
fn asks_for_a_grant(c: &mut HoldCandidate) -> (RoundId, Stamp) {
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
    let mut out = c.handle(1, sign(1, c.id(), yes));
    out.extend(c.handle(2, sign(2, c.id(), yes)));
    let Some(Output::Request(_, HoldRequest::Grant { round, token, .. })) = out.last().cloned()
    else {
        panic!("{out:?}");
    };
    (round, token)
}

/// The voters that `out` asks to release `token`.
fn releases_of(out: &[Output], token: Stamp) -> Vec<WorkerId> {
    (out.iter())
        .filter_map(|o| match o {
            Output::Request(v, HoldRequest::Release { token: t, .. }) if *t == token => Some(*v),
            _ => None,
        })
        .collect()
}

/// A certificate of `token` handed to 20, by the votes of `voters`.
fn handed(token: Stamp, voters: &[WorkerId]) -> Certificate {
    Certificate::from_votes(
        token,
        lifetime(20),
        (voters.iter())
            .map(|&v| SignedVote::sign(&Instance::default(), 0, token, lifetime(20), 0, &Key(v))),
    )
}

/// 10 waits at a voter where 9 holds, and is told so; 9 releases, the
/// voter names 10, and 9, which ranks before it, comes to hold there again
/// under a newer epoch. 10 hears of it again: a member that holds again
/// may keep that epoch there for a handover while it waits elsewhere, and
/// only a claim makes it let go. Each holding is told once, not each
/// holder.
#[test]
fn a_waiter_hears_of_a_holder_again_under_each_epoch() {
    let mut v = held(None);
    let told = |v: &mut HoldVoter| {
        let mut told = Vec::new();
        while let Some((to, reply)) = v.due() {
            told.push((to, refusal(&reply)));
        }
        told
    };
    ask(&mut v, &[10]);
    assert_eq!(told(&mut v), [], "its own answer named 9");
    let release = HoldRequest::Release {
        round: r(2),
        token: token(1),
        successor: None,
        version: 0,
        waits: false,
    };
    v.handle(9, &release);
    assert_eq!(told(&mut v), [(10, None)], "10 is named");
    v.handle(9, &grant(3, 2));
    assert_eq!(v.holding().map(|h| h.worker), Some(9));
    assert_eq!(
        told(&mut v),
        [(10, Some(Refusal::Held { holder: 9 }))],
        "told again under epoch 2"
    );
}

/// Voter 3 refuses 20's grant naming 10, which ranks before it, but 1 and
/// 2 grant it: 20 holds, and once it lets go it asks again as any member
/// does. The refusal binds it no more.
#[test]
fn a_candidate_granted_despite_a_naming_does_not_make_way() {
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
    c.handle(3, sign(3, 20, named));
    for v in [1, 2] {
        let granted = HoldReply::Granted {
            round,
            token: t,
            holder: lifetime(20),
        };
        c.handle(v, sign(v, 20, granted));
    }
    assert_eq!(c.holding(), Some(t));
    assert!(c.made_way_at().is_empty());
}

/// Voter 1 refuses 20's grant naming 10, then answers 20's pre-vote again
/// before the grant round ends: its word changed, and 20 withdraws that
/// pre-vote. When voter 2's refusal ends the round, 20 makes way nowhere,
/// as nothing of it waits at 1, and asks again.
#[test]
fn a_candidate_makes_no_way_at_a_voter_that_spoke_again() {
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
    let Some(Output::Request(_, HoldRequest::Grant { round, .. })) = out.last().cloned() else {
        panic!("{out:?}");
    };
    let named = HoldReply::Refused {
        round,
        refusal: Refusal::Named { holder: 10 },
        highest: token(0),
    };
    c.handle(1, sign(1, 20, named));
    let out = c.handle(1, sign(1, 20, yes));
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Withdraw(1, r) if *r == asked)),
        "{out:?}"
    );
    let mut out = c.handle(2, sign(2, 20, named));
    let release = (out.iter()).find_map(|o| match o {
        Output::Request(_, HoldRequest::Release { round, .. }) => Some(*round),
        _ => None,
    });
    if let Some(release) = release {
        for v in [1, 2, 3] {
            let released = HoldReply::Released { round: release };
            out.extend(c.handle(v, sign(v, 20, released)));
        }
    }
    assert!(c.made_way_at().is_empty());
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Request(_, HoldRequest::PreVote { .. }))),
        "asks again: {out:?}"
    );
}

/// 20 holds, releases, and asks again; its release, lost on a link that
/// closed, comes again after its new pre-vote: the voter names it still.
/// That pre-vote is its own, newer than the release, which does not answer
/// it.
#[test]
fn a_holder_that_asks_again_before_its_release_comes_stays_named() {
    let mut v = HoldVoter::new();
    ask(&mut v, &[20]);
    v.handle(20, &grant(2, 1));
    assert_eq!(v.holding().map(|h| h.worker), Some(20));
    let again = pre_vote(5);
    let reply = v.vote(20, &again, false).reply;
    v.take_pre_vote(20, 0, &again, &reply);
    assert_eq!(v.named(), Some(20));
    let release = HoldRequest::Release {
        round: r(4),
        token: token(1),
        successor: None,
        version: 0,
        waits: false,
    };
    v.handle(20, &release);
    assert_eq!(v.named(), Some(20), "its pre-vote is not answered");
}

/// 30 holds at the voter, where a waiter waits. 30 asks again, and is
/// named, then makes way and releases: its release ends that attempt, and
/// the waiter is named. Left named, 30 would hold the voter from the
/// waiter, while voters that name the waiter hold it from 30. A waiter that
/// ranks after 30 is named only by this end of the naming, as no
/// better-ranked waiter displaces 30, and only when 30 releases without
/// waiting for the hold.
#[test]
fn a_release_ends_the_naming_of_an_older_pre_vote_of_its_member() {
    for (waiter, waits) in [(10, true), (10, false), (40, false)] {
        let mut v = HoldVoter::new();
        ask(&mut v, &[30]);
        v.handle(30, &grant(2, 1));
        assert_eq!(
            refusal(&v.handle(waiter, &pre_vote(1))),
            Some(Refusal::Held { holder: 30 })
        );
        while v.due().is_some() {}
        let again = pre_vote(3);
        let reply = v.vote(30, &again, false).reply;
        v.take_pre_vote(30, 0, &again, &reply);
        assert_eq!(v.named(), Some(30));
        let release = HoldRequest::Release {
            round: r(4),
            token: token(1),
            successor: None,
            version: 0,
            waits,
        };
        assert!(matches!(v.handle(30, &release), HoldReply::Released { .. }));
        assert_eq!(
            v.due().map(|(w, _)| w),
            Some(waiter),
            "{waiter}, waits: {waits}"
        );
        assert_eq!(v.named(), Some(waiter));
    }
}

/// The voter names 5 while it takes the holder 9 for dead by mistake, and
/// 7 hears `named` 5; both rank before 9. 9 is alive after all, and holds
/// there again: the naming ends, as when another member comes to hold, and
/// each waiter that ranks before 9 hears that 9 holds. Left with a naming,
/// 7 would wait on 5, which no voter grants while 9 holds.
#[test]
fn a_holder_taken_for_dead_by_mistake_holds_again_for_the_waiters() {
    let mut v = held(None);
    v.verdict(9, Verdict::Dead);
    let yes = |r: &HoldReply| matches!(r, HoldReply::PreVote { refusal: None, .. });
    assert!(yes(&ask(&mut v, &[5])[0]));
    assert_eq!(v.named(), Some(5));
    v.verdict(9, Verdict::Alive);
    assert_eq!(v.named(), None, "9 holds again");
    assert!(v.waiting().any(|w| w == 5), "5 waits again");
    v.verdict(9, Verdict::Dead);
    assert!(yes(&v.due().expect("5 is named again").1));
    let reply = ask(&mut v, &[7])[0];
    assert!(matches!(
        reply,
        HoldReply::PreVote {
            refusal: Some(Refusal::Named { holder: 5 }),
            ..
        }
    ));
    v.verdict(9, Verdict::Alive);
    let mut told = Vec::new();
    while let Some((to, reply)) = v.due() {
        told.push((to, reply));
    }
    let held = |w: WorkerId| {
        told.iter().any(|(to, r)| {
            *to == w
                && matches!(
                    r,
                    HoldReply::PreVote {
                        refusal: Some(Refusal::Held { holder: 9 }),
                        ..
                    }
                )
        })
    };
    assert!(held(5) && held(7), "{told:?}");
    assert_eq!(v.named(), None);
}
