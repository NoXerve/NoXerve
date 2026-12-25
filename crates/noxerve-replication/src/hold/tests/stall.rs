//! Candidates that wait: they send nothing while nothing changes, the
//! best-ranked of them gets the hold once it is free, and those that reach
//! too few voters withdraw, so that the voters never split their naming
//! among candidates that cannot win.

use super::*;

/// The requests, peer messages and withdrawals that `out` holds.
fn sent(out: &[Output]) -> usize {
    out.iter()
        .filter(|o| !matches!(o, Output::Event(_)))
        .count()
}

/// 10 holds; 20 and 30 wait at every voter.
fn waiting() -> World {
    let mut w = World::new(&[(10, 0), (20, 1), (30, 2)]);
    w.rounds(1);
    assert_eq!(w.holders(), vec![(10, token(1))]);
    for c in [20, 30] {
        assert!(w.cands[&c].is_attempting());
    }
    w.take_events();
    w
}

#[test]
fn a_waiting_candidate_sends_nothing_while_nothing_changes() {
    let mut w = waiting();
    for _ in 0..1_000 {
        for c in [20, 30] {
            let c = w.cands.get_mut(&c).unwrap();
            assert_eq!(sent(&c.heartbeat()), 0);
            assert_eq!(sent(&c.resume()), 0);
        }
    }
    for v in [1, 2, 3] {
        let mut waiting: Vec<WorkerId> = w.voters[&v].waiting().collect();
        waiting.sort_unstable();
        assert_eq!(waiting, vec![20, 30], "voter {v}");
    }
}

#[test]
fn the_best_ranked_waiter_has_the_hold_once_it_is_free() {
    // Released: no heartbeat passes, and the voters answer the waiters.
    let mut w = waiting();
    let out = w.cands.get_mut(&10).unwrap().release();
    w.run(10, out);
    assert_eq!(w.holders(), vec![(20, token(2))]);
    // Its holder dead: the same.
    let mut w = waiting();
    w.cands.remove(&10);
    w.verdict(10, Verdict::Dead);
    assert_eq!(w.holders(), vec![(20, token(2))]);
    // 30 waits on.
    assert!(w.cands[&30].is_attempting());
}

#[test]
fn a_candidate_that_reaches_too_few_voters_withdraws_and_comes_back() {
    let mut w = waiting();
    let out = (w.cands.get_mut(&30).unwrap()).voters_out_of_reach(BTreeSet::from([1, 2]));
    let withdrawn: BTreeSet<WorkerId> = (out.iter())
        .filter_map(|o| match o {
            Output::Withdraw(v, _) => Some(*v),
            _ => None,
        })
        .collect();
    assert_eq!(withdrawn, BTreeSet::from([1, 2, 3]), "everywhere it waits");
    w.run(30, out);
    assert!(w.cands[&30].is_idle());
    for v in [1, 2, 3] {
        assert!(!w.voters[&v].waiting().any(|c| c == 30));
    }
    // Nothing brings it back but reach: not the heartbeat.
    assert!(w.cands.get_mut(&30).unwrap().heartbeat().is_empty());
    assert!(w.cands.get_mut(&30).unwrap().resume().is_empty());
    let out = (w.cands.get_mut(&30).unwrap()).voters_out_of_reach(BTreeSet::from([1]));
    assert_eq!(requests(out).len(), 3);
}

/// Three voters; 10 ranks before 20, and 20 before 30. Voter 1 reaches
/// only 10; voter 2 reaches 20 and 30; voter 3 reaches only 30. Every voter
/// names the best waiter it reaches: without the withdrawals, voter 1
/// names 10, voter 2 names 20 and voter 3 names 30, and nobody ever has a
/// majority. 10 and 20 reach one voter each, and withdraw: 30 reaches two
/// and wins.
#[test]
fn candidates_that_cannot_win_make_way_for_one_that_can() {
    let mut w = World::new(&[(9, 0)]);
    w.rounds(1);
    assert_eq!(w.holders(), vec![(9, token(1))]);
    let reaches = [(10, vec![1]), (20, vec![2]), (30, vec![2, 3])];
    for (c, voters) in &reaches {
        w.cands.insert(*c, HoldCandidate::new(*c, 1, config(), 0));
        for v in [1, 2, 3] {
            if !voters.contains(&v) {
                w.cut.insert((*c, v));
            }
        }
    }
    for (c, voters) in &reaches {
        let gone = [1, 2, 3]
            .into_iter()
            .filter(|v| !voters.contains(v))
            .collect();
        let out = w.cands.get_mut(c).unwrap().voters_out_of_reach(gone);
        w.run(*c, out);
        let out = w.cands.get_mut(c).unwrap().resume();
        w.run(*c, out);
    }
    assert!(w.cands[&10].is_idle() && w.cands[&20].is_idle());
    assert!(w.cands[&30].is_attempting());
    // The holder is lost: the voters that reach 30 name it, and it holds.
    w.cands.remove(&9);
    w.verdict(9, Verdict::Dead);
    assert_eq!(w.holders(), vec![(30, token(2))]);
}

/// A voter that comes back while the candidate releases counts in reach
/// for the attempt after the release: the last attempt reached too few
/// voters, and nothing else would tell the candidate that one is back.
#[test]
fn a_voter_back_during_a_release_counts_for_the_next_attempt() {
    let mut w = World::new(&[(20, 1)]);
    w.down.extend([2, 3]);
    // A voter keeps an epoch for 20, which another member says: 20 asks,
    // reaches one voter only, and releases that epoch.
    let back = PeerMessage::Back {
        rank: 2,
        version: 0,
        incarnation: 1,
        token: token(1),
        claims: false,
    };
    let c = w.cands.get_mut(&20).unwrap();
    c.set_wish(Wish::Hold);
    let out = c.handle_peer(30, back);
    w.run(20, out);
    assert!(w.cands[&20].waits_for_release());
    w.down.remove(&2);
    let out = w.cands.get_mut(&20).unwrap().voter_back(2);
    w.run(20, out);
    assert_eq!(w.holders(), vec![(20, token(2))]);
}

/// A voter is back before its request of the round under way is known not
/// to have reached it: that request went before, and the voter is asked
/// again, once for each time it is back.
#[test]
fn a_request_that_went_before_the_voter_was_back_is_sent_again() {
    let mut w = World::new(&[(20, 1)]);
    let c = w.cands.get_mut(&20).unwrap();
    c.set_wish(Wish::Hold);
    let out = c.resume();
    let Some(Output::Request(_, request)) = out.first() else {
        panic!("20 asks");
    };
    let round = request.round();
    assert!(c.voter_back(3).is_empty(), "its request is on its way");
    let again = c.unreachable(3, round);
    assert!(
        matches!(
            again.as_slice(),
            [Output::Request(3, HoldRequest::PreVote { .. })]
        ),
        "{again:?}"
    );
    let out = c.unreachable(3, round);
    assert!(
        !out.iter().any(|o| matches!(o, Output::Request(3, _))),
        "{out:?}"
    );
}

/// A request did not reach voter 3, which answered the round all the same,
/// by another request: after the attempt, which voter 1 ends out of reach,
/// voter 3 counts in reach, and the next attempt asks it.
#[test]
fn a_voter_that_answered_counts_in_reach_after_the_attempt() {
    let mut w = World::new(&[(20, 1)]);
    let c = w.cands.get_mut(&20).unwrap();
    c.set_wish(Wish::Hold);
    let out = c.resume();
    let Some(Output::Request(_, request)) = out.first() else {
        panic!("20 asks");
    };
    let round = request.round();
    let refused = |v| {
        let reply = HoldReply::PreVote {
            round,
            refusal: Some(Refusal::Held { holder: 30 }),
            highest: Stamp::default(),
        };
        sign(v, 20, reply)
    };
    c.unreachable(3, round);
    c.handle(3, refused(3));
    // The attempt ends, and the next one starts at once.
    let out = c.unreachable(1, round);
    assert_eq!(c.unreached, BTreeSet::from([1]));
    let asked = |o: &Output| matches!(o, Output::Request(3, HoldRequest::PreVote { round: r, .. }) if *r > round);
    assert!(out.iter().any(asked), "{out:?}");
}

/// 20 holds, and 10, which ranks before it, asks: its claim is lost on
/// the way to 20, as a link that took it breaks, and 20 keeps the hold
/// while 10 waits, sending nothing. Once a way to 20 is back and 10 hears of it again, 10
/// claims the hold once more, and 20 makes way for it. Were the claim not
/// sent again, 10 would wait for good on voters that name 20, which would
/// never hear of 10.
#[test]
fn a_claim_lost_before_a_way_is_back_is_sent_again() {
    let ids = |w: &World| w.holders().iter().map(|&(id, _)| id).collect::<Vec<_>>();
    let mut w = World::new(&[(20, 1)]);
    w.rounds(1);
    assert_eq!(ids(&w), vec![20]);
    w.cands.insert(10, HoldCandidate::new(10, 1, config(), 0));
    w.peer_lost.insert((10, 20));
    let out = w.cands.get_mut(&10).unwrap().resume();
    w.run(10, out);
    w.peer_lost.clear();
    for _ in 0..3 {
        w.tick(20);
        let c = w.cands.get_mut(&10).unwrap();
        assert_eq!(sent(&c.heartbeat()), 0, "10 waits, and sends nothing");
    }
    assert_eq!(ids(&w), vec![20], "10's claim was lost");
    let out = w.cands.get_mut(&10).unwrap().holder_heard(20);
    w.run(10, out);
    w.tick(20);
    assert_eq!(ids(&w), vec![10], "20 made way once it heard the claim");
}

/// Five voters, 4 and 5 out of 20's reach, and 10 apart from 20. 20's
/// grant is refused `named` by voter 3, which names 10: 20 makes way
/// there. Voter 2 then refuses it `held` by 10, which cannot release
/// there as far as 20 knows: voter 2 counts out, too few voters are left,
/// and the attempt ends as stalled. Its pre-vote stays at voter 3 as at
/// voter 2: withdrawn there, 20 would wait for a word that never comes.
#[test]
fn a_stall_in_a_grant_round_keeps_the_way_made() {
    let config = HoldConfig::new([1, 2, 3, 4, 5])
        .unwrap()
        .with_scheme(scheme());
    let mut c = HoldCandidate::new(20, 1, config, 2);
    c.members_apart(BTreeSet::from([10]));
    let pre_votes = c.voters_out_of_reach(BTreeSet::from([4, 5]));
    let Some(Output::Request(_, HoldRequest::PreVote { round, .. })) = pre_votes.first().cloned()
    else {
        panic!("{pre_votes:?}");
    };
    let yes = HoldReply::PreVote {
        round,
        refusal: None,
        highest: token(0),
    };
    let mut out = Vec::new();
    for v in [1, 2, 3] {
        out = c.handle(v, sign(v, 20, yes));
    }
    let Some(Output::Request(_, HoldRequest::Grant { round, .. })) = out.first().cloned() else {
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
    c.handle(3, sign(3, 20, named));
    assert_eq!(c.made_way_at(), &BTreeSet::from([3]));
    let out = c.handle(2, sign(2, 20, held));
    assert!(!c.is_attempting(), "{out:?}");
    let withdrawn: Vec<WorkerId> = (out.iter())
        .filter_map(|o| match o {
            Output::Withdraw(v, _) => Some(*v),
            _ => None,
        })
        .collect();
    assert_eq!(withdrawn, [1], "{out:?}");
    assert_eq!(c.made_way_at(), &BTreeSet::from([3]));
}
