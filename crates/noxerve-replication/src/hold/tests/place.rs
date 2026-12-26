//! A member that makes way keeps its place: its release with `waits`
//! names it again at the voters that take it.

use super::*;

fn release(seq: u64, epoch: u64, waits: bool) -> HoldRequest {
    HoldRequest::Release {
        round: r(seq),
        token: token(epoch),
        successor: None,
        version: 0,
        waits,
    }
}

fn yes(reply: &HoldReply) -> bool {
    matches!(reply, HoldReply::PreVote { refusal: None, .. })
}

/// A voter that named 20, and refused 30 naming it, grants 20, which then
/// makes way elsewhere and releases. With `waits`, the voter names 20
/// again, and 30 waits on: woken, it would ask in vain while 20 asks
/// again. 20's next pre-vote takes the naming's place; once 20 withdraws,
/// 30 is named. Without `waits`, 30 is named at once.
#[test]
fn a_member_that_makes_way_keeps_its_place_at_a_voter_that_took_its_release() {
    for waits in [true, false] {
        let mut v = HoldVoter::new();
        assert!(yes(&v.handle(20, &pre_vote(1))));
        assert_eq!(
            refusal(&v.handle(30, &pre_vote(1))),
            Some(Refusal::Named { holder: 20 })
        );
        assert!(matches!(
            v.handle(20, &grant(1, 1)),
            HoldReply::Granted { .. }
        ));
        while v.due().is_some() {}
        assert!(matches!(
            v.handle(20, &release(2, 1, waits)),
            HoldReply::Released { .. }
        ));
        if !waits {
            assert_eq!(v.due().map(|(w, _)| w), Some(30));
            continue;
        }
        assert_eq!(v.named(), Some(20));
        assert_eq!(v.due(), None, "30 waits on");
        assert_eq!(
            refusal(&v.handle(30, &pre_vote(2))),
            Some(Refusal::Named { holder: 20 })
        );
        assert!(yes(&v.handle(20, &pre_vote(3))), "its own place");
        assert_eq!(v.named(), Some(20));
        v.withdraw(20, r(3));
        assert_eq!(v.due().map(|(w, _)| w), Some(30));
    }
}

/// A naming that a release with `waits` kept ends as any other: a
/// better-ranked member that asks is named in its place, and the member
/// that made way has no pre-vote there to wait again; nor does one that
/// a voter took for dead.
#[test]
fn a_kept_place_gives_way_to_a_better_member_and_leaves_nothing_waiting() {
    let mut v = HoldVoter::new();
    v.handle(20, &pre_vote(1));
    v.handle(20, &grant(1, 1));
    v.handle(20, &release(2, 1, true));
    assert_eq!(v.named(), Some(20));
    assert!(yes(&v.handle(10, &pre_vote(1))));
    assert_eq!(v.named(), Some(10));
    assert_eq!(v.waiting().count(), 0, "20 asked nothing here");
    // A better waiter there already: the release keeps no place.
    let mut v = HoldVoter::new();
    v.handle(20, &pre_vote(1));
    v.handle(20, &grant(1, 1));
    assert_eq!(
        refusal(&v.handle(10, &pre_vote(1))),
        Some(Refusal::Held { holder: 20 })
    );
    while v.due().is_some() {}
    v.handle(20, &release(2, 1, true));
    assert_eq!(v.due().map(|(w, _)| w), Some(10));
}

/// 20's grant is refused at voter 1, which names 10, and superseded at
/// voter 3: it makes way, and releases at voter 2 with `waits`, as it
/// wants the hold still. Its program then gives up: it withdraws at every
/// voter, as one that took that release names it.
#[test]
fn a_member_that_made_way_and_gives_up_leaves_its_place() {
    let mut c = HoldCandidate::new(20, 1, config(), 1);
    let mut grants = Vec::new();
    for o in c.resume() {
        if let Output::Request(v, HoldRequest::PreVote { round, .. }) = o {
            let reply = HoldReply::PreVote {
                round,
                refusal: None,
                highest: token(0),
            };
            grants.extend(c.handle(v, sign(v, 20, reply)));
        }
    }
    let Some(&Output::Request(
        _,
        HoldRequest::Grant {
            round, token: t, ..
        },
    )) = grants.first()
    else {
        panic!("{grants:?}");
    };
    let named = HoldReply::Refused {
        round,
        refusal: Refusal::Named { holder: 10 },
        highest: token(0),
    };
    let superseded = HoldReply::Refused {
        round,
        refusal: Refusal::Superseded,
        highest: token(5),
    };
    c.handle(1, sign(1, 20, named));
    let granted = HoldReply::Granted {
        round,
        token: t,
        holder: Holder {
            worker: 20,
            incarnation: 1,
        },
    };
    c.handle(2, sign(2, 20, granted));
    let out = c.handle(3, sign(3, 20, superseded));
    let released = |o: &Output| match o {
        Output::Request(v, HoldRequest::Release { waits, round, .. }) => Some((*v, *waits, *round)),
        _ => None,
    };
    let releases: Vec<_> = out.iter().filter_map(released).collect();
    assert!(
        releases.iter().any(|&(v, waits, _)| v == 2 && waits),
        "{out:?}"
    );
    assert!(releases.iter().all(|&(v, ..)| v != 1), "{out:?}");
    let round = releases[0].2;
    c.set_wish(Wish::Nothing);
    let mut out = Vec::new();
    for v in [2, 3] {
        out.extend(c.handle(v, sign(v, 20, HoldReply::Released { round })));
    }
    out.extend(c.abandon());
    let withdrawn: BTreeSet<WorkerId> = (out.iter())
        .filter_map(|o| match o {
            Output::Withdraw(v, _) => Some(*v),
            _ => None,
        })
        .collect();
    assert_eq!(withdrawn, BTreeSet::from([1, 2, 3]), "{out:?}");
}

/// A release with `waits` that comes after a newer pre-vote of its member,
/// as one sent again over the next link, takes nothing's place: that
/// pre-vote waits on, and the voter, free again as the holder's lifetime
/// ended, names it as of its own round. Named as of the release, the member would withdraw that answer
/// to a round that is over, and its pre-vote would be gone where it
/// believes that it waits.
#[test]
fn a_late_release_leaves_a_newer_pre_vote_of_its_member_waiting() {
    let mut v = HoldVoter::new();
    v.handle(10, &pre_vote(1));
    v.handle(10, &grant(1, 1));
    assert_eq!(
        refusal(&v.handle(20, &pre_vote(5))),
        Some(Refusal::Held { holder: 10 })
    );
    while v.due().is_some() {}
    // The holder's lifetime ends: the voter is free, and takes the release.
    v.lifetime(10, r(1).incarnation + 1);
    assert!(matches!(
        v.handle(20, &release(4, 2, true)),
        HoldReply::Released { .. }
    ));
    assert_eq!(v.kept_round(20), Some(r(5)));
    match v.due() {
        Some((20, HoldReply::PreVote { round, refusal, .. })) => {
            assert_eq!(round, r(5), "named as of its own round");
            assert_eq!(refusal, None);
        }
        other => panic!("20 is named as of its pre-vote: {other:?}"),
    }
}

/// A release with `waits` that comes after a newer pre-vote of its member
/// that the voter answered, and kept nowhere, takes nothing's place either:
/// its member asked again since. Named as of the release, a member that
/// then gave up would be named for good, and every worse-ranked waiter
/// there would wait for it.
#[test]
fn a_late_release_names_nobody_once_a_newer_pre_vote_was_answered() {
    let mut v = HoldVoter::new();
    v.handle(10, &pre_vote(1));
    v.handle(10, &grant(1, 1));
    // The holder's lifetime ends: the voter is free.
    v.lifetime(10, r(1).incarnation + 1);
    v.stored(v.observe_version(1).expect("a newer version"));
    // 20 asks, behind the version: the voter answers, and keeps that
    // pre-vote nowhere.
    assert_eq!(
        refusal(&v.handle(20, &pre_vote(5))),
        Some(Refusal::Behind { version: 1 })
    );
    assert_eq!(v.kept_round(20), None);
    // A release of 20 with `waits`, sent before, comes now.
    assert!(matches!(
        v.handle(20, &release(4, 2, true)),
        HoldReply::Released { .. }
    ));
    assert_eq!(v.named(), None);
    assert_eq!(v.kept_round(20), None);
}

/// The same once the voter answers a waiting pre-vote `behind` later, as
/// a second answer, and keeps it nowhere: here once the holder's lifetime
/// ends and the voter is free, under a newer state version than the
/// waiter's. A late release with `waits` of an older round names nobody.
#[test]
fn a_late_release_names_nobody_once_a_waiter_was_told_it_is_behind() {
    let mut v = HoldVoter::new();
    v.handle(10, &pre_vote(1));
    v.handle(10, &grant(1, 1));
    assert_eq!(
        refusal(&v.handle(20, &pre_vote(5))),
        Some(Refusal::Held { holder: 10 })
    );
    while v.due().is_some() {}
    v.stored(v.observe_version(1).expect("a newer version"));
    while v.due().is_some() {}
    assert_eq!(v.kept_round(20), Some(r(5)), "it waits while 10 holds");
    v.lifetime(10, r(1).incarnation + 1);
    match v.due() {
        Some((20, HoldReply::PreVote { round, refusal, .. })) => {
            assert_eq!(round, r(5));
            assert_eq!(refusal, Some(Refusal::Behind { version: 1 }));
        }
        other => panic!("20 hears that it is behind: {other:?}"),
    }
    assert_eq!(v.kept_round(20), None);
    assert!(matches!(
        v.handle(20, &release(4, 2, true)),
        HoldReply::Released { .. }
    ));
    assert_eq!(v.named(), None);
    assert_eq!(v.kept_round(20), None);
}

/// A pre-vote refused `behind` and kept nowhere does not stop the grant
/// of that round from waiting once refused `named`: the candidate caught
/// up, won its pre-vote round elsewhere, and makes way here, so the
/// voter's next word must reach it.
#[test]
fn a_grant_refused_named_waits_after_its_pre_vote_was_told_it_is_behind() {
    let mut v = HoldVoter::new();
    v.stored(v.observe_version(1).expect("a newer version"));
    assert_eq!(
        refusal(&v.handle(20, &pre_vote(5))),
        Some(Refusal::Behind { version: 1 })
    );
    let caught_up = |seq| HoldRequest::PreVote {
        round: r(seq),
        version: 1,
        probe: false,
    };
    assert!(yes(&v.handle(10, &caught_up(1))));
    let grant = HoldRequest::Grant {
        round: r(5),
        token: token(1),
        version: 1,
    };
    assert_eq!(
        refusal(&v.handle(20, &grant)),
        Some(Refusal::Named { holder: 10 })
    );
    assert_eq!(v.kept_round(20), Some(r(5)), "its grant's round waits");
}

/// Which plant the test of a member that gives up while voters are down
/// sets.
#[derive(Clone, Copy, Debug, PartialEq)]
enum GivesUp {
    Honest,
    LeavesNoPlace,
    StaleWaits,
}

/// Voters 2 and 3 are down as 10's grant goes out: its attempt fails, and
/// its release, with `waits`, reaches voter 1 alone, which names it. 10's
/// program then gives up. Voter 2 comes back and takes the release, which
/// ends: 10 withdraws at every voter, and 1 names it no more; 3 is still
/// down and hears nothing. Voter 3 comes back, and takes the release
/// again, without `waits` now. With voter 2 down, 20 asks, and gets the
/// hold from 1 and 3. Planted, one of them names 10 still, and 20 waits
/// on it for good: 10 withdraws nowhere, or the release goes to 3 again
/// with the `waits` it was first sent with. Returns who holds at the end.
fn gives_up_while_voters_are_down(plant: GivesUp) -> Vec<(WorkerId, Stamp)> {
    let mut w = World::new(&[(10, 0), (20, 1)]);
    let c = w.cands.get_mut(&20).unwrap();
    c.set_wish(Wish::Nothing);
    let c = w.cands.get_mut(&10).unwrap();
    c.leaves_no_place = plant == GivesUp::LeavesNoPlace;
    c.stale_waits = plant == GivesUp::StaleWaits;
    // The pre-votes, each answered yes; the grants are held back.
    let mut grants = Vec::new();
    for o in c.resume() {
        if let Output::Request(v, req) = o {
            let reply = w.voters.get_mut(&v).unwrap().handle(10, &req);
            let c = w.cands.get_mut(&10).unwrap();
            grants.extend(c.handle(v, sign(v, 10, reply)));
        }
    }
    assert!(
        grants
            .iter()
            .any(|o| matches!(o, Output::Request(1, HoldRequest::Grant { .. })))
    );
    w.down.extend([2, 3]);
    w.run(10, grants);
    assert!(w.cands[&10].waits_for_release(), "it releases");
    assert_eq!(w.voters[&1].named(), Some(10), "its place is kept");
    w.cands.get_mut(&10).unwrap().set_wish(Wish::Nothing);
    act(&mut w, HoldCandidate::abandon);
    w.down.remove(&2);
    act(&mut w, |c| c.voter_back(2));
    assert!(w.cands[&10].is_idle(), "the release ended");
    w.down.remove(&3);
    act(&mut w, |c| c.voter_back(3));
    w.down.insert(2);
    w.cands.get_mut(&20).unwrap().set_wish(Wish::Hold);
    w.rounds(4);
    w.holders()
}

#[test]
fn a_member_that_gives_up_while_voters_are_down_leaves_its_place() {
    assert_eq!(
        gives_up_while_voters_are_down(GivesUp::Honest),
        vec![(20, token(2))]
    );
    for plant in [GivesUp::LeavesNoPlace, GivesUp::StaleWaits] {
        let holders = gives_up_while_voters_are_down(plant);
        assert!(holders.is_empty(), "{plant:?}: {holders:?}");
    }
}
