//! The register model as Stateright searches it: first states, actions and
//! laws.

use super::*;

impl Model for RegisterModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let pinned = |set: &[WorkerId]| RegisterDurable {
            set: set.to_vec(),
            ..RegisterDurable::default()
        };
        let group = self.group();
        let old: Vec<WorkerId> = (1..=self.old.unwrap_or(self.replicas)).collect();
        vec![World {
            replicas: group
                .iter()
                .map(|r| ReplicaNode {
                    incarnation: 1,
                    replica: match self.mutant {
                        RegisterMutant::UnlearnedPin if !old.contains(r) => RegisterReplica::new(1),
                        _ => RegisterReplica::from_durable(pinned(&old), 1),
                    },
                    recovery: None,
                })
                .collect(),
            clients: CLIENTS[..self.scripts.len()]
                .iter()
                .enumerate()
                .map(|(c, &id)| {
                    let config = if self.shrunk == Some(c) {
                        Self::majority(&[1])
                    } else if c == 0 {
                        Self::majority(&old)
                    } else {
                        Self::majority(&group)
                    };
                    ClientNode {
                        client: RegisterClient::new(id, 1, config, 1)
                            .with_ranking(CLIENTS.to_vec()),
                        next: 0,
                        running: None,
                        seen: None,
                        copy: None,
                    }
                })
                .collect(),
            net: Vec::new(),
            history: Vec::new(),
            effects: Slot::default().encode(),
            completions: 0,
            faults: self.faults,
            amnesia: self.amnesia,
            unlinearizable: false,
            regressed: false,
            answered_while_recovering: false,
            abandoned: false,
            recovered: false,
            outbid: false,
            votes: Vec::new(),
            decided: None,
            torn: false,
            early: false,
            killed: false,
            stuck: false,
            looks: 0,
        }]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        for (c, node) in w.clients.iter().enumerate() {
            let id = CLIENTS[c];
            if node.running.is_none() {
                if node.copy.is_some() {
                    actions.push(Action::Copy(id));
                } else if node.next < self.scripts[c].len() {
                    actions.push(Action::Start(id));
                }
            }
            if node.running.is_some() && w.waits_on_nothing(id) {
                actions.push(Action::Tick(id));
            }
            if self.kills && !w.killed && node.running.as_ref().is_some_and(|r| r.grow.is_some()) {
                actions.push(Action::Kill(id));
            }
        }
        for (r, node) in w.replicas.iter().enumerate() {
            let id = r as WorkerId + 1;
            if node.recovery.is_some() && w.waits_on_nothing(id) {
                actions.push(Action::Tick(id));
            }
            for (t, told) in w.replicas.iter().enumerate() {
                let (mut mine, said) = (node.replica.clone(), told.replica.durable());
                let grew = !told.replica.is_recovering() && !said.from.is_empty();
                if grew && mine.name(&said.set, &said.from) {
                    actions.push(Action::Hear(id, t as WorkerId + 1));
                }
            }
            if w.faults > 0 {
                actions.push(Action::Restart(id));
                if w.amnesia > 0 && !node.replica.is_recovering() && self.spares(w, id) {
                    let mut named: Vec<&[WorkerId]> = Vec::new();
                    for (t, told) in w.replicas.iter().enumerate() {
                        let set = told.replica.set();
                        if t != r && !told.replica.is_recovering() && !named.contains(&set) {
                            named.push(set);
                            actions.push(Action::Forget(id, t as WorkerId + 1));
                        }
                    }
                }
            }
        }
        for (_, e) in &w.net {
            actions.push(Action::Deliver(e.clone()));
            if w.faults > 0 {
                actions.push(Action::Duplicate(e.clone()));
                actions.push(Action::Lose(e.clone()));
                actions.push(Action::LoseReply(e.clone()));
                actions.push(Action::FailStore(e.clone()));
            }
        }
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        match action {
            Action::Start(id) => {
                let c = Self::client(id)?;
                let node = &mut w.clients[c];
                let step = node.next;
                node.next += 1;
                let value = Self::value(c, step);
                let kind = match self.scripts[c][step] {
                    Script::Read => Kind::Read,
                    Script::Write => Kind::Write(value),
                    Script::Cas => Kind::Cas(node.seen, value),
                };
                if let (true, 0, Kind::Write(v)) = (self.copies, c, kind)
                    && self.mutant != RegisterMutant::CopiedWrite
                {
                    // The first run claims the write's key.
                    let (key, args, root) = Self::keyed(c, step, v);
                    let slot = Self::slot(&w);
                    match effect::step(
                        &slot,
                        &key,
                        &args,
                        root,
                        Self::claim(c, 0),
                        &Known::default(),
                    ) {
                        Step::Claim(next) => w.effects = next.encode(),
                        other => unreachable!("a fresh key took {other:?}"),
                    }
                }
                let node = &mut w.clients[c];
                let (op, out) = kind.start(&mut node.client);
                let set = op.config().replicas().to_vec();
                // What it returned is filled in when it returns.
                let record = match kind {
                    Kind::Read => RegisterOp::Read(None),
                    Kind::Write(v) => RegisterOp::Write(v.into()),
                    Kind::Cas(x, v) => RegisterOp::Cas {
                        expected: x.map(u64::from),
                        new: v.into(),
                        result: CasResult::Swapped,
                    },
                };
                w.history.push(Call {
                    maker: id,
                    op: Op {
                        op: record,
                        call: 2 * w.completions + 1,
                        ret: None,
                    },
                });
                w.clients[c].running = Some(Running {
                    call: w.history.len() - 1,
                    kind,
                    op,
                    grow: None,
                    ballot: Tag::default(),
                    raised: 0,
                    copy: false,
                });
                Self::send(&mut w, id, &set, out);
            }
            Action::Copy(id) if self.copies && self.mutant != RegisterMutant::CopiedWrite => {
                // The copy takes the step its effect record gives.
                let c = Self::client(id)?;
                let (call, v) = w.clients[c].copy.take()?;
                let step = w.clients[c].next - 1;
                let (key, args, root) = Self::keyed(c, step, v);
                let slot = Self::slot(&w);
                match effect::step(
                    &slot,
                    &key,
                    &args,
                    root,
                    Self::claim(c, 1),
                    &Known::default(),
                ) {
                    Step::Replay(o) if o == b"written" => {
                        let tag = Default::default();
                        Self::returned(&mut w, c, call, Kind::Write(v), Outcome::Written { tag });
                    }
                    // May or may not have taken effect: never returns.
                    Step::Replay(_) => {}
                    other => panic!("a copy of a finished write took {other:?}"),
                }
            }
            Action::Copy(id) => {
                let c = Self::client(id)?;
                let node = &mut w.clients[c];
                let (call, v) = node.copy.take()?;
                let kind = Kind::Write(v);
                let (op, out) = kind.start(&mut node.client);
                let set = op.config().replicas().to_vec();
                node.running = Some(Running {
                    call,
                    kind,
                    op,
                    grow: None,
                    ballot: Tag::default(),
                    raised: 0,
                    copy: true,
                });
                Self::send(&mut w, id, &set, out);
            }
            Action::Deliver(e) => {
                w.remove(&e);
                self.deliver(&mut w, e, false);
            }
            Action::Duplicate(e) => {
                w.faults -= 1;
                self.deliver(&mut w, e, false);
            }
            Action::LoseReply(e) => {
                w.faults -= 1;
                w.remove(&e);
                self.deliver(&mut w, e, true);
            }
            Action::Lose(e) => {
                w.faults -= 1;
                w.remove(&e);
            }
            Action::FailStore(e) => {
                let r = Self::replica(e.to)?;
                let node = &mut w.replicas[r];
                let mut copy = node.replica.clone();
                copy.handle(e.from, self.set(&e), e.request.clone());
                if copy.durable() == node.replica.durable() {
                    // Nothing to store: no store to fail.
                    return None;
                }
                if self.mutant == RegisterMutant::ForgottenPromise {
                    let before = node.replica.promised();
                    node.replica = RegisterReplica::new(node.incarnation);
                    if node.replica.promised() < before {
                        w.regressed = true;
                    }
                }
                w.faults -= 1;
                w.remove(&e);
            }
            Action::Tick(id) => {
                if let Some(c) = Self::client(id) {
                    let run = w.clients[c].running.as_mut()?;
                    let active = run.grow.as_mut().unwrap_or(&mut run.op);
                    let out = active.tick();
                    self.advance(&mut w, c, out);
                } else {
                    let rec = w.replicas[Self::replica(id)?].recovery.clone()?;
                    Self::send(&mut w, id, rec.set(), rec.resend());
                }
            }
            Action::Kill(id) => {
                let c = Self::client(id)?;
                w.clients[c].running = None;
                w.clients[c].next = self.scripts[c].len();
                w.killed = true;
                w.stuck = !self.ends(w.clone());
            }
            Action::Restart(id) => {
                w.faults -= 1;
                let r = Self::replica(id)?;
                if w.replicas[r].replica.is_recovering() {
                    // Recovery is volatile: it starts again.
                    w.replicas[r].incarnation += 1;
                    let node = &mut w.replicas[r];
                    let d = node.replica.durable().clone();
                    node.replica = RegisterReplica::recovering_from(d, node.incarnation);
                    self.recover(&mut w, r);
                } else {
                    let node = &mut w.replicas[r];
                    node.incarnation += 1;
                    let durable = node.replica.durable().clone();
                    let before = node.replica.promised();
                    node.replica = RegisterReplica::from_durable(durable, node.incarnation);
                    if node.replica.promised() < before {
                        w.regressed = true;
                    }
                }
            }
            Action::Hear(id, told) => {
                self.hear(&mut w, Self::replica(id)?, Self::replica(told)?);
            }
            Action::Forget(id, told) => {
                w.faults -= 1;
                w.amnesia -= 1;
                self.forget(&mut w, Self::replica(id)?, Self::replica(told)?);
                w.stuck |= self.kills && !self.ends(w.clone());
            }
        }
        Some(w)
    }

    /// Competing rounds can reject each other, each with larger tags: runs
    /// stop at a bound on the tags' sequence numbers.
    fn within_boundary(&self, w: &World) -> bool {
        w.replicas.iter().all(|r| {
            let d = r.replica.durable();
            d.tag.stamp.sequence <= self.max_number && d.promised.stamp.sequence <= self.max_number
        })
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always("the history is linearizable", |_, w: &World| {
                !w.unlinearizable
            }),
            Property::always("no replica's promise or tag goes down", |_, w: &World| {
                !w.regressed
            }),
            Property::always(
                "a replica without its state answers nothing",
                |_, w: &World| !w.answered_while_recovering,
            ),
            Property::always("no yielder waits on a round that ended", |_, w: &World| {
                !w.abandoned
            }),
            Property::always("a set moves once, with one value", |_, w: &World| !w.torn),
            Property::always("only a decided growth moves a replica", |_, w: &World| {
                !w.early
            }),
            Property::always(
                "a replica keeps nothing of a set it left",
                |_, w: &World| {
                    w.replicas.iter().all(|r| {
                        let d = r.replica.durable();
                        let on = |to: &[WorkerId]| precedes(&d.set, to);
                        (d.moving.is_empty() || on(&d.moving))
                            && d.sealed.as_ref().is_none_or(|s| on(&s.to))
                    })
                },
            ),
            Property::always("a decided growth is not outbid", |_, w: &World| !w.outbid),
            Property::always("no growth waits for a dead one for ever", |_, w: &World| {
                !w.stuck
            }),
            Property::always(
                "a recovery of a key with one first set ends once every other replica answered",
                |_, w: &World| {
                    let knows = |n: &ReplicaNode| !n.replica.is_recovering();
                    w.replicas.iter().enumerate().all(|(r, n)| {
                        let stuck = n.recovery.as_ref().is_some_and(Recovery::is_stuck);
                        let others = w.replicas.iter().enumerate().filter(|(o, _)| *o != r);
                        !stuck || !others.map(|(_, o)| o).all(knows)
                    })
                },
            ),
            Property::sometimes("every operation completes", |m: &Self, w: &World| {
                w.history.len() == m.scripts.iter().map(Vec::len).sum::<usize>()
                    && w.history.iter().all(|c| c.op.ret.is_some())
            }),
            Property::sometimes("a compare-and-set swaps", |_, w: &World| {
                w.history.iter().any(|c| {
                    c.op.ret.is_some()
                        && matches!(
                            c.op.op,
                            RegisterOp::Cas {
                                result: CasResult::Swapped,
                                ..
                            }
                        )
                })
            }),
            Property::sometimes("a compare-and-set mismatches", |_, w: &World| {
                w.history.iter().any(|c| {
                    c.op.ret.is_some()
                        && matches!(
                            c.op.op,
                            RegisterOp::Cas {
                                result: CasResult::Found(_),
                                ..
                            }
                        )
                })
            }),
            Property::sometimes("a recovery completes", |_, w: &World| w.recovered),
        ]
    }
}

impl RegisterModel {
    /// Whether every client still alive ends what it runs, and what it has
    /// left to run, if from now on every message arrives: round by round,
    /// the messages on their way, then a tick of each client that waits for
    /// no message.
    fn ends(&self, mut w: World) -> bool {
        for _ in 0..ROUNDS_TO_END {
            let mut actions = Vec::new();
            self.actions(&w, &mut actions);
            actions.retain(|a| {
                use Action::{Deliver, Hear, Start, Tick};
                matches!(a, Start(_) | Deliver(_) | Tick(_) | Hear(..))
            });
            if actions.is_empty() {
                return w.clients.iter().all(|c| c.running.is_none());
            }
            for action in actions {
                // A message an earlier one of this round made stale is gone.
                if let Action::Deliver(e) = &action
                    && !w.net.iter().any(|(_, x)| x == e)
                {
                    continue;
                }
                if let Some(next) = self.next_state(&w, action) {
                    w = next;
                }
            }
        }
        false
    }

    /// A one-line description of a state, for counterexamples: each
    /// replica's incarnation, then its tag (sequence, writer), value and
    /// promise; each operation, with what it returned.
    pub fn describe(&self, w: &World) -> String {
        let replicas: Vec<String> = w
            .replicas
            .iter()
            .zip(1..)
            .map(|(r, id)| {
                let d = r.replica.durable();
                let state = if r.replica.is_recovering() {
                    "recovering".to_string()
                } else {
                    format!(
                        "{:?}{}{}({},{})={:?} p({},{})",
                        d.set,
                        if d.awaiting { "awaiting" } else { "" },
                        if d.sealed.is_some() { "sealed" } else { "" },
                        d.tag.stamp.sequence,
                        d.tag.writer,
                        d.value,
                        d.promised.stamp.sequence,
                        d.promised.writer
                    )
                };
                format!("r{id}@{}={state}", r.incarnation)
            })
            .collect();
        let calls: Vec<String> = w
            .history
            .iter()
            .map(|c| match c.op.ret {
                Some(_) => format!("{}:{:?}", c.maker, c.op.op),
                None => format!("{}:open", c.maker),
            })
            .collect();
        format!("{} | {}", replicas.join(" "), calls.join(" "))
    }
}
