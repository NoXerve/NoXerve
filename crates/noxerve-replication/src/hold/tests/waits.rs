//! Pre-votes that wait at a voter, and the one it names.

use super::*;
use noxerve_placement::GroupSalt;

pub(super) fn pre_vote(seq: u64) -> HoldRequest {
    HoldRequest::PreVote {
        round: r(seq),
        version: 0,
        probe: false,
    }
}

/// A voter that granted the hold to 9, with `ranking`.
pub(super) fn held(salt: Option<&GroupSalt>) -> HoldVoter {
    let mut v = HoldVoter::new();
    if let Some(salt) = salt {
        v = v.with_ranking(salt.clone(), b"lead");
    }
    v.handle(9, &grant(1, 1));
    v
}

/// Asks `v` for a pre-vote of each of `from`, and keeps what waits.
pub(super) fn ask(v: &mut HoldVoter, from: &[WorkerId]) -> Vec<HoldReply> {
    let mut replies = Vec::new();
    for &f in from {
        let request = pre_vote(1);
        let reply = v.vote(f, &request, false).reply;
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
        waits: false,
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
    let (told, reply) = v.due().expect("30 hears that 9 holds again");
    assert_eq!(told, 30);
    assert!(
        matches!(
            reply,
            HoldReply::PreVote {
                refusal: Some(Refusal::Held { holder: 9 }),
                ..
            }
        ),
        "{reply:?}"
    );
    assert_eq!(v.due(), None, "9 holds");
    let release = HoldRequest::Release {
        round: r(2),
        token: token(1),
        successor: None,
        version: 0,
        waits: false,
    };
    v.handle(9, &release);
    let (named, reply) = v.due().expect("10 is named");
    assert_eq!(named, 10);
    assert!(yes(&reply));
    assert_eq!(v.named(), Some(10));
    assert!(v.waiting().any(|w| w == 30), "30 waits again");
    assert_eq!(v.due(), None, "10 ranks first");
}

/// 10 asks while 30 holds here, and waits. 30 asks again itself and is
/// named, as the holder; then its release comes, of a round older than
/// that pre-vote, as one sent again after a heal, which ends no naming
/// (rule 7k). The voter is free, and names 10, which ranks before 30, in
/// its place: otherwise 10 would wait here for a word that no event
/// brings, while 30 waits at voters that name 10.
#[test]
fn a_free_voter_names_a_waiter_refused_while_the_holder_held_in_its_place() {
    let mut v = HoldVoter::new();
    v.handle(30, &grant(1, 1));
    assert!(matches!(
        ask(&mut v, &[10])[0],
        HoldReply::PreVote {
            refusal: Some(Refusal::Held { holder: 30 }),
            ..
        }
    ));
    let reply = v.handle(30, &pre_vote(4));
    assert!(matches!(reply, HoldReply::PreVote { refusal: None, .. }));
    assert_eq!(v.named(), Some(30));
    let release = HoldRequest::Release {
        round: r(3),
        token: token(1),
        successor: None,
        version: 0,
        waits: true,
    };
    v.handle(30, &release);
    let (named, reply) = v.due().expect("10 is named");
    assert_eq!(named, 10);
    assert!(matches!(reply, HoldReply::PreVote { refusal: None, .. }));
    assert_eq!(v.named(), Some(10));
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
        waits: false,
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
    let reply = v.vote(10, &newer, false).reply;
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
        waits: false,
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

/// A handover makes 10 the holder while its pre-vote of round 3 waits:
/// the voter tells it so and lets that pre-vote go. 10 releases, the
/// voter names 5, and a copy of the pre-vote of round 3 comes, as 10 asks
/// again over the next link once the link that took the first closed:
/// refused `named`, it waits here, as the answer to the first may be lost
/// with its link, and 10 would otherwise wait here for nothing. If 10 no
/// longer waits there, the voter's next word of it ends it: 10 withdraws
/// a round that is over, on that word, with no timer.
#[test]
fn a_copy_of_a_pre_vote_let_go_answered_waits_as_it_is_answered() {
    let mut v = held(None);
    let first = pre_vote(3);
    let reply = v.vote(10, &first, false).reply;
    v.take_pre_vote(10, 0, &first, &reply);
    let handover = HoldRequest::Release {
        round: r(2),
        token: token(1),
        successor: Some(Holder {
            worker: 10,
            incarnation: 1,
        }),
        version: 0,
        waits: false,
    };
    v.handle(9, &handover);
    assert_eq!(v.due().map(|(w, _)| w), Some(10), "10 is told it holds");
    assert_eq!(v.kept_round(10), None);
    let release = HoldRequest::Release {
        round: r(2),
        token: v.durable.highest,
        successor: None,
        version: 0,
        waits: false,
    };
    v.handle(10, &release);
    assert_eq!(v.holding(), None);
    ask(&mut v, &[5]);
    assert_eq!(v.named(), Some(5));
    let reply = v.vote(10, &first, false).reply;
    assert!(matches!(
        reply,
        HoldReply::PreVote {
            refusal: Some(Refusal::Named { holder: 5 }),
            ..
        }
    ));
    v.take_pre_vote(10, 1, &first, &reply);
    assert_eq!(v.kept_round(10), Some(r(3)), "the copy waits as answered");
    assert_eq!(v.link(10), Some(1));
    // If 10 no longer waits there, as the answer of the first came last,
    // the voter's next word of that pre-vote ends it: named once 5 is
    // done, 10 withdraws a round that is over (candidate side:
    // `a_candidate_ignores_foreign_and_repeated_replies`), and nothing of
    // 10 waits or is named here.
    v.withdraw(5, r(1));
    let (named, yes) = v.due().expect("the copy is answered");
    assert_eq!(named, 10);
    assert!(matches!(yes, HoldReply::PreVote { round, refusal: None, .. } if round == r(3)));
    v.withdraw(10, r(3));
    assert_eq!(v.kept_round(10), None);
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
    let reply = v.vote(order[1], &newer, false).reply;
    v.take_pre_vote(order[1], 0, &newer, &reply);
    assert_eq!(v.named(), Some(order[1]));
    ask(&mut v, &[order[0]]);
    assert_eq!(v.named(), Some(order[0]));
    let late = pre_vote(1);
    let reply = v.vote(order[1], &late, false).reply;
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
    let reply = v.vote(10, &newer, false).reply;
    v.take_pre_vote(10, 0, &newer, &reply);
    assert_eq!(v.named(), Some(10));
    v.handle(10, &grant(3, 2));
    assert_eq!(v.named(), None);
    let late = pre_vote(1);
    let reply = v.vote(10, &late, false).reply;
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
        let reply = v.vote(20, &request, false).reply;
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

/// A holder that does not know voter 3's key confirms, and 3 has not
/// answered yet. It sends 3 no probe while the confirm is under way, nor
/// when its link to 3 closes and the confirm goes again: a probe of a
/// later round that came first would leave the confirm unkept at 3. Once
/// the confirm ends, it probes 3.
#[test]
fn a_candidate_probes_no_voter_while_a_round_is_under_way() {
    let mut w = World::new(&[(20, 1)]);
    w.down.insert(3);
    w.rounds(3);
    assert_eq!(w.holders().len(), 1);
    assert!(!w.cands[&20].voter_keys().contains_key(&3));
    w.down.remove(&3);
    w.slow.extend([2, 3]);
    let probes = |out: &[Output]| {
        out.iter()
            .filter(|o| {
                matches!(
                    o,
                    Output::Request(_, HoldRequest::PreVote { probe: true, .. })
                )
            })
            .count()
    };
    let c = w.cands.get_mut(&20).unwrap();
    let out = c.confirm();
    w.run(20, out);
    let c = w.cands.get_mut(&20).unwrap();
    assert_eq!(
        probes(&c.probe()),
        0,
        "a probe while the confirm is under way"
    );
    let again = c.link_closed(3);
    assert!(
        again
            .iter()
            .any(|o| matches!(o, Output::Request(3, HoldRequest::Confirm { .. }))),
        "{again:?}"
    );
    assert_eq!(probes(&again), 0, "{again:?}");
    assert_eq!(
        probes(&c.probe()),
        0,
        "a probe while the confirm is under way"
    );
    w.slow.remove(&2);
    let out = w.cands.get_mut(&20).unwrap().link_closed(2);
    w.run(20, out);
    let c = w.cands.get_mut(&20).unwrap();
    let out = c.probe();
    assert_eq!(probes(&out), 1, "{out:?}");
    assert!(matches!(out[..], [Output::Request(3, _)]), "{out:?}");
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
/// When the ranks change and 10 now ranks before 20, 10 tells 20 again
/// with its new one: 20, which took the old rank for a worse one, may now
/// make way. Only a member named in the attempt hears it, and the rank
/// alone changes nothing: a holder that ranks before 10 is told nothing
/// again.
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
    assert!(c.set_rank(1).is_empty(), "the rank alone tells nobody");
    assert_eq!(c.named_holders(), vec![20]);
    assert_eq!(told(&c.tell_rank(20), 1), 1, "its new rank");
    assert!(c.tell_rank(30).is_empty(), "a member not named");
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
    let reply = v.vote(10, &request, false).reply;
    v.take_pre_vote(10, 0, &request, &reply);
    assert_eq!(v.waiting().collect::<Vec<_>>(), vec![10]);
    v.withdraw(10, r(2));
    let late = pre_vote(1);
    let reply = v.vote(10, &late, false).reply;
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
        let reply = v.vote(10, &request, false).reply;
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
    let reply = v.vote(30, &current, false).reply;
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
    let reply = v.vote(10, &again, false).reply;
    v.take_pre_vote(10, 0, &again, &reply);
    assert!(
        yes(&reply),
        "a better-ranked member that asks is named at once"
    );
    assert_eq!(v.named(), Some(10));
}

/// Nobody holds, but the voter keeps a tenure of 9 that may still be held,
/// and 9's lifetime is not over: 10's pre-vote, asked under the voter's
/// version, is refused for 9 and waits. It hears no `behind`, on which it
/// would ask again at once under the same version, be refused for 9 and
/// wait again, for ever, while no time passes.
#[test]
fn a_waiter_that_an_open_tenure_blocks_hears_no_behind() {
    let open = OpenTenure {
        tenure: Tenure {
            token: token(1),
            holder: lifetime(9),
        },
        proven: false,
        signs: false,
    };
    let mut v = HoldVoter::from_durable(VoterDurable {
        highest: token(1),
        released: true,
        open: vec![open],
        ..VoterDurable::default()
    });
    let replies = ask(&mut v, &[10]);
    let held = Some(Refusal::Held { holder: 9 });
    assert!(
        matches!(replies[..], [HoldReply::PreVote { refusal, .. }] if refusal == held),
        "{replies:?}"
    );
    assert_eq!(v.kept_round(10), Some(r(1)));
    assert_eq!(v.due(), None);
    assert_eq!(v.kept_round(10), Some(r(1)), "it still waits");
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
    let reply = v.vote(10, &request, false).reply;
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
    let reply = v.vote(10, &first, false).reply;
    v.take_pre_vote(10, 1, &first, &reply);
    let again = pre_vote(2);
    let reply = v.vote(10, &again, false).reply;
    v.take_pre_vote(10, 2, &again, &reply);
    v.link_closed(10, 1);
    assert_eq!(v.kept_round(10), Some(r(2)), "it came on link 2");
    assert_eq!(v.link(10), Some(2));
    v.link_closed(10, 2);
    assert_eq!(v.kept_round(10), None);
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
