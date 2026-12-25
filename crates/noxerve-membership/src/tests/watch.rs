//! A member that left watches only the members it still has messages for.

use super::*;

/// Asked about 2, the others cannot reach it either and say so; every
/// other ping is answered.
fn two_is_silent(round: u64, o: &Outgoing) -> Vec<(WorkerId, Message)> {
    match o.message {
        Message::Ping { target: 2, .. } => vec![],
        Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
        Message::PingReq { target: 2, seq, .. } => vec![(o.to.expect("helper"), nack(round, seq))],
        _ => vec![],
    }
}

/// A member that left and watches a silent member finds it dead, as it
/// would have before it left, and probes nobody else: it pings the watched
/// member, asks helpers about it, and exchanges no list.
#[test]
fn a_member_that_left_finds_a_silent_watched_member_dead() {
    let mut m = with_members(2..=5);
    m.leave();
    m.watch(BTreeSet::from([2]));
    let mut about = BTreeSet::new();
    let events = drive(&mut m, 120, |round, o| {
        match o.message {
            Message::Ping { target, .. } | Message::PingReq { target, .. } => {
                about.insert(target);
            }
            Message::Sync { .. } => panic!("a member that left sent its list"),
            _ => {}
        }
        two_is_silent(round, o)
    });
    assert_eq!(about, BTreeSet::from([2]), "it probed others than 2");
    assert!(events.contains(&Event::Died(2, None)), "{events:?}");
    assert_eq!(m.status(2), Some(Status::Dead));
}

/// Alone with the watched member, a member that left counts its own rounds,
/// as a group of two does.
#[test]
fn a_member_that_left_alone_with_a_silent_watched_member_finds_it_dead() {
    let mut m = with_members([2]);
    m.leave();
    m.watch(BTreeSet::from([2]));
    let events = drive(&mut m, 60, |_, _| vec![]);
    assert!(events.contains(&Event::Died(2, None)), "{events:?}");
}

/// A watched member that answers is no suspect, and a member that left
/// and watches nobody sends nothing.
#[test]
fn a_member_that_left_probes_nobody_it_does_not_watch() {
    let mut m = with_members(2..=5);
    m.leave();
    m.watch(BTreeSet::from([3]));
    let mut pings = 0;
    let events = drive(&mut m, 60, |round, o| {
        if let Message::Ping { target, .. } = o.message {
            assert_eq!(target, 3);
            pings += 1;
        }
        two_is_silent(round, o)
    });
    assert!(pings > 0);
    assert!(
        !events.iter().any(|e| matches!(e, Event::Suspected(_, _))),
        "{events:?}"
    );
    m.watch(BTreeSet::new());
    drive(&mut m, 60, |_, o| panic!("sent {o:?} watching nobody"));
}
