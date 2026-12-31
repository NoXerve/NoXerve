//! Lifetimes that a voter takes for dead: a verdict ends one lifetime
//! alone, and a pre-vote of a lifetime taken for dead waits nowhere.

use super::waits::{ask, held};
use super::*;

/// A voter that takes a lifetime for dead refuses its pre-vote with
/// `dead` and keeps nothing of it, also while another member holds; one
/// that dies while it waits hears so and is never named. Once the verdict
/// is taken back, or the member runs a new lifetime, it is answered as
/// any candidate.
#[test]
fn a_lifetime_taken_for_dead_is_refused_and_waits_nowhere() {
    let dead = |reply: &HoldReply| {
        matches!(
            reply,
            HoldReply::PreVote {
                refusal: Some(Refusal::Dead),
                ..
            }
        )
    };
    let mut v = held(None);
    v.lifetime(20, 1);
    v.verdict(20, Verdict::Dead);
    assert!(dead(&ask(&mut v, &[20])[0]));
    assert_eq!(v.waiting().count(), 0);
    assert_eq!(v.kept_round(20), None);
    // Free to grant: still refused, and named nowhere.
    v.verdict(9, Verdict::Dead);
    assert!(dead(&ask(&mut v, &[20])[0]));
    assert_eq!(v.due(), None);
    assert_eq!(v.named(), None);
    // Taken back: the same lifetime is answered yes, and named.
    let mut alive = v.clone();
    alive.verdict(20, Verdict::Alive);
    let reply = ask(&mut alive, &[20]).remove(0);
    assert!(matches!(reply, HoldReply::PreVote { refusal: None, .. }));
    assert_eq!(alive.named(), Some(20));
    // A new lifetime is alive, whatever the verdict on the old one.
    v.lifetime(20, 2);
    let request = HoldRequest::PreVote {
        round: RoundId {
            incarnation: 2,
            seq: 1,
        },
        version: 0,
        probe: false,
    };
    let reply = v.handle(20, &request);
    assert!(matches!(reply, HoldReply::PreVote { refusal: None, .. }));
    assert_eq!(v.named(), Some(20));
    // A waiter that dies while it waits hears so, and is never named.
    let mut v = held(None);
    v.lifetime(30, 1);
    ask(&mut v, &[30]);
    assert_eq!(v.waiting().collect::<Vec<_>>(), vec![30]);
    v.verdict(30, Verdict::Dead);
    let (to, reply) = v.due().unwrap();
    assert_eq!(to, 30);
    assert!(dead(&reply));
    assert_eq!(v.waiting().count(), 0);
    v.verdict(9, Verdict::Dead);
    assert_eq!(v.due(), None);
    assert_eq!(v.named(), None);
}

/// A grant or a confirm of a lifetime taken for dead is refused with
/// `dead` before any check, as its pre-vote is: a copy of the grant the
/// voter gave that lifetime too, which counts no more, and a confirm that
/// would take a grant the voter missed. Another lifetime of the member is
/// answered as before.
#[test]
fn a_grant_or_confirm_of_a_lifetime_taken_for_dead_is_refused() {
    let confirm = |seq, epoch| HoldRequest::Confirm {
        round: r(seq),
        token: token(epoch),
        version: 0,
        certificate: None,
    };
    let mut v = held(None);
    v.verdict_on(9, 1, Verdict::Dead);
    assert_eq!(refusal(&v.handle(9, &grant(1, 1))), Some(Refusal::Dead));
    assert_eq!(refusal(&v.handle(9, &confirm(1, 1))), Some(Refusal::Dead));
    assert_eq!(refusal(&v.handle(9, &confirm(1, 2))), Some(Refusal::Dead));
    // Another member is not held from: the dead holder's epoch is over.
    assert_eq!(refusal(&v.handle(10, &grant(1, 2))), None);
    // A later lifetime of the dead one is not refused for it.
    let mut v = held(None);
    v.verdict_on(9, 1, Verdict::Dead);
    let later = HoldRequest::Grant {
        round: RoundId {
            incarnation: 2,
            seq: 1,
        },
        token: token(2),
        version: 0,
    };
    assert_ne!(refusal(&v.handle(9, &later)), Some(Refusal::Dead));
}
