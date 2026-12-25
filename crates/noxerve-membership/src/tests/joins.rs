//! A suspicion while others join: what its verdict needs does not grow
//! with the view.

use super::*;

/// Member 1 among `others`, of which 2 stopped: the rest answer, and as
/// helpers they nack the probes of 2. Once 2 is suspected by everyone who
/// can accuse it, `newcomers` join, which answer too. Returns the rounds
/// from that moment to the verdict.
fn rounds_to_the_verdict(others: &[WorkerId], newcomers: &[WorkerId]) -> u64 {
    let mut m = with_members(others.iter().copied());
    let mut answer = |round: u64, o: &Outgoing| match o.message {
        Message::Ping { target: 2, .. } => vec![],
        Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
        Message::PingReq { seq, .. } => vec![(o.to.expect("helper"), nack(round, seq))],
        _ => vec![],
    };
    while m.status(2) != Some(Status::Suspect) {
        drive(&mut m, 1, &mut answer);
        assert!(m.round() < 50, "2 is never suspected");
    }
    for &accuser in others.iter().filter(|&&id| id != 2) {
        let u = Update {
            accuser: Some(accuser),
            ..with(alive(2, 0), Status::Suspect)
        };
        m.receive(accuser, gossip(0, vec![u]));
    }
    for &id in newcomers {
        let out = m.receive(
            id,
            Message::Join {
                heartbeat: 1,
                member: alive(id, 0),
            },
        );
        assert_eq!(out.events, vec![Event::Joined(id, None)]);
    }
    let began = m.round();
    while !drive(&mut m, 1, &mut answer).contains(&Event::Died(2, None)) {
        // Every other member makes progress that this one hears of.
        for &id in others.iter().chain(newcomers).filter(|&&id| id != 2) {
            m.receive(id, gossip(1_000 + m.round(), vec![]));
        }
        assert!(m.round() - began < 100, "no verdict");
    }
    m.round() - began
}

/// The most rounds one probe of the member's own takes: one for the ack,
/// and up to three for the helpers' nacks.
const ONE_PROBE: u64 = 4;

#[test]
fn a_replacement_that_joins_during_a_suspicion_costs_one_probe_at_most() {
    let alone = rounds_to_the_verdict(&[2, 3], &[]);
    assert!(alone <= Config::default().suspicion_rounds(3) + 1);
    for newcomers in [&[4][..], &[4, 5, 6, 7]] {
        let joined = rounds_to_the_verdict(&[2, 3], newcomers);
        assert!(joined <= alone + ONE_PROBE, "{alone}, then {joined} rounds");
    }
}

#[test]
fn joins_during_a_suspicion_cost_one_probe_at_most_at_any_size() {
    for n in [2, 3, 4, 5, 10, 40] {
        let others: Vec<WorkerId> = (2..=n).collect();
        let before = rounds_to_the_verdict(&others, &[]);
        for count in [1, 10, 200] {
            let newcomers: Vec<WorkerId> = (1_000..1_000 + count).collect();
            let after = rounds_to_the_verdict(&others, &newcomers);
            assert!(
                after <= before + ONE_PROBE,
                "{count} join {n} members: {before}, then {after} rounds"
            );
        }
    }
}

#[test]
fn what_a_verdict_needs_never_falls_as_the_view_grows() {
    // So the smallest view asks for the least.
    let c = Config::default();
    for n in 2..3_000 {
        assert!(c.confirmations_in(n) <= c.confirmations_in(n + 1));
        assert!(c.witnesses_in(n) <= c.witnesses_in(n + 1));
        for confirmations in 0..c.confirmations {
            assert!(
                c.suspicion_rounds_after(n, confirmations)
                    <= c.suspicion_rounds_after(n + 1, confirmations)
            );
        }
    }
}

#[test]
fn a_newcomer_passes_on_the_end_of_a_member_it_never_knew() {
    let mut m = with_members([2, 3]);
    m.receive(2, gossip(1, vec![with(alive(9, 0), Status::Dead)]));
    let passed_on = m.tick().messages.iter().any(|o| match &o.message {
        Message::Ping { gossip, .. } => {
            gossip.iter().any(|u| u.id == 9 && u.status == Status::Dead)
        }
        _ => false,
    });
    assert!(passed_on);
}

#[test]
fn a_list_that_is_being_applied_is_no_view() {
    // A newcomer hears of 2, and then, in the list that lets it in, that 2
    // is suspected. Entry by entry its view grows from two members to
    // nine: the suspicion stands in the view of nine.
    let mut m = new(1);
    m.join(["test://3".to_string()]);
    m.receive(3, gossip(1, vec![alive(2, 0)]));
    let mut members = vec![Update {
        accuser: Some(3),
        ..with(alive(2, 0), Status::Suspect)
    }];
    members.extend((3..=9).map(|id| alive(id, 0)));
    m.receive(
        3,
        Message::Sync {
            heartbeat: 2,
            members,
            reply: false,
        },
    );
    assert_eq!(m.len(), 9);
    assert_eq!(m.status(2), Some(Status::Suspect));
    let wait = m.config().suspicion_rounds_after(9, 0);
    for beat in 0..wait - 1 {
        for id in 3..=9 {
            m.receive(id, gossip(10 + beat, vec![]));
        }
        assert!(
            !m.tick().events.contains(&Event::Died(2, None)),
            "round {beat}"
        );
    }
}

/// Whether member 1 declares 2 dead in 200 rounds, after 1 and 3 accused it
/// and newcomer 4 joined, when only `live` answers it, also that it finds 2
/// silent.
fn decided_with(live: WorkerId) -> bool {
    let mut m = with_members([2, 3]);
    for accuser in [1, 3] {
        let u = Update {
            accuser: Some(accuser),
            ..with(alive(2, 0), Status::Suspect)
        };
        m.receive(3, gossip(0, vec![u]));
    }
    m.receive(3, gossip(0, vec![alive(4, 0)]));
    (0..200).any(|_| {
        let beat = 1_000 + m.round();
        m.receive(live, gossip(beat, vec![]));
        drive(&mut m, 1, |round, o| match o.message {
            Message::Ping { seq, target, .. } if target == live => {
                vec![(live, ack(2_000 + round, seq))]
            }
            Message::PingReq { seq, .. } if o.to == Some(live) => {
                vec![(live, nack(2_000 + round, seq))]
            }
            _ => vec![],
        })
        .contains(&Event::Died(2, None))
    })
}

#[test]
fn a_verdict_before_the_newcomers_count_needs_a_first_member() {
    assert!(decided_with(3));
    assert!(!decided_with(4), "cut off with one newcomer");
}

#[test]
fn a_newcomer_holds_the_suspects_of_its_list_in_its_view() {
    let mut m = new(4);
    m.join(["test://3".to_string()]);
    let members = vec![with(alive(2, 0), Status::Suspect), alive(3, 0), alive(1, 0)];
    let out = m.receive(
        3,
        Message::Sync {
            heartbeat: 1,
            members,
            reply: false,
        },
    );
    assert_eq!(m.len(), 4);
    assert_eq!(m.status(2), Some(Status::Suspect));
    assert!(out.events.contains(&Event::Joined(2, None)));
    assert!(out.events.contains(&Event::Suspected(2, None)));
}

#[test]
fn a_member_that_goes_lowers_what_a_verdict_needs() {
    // Two of four suspect 2: the third accuser is missing, until it leaves.
    let mut m = with_members([2, 3, 4]);
    for accuser in [1, 3] {
        let u = Update {
            accuser: Some(accuser),
            ..with(alive(2, 0), Status::Suspect)
        };
        m.receive(3, gossip(0, vec![u]));
    }
    let need = m.config().suspicion_rounds(4);
    let beats = |m: &mut Membership, from: u64, rounds: u64| {
        let mut died = false;
        for beat in from..from + rounds {
            m.receive(3, gossip(beat, vec![]));
            m.receive(4, gossip(beat, vec![]));
            died |= m.tick().events.contains(&Event::Died(2, None));
        }
        died
    };
    assert!(!beats(&mut m, 1, need + 1));
    m.receive(4, gossip(100, vec![with(alive(4, 1), Status::Left)]));
    assert!(beats(&mut m, 101, 1));
}
