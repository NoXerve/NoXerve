//! Pre-votes that wait at a voter, and the one it names.

use super::*;
use noxerve_placement::GroupSalt;

fn pre_vote(seq: u64) -> HoldRequest {
    HoldRequest::PreVote {
        round: r(seq),
        version: 0,
        probe: false,
    }
}

/// A voter that granted the hold to 9, with `ranking`.
fn held(salt: Option<&GroupSalt>) -> HoldVoter {
    let mut v = HoldVoter::new();
    if let Some(salt) = salt {
        v = v.with_ranking(salt.clone(), b"lead");
    }
    v.handle(9, &grant(1, 1));
    v
}

/// Asks `v` for a pre-vote of each of `from`, and keeps what waits.
fn ask(v: &mut HoldVoter, from: &[WorkerId]) -> Vec<HoldReply> {
    let mut replies = Vec::new();
    for &f in from {
        let request = pre_vote(1);
        let reply = v.vote(f, &request).reply;
        v.take_pre_vote(f, 0, &request, &reply);
        replies.push(reply);
    }
    replies
}

#[test]
fn a_voter_names_the_best_ranked_waiter_once_it_can_grant() {
    let salt = GroupSalt::derive(b"test");
    let order = succession(&salt, &View::new(0, [10, 20, 30]), b"lead");
    for arrival in [[10, 20, 30], [30, 20, 10], [20, 30, 10]] {
        let mut v = held(Some(&salt));
        assert!(ask(&mut v, &arrival).iter().all(|r| matches!(
            r,
            HoldReply::PreVote {
                refusal: Some(Refusal::Held { holder: 9 }),
                ..
            }
        )));
        assert_eq!(v.due(), None, "held still");
        v.verdict(9, Verdict::Dead);
        let (named, reply) = v.due().unwrap();
        assert_eq!(named, order[0], "whatever the order they came in");
        assert!(matches!(reply, HoldReply::PreVote { refusal: None, .. }));
        // Nobody else until the one named holds, goes or asks again.
        assert_eq!(v.due(), None);
        v.link_closed(order[0], 0);
        let (next, _) = v.due().unwrap();
        assert_eq!(next, order[1]);
    }
}

#[test]
fn a_waiter_whose_link_closes_is_not_named() {
    let mut v = held(None);
    ask(&mut v, &[10, 20]);
    v.link_closed(10, 0);
    let release = HoldRequest::Release {
        round: r(1),
        token: token(1),
        successor: None,
        version: 0,
    };
    v.handle(9, &release);
    assert_eq!(v.due().map(|(w, _)| w), Some(20));
}

#[test]
fn the_member_named_holds_and_the_others_wait_on() {
    let mut v = held(None);
    ask(&mut v, &[10, 20]);
    v.verdict(9, Verdict::Dead);
    assert_eq!(v.due().map(|(w, _)| w), Some(10));
    v.handle(10, &grant(2, 2));
    assert_eq!(v.named(), None);
    assert_eq!(v.due(), None, "10 holds");
    assert_eq!(v.waiting().collect::<Vec<_>>(), vec![20]);
    // A new pre-vote of the member named means that its attempt failed.
    let mut v = held(None);
    ask(&mut v, &[10, 20]);
    v.verdict(9, Verdict::Dead);
    v.due();
    let again = ask(&mut v, &[10]);
    assert!(matches!(again[0], HoldReply::PreVote { refusal: None, .. }));
    assert_eq!(v.named(), Some(10));
    assert_eq!(v.due(), None);
}

/// The voter names 30 while it thinks the holder 9 dead; 9 is alive after
/// all, and 10's pre-vote, which comes then, is refused and waits. Once 9
/// releases, the voter is free, and names 10, which ranks before 30, in
/// 30's place: 30 waits again. Otherwise 10 would wait on a voter that
/// names 30, and 30 on voters that name 10, where the quorum needs them all.
#[test]
fn a_free_voter_names_a_better_waiter_in_place_of_the_one_it_named() {
    let mut v = held(None);
    v.verdict(9, Verdict::Dead);
    let yes = |r: &HoldReply| matches!(r, HoldReply::PreVote { refusal: None, .. });
    assert!(yes(&ask(&mut v, &[30])[0]));
    assert_eq!(v.named(), Some(30));
    v.verdict(9, Verdict::Alive);
    assert!(matches!(
        ask(&mut v, &[10])[0],
        HoldReply::PreVote {
            refusal: Some(Refusal::Held { holder: 9 }),
            ..
        }
    ));
    assert_eq!(v.due(), None, "9 holds");
    let release = HoldRequest::Release {
        round: r(2),
        token: token(1),
        successor: None,
        version: 0,
    };
    v.handle(9, &release);
    let (named, reply) = v.due().expect("10 is named");
    assert_eq!(named, 10);
    assert!(yes(&reply));
    assert_eq!(v.named(), Some(10));
    assert!(v.waiting().any(|w| w == 30), "30 waits again");
    assert_eq!(v.due(), None, "10 ranks first");
}

/// A member that held here and released, and whose grant of a newer epoch
/// comes after the voter named a better-ranked one, holds there again:
/// the naming ends, and the pre-vote of the member named waits again.
#[test]
fn a_voter_names_nobody_once_a_member_that_released_holds_again() {
    let mut v = held(None);
    v.verdict(9, Verdict::Dead);
    let yes = |r: &HoldReply| matches!(r, HoldReply::PreVote { refusal: None, .. });
    assert!(yes(&ask(&mut v, &[10])[0]));
    v.handle(10, &grant(2, 2));
    let release = HoldRequest::Release {
        round: r(3),
        token: token(2),
        successor: None,
        version: 0,
    };
    v.handle(10, &release);
    assert_eq!(v.holding(), None, "10 released");
    // 20 asks and is named; 10, which ranks before it, asks for a newer
    // epoch on the yeses it had of the others.
    assert!(yes(&ask(&mut v, &[20])[0]));
    assert_eq!(v.named(), Some(20));
    v.handle(10, &grant(5, 3));
    assert_eq!(v.holding().map(|h| h.worker), Some(10));
    assert_eq!(v.named(), None, "10 holds here");
    assert!(v.waiting().any(|w| w == 20), "20 waits again");
}

/// A handover makes 10 the holder while its pre-vote of round 3 waits:
/// the voter tells it so and lets that pre-vote go. A copy of its older
/// pre-vote of round 1 that comes late, before the withdrawal of that
/// round, waits nowhere and names nobody: the voter keeps no pre-vote of
/// 10 older than the newest it had.
#[test]
fn a_late_pre_vote_of_a_member_told_it_holds_waits_nowhere() {
    let mut v = held(None);
    let newer = HoldRequest::PreVote {
        round: r(3),
        version: 0,
        probe: false,
    };
    let reply = v.vote(10, &newer).reply;
    v.take_pre_vote(10, 0, &newer, &reply);
    assert_eq!(v.kept_round(10), Some(r(3)));
    let handover = HoldRequest::Release {
        round: r(2),
        token: token(1),
        successor: Some(Holder {
            worker: 10,
            incarnation: 1,
        }),
        version: 0,
    };
    v.handle(9, &handover);
    let (told, reply) = v.due().expect("10 is told");
    assert_eq!(told, 10);
    assert!(matches!(
        reply,
        HoldReply::PreVote {
            refusal: Some(Refusal::Held { holder: 10 }),
            ..
        }
    ));
    let late = ask(&mut v, &[10]);
    assert_eq!(late.len(), 1);
    assert_eq!(v.kept_round(10), None, "the late copy waits nowhere");
    assert_eq!(v.named(), None);
}

/// A member named, which a better-ranked one then takes the place of,
/// waits again with its newest pre-vote: a copy of an older one that comes
/// late takes its place nowhere.
#[test]
fn a_late_pre_vote_of_a_member_named_before_a_better_one_takes_no_place() {
    let salt = GroupSalt::derive(b"test");
    let order = succession(&salt, &View::new(0, [10, 20, 30]), b"lead");
    let mut v = HoldVoter::new().with_ranking(salt, b"lead");
    let newer = pre_vote(3);
    let reply = v.vote(order[1], &newer).reply;
    v.take_pre_vote(order[1], 0, &newer, &reply);
    assert_eq!(v.named(), Some(order[1]));
    ask(&mut v, &[order[0]]);
    assert_eq!(v.named(), Some(order[0]));
    let late = pre_vote(1);
    let reply = v.vote(order[1], &late).reply;
    assert!(matches!(
        reply,
        HoldReply::PreVote {
            refusal: Some(Refusal::Named { .. }),
            ..
        }
    ));
    v.take_pre_vote(order[1], 0, &late, &reply);
    assert_eq!(v.kept_round(order[1]), Some(r(3)), "the newest waits again");
}

/// The voter names 10 for its pre-vote of round 2 and then grants it the
/// hold: an older pre-vote of 10 that comes late waits nowhere.
#[test]
fn a_late_pre_vote_of_a_member_named_that_came_to_hold_waits_nowhere() {
    let mut v = HoldVoter::new();
    let newer = pre_vote(2);
    let reply = v.vote(10, &newer).reply;
    v.take_pre_vote(10, 0, &newer, &reply);
    assert_eq!(v.named(), Some(10));
    v.handle(10, &grant(3, 2));
    assert_eq!(v.named(), None);
    let late = pre_vote(1);
    let reply = v.vote(10, &late).reply;
    v.take_pre_vote(10, 0, &late, &reply);
    assert_eq!(v.kept_round(10), None, "the late copy waits nowhere");
}

/// A member that ranks before the one named is named at once; one that
/// ranks after waits.
#[test]
fn a_better_ranked_member_is_named_at_once() {
    let salt = GroupSalt::derive(b"test");
    let order = succession(&salt, &View::new(0, [10, 20, 30]), b"lead");
    let mut v = HoldVoter::new().with_ranking(salt, b"lead");
    let first = ask(&mut v, &[order[1]]);
    assert!(matches!(first[0], HoldReply::PreVote { refusal: None, .. }));
    let worse = ask(&mut v, &[order[2]]);
    assert!(matches!(
        worse[0],
        HoldReply::PreVote {
            refusal: Some(Refusal::Named { holder }),
            ..
        } if holder == order[1]
    ));
    let better = ask(&mut v, &[order[0]]);
    assert!(matches!(
        better[0],
        HoldReply::PreVote { refusal: None, .. }
    ));
    assert_eq!(v.named(), Some(order[0]));
    let mut waiting: Vec<WorkerId> = v.waiting().collect();
    waiting.sort();
    let mut expected = vec![order[1], order[2]];
    expected.sort();
    assert_eq!(waiting, expected, "the member named before waits again");
}

/// A candidate whose pre-vote waits at a voter probes no voter for its
/// key: the probe's pre-vote would take the place of the waiting one, and
/// its withdrawal would end that too, while the candidate counts on it.
#[test]
fn an_attempt_under_way_sends_no_probe() {
    let mut c = HoldCandidate::new(10, 1, HoldConfig::new([1, 2, 3]).unwrap(), 1);
    let asks = |out: Vec<Output>| {
        out.iter()
            .filter(|o| matches!(o, Output::Request(..)))
            .count()
    };
    assert_eq!(asks(c.probe()), 3, "idle, it knows no key");
    let asked = c.resume();
    assert_eq!(asked.len(), 3);
    assert!(c.is_attempting());
    assert!(c.probe().is_empty());
}

/// A pre-vote of an older round, which came late over another link, takes
/// the place of neither the newer one that waits nor the one named: the
/// candidate withdraws the old round when its answer comes, and would wait
/// at this voter for nothing.
#[test]
fn a_late_older_pre_vote_changes_nothing() {
    let mut v = held(None);
    let ask_in = |v: &mut HoldVoter, seq| {
        let request = pre_vote(seq);
        let reply = v.vote(20, &request).reply;
        v.take_pre_vote(20, 0, &request, &reply);
    };
    ask_in(&mut v, 2);
    ask_in(&mut v, 1);
    v.withdraw(20, r(1));
    assert_eq!(v.waiting().collect::<Vec<_>>(), vec![20]);
    v.verdict(9, Verdict::Dead);
    assert_eq!(v.due().map(|(n, _)| n), Some(20));
    ask_in(&mut v, 1);
    v.withdraw(20, r(1));
    assert_eq!(v.named(), Some(20));
}

/// A worker that only asks for the voters' keys, while another one holds,
/// leaves no pre-vote waiting, and withdraws none: once the holder lets
/// go, no voter names the worker, which does not want the hold.
#[test]
fn a_probe_waits_at_no_voter() {
    let mut w = World::new(&[(20, 1)]);
    w.rounds(3);
    assert_eq!(w.holders().len(), 1);
    let mut c = HoldCandidate::new(10, 1, config(), 0);
    let out = c.probe();
    assert!(out.iter().all(|o| matches!(
        o,
        Output::Request(_, HoldRequest::PreVote { probe: true, .. })
    )));
    w.cands.insert(10, c);
    w.run(10, out);
    assert_eq!(
        w.cands[&10].voter_keys().len(),
        3,
        "the answers show the keys"
    );
    for v in w.voters.values() {
        assert_eq!(v.waiting().count(), 0);
    }
    let out = w.cands.get_mut(&20).unwrap().release();
    w.run(20, out);
    for v in w.voters.values() {
        assert_eq!(v.named(), None);
    }
}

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

/// A voter names 20, and then grants the hold to 10, which ranks before
/// it and asked of the others: the naming ends, and 20's pre-vote waits
/// again. Once 10 is lost, the voter names a waiter again; still naming
/// 20, it would name nobody, and with voters split between two such
/// members nobody would ever have a majority.
#[test]
fn a_naming_ends_when_another_member_holds() {
    let mut v = held(None);
    ask(&mut v, &[20]);
    v.verdict(9, Verdict::Dead);
    assert_eq!(v.due().map(|(n, _)| n), Some(20));
    assert_eq!(v.named(), Some(20));
    let granted = v.handle(10, &grant(1, 2));
    assert!(matches!(granted, HoldReply::Granted { .. }), "{granted:?}");
    assert_eq!(v.named(), None);
    assert_eq!(v.waiting().collect::<Vec<_>>(), vec![20]);
    v.verdict(10, Verdict::Dead);
    let (named, reply) = v.due().unwrap();
    assert_eq!(named, 20);
    assert!(matches!(reply, HoldReply::PreVote { refusal: None, .. }));
}

/// A voter names 20 with a newer epoch than the one that 10 told it of in
/// this attempt: 20 took a handover meanwhile. 10 tells it again, with that
/// epoch, so that 20 lets go of it if it does not hold.
#[test]
fn a_holder_named_with_a_newer_epoch_is_told_again() {
    let mut w = World::new(&[(10, 0)]);
    let c = w.cands.get_mut(&10).unwrap();
    c.set_wish(Wish::Hold);
    let Some(Output::Request(_, HoldRequest::PreVote { round, .. })) = c.resume().first().cloned()
    else {
        panic!("10 asks");
    };
    let held = |highest| HoldReply::PreVote {
        round,
        refusal: Some(Refusal::Held { holder: 20 }),
        highest,
    };
    let told = |out: &[Output]| -> Vec<Stamp> {
        out.iter()
            .filter_map(|o| match o {
                Output::Peer(20, PeerMessage::Back { token, .. }) => Some(*token),
                _ => None,
            })
            .collect()
    };
    let out = c.handle(1, sign(1, 10, held(token(1))));
    assert_eq!(told(&out), vec![token(1)]);
    let out = c.handle(2, sign(2, 10, held(token(1))));
    assert!(told(&out).is_empty(), "told once of one epoch");
    let out = c.handle(3, sign(3, 10, held(token(2))));
    assert_eq!(told(&out), vec![token(2)]);
}

/// 20 held an epoch and let it go, and a voter missed the release. 10,
/// which ranks before it, says so while 20 is idle and wants the hold: 20
/// makes way, and releases that epoch before it asks again.
#[test]
fn an_idle_candidate_makes_way_for_a_better_claim_before_it_asks() {
    let mut w = World::new(&[(20, 1)]);
    w.rounds(3);
    let (_, held) = w.holders()[0];
    w.down.insert(3);
    let out = w.cands.get_mut(&20).unwrap().release();
    w.run(20, out);
    w.down.clear();
    let c = w.cands.get_mut(&20).unwrap();
    c.set_wish(Wish::Hold);
    let back = PeerMessage::Back {
        rank: 0,
        version: 0,
        incarnation: 1,
        token: held,
        claims: true,
    };
    let out = c.handle_peer(10, back);
    let release = |o: &Output| matches!(o, Output::Request(_, HoldRequest::Release { token, .. }) if *token == held);
    assert!(out.iter().any(release), "{out:?}");
    let pre_vote = |o: &Output| matches!(o, Output::Request(_, HoldRequest::PreVote { .. }));
    assert!(!out.iter().any(pre_vote), "{out:?}");
}

/// Voters named 20 to 10, which told it that it is back. 20 claims the hold
/// in turn, as it may have taken an epoch at those voters since: 10, which
/// ranks before it, tells it once more in this round, and only once.
#[test]
fn a_later_claim_of_a_named_holder_is_answered_once() {
    let mut w = World::new(&[(10, 0)]);
    let c = w.cands.get_mut(&10).unwrap();
    c.set_wish(Wish::Hold);
    let Some(Output::Request(_, HoldRequest::PreVote { round, .. })) = c.resume().first().cloned()
    else {
        panic!("10 asks");
    };
    let held = HoldReply::PreVote {
        round,
        refusal: Some(Refusal::Held { holder: 20 }),
        highest: token(1),
    };
    let told = |out: &[Output]| {
        (out.iter())
            .filter(|o| matches!(o, Output::Peer(20, PeerMessage::Back { claims: true, .. })))
            .count()
    };
    assert_eq!(told(&c.handle(1, sign(1, 10, held))), 1);
    let claim = PeerMessage::Back {
        rank: 1,
        version: 0,
        incarnation: 1,
        token: token(2),
        claims: true,
    };
    assert_eq!(told(&c.handle_peer(20, claim.clone())), 1);
    assert_eq!(told(&c.handle_peer(20, claim)), 0, "once in a round");
}

/// Voters named 20 to 10, and 10 told it that it is back, with its rank.
/// When the ranks change, 10 tells 20 again with its new one: 20, which
/// took the old rank for a worse one, may now make way. A rank that does
/// not change tells nothing.
#[test]
fn a_waiting_candidate_tells_its_new_rank() {
    let mut w = World::new(&[(10, 0)]);
    let c = w.cands.get_mut(&10).unwrap();
    c.set_rank(3);
    c.set_wish(Wish::Hold);
    let Some(Output::Request(_, HoldRequest::PreVote { round, .. })) = c.resume().first().cloned()
    else {
        panic!("10 asks");
    };
    let held = HoldReply::PreVote {
        round,
        refusal: Some(Refusal::Held { holder: 20 }),
        highest: token(1),
    };
    let told = |out: &[Output], rank: u32| {
        (out.iter())
            .filter(|o| {
                matches!(o, Output::Peer(20, PeerMessage::Back { claims: true, rank: r, .. }) if *r == rank)
            })
            .count()
    };
    assert_eq!(told(&c.handle(1, sign(1, 10, held)), 3), 1);
    assert_eq!(told(&c.set_rank(1), 1), 1, "its new rank");
    assert!(c.set_rank(1).is_empty(), "no change");
    assert!(c.is_attempting());
}

/// Voters named 20 to 10, which told it that it is back; the `back` may
/// have found no link. When 20 is heard of again, by its announcement or a
/// link to it that opens, 10 tells it again, and a member that voters did
/// not name hears nothing.
#[test]
fn a_named_member_that_is_heard_again_is_told_again() {
    let mut w = World::new(&[(10, 0)]);
    let c = w.cands.get_mut(&10).unwrap();
    c.set_wish(Wish::Hold);
    let Some(Output::Request(_, HoldRequest::PreVote { round, .. })) = c.resume().first().cloned()
    else {
        panic!("10 asks");
    };
    let held = HoldReply::PreVote {
        round,
        refusal: Some(Refusal::Held { holder: 20 }),
        highest: token(1),
    };
    let told = |out: &[Output], to| {
        (out.iter())
            .filter(|o| matches!(o, Output::Peer(t, PeerMessage::Back { token: k, .. }) if *t == to && *k == token(1)))
            .count()
    };
    assert_eq!(told(&c.handle(1, sign(1, 10, held)), 20), 1);
    assert_eq!(told(&c.holder_heard(20), 20), 1);
    assert_eq!(told(&c.holder_heard(20), 20), 1, "each time it is heard");
    assert!(c.holder_heard(30).is_empty(), "30 was not named");
}

/// 10 withdrew round 2, and a copy of its pre-vote of round 1 comes late,
/// over a link that closed: it waits nowhere, as the attempt it belongs to
/// is over.
#[test]
fn a_pre_vote_of_a_withdrawn_round_that_comes_late_waits_nowhere() {
    let mut v = held(None);
    let request = pre_vote(2);
    let reply = v.vote(10, &request).reply;
    v.take_pre_vote(10, 0, &request, &reply);
    assert_eq!(v.waiting().collect::<Vec<_>>(), vec![10]);
    v.withdraw(10, r(2));
    let late = pre_vote(1);
    let reply = v.vote(10, &late).reply;
    v.take_pre_vote(10, 0, &late, &reply);
    assert_eq!(v.waiting().count(), 0);
}

/// The link to 10 closes: its pre-vote waits no more, but its attempt goes
/// on, and the same round asked again over the next link waits again.
#[test]
fn a_pre_vote_asked_again_after_its_link_closed_waits_again() {
    let mut v = held(None);
    for _ in 0..2 {
        let request = pre_vote(2);
        let reply = v.vote(10, &request).reply;
        v.take_pre_vote(10, 0, &request, &reply);
        assert_eq!(v.waiting().collect::<Vec<_>>(), vec![10]);
        v.link_closed(10, 0);
        assert_eq!(v.waiting().count(), 0);
    }
}

/// What a voter remembers of withdrawn rounds does not grow with them: one
/// round per candidate, its newest, until a newer lifetime of it.
#[test]
fn a_voter_remembers_one_withdrawn_round_per_candidate() {
    let mut v = held(None);
    for seq in 1..=100 {
        for candidate in [10, 11] {
            v.withdraw(candidate, r(seq));
        }
    }
    // An older round withdrawn late changes nothing.
    v.withdraw(10, r(7));
    assert_eq!(v.withdrawn(10), Some(r(100)));
    assert_eq!(v.withdrawn(11), Some(r(100)));
    v.lifetime(10, r(1).incarnation + 1);
    assert_eq!(v.withdrawn(10), None);
    assert_eq!(v.withdrawn(11), Some(r(100)));
}

/// 10's pre-vote waits while 9 holds, asked under state version 0. The
/// voter then stores version 1, 30 asks under it, and the voter learns 9
/// dead: it is free, and names 30. 10 ranks before 30, but 10 asked under
/// an older version, so the voter may not name it. It tells 10 `behind`, as it would if it named nobody, and
/// names 10 when 10 asks again under version 1. Otherwise 10 would wait
/// there for ever, believing its pre-vote waits for the voter to be free.
#[test]
fn a_better_waiter_that_is_behind_hears_so_while_the_voter_names_another() {
    let mut v = held(None);
    let yes = |r: &HoldReply| matches!(r, HoldReply::PreVote { refusal: None, .. });
    ask(&mut v, &[10]);
    assert_eq!(v.kept_round(10), Some(r(1)));
    let newer = v.observe_version(1).expect("a newer version");
    v.stored(newer);
    let current = HoldRequest::PreVote {
        round: r(1),
        version: 1,
        probe: false,
    };
    let reply = v.vote(30, &current).reply;
    v.take_pre_vote(30, 0, &current, &reply);
    v.verdict(9, Verdict::Dead);
    let (to, reply) = v.due().expect("30 is named");
    assert_eq!(to, 30);
    assert!(yes(&reply));
    let (to, reply) = v.due().expect("10 hears that it is behind");
    assert_eq!(to, 10);
    assert!(matches!(
        reply,
        HoldReply::PreVote {
            refusal: Some(Refusal::Behind { version: 1 }),
            ..
        }
    ));
    assert_eq!(v.kept_round(10), None, "answered");
    assert_eq!(v.named(), Some(30));
    let again = HoldRequest::PreVote {
        round: r(2),
        version: 1,
        probe: false,
    };
    let reply = v.vote(10, &again).reply;
    v.take_pre_vote(10, 0, &again, &reply);
    assert!(
        yes(&reply),
        "a better-ranked member that asks is named at once"
    );
    assert_eq!(v.named(), Some(10));
}

/// 10's pre-vote of round 10 waits while 9 holds. A grant that 10 sent in
/// an older attempt, of round 2, comes late, once the voter learned 9
/// dead: the voter grants it. The pre-vote of round 10 is newer than that
/// attempt, so it still waits, and the voter tells 10 that it holds there
/// now. Were it dropped unanswered, 10 would wait at the voter for good.
#[test]
fn a_late_grant_of_an_older_attempt_leaves_a_newer_pre_vote_waiting() {
    let mut v = held(None);
    let request = pre_vote(10);
    let reply = v.vote(10, &request).reply;
    v.take_pre_vote(10, 0, &request, &reply);
    assert_eq!(v.kept_round(10), Some(r(10)));
    v.verdict(9, Verdict::Dead);
    let late = HoldRequest::Grant {
        round: r(2),
        token: token(2),
        version: 0,
    };
    let reply = v.handle(10, &late);
    assert!(matches!(reply, HoldReply::Granted { .. }), "{reply:?}");
    assert_eq!(v.kept_round(10), Some(r(10)), "the newer pre-vote waits");
    let (to, reply) = v.due().expect("10 hears that it holds here");
    assert_eq!(to, 10);
    assert!(matches!(
        reply,
        HoldReply::PreVote {
            round,
            refusal: Some(Refusal::Held { holder: 10 }),
            ..
        } if round == r(10)
    ));
}

/// 10's pre-vote comes on link 1 and waits; link 1 closes, 10 asks again on
/// link 2, and the voter takes in the close of link 1 only after the new
/// pre-vote: the runtime does not order the close of one link against the
/// frames of another. The new pre-vote still waits; the close of link 2
/// ends it.
#[test]
fn the_close_of_an_older_link_leaves_a_pre_vote_of_a_newer_one_waiting() {
    let mut v = held(None);
    let first = pre_vote(1);
    let reply = v.vote(10, &first).reply;
    v.take_pre_vote(10, 1, &first, &reply);
    let again = pre_vote(2);
    let reply = v.vote(10, &again).reply;
    v.take_pre_vote(10, 2, &again, &reply);
    v.link_closed(10, 1);
    assert_eq!(v.kept_round(10), Some(r(2)), "it came on link 2");
    assert_eq!(v.link(10), Some(2));
    v.link_closed(10, 2);
    assert_eq!(v.kept_round(10), None);
}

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
    };
    let reply = v.handle(20, &release);
    assert!(matches!(reply, HoldReply::Released { .. }), "{reply:?}");
    assert_eq!(v.durable().highest, token(1), "nothing stored");
    // A better-ranked member's grant is no lost yes: 10 is granted.
    let reply = v.handle(10, &grant(3, 2));
    assert!(matches!(reply, HoldReply::Granted { .. }), "{reply:?}");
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

/// 20 holds, asks again, and releases, its pre-vote taken first: the voter
/// names it still. That pre-vote is its own, newer than its grant, and the
/// release does not answer it; a copy of it that comes again waits here.
#[test]
fn a_holder_that_asks_again_before_its_release_stays_named() {
    let mut v = HoldVoter::new();
    ask(&mut v, &[20]);
    v.handle(20, &grant(2, 1));
    assert_eq!(v.holding().map(|h| h.worker), Some(20));
    let again = pre_vote(3);
    let reply = v.vote(20, &again).reply;
    v.take_pre_vote(20, 0, &again, &reply);
    assert_eq!(v.named(), Some(20));
    let release = HoldRequest::Release {
        round: r(4),
        token: token(1),
        successor: None,
        version: 0,
    };
    v.handle(20, &release);
    assert_eq!(v.named(), Some(20), "its pre-vote is not answered");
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
    let reply = ask(&mut v, &[7])[0].clone();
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
