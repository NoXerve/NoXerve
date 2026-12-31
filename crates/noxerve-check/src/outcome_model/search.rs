//! The outcome model as Stateright searches it: first states, actions and
//! properties.

use super::*;

impl OutcomeModel {
    /// Whether worker `m` may come back: it was declared dead, has not
    /// come back yet, and a certified change dropped it.
    fn may_return(&self, w: &World, m: u8) -> bool {
        let n = &w.members[m as usize];
        n.alive && n.declared && !n.later && self.dropped(w, m)
    }

    /// The pushes waiting for `m` count as taken. Under the current rules
    /// each pusher's report names it.
    fn give_up_pushes(&self, w: &mut World, m: u8) {
        let names = self.current();
        for n in w.members.iter_mut() {
            for (p, skipped) in n.pushing.iter_mut().zip(n.skipped.iter_mut()) {
                if *p & bit(m) != 0 {
                    *p &= !bit(m);
                    if names {
                        *skipped |= bit(m);
                    }
                }
            }
        }
    }

    /// Adds the reports to `actions`, where they matter (see the module's
    /// reductions): a member reports alone where the next step may read
    /// its report (its handling of a round at the epoch it reports for or
    /// a later one, or its upkeep), or where nothing else is left to do.
    /// Elsewhere it reports just before each of its faults, in one step
    /// with it, and where the reports that may come are all the
    /// completion waits for, they come in one step with it. A report
    /// offered alone already leads to all of these.
    fn reports(&self, w: &World, actions: &mut Vec<Action>) {
        let busy = actions.iter().any(|a| !a.is_fault());
        let all = self.stems.iter().fold(0, |a, &s| a | s);
        let may = members(all)
            .filter(|&m| self.may_report(w, m))
            .fold(0, |a, m| a | bit(m));
        let alone = members(may)
            .filter(|&m| {
                let before = w.members[m as usize].done;
                let asked = w.net.iter().any(|(_, e)| {
                    e.to == m
                        && matches!(e.msg, Msg::Resolve(j, ..) | Msg::Settle(j, ..) if j >= before)
                });
                // A lifetime that the completion may count out decides by
                // its report whether it is in the out set.
                let c = before + 1;
                let out = w.complete < c && self.counts_out(w, m, c);
                asked || out || !busy || self.prunable(w, m)
            })
            .fold(0, |a, m| a | bit(m));
        if w.complete < w.certified {
            let c = w.complete + 1;
            let holding = members(self.stems[(c - 1) as usize])
                .filter(|&m| w.members[m as usize].done < c && !self.counts_out(w, m, c))
                .fold(0, |a, m| a | bit(m));
            if holding & !may == 0 && holding & !alone != 0 {
                let chain = members(holding).fold(Action::Complete, |then, m| {
                    Action::Reported(m, Box::new(then))
                });
                actions.push(chain);
            }
        }
        let fused: Vec<Action> = actions
            .iter()
            .filter_map(|a| match a {
                Action::Die(x) | Action::Forget(x) | Action::Declare(x) | Action::Return(x)
                    if may & !alone & bit(*x) != 0 =>
                {
                    Some(Action::Reported(*x, Box::new(a.clone())))
                }
                _ => None,
            })
            .collect();
        actions.splice(0..0, fused);
        actions.extend(members(alone).map(Action::Report));
    }

    /// The rounds of resolver `m` end with its lifetime, and leave the
    /// budget.
    fn end_rounds(w: &mut World, m: u8) {
        let ended = w.open.iter().filter(|r| r.by == m).count() as u8;
        w.rounds -= ended;
        w.open.retain(|r| r.by != m);
    }
}

impl Model for OutcomeModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let mut members: [Member; 8] = Default::default();
        let all = self.stems.iter().fold(0, |a, &s| a | s);
        for (m, n) in members.iter_mut().enumerate() {
            n.alive = all & (1 << m) != 0;
        }
        vec![World {
            members,
            clients: vec![Client::Waiting; self.clients.len()],
            net: Vec::new(),
            certified: 0,
            complete: 0,
            outs: [0; EPOCHS],
            unreached: [0; EPOCHS],
            open: Vec::new(),
            rounds: 0,
            early: false,
            ballots: 0,
            faults: self.faults,
            deaf: false,
            firsts: Vec::new(),
            chosen: 0,
            told: [0; 2],
        }]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        // Faults first: the search takes the last action first, so runs
        // without faults are searched before those with them. The order
        // changes how soon a counterexample is found, not what is.
        for (_, e) in &w.net {
            if w.faults > 0 && matches!(e.msg, Msg::Resolve(..) | Msg::Settle(..)) {
                if self.kinds != Faults::Twice {
                    actions.push(Action::Mute(*e));
                }
                if self.kinds != Faults::Lost {
                    actions.push(Action::Twice(*e));
                }
            }
        }
        let all = self.stems.iter().fold(0, |a, &s| a | s);
        for m in members(all) {
            let n = &w.members[m as usize];
            if !n.alive {
                continue;
            }
            if self.mortal & bit(m) != 0 {
                actions.push(Action::Die(m));
            }
            if self.amnesiac & bit(m) != 0 && n.lost.is_none() {
                actions.push(Action::Forget(m));
            }
            if self.returning & bit(m) != 0 && !n.declared && n.lost.is_none() {
                actions.push(Action::Declare(m));
            }
            if self.may_return(w, m) {
                actions.push(Action::Return(m));
            }
        }
        // A lifetime a change may drop: dead, without its state, or
        // declared dead; a later one replaces none of these.
        let over = |m: u8| {
            let n = &w.members[m as usize];
            !n.alive || n.lost.is_some() || n.declared
        };
        let next = w.certified as usize + 1;
        if next < self.stems.len() {
            let dropped = self.stems[next - 1] & !self.stems[next];
            // The second design proposed a change only once the one before
            // was complete; the later ones run them one after another.
            let waits = self.rules == Rules::Shortcut && w.certified > 0;
            if members(dropped).all(over) && (!waits || w.complete == w.certified) {
                actions.push(Action::Certify);
            }
        }
        if w.complete < w.certified {
            let c = w.complete + 1;
            // A later lifetime with its state is waited for (rule 7).
            let ready = members(self.stems[(c - 1) as usize])
                .all(|m| w.members[m as usize].done >= c || self.counts_out(w, m, c));
            if ready {
                actions.push(Action::Complete);
            }
        }
        for m in members(all) {
            let n = &w.members[m as usize];
            if !n.alive {
                continue;
            }
            let e = n.epoch as usize;
            let later = self.stems[e..=w.certified as usize]
                .iter()
                .fold(0, |a, &s| a | s);
            if n.epoch < w.certified && later & bit(m) != 0 {
                actions.push(Action::Learn(m));
            }
            if n.heard < w.complete {
                actions.push(Action::Hear(m));
            }
            if self.prunable(w, m) {
                actions.push(Action::Prune(m));
            }
            if self.conclusion(w, m).is_some() {
                actions.push(Action::Conclude(m));
            }
            if self.to_resolve(w, m).is_some() {
                actions.push(Action::Resolve(m));
            }
        }
        for (i, &e) in self.clients.iter().enumerate() {
            if w.clients[i] == Client::Waiting && e <= w.certified {
                actions.push(Action::Start(i as u8));
            }
        }
        let mut dead: Set = 0;
        for (_, e) in &w.net {
            actions.push(Action::Deliver(*e));
            if e.from < 10 && !w.members[e.from as usize].alive {
                dead |= bit(e.from);
            }
        }
        actions.extend(members(dead).map(Action::Drop));
        self.reports(w, actions);
        if self.faults_first {
            // The search takes the last action first.
            let (faults, rest): (Vec<Action>, Vec<Action>) =
                actions.drain(..).partition(Action::is_fault);
            actions.extend(rest);
            actions.extend(faults);
        }
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        match action {
            Action::Certify => {
                w.certified += 1;
                // Under the current rules, a push to a lifetime declared
                // dead counts as taken once a certified change dropped it.
                if self.current() {
                    let c = w.certified as usize;
                    for m in members(self.stems[c - 1] & !self.stems[c]) {
                        if self.unanswered(&w, m) {
                            self.give_up_pushes(&mut w, m);
                        }
                    }
                    self.settle_all(&mut w);
                }
            }
            Action::Complete => {
                let c = w.complete + 1;
                let out = members(self.stems[(c - 1) as usize])
                    .filter(|&m| w.members[m as usize].done < c && self.counts_out(&w, m, c))
                    .fold(0, |a, m| a | bit(m));
                w.complete = c;
                w.outs[c as usize] = out;
                self.settle_all(&mut w);
            }
            Action::Learn(m) => {
                let to = w.members[m as usize].epoch + 1;
                self.learn(&mut w, m, to);
                self.settle_held(&mut w, m);
            }
            Action::Die(m) | Action::Forget(m) => {
                let lost = matches!(action, Action::Forget(_));
                let node = &mut w.members[m as usize];
                if lost {
                    let epoch = node.epoch;
                    *node = Member {
                        alive: true,
                        lost: Some(epoch),
                        epoch,
                        carried: epoch,
                        done: node.done,
                        ..Member::default()
                    };
                } else {
                    node.alive = false;
                    node.held.clear();
                    w.net.retain(|(_, e)| e.to != m);
                }
                Self::end_rounds(&mut w, m);
                if self.outcomes() {
                    self.give_up_pushes(&mut w, m);
                }
                self.settle_all(&mut w);
            }
            Action::Declare(m) => {
                // Its lifetime is over for the stem. It still runs, and may
                // still hear and answer. Before the current rules, pushes to
                // it count as taken at once; under them, once a certified
                // change dropped it.
                w.members[m as usize].declared = true;
                if !self.current() || self.unanswered(&w, m) {
                    self.give_up_pushes(&mut w, m);
                }
                self.settle_all(&mut w);
            }
            Action::Return(m) => {
                let ignores = self.return_ignores();
                let outs = w.outs;
                let n = &mut w.members[m as usize];
                n.later = true;
                // Its own records at the epochs up to the last whose
                // completion counted it out, under the third design.
                let last = (0..EPOCHS - 1).rev().find(|&j| outs[j + 1] & bit(m) != 0);
                if let Some(last) = last.filter(|_| ignores) {
                    let own = n.accepted.iter_mut().zip(n.promised.iter_mut());
                    for (a, p) in own.take(last + 1) {
                        *a = None;
                        *p = 0;
                    }
                }
                self.settle_all(&mut w);
            }
            Action::Report(m) => self.report(&mut w, m),
            Action::Hear(m) => {
                w.members[m as usize].heard += 1;
                self.carry_owed(&mut w, m);
                self.settle_held(&mut w, m);
            }
            Action::Reported(m, then) => {
                self.report(&mut w, m);
                return self.next_state(&w, *then);
            }
            Action::Prune(m) => self.prune(&mut w, m),
            Action::Start(i) => {
                let e = self.clients[i as usize];
                w.clients[i as usize] = Client::Running(0);
                for m in members(self.place(e as usize)) {
                    Self::send(&mut w, 10 + i, m, Msg::First(i, e));
                }
            }
            Action::Conclude(m) => {
                for (j, o) in self.conclusion(&w, m)? {
                    Self::know(&mut w, m, j, o);
                }
                self.settle_held(&mut w, m);
            }
            Action::Resolve(m) => {
                let j = self.to_resolve(&w, m)?;
                w.rounds += 1;
                w.ballots += 1;
                let heard = w.members[m as usize].heard;
                w.early |= heard <= j;
                let after = self.since_third() && heard > j;
                let ballot = if after {
                    COMPLETION + w.ballots
                } else {
                    w.ballots
                };
                let decreed = self.decree_value(&w, m, j as usize);
                w.open.push(Round {
                    by: m,
                    ballot,
                    decreed,
                    promised: 0,
                    known: None,
                    best: None,
                    value: None,
                    settled: 0,
                });
                for to in members(self.place(j as usize)) {
                    Self::send(&mut w, m, to, Msg::Resolve(j, ballot, decreed.is_some()));
                }
            }
            Action::Deliver(e) => {
                w.net.retain(|(_, x)| *x != e);
                self.deliver(&mut w, e, true);
            }
            Action::Drop(m) => w.net.retain(|(_, x)| x.from != m),
            Action::Mute(e) => {
                w.faults -= 1;
                w.deaf = true;
                w.net.retain(|(_, x)| *x != e);
                self.deliver(&mut w, e, false);
            }
            Action::Twice(e) => {
                w.faults -= 1;
                self.deliver(&mut w, e, true);
            }
        }
        Self::canonical(&mut w);
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always(
                "a key has at most one first set",
                |_: &OutcomeModel, w: &World| {
                    let used = w.chosen | w.told[Outcome::Used as usize];
                    let mut epochs = w
                        .firsts
                        .iter()
                        .map(|&e| e as usize)
                        .chain((0..EPOCHS).filter(|&j| used & bit(j as u8) != 0));
                    match epochs.next() {
                        Some(first) => epochs.all(|e| e == first),
                        None => true,
                    }
                },
            ),
            Property::always(
                "an outcome is one at each epoch",
                |_: &OutcomeModel, w: &World| w.told[0] & w.told[1] == 0,
            ),
            Property::always("the key stays usable", |m: &OutcomeModel, w: &World| {
                if !m.live || w.deaf || m.lost_a_quorum(w) {
                    return true;
                }
                let mut next = Vec::new();
                m.actions(w, &mut next);
                next.iter().any(|a| !a.is_fault()) || m.usable(w)
            }),
            Property::sometimes("a first use completes", |_, w: &World| !w.firsts.is_empty()),
            Property::sometimes("two rounds straddle the completion", |_, w: &World| {
                w.open.iter().any(|r| r.ballot < COMPLETION)
                    && w.open.iter().any(|r| r.ballot > COMPLETION)
            }),
        ]
    }
}
