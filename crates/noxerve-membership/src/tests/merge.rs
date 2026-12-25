//! Tests of merging after a partition: lost members are tried again, and
//! both sides converge.

use super::*;
use crate::probe::tries;

/// The pings member `m` sends to `to` while it runs `rounds` rounds.
fn pings_to(m: &mut Membership, to: WorkerId, rounds: u64) -> Vec<(u64, Vec<Update>)> {
    let mut pings = Vec::new();
    for _ in 0..rounds {
        for o in m.tick().messages {
            if let (Some(t), Message::Ping { gossip, .. }) = (o.to, o.message)
                && t == to
            {
                pings.push((m.round(), gossip));
            }
        }
    }
    pings
}

#[test]
fn a_lost_member_is_tried_again_with_its_verdict() {
    let mut m = with_members([2, 3, 4]);
    m.receive(3, gossip(0, vec![with(alive(2, 3), Status::Dead)]));
    assert_eq!(m.lost().collect::<Vec<_>>(), [2]);
    let every = u64::from(m.config().rejoin_rounds);
    let pings = pings_to(&mut m, 2, 3 * every);
    // One attempt every `rejoin_rounds`, each carrying the verdict, so
    // that a member alive on the other side refutes it, and this
    // member's own record.
    assert_eq!(pings.len(), 3, "{pings:?}");
    assert!(pings.windows(2).all(|w| w[1].0 - w[0].0 == every));
    for (_, g) in &pings {
        assert_eq!(
            (g[0].id, g[0].incarnation, g[0].status),
            (2, 3, Status::Dead)
        );
        assert_eq!((g[1].id, g[1].status), (1, Status::Alive));
    }
    // Forgotten after `lost_rounds`: no more attempts.
    let config = Config {
        lost_rounds: 15,
        ..Config::default()
    };
    let mut m = Membership::new(1, "test://1", Meta::new(), config, test_draws(1, 1));
    m.join([]);
    m.receive(3, gossip(0, vec![alive(2, 0), alive(3, 0), alive(4, 0)]));
    m.receive(3, gossip(0, vec![with(alive(2, 0), Status::Dead)]));
    assert!(!pings_to(&mut m, 2, 15).is_empty());
    assert_eq!(m.lost().count(), 0);
    assert!(pings_to(&mut m, 2, 40).is_empty());
}

#[test]
fn a_lost_member_is_no_longer_tried_once_back_or_gone() {
    let mut m = with_members([2, 3, 4]);
    m.receive(3, gossip(0, vec![with(alive(2, 0), Status::Dead)]));
    m.receive(3, gossip(0, vec![with(alive(4, 0), Status::Dead)]));
    assert_eq!(m.lost().collect::<Vec<_>>(), [2, 4]);
    // 2 refutes; 4 leaves for good.
    m.receive(3, gossip(1, vec![alive(2, 1)]));
    m.receive(3, gossip(2, vec![with(alive(4, 1), Status::Left)]));
    assert_eq!(m.lost().count(), 0);
    assert!(pings_to(&mut m, 4, 30).is_empty());
    // A member that left was never lost.
    m.receive(3, gossip(3, vec![with(alive(2, 2), Status::Left)]));
    assert_eq!(m.lost().count(), 0);
}

#[test]
fn about_k_members_of_a_view_try_each_lost_member() {
    let k = Config::default().observers;
    for n in [3usize, 5, 50, 1000] {
        for lost in [7u64, 1234, u64::MAX / 3] {
            let trying = (0..n as u64).filter(|&me| tries(me, lost, k, n)).count();
            if n <= k {
                assert_eq!(trying, n);
            } else {
                assert!((1..=4 * k).contains(&trying), "{n}, {lost}: {trying}");
            }
        }
    }
}

#[test]
fn a_ping_from_a_member_held_dead_is_answered_with_its_verdict() {
    let mut m = with_members([2, 3]);
    m.receive(3, gossip(0, vec![with(alive(2, 4), Status::Dead)]));
    let ping = Message::Ping {
        heartbeat: 9,
        seq: 1,
        target: 1,
        digest: 0,
        gossip: vec![alive(2, 4)],
    };
    let out = m.receive(2, ping);
    let Some(Message::Ack { gossip, .. }) = out
        .messages
        .iter()
        .find(|o| o.to == Some(2))
        .map(|o| o.message.clone())
    else {
        panic!("no ack: {out:?}");
    };
    assert_eq!(
        (gossip[0].id, gossip[0].incarnation, gossip[0].status),
        (2, 4, Status::Dead)
    );
    // The sender's own alive record of the same incarnation does not
    // outrank the verdict.
    assert_eq!(m.status(2), Some(Status::Dead));
}

#[test]
fn a_ping_that_says_i_am_dead_is_refuted_in_the_ack() {
    let mut m = with_members([2, 3]);
    let ping = Message::Ping {
        heartbeat: 1,
        seq: 1,
        target: 1,
        digest: 0,
        gossip: vec![with(alive(1, 0), Status::Dead), alive(2, 0)],
    };
    let out = m.receive(2, ping);
    assert_eq!(out.events, vec![Event::Refuted { incarnation: 1 }]);
    let ack = out.messages.iter().find(|o| o.to == Some(2)).unwrap();
    let Message::Ack { gossip, .. } = &ack.message else {
        panic!("{ack:?}");
    };
    assert_eq!((gossip[0].id, gossip[0].incarnation), (1, 1));
    assert_eq!(gossip[0].status, Status::Alive);
}

#[test]
fn an_ack_that_brings_its_sender_back_starts_a_full_list_exchange() {
    let mut m = with_members([2, 3]);
    m.receive(3, gossip(0, vec![with(alive(2, 0), Status::Dead)]));
    let ack = Message::Ack {
        heartbeat: 5,
        seq: 99,
        digest: 0,
        gossip: vec![alive(2, 1)],
    };
    let out = m.receive(2, ack);
    assert_eq!(out.events, vec![Event::Joined(2, None)]);
    assert!(
        out.messages
            .iter()
            .any(|o| o.to == Some(2) && matches!(o.message, Message::Sync { reply: true, .. })),
        "{out:?}"
    );
    // An ack from a member that stayed in the view starts none.
    let ack = Message::Ack {
        heartbeat: 6,
        seq: 100,
        digest: 0,
        gossip: vec![],
    };
    let out = m.receive(3, ack);
    assert!(
        !out.messages
            .iter()
            .any(|o| matches!(o.message, Message::Sync { .. })),
        "{out:?}"
    );
}

#[test]
fn a_full_list_suspects_a_member_held_alive_that_it_declares_dead() {
    let mut m = with_members([2, 3, 4]);
    let list = Message::Sync {
        heartbeat: 1,
        members: vec![with(alive(2, 0), Status::Dead), alive(3, 0)],
        reply: false,
    };
    let out = m.receive(3, list);
    assert_eq!(out.events, vec![Event::Suspected(2, None)]);
    assert_eq!(m.status(2), Some(Status::Suspect));
    // A list's verdict applies at once to a member held suspected, and
    // gossip's verdicts always do.
    let list = Message::Sync {
        heartbeat: 2,
        members: vec![with(alive(2, 0), Status::Dead)],
        reply: false,
    };
    assert_eq!(m.receive(3, list).events, vec![Event::Died(2, None)]);
    let out = m.receive(3, gossip(3, vec![with(alive(4, 0), Status::Dead)]));
    assert_eq!(out.events, vec![Event::Died(4, None)]);
}

/// A full list's verdict on a later start than the one held alive is a
/// suspicion only, whatever its incarnation, as one on the start held at
/// its incarnation or a higher one is. One on an earlier start changes
/// nothing.
#[test]
fn a_full_list_suspects_a_later_start_whatever_its_incarnation() {
    let mut m = with_members([3, 4]);
    m.receive(2, gossip(0, vec![of_start(alive(2, 5), "20")]));
    let sync = |heartbeat, members| Message::Sync {
        heartbeat,
        members,
        reply: false,
    };
    let earlier = with(of_start(alive(2, 9), "10"), Status::Dead);
    assert_eq!(m.receive(3, sync(1, vec![earlier])).events, vec![]);
    assert_eq!(m.status(2), Some(Status::Alive));
    let later = with(of_start(alive(2, 0), "30"), Status::Dead);
    let out = m.receive(3, sync(2, vec![later]));
    assert_eq!(
        out.events,
        vec![Event::Updated(2), Event::Suspected(2, Some(30))]
    );
    assert_eq!(m.status(2), Some(Status::Suspect));
}

/// A tombstone, a dead or left record with an empty address and no
/// metadata, is a verdict to the view like any other: about a member the
/// view knows, it keeps the address and metadata that it knew; about one
/// it does not know, the member is recorded out of the view, and no empty
/// address enters it. Either way it is forgotten as other verdicts are.
#[test]
fn a_tombstone_is_a_verdict_and_keeps_what_the_view_knew() {
    let mut m = with_members([2, 3, 4]);
    let tombstone = |id, incarnation, status| Update {
        addr: String::new(),
        meta: Meta::new(),
        ..with(alive(id, incarnation), status)
    };
    let sync = |heartbeat, members| Message::Sync {
        heartbeat,
        members,
        reply: false,
    };
    m.receive(
        3,
        sync(
            0,
            vec![tombstone(2, 1, Status::Left), tombstone(9, 4, Status::Dead)],
        ),
    );
    let known = m.member(2).expect("2 is known");
    assert_eq!((known.status, known.incarnation), (Status::Left, 1));
    assert_eq!(known.addr, "test://2", "the address it knew");
    let unknown = m.member(9).expect("9 is recorded");
    assert_eq!((unknown.status, unknown.addr), (Status::Dead, ""));
    assert!(!m.view().contains(9) && !m.view().contains(2));
    for beat in 1..=m.config().tombstone_heartbeats {
        m.receive(3, gossip(beat, vec![]));
    }
    m.tick();
    assert_eq!((m.status(2), m.status(9)), (None, None));
}
