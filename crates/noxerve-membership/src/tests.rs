//! Tests of one member, driven by hand: joins, heartbeats, probes,
//! suspicions and verdicts.

use super::*;
use std::collections::BTreeSet;

mod clusters;
mod corrections;
mod joins;
mod merge;
mod questions;
mod watch;

fn test_draws(id: WorkerId, seed: u64) -> NodeDraws {
    NodeDraws::new(
        noxerve_placement::draw::DrawKey::derive(&seed.to_be_bytes()),
        id,
        1,
    )
}

fn new(id: WorkerId) -> Membership {
    Membership::new(
        id,
        format!("test://{id}"),
        Meta::new(),
        Config::default(),
        test_draws(id, 1),
    )
}

fn alive(id: WorkerId, incarnation: u64) -> Update {
    Update {
        id,
        incarnation,
        status: Status::Alive,
        addr: format!("test://{id}"),
        meta: Meta::new(),
        accuser: None,
    }
}

fn with(u: Update, status: Status) -> Update {
    Update { status, ..u }
}

fn gossip(heartbeat: u64, gossip: Vec<Update>) -> Message {
    Message::Gossip { heartbeat, gossip }
}

fn ack(heartbeat: u64, seq: u64) -> Message {
    Message::Ack {
        heartbeat,
        seq,
        digest: 0,
        gossip: vec![],
    }
}

fn nack(heartbeat: u64, seq: u64) -> Message {
    Message::Nack { heartbeat, seq }
}

/// Member 1, started alone, then told of members `others`.
fn with_members(others: impl IntoIterator<Item = WorkerId>) -> Membership {
    let mut m = new(1);
    m.join([]);
    let all: Vec<Update> = others.into_iter().map(|id| alive(id, 0)).collect();
    let from = all[0].id;
    m.receive(from, gossip(0, all));
    m
}

/// Runs `rounds` rounds of `m`. Every message of a round goes to
/// `answer`, whose answers (sender, message) `m` receives before its
/// next round. The others run at the same pace: `answer` gets the
/// round number to use as their heartbeat.
fn drive(
    m: &mut Membership,
    rounds: u64,
    mut answer: impl FnMut(u64, &Outgoing) -> Vec<(WorkerId, Message)>,
) -> Vec<Event> {
    let mut events = Vec::new();
    for _ in 0..rounds {
        let out = m.tick();
        events.extend(out.events);
        let round = m.round();
        let mut queue: VecDeque<Outgoing> = out.messages.into();
        while let Some(o) = queue.pop_front() {
            for (from, reply) in answer(round, &o) {
                let out = m.receive(from, reply);
                events.extend(out.events);
                queue.extend(out.messages);
            }
        }
    }
    events
}

/// Everyone answers: pings with acks, ping-reqs with the target's ack.
fn everyone_answers(round: u64, o: &Outgoing) -> Vec<(WorkerId, Message)> {
    match o.message {
        Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
        Message::PingReq { seq, .. } => vec![(o.to.expect("helper"), ack(round, seq))],
        _ => vec![],
    }
}

#[test]
fn join_through_any_member_returns_the_list() {
    let mut a = new(1);
    a.join([]);
    a.receive(3, gossip(0, vec![alive(3, 0)]));
    let mut b = new(2);
    let out = b.join(["test://1".to_string()]);
    assert_eq!(out.messages.len(), 1);
    assert_eq!(out.messages[0].addr.as_deref(), Some("test://1"));
    let out = a.receive(2, out.messages[0].message.clone());
    assert_eq!(out.events, vec![Event::Joined(2, None)]);
    let reply = out.messages[0].clone();
    assert_eq!(reply.to, Some(2));
    let out = b.receive(1, reply.message);
    assert!(b.is_joined());
    assert_eq!(out.events.len(), 2);
    assert_eq!(b.view().members(), &[1, 2, 3]);
    assert_eq!(a.view().members(), &[1, 2, 3]);
}

/// A member that is not in the group yet has no list to give: it answers
/// no join and sends no list, so that nobody counts it as in a group from
/// what it says.
#[test]
fn a_member_not_in_the_group_yet_gives_no_list() {
    let mut b = new(2);
    b.join(["test://1".to_string()]);
    // It knows 3 from gossip, which is no list.
    b.receive(3, gossip(0, vec![alive(3, 0)]));
    let join = Message::Join {
        heartbeat: 0,
        member: alive(4, 0),
    };
    let out = b.receive(4, join);
    assert!(out.messages.is_empty(), "{:?}", out.messages);
    let mut sent = Vec::new();
    drive(&mut b, 40, |round, o| {
        sent.push(o.message.clone());
        everyone_answers(round, o)
    });
    let list = |m: &Message| matches!(m, Message::Sync { .. });
    assert!(!sent.iter().any(list), "{sent:?}");
    assert!(!b.is_joined());
    // Its admitter's list puts it in the group, and from then on it gives
    // its own.
    let mut a = new(1);
    a.join([]);
    let out = a.receive(
        2,
        Message::Join {
            heartbeat: 0,
            member: alive(2, 0),
        },
    );
    b.receive(1, out.messages[0].message.clone());
    assert!(b.is_joined());
    let join = Message::Join {
        heartbeat: 0,
        member: alive(4, 0),
    };
    let out = b.receive(4, join);
    assert!(out.messages.iter().any(|o| list(&o.message)));
}

/// The joins a member sent: their addresses.
fn joins_to(out: &Output) -> Vec<String> {
    let joins = out
        .messages
        .iter()
        .filter(|o| matches!(o.message, Message::Join { .. }));
    joins.map(|o| o.addr.clone().expect("an address")).collect()
}

#[test]
fn a_join_tries_the_next_address_only_when_unreachable() {
    let mut b = new(2);
    let seeds = ["test://1".to_string(), "test://3".to_string()];
    let first = joins_to(&b.join(seeds)).pop().expect("a join");
    // Rounds without an answer: the same address again, at their pace.
    for _ in 0..5 {
        assert_eq!(joins_to(&b.tick()), [first.as_str()]);
    }
    // The link driver could not reach it: the other one at once, and then
    // that one on the rounds.
    let second = joins_to(&b.unreachable(&first)).pop().expect("a join");
    assert_ne!(first, second);
    assert_eq!(joins_to(&b.tick()), [second.as_str()]);
    // Reports about other addresses change nothing.
    assert!(b.unreachable("test://9").messages.is_empty());
    assert!(b.unreachable(&first).messages.is_empty());
    // Unreachable too: back to the first.
    assert_eq!(joins_to(&b.unreachable(&second)), [first]);
}

#[test]
fn a_join_in_order_tries_the_first_address_first() {
    for id in 2..40 {
        let mut b = new(id);
        let seeds = ["test://101".to_string(), "test://103".to_string()];
        assert_eq!(joins_to(&b.join_in_order(seeds)), ["test://101"]);
        assert_eq!(joins_to(&b.unreachable("test://101")), ["test://103"]);
    }
}

/// A worker restarts with the same id, so with incarnation 0, while the
/// group remembers its earlier life at a higher incarnation: alive, or
/// declared dead. The list it gets back names its earlier life, and it
/// refutes it with a higher incarnation, which brings it back.
#[test]
fn a_member_that_restarts_with_its_id_is_admitted_again() {
    for earlier in [Status::Alive, Status::Dead, Status::Left] {
        let mut a = new(1);
        a.join([]);
        let old = Update {
            addr: "test://old".into(),
            ..with(alive(2, 7), earlier)
        };
        a.receive(3, gossip(0, vec![old]));
        assert_eq!(a.view().members().contains(&2), earlier.in_view());

        let mut b = new(2);
        let out = b.join(["test://1".to_string()]);
        let out = a.receive(2, out.messages[0].message.clone());
        let out = b.receive(1, out.messages[0].message.clone());
        assert!(b.is_joined());
        assert_eq!(b.incarnation(), 8, "after {earlier:?}");
        assert!(out.events.contains(&Event::Joined(1, None)));
        // Its next message carries the refutation.
        let rumors = b.gossip(Some(1));
        let out = a.receive(2, gossip(1, rumors));
        assert!(a.view().members().contains(&2), "after {earlier:?}");
        assert_eq!(a.member(2).unwrap().addr, "test://2");
        assert_eq!(a.member(2).unwrap().incarnation, 8);
        if !earlier.in_view() {
            assert!(out.events.contains(&Event::Joined(2, None)));
        }
    }
}

#[test]
fn precedence_follows_incarnation_then_status() {
    let mut m = new(1);
    m.join([]);
    m.receive(2, gossip(0, vec![alive(2, 5)]));
    let epoch = m.epoch();
    // Older news is ignored.
    m.receive(3, gossip(0, vec![with(alive(2, 4), Status::Dead)]));
    assert_eq!(m.status(2), Some(Status::Alive));
    // Same incarnation: suspect beats alive, alive does not undo it.
    let out = m.receive(3, gossip(0, vec![with(alive(2, 5), Status::Suspect)]));
    assert_eq!(out.events, vec![Event::Suspected(2, None)]);
    m.receive(3, gossip(0, vec![alive(2, 5)]));
    assert_eq!(m.status(2), Some(Status::Suspect));
    assert_eq!(m.epoch(), epoch, "a suspicion does not change the view");
    // A higher incarnation refutes.
    let out = m.receive(3, gossip(0, vec![alive(2, 6)]));
    assert_eq!(out.events, vec![Event::Recovered(2, None)]);
    // Dead is final for that incarnation, and leaves the view.
    let out = m.receive(3, gossip(0, vec![with(alive(2, 6), Status::Dead)]));
    assert_eq!(out.events, vec![Event::Died(2, None)]);
    assert_eq!(m.epoch(), epoch + 1);
    assert!(!m.view().contains(2));
    m.receive(3, gossip(0, vec![alive(2, 6)]));
    assert_eq!(m.status(2), Some(Status::Dead));
    // Unless the member comes back with a higher incarnation.
    let out = m.receive(3, gossip(0, vec![alive(2, 7)]));
    assert_eq!(out.events, vec![Event::Joined(2, None)]);
    assert_eq!(m.epoch(), epoch + 2);
}

/// An event on a member names the start that the record it was taken on
/// names, and a record that names no start, as a tombstone of a list that
/// forgot it would be, names none.
#[test]
fn an_event_names_the_start_of_its_record() {
    let mut m = new(1);
    m.join([]);
    let out = m.receive(2, gossip(0, vec![of_start(alive(2, 1), "20")]));
    assert_eq!(out.events, vec![Event::Joined(2, Some(20))]);
    let suspect = with(of_start(alive(2, 1), "20"), Status::Suspect);
    let out = m.receive(3, gossip(0, vec![suspect]));
    assert_eq!(out.events, vec![Event::Suspected(2, Some(20))]);
    let tombstone = Update {
        addr: String::new(),
        meta: Meta::new(),
        ..with(alive(2, 6), Status::Dead)
    };
    let out = m.receive(3, gossip(0, vec![tombstone]));
    assert_eq!(out.events, vec![Event::Died(2, None)]);
}

/// `u` with start `start` in its metadata.
fn of_start(mut u: Update, start: &str) -> Update {
    u.meta.insert(START_KEY.into(), start.into());
    u
}

/// Of two records of a member that name different starts, the one of the
/// later start wins, whatever their incarnations. News of an old start's
/// death, at a higher incarnation than the record of the next start,
/// changes nothing: the next start stays alive, and is suspected and
/// declared dead on its own. A death of a later start ends the record of
/// an earlier one, and the record then names the start that died, so a
/// late record of the earlier start, at any incarnation, brings back
/// nothing; the later start does, with a higher incarnation.
#[test]
fn a_record_of_a_later_start_wins_whatever_its_incarnation() {
    let mut m = new(1);
    m.join([]);
    m.receive(2, gossip(0, vec![of_start(alive(2, 1), "20")]));
    let late = with(of_start(alive(2, 4), "10"), Status::Dead);
    let out = m.receive(3, gossip(0, vec![late]));
    assert_eq!(out.events, vec![]);
    assert_eq!(m.status(2), Some(Status::Alive));
    let late = with(of_start(alive(2, 4), "10"), Status::Suspect);
    let out = m.receive(3, gossip(0, vec![late]));
    assert_eq!(out.events, vec![]);
    let suspect = with(of_start(alive(2, 1), "20"), Status::Suspect);
    let out = m.receive(3, gossip(0, vec![suspect]));
    assert_eq!(out.events, vec![Event::Suspected(2, Some(20))]);
    let later = with(of_start(alive(2, 0), "30"), Status::Dead);
    let out = m.receive(3, gossip(0, vec![later]));
    assert_eq!(out.events, vec![Event::Died(2, Some(30))]);
    let late = of_start(alive(2, 9), "20");
    let out = m.receive(3, gossip(0, vec![late]));
    assert_eq!(out.events, vec![]);
    assert_eq!(m.status(2), Some(Status::Dead));
    let back = of_start(alive(2, 1), "30");
    let out = m.receive(2, gossip(0, vec![back]));
    assert_eq!(out.events, vec![Event::Joined(2, Some(30))]);
}

/// A suspicion of a later start than the record held is one of that start.
/// The record takes its address and metadata, and the suspicion and its
/// event name the later start, at whatever incarnation, also over a
/// suspicion of the earlier start.
#[test]
fn a_suspicion_of_a_later_start_names_that_start() {
    let mut m = new(1);
    m.join([]);
    m.receive(2, gossip(0, vec![of_start(alive(2, 4), "10")]));
    let next = Update {
        addr: "test://2/next".into(),
        ..with(of_start(alive(2, 1), "20"), Status::Suspect)
    };
    let out = m.receive(3, gossip(0, vec![next]));
    assert_eq!(
        out.events,
        vec![Event::Updated(2), Event::Suspected(2, Some(20))]
    );
    let held = m.member(2).expect("held");
    assert_eq!((held.status, held.incarnation), (Status::Suspect, 1));
    assert_eq!(
        (held.addr, start_of(held.meta)),
        ("test://2/next", Some(20))
    );
    let after = with(of_start(alive(2, 0), "30"), Status::Suspect);
    let out = m.receive(3, gossip(0, vec![after]));
    assert_eq!(
        out.events,
        vec![Event::Updated(2), Event::Suspected(2, Some(30))]
    );
}

#[test]
fn a_suspicion_about_me_is_refuted() {
    let mut m = with_members([2]);
    let out = m.receive(
        2,
        Message::Ping {
            heartbeat: 4,
            seq: 9,
            target: 1,
            digest: 0,
            gossip: vec![with(alive(1, 0), Status::Suspect)],
        },
    );
    assert_eq!(out.events, vec![Event::Refuted { incarnation: 1 }]);
    let Message::Ack { seq: 9, gossip, .. } = &out.messages[0].message else {
        panic!("expected an ack, got {:?}", out.messages);
    };
    assert!(
        gossip.contains(&alive(1, 1)),
        "the ack carries the refutation"
    );
}

#[test]
fn every_message_carries_the_heartbeat_and_a_fresh_one_counts_once() {
    let mut m = with_members([2, 3]);
    for _ in 0..3 {
        let out = m.tick();
        for o in &out.messages {
            assert_eq!(o.message.heartbeat(), m.round());
        }
    }
    assert_eq!(m.round(), 3);
    let before = m.progress();
    m.receive(2, gossip(5, vec![]));
    m.receive(2, gossip(5, vec![]));
    m.receive(2, gossip(4, vec![]));
    assert_eq!(m.progress(), before + 1, "one fresh heartbeat");
    assert_eq!(m.heartbeat_of(2), Some(5));
    m.receive(2, gossip(6, vec![]));
    m.receive(3, gossip(1, vec![]));
    assert_eq!(m.progress(), before + 3);
    // A member that restarted counts again from its new incarnation.
    m.receive(3, gossip(1, vec![alive(2, 1)]));
    m.receive(2, gossip(1, vec![]));
    assert_eq!(m.heartbeat_of(2), Some(1));
    assert_eq!(m.progress(), before + 4);
    // Unknown members count nothing.
    m.receive(9, gossip(100, vec![]));
    assert_eq!(m.progress(), before + 4);
}

#[test]
fn nacks_make_a_missed_probe_conclusive() {
    let mut m = with_members(2..=5);
    let mut first = None;
    let events = drive(&mut m, 3, |round, o| match o.message {
        Message::Ping { target, .. } if first.is_none() || first == Some(target) => {
            first = Some(target);
            vec![]
        }
        Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
        Message::PingReq { seq, .. } => vec![(o.to.expect("helper"), nack(round, seq))],
        _ => vec![],
    });
    let target = first.expect("a probe went out");
    assert!(
        events.contains(&Event::Suspected(target, None)),
        "{events:?}"
    );
    assert_eq!(m.local_health(), 0);
}

#[test]
fn a_probe_without_controls_accuses_nobody_and_raises_local_health() {
    let mut m = with_members(2..=5);
    // Nobody answers anything, helpers included: the fault may be this
    // member's own.
    let mut first = None;
    let events = drive(&mut m, 30, |_, o| {
        if let Message::Ping { target, seq, .. } = o.message
            && first.is_none()
        {
            first = Some((target, seq));
        }
        vec![]
    });
    let (target, seq) = first.expect("a probe went out");
    assert!(
        !events.iter().any(|e| matches!(e, Event::Suspected(_, _))),
        "{events:?}"
    );
    assert!(m.local_health() >= 3, "health {}", m.local_health());
    assert!(m.is_degraded());
    // One nack is not enough either: the controls are two.
    let mut m = with_members(2..=5);
    let mut nacked = false;
    let events = drive(&mut m, 30, |round, o| match o.message {
        Message::PingReq { seq, .. } if !nacked => {
            nacked = true;
            vec![(o.to.expect("helper"), nack(round, seq))]
        }
        _ => vec![],
    });
    assert!(nacked);
    assert!(!events.iter().any(|e| matches!(e, Event::Suspected(_, _))));
    // A late answer to the first probe brings no suspicion.
    let health = m.local_health();
    let out = m.receive(target, ack(100, seq));
    // Hearing it ends the degradation: a change of reach, and nothing else.
    assert_eq!(out.events, vec![Event::Reach]);
    assert!(m.local_health() <= health);
}

#[test]
fn a_helper_nacks_after_a_full_round_of_its_own() {
    let mut m = with_members([2, 3]);
    let out = m.receive(
        2,
        Message::PingReq {
            heartbeat: 1,
            seq: 77,
            target: 3,
            target_addr: "test://3".into(),
            gossip: vec![],
        },
    );
    assert!(matches!(
        out.messages[0].message,
        Message::Ping { target: 3, .. }
    ));
    let nacks = |out: &Output| {
        out.messages
            .iter()
            .filter(|o| matches!(o.message, Message::Nack { seq: 77, .. }))
            .count()
    };
    // The round in which it arrived ends: not yet.
    assert_eq!(nacks(&m.tick()), 0);
    // A full round passed.
    let out = m.tick();
    assert_eq!(nacks(&out), 1);
    assert_eq!(
        out.messages.iter().find(|o| o.to == Some(2)).unwrap().to,
        Some(2)
    );
    assert_eq!(nacks(&m.tick()), 0, "once");
    // A late ack from the target is still relayed.
    let out = m.receive(3, ack(9, 2));
    assert!(
        out.messages
            .iter()
            .any(|o| o.to == Some(2) && matches!(o.message, Message::Ack { seq: 77, .. })),
        "{:?}",
        out.messages
    );
}

/// The driver hands over the messages that arrived before a round:
/// however long the process stood still, an ack that waited in its
/// queue counts, and no round is "late".
#[test]
fn answers_that_waited_in_the_queue_count() {
    let mut m = with_members([2, 3, 4]);
    let out = m.tick();
    let (target, seq) = out
        .messages
        .iter()
        .find_map(|o| match o.message {
            Message::Ping { target, seq, .. } => Some((target, seq)),
            _ => None,
        })
        .expect("a probe");
    // The process stops; the ack waits in its queue, then comes first.
    let out = m.receive(target, ack(50, seq));
    assert!(out.events.is_empty());
    let events = drive(&mut m, 10, everyone_answers);
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(m.local_health(), 0);
}

/// Hearing from the target in any message answers the probe: it made
/// progress.
#[test]
fn a_fresh_heartbeat_from_the_target_answers_its_probe() {
    let mut m = with_members([2, 3, 4]);
    let out = m.tick();
    let target = out
        .messages
        .iter()
        .find_map(|o| match o.message {
            Message::Ping { target, .. } => Some(target),
            _ => None,
        })
        .expect("a probe");
    m.receive(target, gossip(1, vec![]));
    let events = drive(&mut m, 6, |round, o| match o.message {
        Message::Ping { target: t, .. } if t == target => vec![],
        Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
        Message::PingReq { seq, .. } => vec![(o.to.expect("helper"), nack(round, seq))],
        _ => vec![],
    });
    // Its next probe (a pass later) may miss; the first one did not.
    assert!(
        events.iter().all(|e| *e != Event::Suspected(target, None)) || m.round() > 3,
        "{events:?}"
    );
}

#[test]
fn a_silent_member_is_suspected_then_dead() {
    let mut m = with_members(2..=5);
    let mut asked = 0;
    let mut pinged = false;
    let events = drive(&mut m, 120, |round, o| match o.message {
        Message::Ping { target: 2, .. } => {
            pinged = true;
            vec![]
        }
        Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
        // Asked to help, the others cannot reach 2 either and say so.
        Message::PingReq { target: 2, seq, .. } => {
            asked += 1;
            vec![(o.to.expect("helper"), nack(round, seq))]
        }
        _ => vec![],
    });
    assert!(pinged);
    assert!(asked >= 1, "indirect probes went out");
    assert!(events.contains(&Event::Suspected(2, None)));
    assert!(events.contains(&Event::Died(2, None)));
    assert_eq!(m.view().members(), &[1, 3, 4, 5]);
    assert_eq!(
        m.local_health(),
        0,
        "every helper nacked: not this member's fault"
    );
}

#[test]
fn a_confirmed_suspicion_waits_for_the_others_progress() {
    let mut m = with_members(2..=8);
    let n = m.len();
    let need = m.config().suspicion_rounds(n);
    assert_eq!(m.config().confirmations_in(n), 3);
    // Three accusers of 2's incarnation 0.
    for accuser in [3, 4, 5] {
        let u = Update {
            accuser: Some(accuser),
            ..with(alive(2, 0), Status::Suspect)
        };
        m.receive(accuser, gossip(0, vec![u]));
    }
    assert_eq!(m.status(2), Some(Status::Suspect));
    // However many rounds pass, without others' progress no verdict.
    let events = drive(&mut m, 50, |_, _| vec![]);
    assert!(!events.contains(&Event::Died(2, None)));
    // Many rounds with fresh heartbeats from one member are not
    // enough: they must come from `witnesses` members.
    for beat in 1..=need * 3 {
        m.receive(6, gossip(beat, vec![]));
        assert!(!m.tick().events.contains(&Event::Died(2, None)));
    }
    // Hearing from the suspect starts the count again.
    m.receive(2, gossip(1, vec![]));
    assert!(!m.tick().events.contains(&Event::Died(2, None)));
    // Many fresh heartbeats from three members in one round count once.
    for beat in 1..=need * 3 {
        m.receive(6 + beat % 3, gossip(1_000 + beat, vec![]));
    }
    assert!(!m.tick().events.contains(&Event::Died(2, None)));
    for beat in 2..need {
        m.receive(6 + beat % 3, gossip(2_000 + beat, vec![]));
        assert!(!m.tick().events.contains(&Event::Died(2, None)));
    }
    // The witnesses count while they are fresh: all three in the last
    // round.
    for witness in 6..9 {
        m.receive(witness, gossip(3_000, vec![]));
    }
    let out = m.tick();
    assert!(
        out.events.contains(&Event::Died(2, None)),
        "{:?}",
        out.events
    );
}

#[test]
fn an_unconfirmed_suspicion_waits_longer_and_checks_first() {
    let c = Config::default();
    let n = 8;
    assert!(c.suspicion_rounds_after(n, 0) > c.suspicion_rounds_after(n, 1));
    assert!(c.suspicion_rounds_after(n, 1) > c.suspicion_rounds_after(n, 2));
    assert_eq!(c.suspicion_rounds_after(n, 2), c.suspicion_rounds(n));
    let mut m = with_members(2..=8);
    let u = Update {
        accuser: Some(3),
        ..with(alive(2, 0), Status::Suspect)
    };
    m.receive(3, gossip(0, vec![u]));
    let wait = c.suspicion_rounds_after(n, 0);
    // Every round brings fresh heartbeats from 6, 7 and 8; everyone
    // but 2 answers, and helpers nack the probes of 2.
    let mut probed = 0;
    let mut answer = |round: u64, o: &Outgoing| match o.message {
        Message::Ping { target: 2, .. } => {
            probed += 1;
            vec![]
        }
        Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
        Message::PingReq { seq, .. } => vec![(o.to.expect("helper"), nack(round, seq))],
        _ => vec![],
    };
    let mut died = None;
    for round in 1..=wait + 12 {
        for id in 6..=8 {
            m.receive(id, gossip(10_000 + round, vec![]));
        }
        if drive(&mut m, 1, &mut answer).contains(&Event::Died(2, None)) {
            died = Some(round);
            break;
        }
    }
    // This member's own probes of 2 miss too, so it accuses 2 as well:
    // two accusers, not the three that confirm. The verdict waits for
    // the longer wait, and this member probed 2 itself before it.
    let died = died.expect("a verdict");
    assert!(died > c.suspicion_rounds_after(n, 1), "{died} rounds");
    assert!(wait > c.suspicion_rounds_after(n, 1));
    assert!(probed >= 2, "{probed}");
}

#[test]
fn the_first_accuser_tells_the_observers_who_probe_out_of_turn() {
    let mut m = with_members(2..=12);
    let observers = m.observers_of(2);
    assert_eq!(observers.len(), m.config().observers);
    assert!(!observers.contains(&2));
    // Every member with the same view computes the same observers.
    let mut other = Membership::new(
        7,
        "test://7",
        Meta::new(),
        Config::default(),
        test_draws(7, 99),
    );
    other.join([]);
    let all: Vec<Update> = (1..=12).filter(|&i| i != 7).map(|i| alive(i, 0)).collect();
    other.receive(1, gossip(0, all));
    assert_eq!(other.observers_of(2), observers);
    // 1 accuses 2 and tells its observers.
    let mut told = BTreeSet::new();
    drive(&mut m, 6, |round, o| match &o.message {
        Message::Ping { target: 2, .. } => vec![],
        Message::Ping { seq, target, .. } => vec![(*target, ack(round, *seq))],
        Message::PingReq { seq, .. } => vec![(o.to.expect("helper"), nack(round, *seq))],
        Message::Gossip { gossip, .. }
            if gossip
                .iter()
                .any(|u| u.id == 2 && u.status == Status::Suspect) =>
        {
            told.insert(o.to.expect("an observer"));
            vec![]
        }
        _ => vec![],
    });
    if m.status(2) == Some(Status::Suspect) {
        let expected: BTreeSet<WorkerId> = observers.iter().copied().filter(|&o| o != 1).collect();
        assert_eq!(told, expected);
    }
    // An observer that hears the accusation probes the suspect in its
    // next round, out of turn.
    let observed = (2..=12)
        .find(|&s| other.observers_of(s).contains(&7))
        .expect("7 observes someone");
    let u = Update {
        accuser: Some(1),
        ..with(alive(observed, 0), Status::Suspect)
    };
    other.receive(1, gossip(1, vec![u]));
    let out = other.tick();
    assert!(
        out.messages
            .iter()
            .any(|o| matches!(o.message, Message::Ping { target, .. } if target == observed)),
        "{:?}",
        out.messages
    );
}

#[test]
fn an_isolated_member_is_degraded_until_it_hears_progress() {
    // Its first probe ends in round 5, unanswered by the target and by
    // every helper. It knows that it hears nobody once the direct phase of
    // that probe is over.
    let mut m = with_members([2, 3, 4]);
    m.tick();
    assert!(!m.hears_nobody());
    m.tick();
    assert!(m.hears_nobody());
    drive(&mut m, 2, |_, _| vec![]);
    assert!(!m.is_degraded());
    m.tick();
    assert!(m.is_degraded());
    m.receive(2, gossip(1, vec![]));
    assert!(!m.is_degraded());
    assert!(!m.hears_nobody());
}

/// However large the group, a member that waits for an answer finds out
/// within a probe of its own that nobody gets one.
#[test]
fn a_member_checked_on_is_probed_at_once_and_only_once_at_a_time() {
    let mut m = with_members(2..=200);
    m.tick();
    let pings = |o: &Output| {
        let is = |o: &&Outgoing| matches!(o.message, Message::Ping { target: 77, .. });
        o.messages.iter().filter(is).count()
    };
    assert_eq!(pings(&m.check_on(77)), 1);
    assert_eq!(pings(&m.check_on(77)), 0);
    // Not itself, nor one that it does not know.
    assert_eq!(m.check_on(1).messages, vec![]);
    assert_eq!(m.check_on(999).messages, vec![]);
    // Every helper says that 77 does not answer.
    let mut suspected = None;
    drive(&mut m, 5, |round, o| match o.message {
        Message::PingReq {
            seq, target: 77, ..
        } => {
            suspected.get_or_insert(round);
            vec![(o.to.unwrap(), nack(round, seq))]
        }
        _ => vec![],
    });
    assert!(suspected.is_some());
    assert!(m.suspects().any(|w| w == 77));
}

/// While anybody is heard in every round, a member never says that it
/// hears nobody, whichever of its probes go unanswered.
#[test]
fn a_member_that_hears_one_other_does_not_say_that_it_hears_nobody() {
    let mut m = with_members([2, 3, 4]);
    for round in 1..100 {
        m.receive(3, gossip(round, vec![]));
        m.tick();
        assert!(!m.hears_nobody(), "round {}", m.round());
    }
}

#[test]
fn a_member_that_one_helper_answers_is_not_degraded() {
    let mut m = with_members([2, 3, 4]);
    for _ in 0..100 {
        drive(&mut m, 1, |round, o| match o.message {
            Message::PingReq { seq, .. } if o.to == Some(3) => vec![(3, nack(round, seq))],
            _ => vec![],
        });
        assert!(!m.is_degraded(), "round {}", m.round());
    }
}

#[test]
fn a_probe_during_which_nobody_was_heard_asks_the_member_heard_last() {
    let mut m = with_members(2..=40);
    m.tick();
    m.receive(9, gossip(1, vec![]));
    let mut asked = 0;
    for _ in 0..8 {
        let helpers: Vec<_> = m
            .tick()
            .messages
            .into_iter()
            .filter(|o| matches!(o.message, Message::PingReq { .. }))
            .map(|o| o.to)
            .collect();
        if helpers.contains(&Some(9)) {
            asked += 1;
        }
        // Besides the three helpers, unless it is one of them.
        if helpers.len() > 3 {
            assert_eq!(helpers[3..], [Some(9)]);
        }
    }
    assert!(asked >= 3, "{asked} probes asked member 9");
}

#[test]
fn the_member_heard_last_proves_nobody_silent() {
    let mut m = with_members(2..=40);
    m.tick();
    m.receive(9, gossip(1, vec![]));
    let (mut asked, mut beat) = (0, 1);
    for _ in 0..60 {
        let mut probes: BTreeMap<u64, Vec<WorkerId>> = BTreeMap::new();
        for o in m.tick().messages {
            if let Message::PingReq { seq, .. } = o.message {
                probes.entry(seq).or_default().push(o.to.unwrap());
            }
        }
        // One helper nacks, one too few for a miss, and so does member 9.
        for (seq, to) in probes {
            if to.len() == 4 && to[3] == 9 {
                asked += 1;
                for from in [to[0], 9] {
                    beat += 1;
                    m.receive(from, nack(beat, seq));
                }
                assert!(m.suspects.is_empty(), "round {}", m.round());
            }
        }
    }
    assert!(asked >= 3, "{asked} probes asked member 9 as well");
}

#[test]
fn a_group_of_two_counts_its_own_rounds() {
    let mut m = with_members([2]);
    let mut pings = 0;
    let events = drive(&mut m, 30, |_, o| {
        if matches!(o.message, Message::Ping { target: 2, .. }) {
            pings += 1;
        }
        assert!(!matches!(o.message, Message::PingReq { .. }));
        vec![]
    });
    let c = m.config();
    assert!(pings >= c.alone_misses);
    assert!(events.contains(&Event::Suspected(2, None)));
    assert!(events.contains(&Event::Died(2, None)), "{events:?}");
}

#[test]
fn leaving_announces_itself() {
    let mut m = with_members([2]);
    let out = m.leave();
    assert!(m.has_left());
    assert!(!m.view().contains(1));
    let Message::Gossip { gossip: g, .. } = &out.messages[0].message else {
        panic!("expected gossip");
    };
    assert_eq!(g[0].status, Status::Left);
    let mut other = new(2);
    other.join([]);
    other.receive(1, gossip(0, vec![alive(1, 0)]));
    let out = other.receive(1, out.messages[0].message.clone());
    assert_eq!(out.events, vec![Event::Left(1, None)]);
}

#[test]
fn tombstones_expire_after_the_others_progress() {
    let mut m = with_members([3, 4]);
    m.receive(3, gossip(0, vec![with(alive(2, 3), Status::Dead)]));
    assert_eq!(m.status(2), Some(Status::Dead));
    // Rounds alone do not expire it.
    drive(&mut m, 500, |_, _| vec![]);
    assert_eq!(m.status(2), Some(Status::Dead));
    for beat in 1..=m.config().tombstone_heartbeats {
        m.receive(3, gossip(beat, vec![]));
    }
    m.tick();
    assert_eq!(m.status(2), None);
}

/// One incarnation may be buried in two starts. The grave of the earlier
/// start, once its time is up, does not forget the tombstone of the later
/// one, which is forgotten only at its own time, and until then no gossip of
/// the later start's life brings it back.
#[test]
fn an_earlier_grave_does_not_forget_a_later_starts_tombstone() {
    let mut m = with_members([3, 4]);
    let wait = m.config().tombstone_heartbeats;
    let beats = |m: &mut Membership, from: u64, to: u64| {
        for beat in from..=to {
            m.receive(3, gossip(beat, vec![]));
        }
        m.tick();
    };
    m.receive(
        3,
        gossip(0, vec![with(of_start(alive(2, 3), "10"), Status::Dead)]),
    );
    beats(&mut m, 1, wait / 2);
    m.receive(2, gossip(0, vec![of_start(alive(2, 3), "20")]));
    assert_eq!(m.status(2), Some(Status::Alive));
    m.receive(
        3,
        gossip(0, vec![with(of_start(alive(2, 3), "20"), Status::Dead)]),
    );
    beats(&mut m, wait / 2 + 1, wait + 1);
    let held = m.member(2).expect("the later start's tombstone");
    assert_eq!((held.status, start_of(held.meta)), (Status::Dead, Some(20)));
    m.receive(4, gossip(0, vec![of_start(alive(2, 3), "20")]));
    assert_eq!(m.status(2), Some(Status::Dead));
    beats(&mut m, wait + 2, wait + wait / 2 + 1);
    assert_eq!(m.status(2), None);
}
