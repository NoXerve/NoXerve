//! One round before a verdict is due, its witnesses are asked.

use super::*;

/// Member 1 among 40, in whose view members `suspects` are suspected by
/// enough others. They never answer it; everybody else does, as `answer`
/// says, and members 30 to 32 talk to it every round. Returns the events with the rounds they came in, and how many
/// questions member 1 sent in each round: pings that carry a suspicion of
/// one of the suspects to somebody else, in rounds without a verdict.
fn judge(
    suspects: std::ops::RangeInclusive<WorkerId>,
    mut answer: impl FnMut(u64, &Outgoing) -> Vec<(WorkerId, Message)>,
) -> Vec<(u64, Event)> {
    let mut m = with_members(2..=40);
    for accuser in [20, 21, 22] {
        let accused = suspects.clone().map(|id| Update {
            accuser: Some(accuser),
            ..with(alive(id, 0), Status::Suspect)
        });
        m.receive(3, gossip(0, accused.collect()));
    }
    let mut events = Vec::new();
    for beat in 1..=60 {
        // Three members are heard every round, so that they are fresh
        // witnesses whether or not anybody answers.
        for witness in 30..=32 {
            m.receive(witness, gossip(beat, vec![]));
        }
        let silent = |o: &Outgoing| match o.message {
            Message::Ping { target, .. } | Message::PingReq { target, .. } => {
                suspects.contains(&target)
            }
            _ => false,
        };
        let new = drive(
            &mut m,
            1,
            |round, o| {
                if silent(o) { vec![] } else { answer(round, o) }
            },
        );
        events.extend(new.into_iter().map(|e| (m.round(), e)));
    }
    events
}

/// The suspicions of `suspects` that a ping carries.
fn carried(o: &Outgoing, suspects: &std::ops::RangeInclusive<WorkerId>) -> Vec<WorkerId> {
    let Message::Ping { gossip, .. } = &o.message else {
        return vec![];
    };
    gossip
        .iter()
        .filter(|u| u.status == Status::Suspect && suspects.contains(&u.id))
        .map(|u| u.id)
        .collect()
}

fn round_of(events: &[(u64, Event)], event: &Event) -> Option<u64> {
    events.iter().find(|(_, e)| e == event).map(|&(r, _)| r)
}

#[test]
fn a_verdict_is_preceded_by_a_question_to_each_witness() {
    let mut pings: Vec<(u64, WorkerId)> = Vec::new();
    let events = judge(7..=7, |round, o| {
        if !carried(o, &(7..=7)).is_empty() {
            pings.push((round, o.to.expect("a member")));
        }
        everyone_answers(round, o)
    });
    let died = round_of(&events, &Event::Died(7, None)).expect("a verdict");
    let asked: Vec<WorkerId> = pings
        .iter()
        .filter(|p| p.0 == died - 1)
        .map(|p| p.1)
        .collect();
    assert!(asked.len() >= 3, "asked {asked:?} in round {}", died - 1);
}

#[test]
fn a_witness_that_knows_better_prevents_the_verdict() {
    // Only an answer to a question brings the refutation: that of somebody
    // who is pinged in a round with several pings.
    let mut last = (0, 0);
    let events = judge(7..=7, |round, o| match o.message {
        Message::Ping { seq, target, .. } => {
            last = (round, if last.0 == round { last.1 + 1 } else { 1 });
            let news = if last.1 >= 3 && !carried(o, &(7..=7)).is_empty() {
                vec![alive(7, 1)]
            } else {
                vec![]
            };
            let answer = Message::Ack {
                heartbeat: round,
                seq,
                digest: 0,
                gossip: news,
            };
            vec![(target, answer)]
        }
        _ => everyone_answers(round, o),
    });
    let recovered = round_of(&events, &Event::Recovered(7, None));
    assert!(recovered.is_some(), "{events:?}");
    assert_eq!(round_of(&events, &Event::Died(7, None)), None);
}

#[test]
fn a_question_that_nobody_answers_delays_nothing() {
    let answered = judge(7..=7, everyone_answers);
    let died = round_of(&answered, &Event::Died(7, None)).expect("a verdict");
    // The questions are the first pings of the round before the verdict.
    let mut questions = 0;
    let unanswered = judge(7..=7, |round, o| {
        let question = round == died - 1 && !carried(o, &(7..=7)).is_empty() && questions < 3;
        questions += u32::from(question);
        if question {
            vec![]
        } else {
            everyone_answers(round, o)
        }
    });
    assert_eq!(questions, 3);
    assert_eq!(round_of(&unanswered, &Event::Died(7, None)), Some(died));
}

#[test]
fn many_verdicts_at_once_share_the_questions() {
    let mut pings = std::collections::BTreeMap::<u64, u32>::new();
    let mut most = 0;
    let suspects = 5..=19;
    let events = judge(suspects.clone(), |round, o| {
        if let Message::Ping { gossip, .. } = &o.message {
            *pings.entry(round).or_default() += 1;
            most = most.max(gossip.len());
        }
        everyone_answers(round, o)
    });
    let died = |e: &&(u64, Event)| matches!(e.1, Event::Died(_, _));
    assert_eq!(events.iter().filter(died).count(), suspects.count());
    // Three questions, the regular probe and one out of turn.
    assert!(pings.values().all(|&n| n <= 5), "{pings:?}");
    assert!(most <= Config::default().max_piggyback + 1);
}
