//! The planted bugs: what the adapters between the model's network and the
//! real state machines change.

use super::*;

/// Hands a request to a worker, and returns its reply; `None` if it gives
/// none.
pub(super) fn handle(mutant: PartsMutant, decider: &mut Decider, e: &Envelope) -> Option<Reply> {
    let request = e.request.clone();
    let of_a_name = matches!(
        request.ask,
        Ask::Lookup { .. } | Ask::Prepare { .. } | Ask::Accept { .. }
    );
    match mutant {
        PartsMutant::AnswerBeforeStore if matches!(request.ask, Ask::Accept { .. }) => {
            Some(decider.clone().handle(e.from, request))
        }
        PartsMutant::FrozenVotes if of_a_name && !decider.is_recovering() => {
            let Some(held) = decider.held().cloned() else {
                return Some(decider.handle(e.from, request));
            };
            let thawed = Held {
                promised: Ballot::default(),
                ..held.clone()
            };
            *decider = with(decider, thawed);
            let reply = decider.handle(e.from, request);
            let after = decider.held().cloned().unwrap_or_default();
            *decider = with(
                decider,
                Held {
                    promised: held.promised,
                    ..after
                },
            );
            Some(reply)
        }
        PartsMutant::InstallAgain => {
            if let (Ask::Install { to, .. }, Some(held)) = (&request.ask, decider.held())
                && held.deciders == *to
                && !decider.is_recovering()
            {
                let mut older = held.clone();
                older.deciders.number -= 1;
                *decider = with(decider, older);
            }
            Some(decider.handle(e.from, request))
        }
        PartsMutant::OpensEarly if matches!(request.ask, Ask::Close(_)) => {
            let mut reply = decider.handle(e.from, request.clone());
            if let Answer::Closed { since } = reply.answer {
                let by = Vec::new();
                let ask = Ask::Open { since, by };
                reply = decider.handle(e.from, Request { ask, ..request });
            }
            Some(reply)
        }
        PartsMutant::EarlierLifetime | PartsMutant::VoidPermission => {
            let mut request = request;
            if let Ask::Open { since, by } = &mut request.ask {
                let closed = decider.held().and_then(|h| h.closed);
                match mutant {
                    PartsMutant::VoidPermission => by.clear(),
                    _ => *since = closed.unwrap_or(*since),
                }
            }
            Some(decider.handle(e.from, request))
        }
        PartsMutant::StaleClose if matches!(request.ask, Ask::Close(_)) => {
            let before = decider.held().and_then(|h| h.closed);
            let mut reply = decider.handle(e.from, request);
            if let (Some(before), Answer::Closed { since }) = (before, &mut reply.answer) {
                *since = before;
                let held = decider.held().cloned().unwrap_or_default();
                let closed = Some(before);
                *decider = with(decider, Held { closed, ..held });
            }
            Some(reply)
        }
        PartsMutant::ForgetsHandOver if matches!(request.ask, Ask::HandOver { .. }) => {
            Some(decider.clone().handle(e.from, request))
        }
        PartsMutant::StickyVote => {
            let vote = decider.held().and_then(|h| h.table.0.get(&name()));
            let vote = vote.and_then(|e| e.vote.clone());
            if let (Ask::Accept { set, .. }, Some(vote)) = (&request.ask, &vote)
                && vote.set != *set
            {
                return None;
            }
            let mut reply = decider.handle(e.from, request);
            if let Answer::Promised(vote) | Answer::Open { vote, .. } = &mut reply.answer {
                *vote = None;
            }
            Some(reply)
        }
        _ => Some(decider.handle(e.from, request)),
    }
}

/// The same worker with another state.
fn with(decider: &Decider, held: Held) -> Decider {
    let durable = Durable {
        place: Place::Held(held),
        recovered: decider.durable().recovered.clone(),
    };
    Decider::from_durable(decider.worker(), decider.incarnation(), durable)
}

/// Changes a reply on its way to the one that asked.
pub(super) fn reply(mutant: PartsMutant, w: &World, e: &Envelope, reply: &mut Reply) {
    match (mutant, &mut reply.answer) {
        (PartsMutant::NoVoid, _) => reply.recovered.clear(),
        (PartsMutant::DecidedOnly, Answer::Frozen { table, .. }) => {
            table.0.retain(|_, entry| entry.decided);
        }
        (PartsMutant::DropMinority, Answer::Frozen { table, .. }) => {
            let deciders = &e.request.deciders;
            drop_minority(w, deciders, table);
        }
        (PartsMutant::SilentBehind, Answer::Behind { from }) => *from = None,
        (PartsMutant::UnreadSeal, Answer::State(Place::Held(held))) => held.sealed = None,
        _ => {}
    }
}

fn drop_minority(w: &World, deciders: &Deciders, table: &mut Table) {
    let votes = |set: &[WorkerId]| {
        let held = w.nodes.iter().filter_map(|n| n.decider.held());
        let of = held.filter(|h| h.deciders == *deciders);
        let entries = of.filter_map(|h| h.table.0.get(&name()));
        entries
            .filter(|e| e.vote.as_ref().is_some_and(|v| v.set == set))
            .count()
    };
    table.0.retain(|_, entry| match &entry.vote {
        Some(vote) => entry.decided || votes(&vote.set) >= deciders.majority(),
        None => false,
    });
}

/// What a recovery hears: the reply; and, if it counts itself, an answer in
/// the name of another decider, as if its own empty state were one; or, if
/// one that knows of no hand-over, or is installed among others, is enough,
/// the reply as that of each. One that keeps old answers hears of no loss.
pub(super) fn read(
    mutant: PartsMutant,
    me: WorkerId,
    e: &Envelope,
    mut reply: Reply,
) -> Vec<(WorkerId, Reply)> {
    let mut all = Vec::new();
    if mutant == PartsMutant::OldAnswer {
        if reply.answer == Answer::Recovering {
            return all;
        }
        reply.recovered.clear();
    }
    if let (PartsMutant::ForgetsOnOneWord, Answer::State(Place::Held(h))) = (mutant, &reply.answer)
        && !h.deciders.holds(me)
    {
        let others = h.deciders.members.iter().filter(|&&w| w != e.to);
        all.extend(others.map(|&w| (w, reply.clone())));
    }
    let counts_itself = mutant == PartsMutant::CountItself;
    if let (PartsMutant::LoneUnaware, Answer::State(Place::Held(h))) = (mutant, &reply.answer)
        && h.sealed.as_ref().is_some_and(|s| s.to == [me])
        && h.handed_over.is_none()
    {
        let others = e.request.deciders.members.iter().copied();
        let others = others.filter(|&w| w != me && w != e.to);
        all.extend(others.map(|w| (w, reply.clone())));
    }
    if counts_itself && reply.answer != Answer::Recovering {
        let empty = Reply {
            answer: Answer::State(Place::None),
            recovered: Vec::new(),
            ..reply.clone()
        };
        let others = e.request.deciders.members.iter().copied();
        let mut others = others.filter(|&w| w != me && w != e.to);
        all.extend(others.next().map(|w| (w, empty)));
    }
    all.push((e.to, reply));
    all
}

/// Hands a reply to a mover; `twice` also in the name of another decider.
pub(super) fn moves(op: &mut Move, e: &Envelope, reply: Reply, twice: bool) -> Outgoing {
    let mut out = Vec::new();
    if twice {
        let other = (e.request.deciders.members.iter()).find(|&&w| w != e.to);
        if let Some(&other) = other {
            out.extend(op.handle(other, reply.clone()));
        }
    }
    out.extend(op.handle(e.to, reply));
    out
}

/// Tells the deciders before `to` to forget the part.
pub(super) fn retire(w: &mut World, nodes: &[Node], e: &Envelope, to: &Deciders) {
    let old = nodes.iter().enumerate().filter(|(_, n)| {
        let number = n.decider.held().map(|h| h.deciders.number);
        number.is_some_and(|number| number < to.number)
    });
    let request = Request {
        ask: Ask::Retire { to: to.clone() },
        ..e.request.clone()
    };
    let out: Outgoing = old
        .map(|(n, _)| n as WorkerId + 1)
        .filter(|&w| !to.holds(w))
        .map(|w| (w, request.clone()))
        .collect();
    w.send(e.from, out);
}
