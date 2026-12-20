//! An outdated suspicion or verdict is corrected by whoever knows better.

use super::*;

/// Member 1 among 40, that heard member 7 refute a suspicion long ago: the
/// rumor of it is spent.
fn long_after_a_refutation() -> Membership {
    let mut m = with_members(2..=40);
    m.receive(3, gossip(1, vec![alive(7, 1)]));
    drive(&mut m, 60, everyone_answers);
    assert!(m.gossip(None).iter().all(|u| u.id != 7), "spent");
    m
}

/// What member 1 answers member 9, whose ping carries `news`.
fn answer(m: &mut Membership, news: Vec<Update>) -> Vec<Update> {
    let heartbeat = m.round() + 1;
    let out = m.receive(
        9,
        Message::Ping {
            heartbeat,
            seq: 1,
            target: 1,
            digest: m.digest(),
            gossip: news,
        },
    );
    let mut acks = out.messages.into_iter().filter_map(|o| match o.message {
        Message::Ack { gossip, .. } if o.to == Some(9) => Some(gossip),
        _ => None,
    });
    acks.next().expect("an ack")
}

#[test]
fn an_ack_corrects_an_outdated_suspicion_or_verdict() {
    for status in [Status::Suspect, Status::Dead] {
        let mut m = long_after_a_refutation();
        let reply = answer(&mut m, vec![with(alive(7, 0), status)]);
        assert_eq!(reply, [alive(7, 1)], "{status:?}");
        assert_eq!(m.status(7), Some(Status::Alive));
    }
}

#[test]
fn an_ack_does_not_contradict_what_is_not_refuted() {
    let mut m = long_after_a_refutation();
    // A newer suspicion, one of a member that refuted nothing, and the
    // departure of a member, which nothing takes back.
    let news = vec![
        with(alive(7, 1), Status::Suspect),
        with(alive(8, 0), Status::Suspect),
        with(alive(10, 0), Status::Left),
    ];
    let reply = answer(&mut m, news);
    assert!(reply.iter().all(|u| u.status != Status::Alive), "{reply:?}");
}

#[test]
fn corrections_leave_half_of_an_ack_to_rumors() {
    let mut m = with_members(2..=40);
    m.receive(3, gossip(1, (10..40).map(|id| alive(id, 1)).collect()));
    drive(&mut m, 60, everyone_answers);
    m.receive(3, gossip(99, (10..40).map(|id| alive(id, 2)).collect()));
    let outdated = (10..40).map(|id| with(alive(id, 0), Status::Suspect));
    let reply = answer(&mut m, outdated.collect());
    let half = m.config().max_piggyback / 2;
    assert_eq!(reply.len(), 2 * half);
}

/// What member 1 answers member 9, that asks it about member `target` with
/// `news`, once the target answered.
fn answer_for(m: &mut Membership, target: WorkerId, news: Vec<Update>) -> Vec<Update> {
    let heartbeat = m.round() + 1;
    let out = m.receive(
        9,
        Message::PingReq {
            heartbeat,
            seq: 5,
            target,
            target_addr: format!("test://{target}"),
            gossip: news,
        },
    );
    let asked = out.messages.iter().find_map(|o| match o.message {
        Message::Ping { seq, .. } if o.to == Some(target) => Some(seq),
        _ => None,
    });
    let out = m.receive(target, ack(heartbeat, asked.expect("a ping to the target")));
    let mut acks = out.messages.into_iter().filter_map(|o| match o.message {
        Message::Ack { seq: 5, gossip, .. } if o.to == Some(9) => Some(gossip),
        _ => None,
    });
    acks.next().expect("an ack for the asker")
}

#[test]
fn a_helper_corrects_the_asker_with_the_ack_it_forwards() {
    // About the member it was asked to probe, and about any other.
    for target in [7, 8] {
        for status in [Status::Suspect, Status::Dead] {
            let mut m = long_after_a_refutation();
            let reply = answer_for(&mut m, target, vec![with(alive(7, 0), status)]);
            assert_eq!(reply, [alive(7, 1)], "{status:?}, probing {target}");
        }
    }
}

#[test]
fn an_asker_tells_its_helpers_that_it_suspects_the_target() {
    let mut m = with_members(2..=40);
    m.receive(3, gossip(1, vec![with(alive(7, 0), Status::Suspect)]));
    // Until the rumor of the suspicion is spent, and beyond.
    let mut asked = 0;
    drive(&mut m, 200, |round, o| match &o.message {
        Message::Ping { target: 7, .. } => vec![],
        Message::PingReq {
            target: 7, gossip, ..
        } => {
            asked += 1;
            assert_eq!(gossip[0].id, 7);
            assert_eq!(gossip[0].status, Status::Suspect);
            vec![]
        }
        _ => everyone_answers(round, o),
    });
    assert!(asked > 0);
}

#[test]
fn a_helper_passes_on_the_refutation_that_the_ack_itself_brings() {
    let mut m = with_members(2..=40);
    let heartbeat = m.round() + 1;
    let out = m.receive(
        9,
        Message::PingReq {
            heartbeat,
            seq: 5,
            target: 7,
            target_addr: "test://7".into(),
            gossip: vec![with(alive(7, 0), Status::Suspect)],
        },
    );
    let ping = out.messages.iter().find_map(|o| match &o.message {
        Message::Ping { seq, gossip, .. } => Some((*seq, gossip.clone())),
        _ => None,
    });
    let (seq, told) = ping.expect("a ping to the target");
    assert_eq!(told[0], with(alive(7, 0), Status::Suspect));
    let refuted = Message::Ack {
        heartbeat,
        seq,
        digest: 0,
        gossip: vec![alive(7, 1)],
    };
    let out = m.receive(7, refuted);
    let to_asker: Vec<&Message> = out
        .messages
        .iter()
        .filter(|o| o.to == Some(9))
        .map(|o| &o.message)
        .collect();
    let [Message::Ack { seq: 5, gossip, .. }] = to_asker[..] else {
        panic!("one ack for the asker: {to_asker:?}");
    };
    assert_eq!(gossip[0], alive(7, 1));
}

#[test]
fn a_correction_and_the_rumor_of_it_take_one_place() {
    let mut m = with_members(2..=40);
    // Refuted just now: the rumor of it is still under way, with others.
    let news = [7, 11, 12, 13].map(|id| alive(id, 1));
    m.receive(3, gossip(1, news.to_vec()));
    let reply = answer(&mut m, vec![with(alive(7, 0), Status::Suspect)]);
    let told = |id| reply.iter().filter(|u| u.id == id).count();
    assert_eq!([7, 11, 12, 13].map(told), [1; 4], "{reply:?}");
}

#[test]
fn an_accusation_still_goes_along_with_the_suspicion() {
    // The record of a suspect names no accuser, the rumor does: to the
    // receiver it is a confirmation.
    let mut m = with_members(2..=40);
    let accused = Update {
        accuser: Some(20),
        ..with(alive(7, 0), Status::Suspect)
    };
    m.receive(3, gossip(1, vec![accused.clone()]));
    let record = with(alive(7, 0), Status::Suspect);
    let message = m.gossip_after(vec![record.clone()], Some(9));
    assert!(message.contains(&record) && message.contains(&accused));
}
