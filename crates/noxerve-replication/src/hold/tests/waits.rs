//! Pre-votes that wait at a voter, and the one it names.

use super::*;
use noxerve_placement::GroupSalt;

fn pre_vote(seq: u64) -> HoldRequest {
    HoldRequest::PreVote {
        round: r(seq),
        version: 0,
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
        v.take_pre_vote(f, &request, &reply);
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
        v.link_closed(order[0]);
        let (next, _) = v.due().unwrap();
        assert_eq!(next, order[1]);
    }
}

#[test]
fn a_waiter_whose_link_closes_is_not_named() {
    let mut v = held(None);
    ask(&mut v, &[10, 20]);
    v.link_closed(10);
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
            refusal: Some(Refusal::Held { holder }),
            ..
        } if holder == order[1]
    ));
    let better = ask(&mut v, &[order[0]]);
    assert!(matches!(
        better[0],
        HoldReply::PreVote { refusal: None, .. }
    ));
    assert_eq!(v.named(), Some(order[0]));
    assert_eq!(v.waiting().collect::<Vec<_>>(), vec![order[2]]);
}

/// A candidate whose pre-vote waits at a voter probes no voter for its
/// key: the probe's pre-vote would take the place of the waiting one, and
/// its withdrawal would end that too, while the candidate counts on it.
#[test]
fn an_attempt_under_way_sends_no_probe() {
    let mut c = HoldCandidate::new(10, 1, HoldConfig::new([1, 2, 3]).unwrap(), 1);
    assert_eq!(c.probe().len(), 3, "idle, it knows no key");
    let asked = c.resume();
    assert_eq!(asked.len(), 3);
    assert!(c.is_attempting());
    assert!(c.probe().is_empty());
}
