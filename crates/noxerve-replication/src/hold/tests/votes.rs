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

/// A voter that membership declared gone is out of reach as well: the
/// attempt ends on that event, though every request to it went out.
#[test]
fn an_attempt_ends_once_too_few_voters_are_left() {
    let mut c = HoldCandidate::new(10, 1, config(), 0);
    requests(c.tick());
    c.voters_gone(&[3, 9].into());
    assert!(c.is_attempting(), "two of three can still vote");
    c.voters_gone(&[2].into());
    assert!(!c.is_attempting());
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

/// The voters 1, 2 and 3, of which 3 is proved to lie after it voted. Its
/// vote then counts no more in the round under way.
struct Liar(BTreeMap<WorkerId, HoldVoter>);

impl Liar {
    fn key() -> VoterKey {
        Key(3).bytes()
    }

    /// A candidate that asked for the hold, and its first requests.
    fn asks() -> (Self, HoldCandidate, BTreeMap<WorkerId, HoldRequest>) {
        let voters = [1, 2, 3].map(|v| (v, HoldVoter::new())).into();
        let mut c = HoldCandidate::new(10, 1, config(), 0);
        let asked = requests(c.tick());
        (Self(voters), c, asked)
    }

    /// `voter` answers its request of `asked`.
    fn answer(
        &mut self,
        c: &mut HoldCandidate,
        asked: &BTreeMap<WorkerId, HoldRequest>,
        voter: WorkerId,
    ) -> Vec<Output> {
        let reply = (self.0.get_mut(&voter).unwrap()).handle(10, &asked[&voter]);
        c.handle(voter, sign(voter, 10, reply))
    }

    /// A holder by the votes of 1 and 3.
    fn holds() -> (Self, HoldCandidate) {
        let (mut voters, mut c, asked) = Self::asks();
        voters.answer(&mut c, &asked, 1);
        let asked = requests(voters.answer(&mut c, &asked, 3));
        voters.answer(&mut c, &asked, 1);
        voters.answer(&mut c, &asked, 3);
        assert_eq!(c.holding(), Some(token(1)));
        (voters, c)
    }

    fn voted(certificate: &Certificate) -> bool {
        certificate.votes.iter().any(|v| v.key == Self::key())
    }
}

#[test]
fn an_attempt_does_not_count_a_vote_of_a_voter_that_lied() {
    for lies_at_once in [true, false] {
        let (mut voters, mut c, mut asked) = Liar::asks();
        if lies_at_once {
            voters.answer(&mut c, &asked, 3);
            c.evict(Liar::key());
            assert_eq!(voters.answer(&mut c, &asked, 1), vec![]);
            asked = requests(voters.answer(&mut c, &asked, 2));
        } else {
            voters.answer(&mut c, &asked, 1);
            asked = requests(voters.answer(&mut c, &asked, 2));
            voters.answer(&mut c, &asked, 3);
            c.evict(Liar::key());
        }
        assert!(matches!(asked[&1], HoldRequest::Grant { .. }));
        assert_eq!(voters.answer(&mut c, &asked, 1), vec![]);
        voters.answer(&mut c, &asked, 2);
        assert!(!Liar::voted(c.certificate().expect("two honest votes")));
    }
}

#[test]
fn an_attempt_ends_when_the_voter_it_needed_lied() {
    let (mut voters, mut c, asked) = Liar::asks();
    c.unreachable(2, asked[&2].round());
    voters.answer(&mut c, &asked, 3);
    assert!(c.is_attempting());
    c.evict(Liar::key());
    assert!(!c.is_attempting());
}

#[test]
fn a_holder_confirms_without_a_voter_that_lied() {
    let (mut voters, mut c) = Liar::holds();
    let asked = requests(c.confirm());
    voters.answer(&mut c, &asked, 3);
    c.evict(Liar::key());
    assert_eq!(voters.answer(&mut c, &asked, 1), vec![]);
    let confirmed = Output::Event(HoldEvent::Confirmed { token: token(1) });
    assert_eq!(voters.answer(&mut c, &asked, 2), vec![confirmed]);
    // The liar's vote was in its certificate: it has another one now, which
    // workers that know of the lie take.
    let certificate = c.certificate().unwrap();
    assert!(!Liar::voted(certificate) && c.certified(certificate));

    // It stops when one of the two others has refused.
    let (mut voters, mut c) = Liar::holds();
    let asked = requests(c.confirm());
    let refused = HoldReply::Refused {
        round: asked[&2].round(),
        refusal: Refusal::Superseded,
        highest: token(1),
    };
    c.handle(2, sign(2, 10, refused));
    voters.answer(&mut c, &asked, 3);
    c.evict(Liar::key());
    assert_eq!(c.holding(), None);
}

#[test]
fn a_handover_does_not_count_a_vote_of_a_voter_that_lied() {
    let (mut voters, mut c) = Liar::holds();
    let asked = requests(c.hand_over(lifetime(20)));
    voters.answer(&mut c, &asked, 3);
    c.evict(Liar::key());
    assert_eq!(voters.answer(&mut c, &asked, 1), vec![]);
    let out = voters.answer(&mut c, &asked, 2);
    let handed = out.iter().find_map(|o| match o {
        Output::Event(HoldEvent::HandedOver { certificate, .. }) => Some(certificate),
        _ => None,
    });
    assert!(!Liar::voted(handed.expect("handed over by 1 and 2")));
}

/// A handover that waits while the candidate reads the voters is taken only
/// if its certificate still stands.
#[test]
fn a_handover_held_back_falls_with_the_voter_that_lied() {
    for lied in [false, true] {
        let (mut voters, mut c, asked) = Liar::asks();
        let votes = [1, 3]
            .map(|v| SignedVote::sign(&Instance::default(), 0, token(4), lifetime(10), &Key(v)));
        let take_over = PeerMessage::TakeOver {
            token: token(4),
            certificate: Some(Certificate::from_votes(token(4), lifetime(10), votes)),
            version: 0,
            back: false,
        };
        c.handle_peer(20, take_over);
        assert_eq!(c.holding(), None, "no voter answered yet");
        if lied {
            c.evict(Liar::key());
        }
        voters.answer(&mut c, &asked, 1);
        voters.answer(&mut c, &asked, 2);
        assert_eq!(c.holding().is_some(), !lied);
    }
}
