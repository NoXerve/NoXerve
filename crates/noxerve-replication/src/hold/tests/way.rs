//! Making way: a candidate that a voter's word, a release that found no
//! way, or a voter out of reach holds up makes way, and asks anew once it
//! hears more.

use super::*;

#[test]
fn a_release_that_finds_no_way_is_told_to_the_claimer() {
    let mut c = HoldCandidate::new(20, 1, config(), 2);
    let back = PeerMessage::Back {
        rank: 1,
        version: 0,
        incarnation: 1,
        token: token(3),
        claims: true,
    };
    let out = c.handle_peer(10, back);
    let round = out
        .iter()
        .find_map(|o| match o {
            Output::Request(
                3,
                HoldRequest::Release {
                    round, token: t, ..
                },
            ) if *t == token(3) => Some(*round),
            _ => None,
        })
        .expect("20 releases epoch 3");
    let out = c.unreachable(3, round);
    assert_eq!(
        out,
        vec![Output::Peer(
            10,
            PeerMessage::Unreleased {
                token: token(3),
                voter: 3
            }
        )]
    );
}

/// 10 waits for voters 2 and 3, as voter 1 is out of its reach; voter 3
/// names 20 as holder. 20 says its release found no way to voter 3: 10
/// counts voter 3 out, has too few voters left, and makes way, as an
/// attempt that stalled. An answer of voter 3 that names another member
/// counts it in reach again.

#[test]
fn a_candidate_makes_way_while_a_voter_keeps_an_unreleased_epoch() {
    let mut c = HoldCandidate::new(10, 1, config(), 1);
    let pre_vote = |round, refusal, e| HoldReply::PreVote {
        round,
        refusal,
        highest: token(e),
    };
    c.voters_out_of_reach([1].into());
    c.resume();
    c.unreachable(1, r(1));
    c.handle(2, sign(2, 10, pre_vote(r(1), None, 3)));
    c.handle(
        3,
        sign(3, 10, pre_vote(r(1), Some(Refusal::Held { holder: 20 }), 3)),
    );
    assert!(c.is_attempting());
    let out = c.handle_peer(
        20,
        PeerMessage::Unreleased {
            token: token(3),
            voter: 3,
        },
    );
    assert!(
        out.iter().any(|o| matches!(o, Output::Withdraw(2, _))),
        "{out:?}"
    );
    assert!(c.is_stalled());
    assert_eq!(c.unreleased().get(&3), Some(&20));
    // An answer that names 20 still keeps it out; one that does not, in.
    c.handle(
        3,
        sign(3, 10, pre_vote(r(1), Some(Refusal::Held { holder: 20 }), 3)),
    );
    assert_eq!(c.unreleased().get(&3), Some(&20));
    let out = c.handle(
        3,
        sign(3, 10, pre_vote(r(1), Some(Refusal::Held { holder: 30 }), 4)),
    );
    assert!(c.unreleased().is_empty());
    assert!(!c.is_stalled());
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Request(2, HoldRequest::PreVote { .. }))),
        "{out:?}"
    );
}

/// As above, 20 says its release of epoch 3 found no way to voter 3, and
/// 10 makes way. Voter 3 then names 20 at epoch 4, so it keeps epoch 3 no
/// more, and the word was of that epoch alone. It counts in reach again,
/// and 10 asks anew.
#[test]
fn a_voter_that_names_the_member_at_a_newer_epoch_counts_in_again() {
    let mut c = HoldCandidate::new(10, 1, config(), 1);
    let pre_vote = |round, refusal, e| HoldReply::PreVote {
        round,
        refusal,
        highest: token(e),
    };
    let held = || Some(Refusal::Held { holder: 20 });
    c.voters_out_of_reach([1].into());
    c.resume();
    c.unreachable(1, r(1));
    c.handle(2, sign(2, 10, pre_vote(r(1), None, 3)));
    c.handle(3, sign(3, 10, pre_vote(r(1), held(), 3)));
    let unreleased = PeerMessage::Unreleased {
        token: token(3),
        voter: 3,
    };
    c.handle_peer(20, unreleased);
    assert!(c.is_stalled());
    let out = c.handle(3, sign(3, 10, pre_vote(r(1), held(), 4)));
    assert!(c.unreleased().is_empty());
    assert!(!c.is_stalled());
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Request(2, HoldRequest::PreVote { .. }))),
        "{out:?}"
    );
}

/// 10 waits for voters 1 and 2, as voter 3 is out of its reach; voter 1
/// names 20 as holder, and no way takes 10's claim to 20. A closed link
/// alone changes nothing: 20 may have crashed, and voter 1 frees itself
/// once membership tells it so. Once membership has 20 out of 10's reach,
/// 10 counts voter 1 out, has too few voters left, and makes way, so that
/// voter 2 may name another member; once membership has 20 in reach
/// again, it asks again.

#[test]
fn a_candidate_makes_way_for_a_holder_out_of_reach_not_for_a_closed_link() {
    let mut c = HoldCandidate::new(10, 1, config(), 1);
    let pre_vote = |round, refusal, e| HoldReply::PreVote {
        round,
        refusal,
        highest: token(e),
    };
    c.voters_out_of_reach([3].into());
    c.resume();
    c.unreachable(3, r(1));
    c.handle(2, sign(2, 10, pre_vote(r(1), None, 2)));
    let out = c.handle(
        1,
        sign(1, 10, pre_vote(r(1), Some(Refusal::Held { holder: 20 }), 2)),
    );
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Peer(20, PeerMessage::Back { claims: true, .. }))),
        "{out:?}"
    );
    assert!(c.back_lost(20).is_empty());
    assert!(!c.is_stalled());
    assert!(c.unreleased().is_empty());
    let out = c.members_apart([20].into());
    assert!(
        out.iter().any(|o| matches!(o, Output::Withdraw(2, _))),
        "{out:?}"
    );
    // The pre-vote waiting at voter 1 stays there.
    assert!(
        !out.iter().any(|o| matches!(o, Output::Withdraw(1, _))),
        "{out:?}"
    );
    assert!(c.is_stalled());
    assert_eq!(c.unreleased().get(&1), Some(&20));
    let out = c.members_apart(BTreeSet::new());
    assert!(c.unreleased().is_empty());
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Request(1, HoldRequest::PreVote { .. }))),
        "{out:?}"
    );
}

/// Voter 1 names 20 as holder, which membership has out of 10's reach;
/// once voter 1 is free of 20's epoch, as when 20's release reaches it,
/// the voter answers the pre-vote that still waits there, and 10 asks
/// anew.

#[test]
fn a_candidate_that_made_way_for_a_holder_out_of_reach_asks_anew_when_its_voter_answers() {
    let mut c = HoldCandidate::new(10, 1, config(), 1);
    let pre_vote = |round, refusal, e| HoldReply::PreVote {
        round,
        refusal,
        highest: token(e),
    };
    c.voters_out_of_reach([3].into());
    c.resume();
    c.unreachable(3, r(1));
    c.handle(2, sign(2, 10, pre_vote(r(1), None, 2)));
    c.handle(
        1,
        sign(1, 10, pre_vote(r(1), Some(Refusal::Held { holder: 20 }), 2)),
    );
    c.members_apart([20].into());
    assert!(c.is_stalled());
    let out = c.handle(1, sign(1, 10, pre_vote(r(1), None, 2)));
    assert!(c.unreleased().is_empty());
    assert!(!c.is_stalled());
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Request(1, HoldRequest::PreVote { .. }))),
        "{out:?}"
    );
}

/// Voters 1 and 2 name 9, which membership has out of 10's reach, and
/// voter 3 is out of reach: 10 makes way. Voter 1 answers once it is free
/// of 9's epoch, and 10 asks anew, but voter 2 still counts out and it
/// makes way again: its pre-vote stays at voter 2, which answers in turn,
/// and 10 asks anew.

#[test]
fn a_candidate_leaves_its_pre_votes_at_every_voter_it_counts_out() {
    let mut c = HoldCandidate::new(10, 1, config(), 1);
    let pre_vote = |round, refusal| HoldReply::PreVote {
        round,
        refusal,
        highest: token(1),
    };
    let held = Some(Refusal::Held { holder: 9 });
    c.voters_out_of_reach([3].into());
    c.resume();
    c.unreachable(3, r(1));
    c.handle(1, sign(1, 10, pre_vote(r(1), held)));
    c.handle(2, sign(2, 10, pre_vote(r(1), held)));
    let out = c.members_apart([9].into());
    assert!(c.is_stalled());
    assert!(
        !out.iter().any(|o| matches!(o, Output::Withdraw(..))),
        "{out:?}"
    );
    let out = c.handle(1, sign(1, 10, pre_vote(r(1), None)));
    assert!(c.is_stalled(), "voter 2 still counts out");
    assert!(
        !out.iter().any(|o| matches!(o, Output::Withdraw(2, _))),
        "{out:?}"
    );
    let out = c.handle(2, sign(2, 10, pre_vote(r(2), None)));
    assert!(!c.is_stalled());
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Request(2, HoldRequest::PreVote { .. }))),
        "{out:?}"
    );
}

/// 10's grant round fails with a claim on 20's hold, and 10 keeps the
/// epoch it asked for. Its next attempt waits at voters 1 and 2, which
/// name 20, with voter 3 out of reach, and 20 says that its release found
/// no way to voter 1: 10 counts it out, makes way, and releases the epoch
/// it kept, past voter 1, which keeps 20's epoch and not 10's, and where
/// 10's pre-vote stays. Once voter 2's answer ends the release, 10 waits;
/// voter 1 then answers that pre-vote without naming 20, so it counts in
/// reach again, and 10 asks anew.

#[test]
fn a_candidate_whose_voter_counts_in_again_after_a_release_asks_anew() {
    let mut c = HoldCandidate::new(10, 1, config(), 1);
    let pre_vote = |round, refusal| HoldReply::PreVote {
        round,
        refusal,
        highest: token(2),
    };
    let held = Some(Refusal::Held { holder: 20 });
    c.voters_out_of_reach([3].into());
    c.resume();
    c.handle(1, sign(1, 10, pre_vote(r(1), None)));
    c.handle(2, sign(2, 10, pre_vote(r(1), None)));
    let granted = HoldReply::Granted {
        round: r(2),
        token: token(2),
        holder: lifetime(10),
    };
    c.handle(1, sign(1, 10, granted));
    let refused = HoldReply::Refused {
        round: r(2),
        refusal: Refusal::Held { holder: 20 },
        highest: token(2),
    };
    c.handle(2, sign(2, 10, refused));
    assert!(c.is_attempting(), "10 asks anew, keeping epoch 2");
    c.handle(1, sign(1, 10, pre_vote(r(3), held)));
    c.handle(2, sign(2, 10, pre_vote(r(3), held)));
    let unreleased = PeerMessage::Unreleased {
        token: token(1),
        voter: 1,
    };
    let out = c.handle_peer(20, unreleased);
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Request(2, HoldRequest::Release { .. }))),
        "{out:?}"
    );
    assert!(
        !out.iter()
            .any(|o| matches!(o, Output::Request(1, HoldRequest::Release { .. }))),
        "its pre-vote stays at voter 1: {out:?}"
    );
    assert!(!c.is_attempting());
    let out = c.handle(2, sign(2, 10, HoldReply::Released { round: r(4) }));
    assert!(c.is_idle(), "{out:?}");
    let out = c.handle(1, sign(1, 10, pre_vote(r(3), None)));
    assert_eq!(c.unreleased().get(&1), None);
    assert!(c.is_attempting(), "{out:?}");
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Request(_, HoldRequest::PreVote { .. }))),
        "{out:?}"
    );
}

/// 30 keeps the epoch its failed attempt asked for, for the handover that
/// its claim on 10's hold may bring. When no way took that claim, the
/// claim counts as not made: 30 releases the epoch at once, as when an
/// attempt fails again, and asks anew; a second report changes nothing.

#[test]
fn a_contender_whose_claim_found_no_way_releases_the_epoch_it_kept() {
    let mut w = World::new(&[(10, 0)]);
    w.rounds(5);
    w.cands.insert(30, HoldCandidate::new(30, 1, config(), 5));
    let out = w.cands.get_mut(&30).unwrap().resume();
    let mut grants = Vec::new();
    for o in out {
        if let Output::Request(v, HoldRequest::PreVote { round, .. }) = o
            && v != 3
        {
            let reply = HoldReply::PreVote {
                round,
                refusal: None,
                highest: token(1),
            };
            grants.extend(w.cands.get_mut(&30).unwrap().handle(v, sign(v, 30, reply)));
        }
    }
    w.run(30, grants);
    assert!(w.cands[&30].is_attempting(), "it asks again, and waits");
    let c = w.cands.get_mut(&30).unwrap();
    let out = c.back_lost(10);
    assert!(
        out.iter().any(|o| matches!(
            o,
            Output::Request(_, HoldRequest::Release { token: t, successor: None, .. }) if *t == token(2)
        )),
        "{out:?}"
    );
    assert!(c.back_lost(10).is_empty(), "once");
}
