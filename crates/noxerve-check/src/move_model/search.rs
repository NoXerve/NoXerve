//! The move model as Stateright searches it: first states, actions and laws.

use super::*;

impl Model for MoveModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let config = self.config();
        let keys = self.from.iter().map(|&v| ModelKey(v).public());
        let mut w = World {
            round: 0,
            voters: self
                .voters
                .iter()
                .map(|_| Voter::Up(HoldVoter::new(), self.from.clone()))
                .collect(),
            lives: vec![1; self.voters.len()],
            recorded: vec![BTreeMap::new(); self.voters.len()],
            resolved: BTreeSet::new(),
            candidates: self
                .candidates
                .iter()
                .enumerate()
                .map(|(rank, &id)| CandidateNode {
                    candidate: HoldCandidate::new(
                        id,
                        1,
                        config.clone(),
                        u32::try_from(rank).expect("few candidates"),
                    ),
                    awaits: None,
                    ticked: false,
                    acted: BTreeSet::new(),
                    installs: BTreeMap::new(),
                    own: Default::default(),
                })
                .collect(),
            movers: self
                .movers
                .iter()
                .map(|_| MoverNode {
                    mover: None,
                    ticked: false,
                    starts: 2,
                    seen: Ballot::default(),
                    done: false,
                })
                .collect(),
            net: Net::default(),
            sink: Fence::with_scheme(VoterSet::new(Instance::default(), keys), MODEL),
            faults: self.faults,
            losses: self.losses,
            asleep: BTreeSet::new(),
            crashed: false,
            restarts: self.restarts,
            released: false,
            newcomers: BTreeSet::new(),
            cut: BTreeSet::new(),
            kept: BTreeMap::new(),
            asks: BTreeMap::new(),
            kept_asks: BTreeMap::new(),
            epochs: BTreeMap::new(),
            shared: false,
            ousted: false,
            bare: false,
            signed: BTreeMap::new(),
            lied: false,
            counted: BTreeMap::new(),
            against_counted: false,
            heard: false,
            frozen_voted: false,
            frozen_unready: false,
            recovered: false,
            targets: BTreeSet::new(),
            sink_regressed: false,
            sink_split: false,
            sink_unmoved: false,
            sink_took: BTreeMap::new(),
            moved: false,
            frozen_both: BTreeSet::new(),
            frozen_then_installed: false,
            outbid: false,
            refused_moving: false,
            confirmed_after_move: false,
            acquired_after_move: false,
            sink_refused_new: false,
            sink_took_new_after_refusal: false,
        };
        self.prelude(&mut w);
        for (v, id) in self.voters.iter().enumerate() {
            if self.joiners_lost && !self.from.contains(id) {
                w.voters[v] = Voter::Recovering(self.recovery(v).0);
                w.asleep.insert(*id);
                continue;
            }
            w.resolved.insert(*id);
            if self.newcomers && !self.from.contains(id) {
                w.voters[v] = Voter::Up(HoldVoter::new(), Vec::new());
                w.newcomers.insert(*id);
            }
        }
        vec![w]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        let faulty = w.faults > 0;
        if let Some(e) = w.net.next() {
            actions.push(Action::Deliver(e.clone()));
            if faulty {
                actions.push(Action::Postpone(e.clone()));
                actions.push(Action::Duplicate(e.clone()));
                actions.push(Action::Lose(e.clone()));
            }
            return;
        }
        if let Some(c) = w.candidates.iter().position(|c| !c.ticked) {
            actions.push(Action::Tick(self.candidates[c]));
            return;
        }
        if let Some(m) = w.movers.iter().position(|m| !m.ticked) {
            actions.push(Action::TickMover(self.movers[m].0));
            return;
        }
        // Between rounds.
        if w.round >= self.horizon {
            return;
        }
        // An effect per tenure and set, with the moves and without them.
        for (c, &id) in w.candidates.iter().zip(&self.candidates) {
            let Some(t) = c.candidate.holding() else {
                continue;
            };
            let set = c.candidate.config().voters().to_vec();
            let releases = actions.len();
            for with_moves in [true, false] {
                if !c.acted.contains(&(t, set.clone(), with_moves)) {
                    actions.push(Action::Act(id, with_moves));
                }
            }
            if actions.len() > releases {
                return;
            }
            if !w.released {
                actions.push(Action::Release(id));
            }
        }
        actions.push(Action::Round);
        for (m, (id, _)) in w.movers.iter().zip(&self.movers) {
            if m.mover.is_none() && !m.done && m.starts == 2 {
                actions.push(Action::Start(*id));
            }
        }
        if !w.asleep.is_empty() {
            actions.push(Action::Wake);
        }
        for &id in &w.newcomers {
            actions.push(Action::CatchUp(id));
        }
        if w.restarts > 0 {
            actions.extend(self.candidates.iter().map(|&id| Action::Again(id)));
        }
        let crash = w.faults > 0 && !w.crashed;
        for (v, &id) in w.voters.iter().zip(&self.voters) {
            match v {
                Voter::Up(..) if crash => actions.push(Action::Crash(id)),
                Voter::Up(..) | Voter::Recovering(_) | Voter::Awaiting { .. } => {}
                Voter::Down(..) => actions.push(Action::Restart(id)),
            }
            if w.losses > 0 && matches!(v, Voter::Up(..)) && self.bears(w, id) {
                actions.push(Action::Forget(id));
            }
        }
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        match action {
            Action::Round => self.new_round(&mut w),
            Action::Deliver(e) => {
                w.net.remove(&e);
                self.deliver(&mut w, e);
            }
            Action::Postpone(e) => {
                w.faults -= 1;
                w.net.postpone(&e);
            }
            Action::Duplicate(e) => {
                w.faults -= 1;
                self.deliver(&mut w, e);
            }
            Action::Lose(e) => {
                w.faults -= 1;
                w.net.remove(&e);
                self.lost(&mut w, &e);
            }
            Action::Tick(id) => {
                let c = self.candidate_index(id)?;
                w.candidates[c].ticked = true;
                if w.candidates[c].awaits.is_none() {
                    let cand = &mut w.candidates[c].candidate;
                    let mut out = cand.heartbeat();
                    out.extend(cand.resume());
                    self.outputs(&mut w, c, out);
                    self.own_move_round(&mut w, c);
                }
            }
            Action::TickMover(id) => {
                let m = self.mover_index(id)?;
                w.movers[m].ticked = true;
                let node = &mut w.movers[m];
                if let Some(mover) = node.mover.as_mut() {
                    let out = mover.tick();
                    self.mover_outputs(&mut w, m, out);
                } else if !node.done && node.starts == 1 {
                    // Refused or given up: once more, above what it saw.
                    self.start_mover(&mut w, m, false);
                }
            }
            Action::Start(id) => {
                let m = self.mover_index(id)?;
                self.start_mover(&mut w, m, true);
            }
            Action::Act(id, with_moves) => {
                let c = self.candidate_index(id)?;
                let node = &mut w.candidates[c];
                let token = node.candidate.holding()?;
                let mut certificate = node.candidate.certificate()?.clone();
                node.acted
                    .insert((token, node.candidate.config().voters().to_vec(), with_moves));
                if !with_moves {
                    certificate.moves.clear();
                }
                w.net.insert(Envelope {
                    from: id,
                    to: SINK,
                    msg: Msg::Effect(certificate),
                });
            }
            Action::Release(id) => {
                w.released = true;
                let c = self.candidate_index(id)?;
                let out = w.candidates[c].candidate.release();
                self.outputs(&mut w, c, out);
            }
            Action::Crash(id) => {
                w.faults -= 1;
                w.crashed = true;
                let v = self.voter_index(id)?;
                let Voter::Up(voter, set) = &w.voters[v] else {
                    return None;
                };
                w.voters[v] = Voter::Down(voter.durable(), voter.moving().clone(), set.clone());
                self.went_down(&mut w, v);
            }
            Action::Forget(id) => {
                w.losses -= 1;
                let v = self.voter_index(id)?;
                self.forget(&mut w, v);
            }
            Action::Wake => {
                for id in std::mem::take(&mut w.asleep) {
                    let v = self.voter_index(id)?;
                    let (recovery, ask) = self.recovery(v);
                    self.ask(&mut w, v, &recovery, ask);
                }
            }
            Action::CatchUp(id) => {
                let v = self.voter_index(id)?;
                self.catch_up(&mut w, v);
            }
            Action::Again(id) => {
                w.restarts -= 1;
                let c = self.candidate_index(id)?;
                self.again(&mut w, c);
            }
            Action::Restart(id) => {
                let v = self.voter_index(id)?;
                let Voter::Down(d, m, set) = &w.voters[v] else {
                    return None;
                };
                w.voters[v] = Voter::Up(
                    HoldVoter::from_durable(d.clone()).with_moving(m.clone()),
                    set.clone(),
                );
                self.came_back(&mut w, v);
            }
        }
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always("each epoch has one holder", |_, w: &World| !w.shared),
            Property::always(
                "a voter keeps no ask of a worker it has no link to",
                |m: &MoveModel, w: &World| m.asks_kept_over_links(w),
            ),
            Property::always("a holder that runs keeps its epoch", |_, w: &World| {
                !w.ousted
            }),
            Property::always(
                "no voter signs two votes in one epoch within one incarnation",
                |_, w: &World| !w.lied,
            ),
            Property::always(
                "a voter whose vote is counted signs no other in that epoch later",
                |_, w: &World| !w.against_counted,
            ),
            Property::always("a holder has the moves to show", |_, w: &World| !w.bare),
            Property::always("a frozen voter votes on nothing", |_, w: &World| {
                !w.frozen_voted
            }),
            Property::always("a voter that can vote keeps no request", |m, w: &World| {
                !m.kept_past_able(w)
            }),
            Property::always("a set moves to one set", |_, w: &World| {
                w.targets.len() <= 1
            }),
            Property::always("a set freezes for one that can vote", |_, w: &World| {
                !w.frozen_unready
            }),
            Property::always("the sink never takes an older epoch", |_, w: &World| {
                !w.sink_regressed
            }),
            Property::always("the sink takes one holder per epoch", |_, w: &World| {
                !w.sink_split
            }),
            Property::always(
                "the sink takes a new set's certificate only after the moves",
                |_, w: &World| !w.sink_unmoved,
            ),
            Property::sometimes("the hold moved", |_, w: &World| w.moved),
            Property::sometimes("one that awaits moves gets them", |_, w: &World| w.heard),
            Property::sometimes("a voter recovered", |_, w: &World| w.recovered),
            Property::sometimes(
                "a voter frozen on the old set is installed on the new one",
                |_, w: &World| w.frozen_then_installed,
            ),
            Property::sometimes("a mover is outbid", |_, w: &World| w.outbid),
            Property::sometimes("a confirm is refused with Moving", |_, w: &World| {
                w.refused_moving
            }),
            Property::sometimes("the holder confirms on the new set", |_, w: &World| {
                w.confirmed_after_move
            }),
            Property::sometimes("a new epoch on the new set", |_, w: &World| {
                w.acquired_after_move
            }),
            Property::sometimes(
                "the sink refuses a new set's certificate, then takes one",
                |_, w: &World| w.sink_took_new_after_refusal,
            ),
        ]
    }
}
