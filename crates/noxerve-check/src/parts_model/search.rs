//! The model as Stateright searches it: first states, actions and laws.

use stateright::{Model, Property};

use super::*;

impl PartsModel {
    /// Whether progress is checked on this state.
    fn is_due(&self, w: &World) -> bool {
        let mut h = DefaultHasher::new();
        w.hash(&mut h);
        self.progress_every > 0 && h.finish().is_multiple_of(self.progress_every)
    }

    /// The numbers of the deciders that one may start from.
    fn views(&self, w: &World) -> impl Iterator<Item = u64> {
        let newest = self.newest(w).number;
        let all = w.sets.keys().copied();
        all.filter(move |&n| self.old_views || n == 0 || n == newest)
    }

    /// The numbers of the deciders that one may hear of.
    fn heard(&self, w: &World) -> impl Iterator<Item = u64> {
        let newest = self.newest(w).number;
        let all = w.sets.keys().copied();
        all.filter(move |&n| self.old_views || n == newest)
    }

    /// Takes out what a worker would do exactly as another one, its twin,
    /// with a smaller name.
    fn leave_to_twins(&self, w: &World, actions: &mut Vec<Action>) {
        let has_twin = |id| (1..id).any(|other| self.are_twins(w, other, id));
        let second: Vec<WorkerId> = (2..=self.workers).filter(|&id| has_twin(id)).collect();
        actions.retain(|a| match a {
            Action::Deliver(e) | Action::Duplicate(e) | Action::Lose(e) | Action::LoseReply(e) => {
                !second.contains(&e.to)
            }
            Action::Forget(id, _) | Action::Hear(id, _) => !second.contains(id),
            Action::Start(..) | Action::Tick(_) | Action::Kill(_) => true,
        });
    }
}

impl Model for PartsModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        vec![self.first_world()]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        for (i, run) in w.runs[..self.tasks.len()].iter().enumerate() {
            match run {
                Run::Idle => actions.extend(self.views(w).map(|n| Action::Start(i, n))),
                Run::Moving { .. } | Run::Deciding { .. } if w.kills > 0 => {
                    actions.push(Action::Kill(i));
                }
                _ => {}
            }
        }
        let runners = RUNNERS..RUNNERS + self.tasks.len() as WorkerId;
        for id in (1..=self.workers).chain(runners) {
            if w.is_busy(id) && w.waits_on_nothing(id) {
                actions.push(Action::Tick(id));
            }
        }
        for id in 1..=self.workers {
            let n = id as usize - 1;
            let later = self.heard(w).map(|number| Self::numbered(w, number));
            let later = later.filter(|d| self.would_hear(w, n, d));
            actions.extend(later.map(|d| Action::Hear(id, d.number)));
        }
        for (_, e) in &w.net {
            actions.push(Action::Deliver(e.clone()));
            if w.faults > 0 {
                actions.push(Action::Duplicate(e.clone()));
                actions.push(Action::Lose(e.clone()));
                actions.push(Action::LoseReply(e.clone()));
            }
        }
        if w.losses > 0 {
            for id in 1..=self.workers {
                let node = &w.nodes[id as usize - 1];
                // One that never decided for the part has nothing to lose.
                let knows = *node.decider.place() != Place::None;
                if knows && !node.decider.is_recovering() && self.bears(w, id) {
                    actions.extend(self.views(w).map(|n| Action::Forget(id, n)));
                }
            }
        }
        if self.twins {
            self.leave_to_twins(w, actions);
        }
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        match action {
            Action::Start(i, number) => {
                let from = Self::numbered(&w, number);
                self.start(&mut w, i, from);
            }
            Action::Deliver(e) => {
                w.remove(&e);
                self.deliver(&mut w, e, false);
            }
            Action::Duplicate(e) => {
                w.faults -= 1;
                self.deliver(&mut w, e, false);
            }
            Action::Lose(e) => {
                w.faults -= 1;
                w.remove(&e);
            }
            Action::LoseReply(e) => {
                w.faults -= 1;
                w.remove(&e);
                self.deliver(&mut w, e, true);
            }
            Action::Tick(id) => self.tick(&mut w, id),
            Action::Forget(id, number) => {
                w.losses -= 1;
                self.forget(&mut w, id, number);
            }
            Action::Hear(id, number) => {
                let deciders = Self::numbered(&w, number);
                self.hear(&mut w, self.node(id)?, &deciders);
            }
            Action::Kill(i) => {
                w.kills -= 1;
                w.runs[i] = Run::Killed;
                w.prune(self.mutant);
            }
        }
        Some(w)
    }

    fn within_boundary(&self, w: &World) -> bool {
        // A mover can go round for ever while an install is in flight, and
        // nobody stores its ballots.
        let begun = w.net.iter().all(|(_, e)| match &e.request.ask {
            Ask::Freeze { ballot } | Ask::Prepare { ballot, .. } => ballot.round <= self.max_round,
            _ => true,
        });
        let held = w.nodes.iter().filter_map(|n| n.decider.held());
        begun
            && held.into_iter().all(|h| {
                let names = h.table.0.values().map(|e| e.promised.round);
                names.chain([h.promised.round]).all(|r| r <= self.max_round)
            })
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always("the name's history is linearizable", |_, w: &World| {
                !w.unlinearizable
            }),
            Property::always("a name has one first set", |_, w: &World| !w.two_firsts),
            Property::always("a number has one set of deciders", |_, w: &World| {
                !w.two_sets
            }),
            Property::always(
                "a decider without its state answers nothing",
                |_, w: &World| !w.answered_lost,
            ),
            Property::always("everything under way can end", |m: &Self, w: &World| {
                !m.is_due(w) || m.settles(w)
            }),
            Property::always(
                "the part can be installed and open",
                |m: &Self, w: &World| !m.is_due(w) || m.waits_for_good(w) || m.opens(w),
            ),
            Property::sometimes("every task ends", |m: &Self, w: &World| {
                let over = |r: &Run| matches!(r, Run::Over);
                w.runs[..m.tasks.len()].iter().all(over)
            }),
            Property::sometimes("a move carries a decided set", |_, w: &World| {
                let carried = |n: &Node| {
                    let held = n.decider.held();
                    held.is_some_and(|h| h.deciders.number > 0 && !h.table.0.is_empty())
                };
                w.first.is_some() && w.nodes.iter().any(carried)
            }),
            Property::sometimes("a move decides a lone vote", |_, w: &World| w.marks.carried),
            Property::sometimes("a single decider is installed closed", |_, w: &World| {
                let closed = |n: &Node| n.decider.held().is_some_and(|h| h.closed.is_some());
                w.nodes.iter().any(closed)
            }),
            Property::sometimes("a part waits for an operator", |m: &Self, w: &World| {
                m.waits_for_good(w)
            }),
            Property::sometimes("a decider recovers", |_, w: &World| w.marks.recovered),
            Property::sometimes("a decider catches up", |_, w: &World| w.marks.caught_up),
            Property::sometimes("a user completes a move", |_, w: &World| w.marks.helped),
            Property::sometimes("a read finds a name never used", |_, w: &World| {
                w.marks.never
            }),
            Property::sometimes("a user finds the value of another", |_, w: &World| {
                let found = |o: &Op| {
                    let RegisterOp::Cas { result, .. } = o.op else {
                        return false;
                    };
                    o.ret.is_some() && result != CasResult::Swapped
                };
                w.history.iter().any(found)
            }),
        ]
    }
}
