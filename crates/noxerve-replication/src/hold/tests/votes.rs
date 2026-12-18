//! When an attempt ends: by its votes, or once too few voters can vote.

use super::*;

#[test]
fn a_vote_counts_however_late_it_comes() {
    let mut voters: BTreeMap<WorkerId, HoldVoter> = [1, 2, 3].map(|v| (v, HoldVoter::new())).into();
    let mut c = HoldCandidate::new(10, 1, config(), 0);
    // The answers to each round come a thousand rounds after it began,
    // however often it was asked again meanwhile.
    for _ in 0..2 {
        let asked = requests(c.tick());
        let asked = if asked.is_empty() {
            requests(
                std::iter::repeat_with(|| c.tick())
                    .find(|o| !o.is_empty())
                    .unwrap(),
            )
        } else {
            asked
        };
        let round = asked[&1].round();
        for _ in 0..1_000 {
            assert!(requests(c.tick()).values().all(|r| r.round() == round));
        }
        assert!(c.is_attempting());
        for (v, req) in asked {
            let reply = voters.get_mut(&v).unwrap().handle(10, &req);
            c.handle(v, sign(v, 10, reply));
        }
    }
    assert_eq!(c.holding(), Some(token(1)));
}

#[test]
fn an_attempt_ends_once_too_few_voters_can_be_reached() {
    let mut c = HoldCandidate::new(10, 1, config(), 0);
    let first = requests(c.tick())[&1].round();
    c.unreachable(3, first);
    c.unreachable(3, first);
    c.unreachable(9, first);
    assert!(c.is_attempting(), "two of three can still vote");
    c.unreachable(2, first);
    assert!(!c.is_attempting());
    // What an earlier round did not reach says nothing about the next one.
    let next = loop {
        if let Some(req) = requests(c.tick()).get(&1) {
            break req.round();
        }
    };
    c.unreachable(1, first);
    c.unreachable(2, first);
    assert!(c.is_attempting());
    // A voter that lied has no vote: with one more out of reach, the
    // attempt ends at the next round.
    c.unreachable(3, next);
    assert!(c.is_attempting());
    let reply = HoldVoter::new().handle(
        10,
        &HoldRequest::PreVote {
            round: next,
            version: 0,
        },
    );
    c.evict(sign(2, 10, reply).key);
    c.tick();
    assert!(!c.is_attempting());
}
