//! Voters that lose their state, and recover.

use super::*;

impl MoveModel {
    /// Voter `v` comes back without its state, and asks those of the old
    /// set, the one it is told of, and of the set the others name. It is a
    /// new start of its worker: its links close, with what was in flight
    /// on them and what it kept to decide later, and open again.
    pub(super) fn forget(&self, w: &mut World, v: usize) {
        self.went_down(w, v);
        w.lives[v] += 1;
        w.recorded[v].clear();
        let (mut recovery, mut ask) = self.recovery(v);
        let (set, from) = self.named(w, Some(v));
        ask.extend(recovery.name(&set, &from));
        self.ask(w, v, &recovery, ask);
        w.voters[v] = Voter::Recovering(recovery);
        self.came_back(w, v);
    }

    /// A round of each voter that recovers and is awake: as the runtime's
    /// does, it takes in the set the others name, which may be one a move
    /// made since the old set, and asks again those that have not answered.
    pub(super) fn tick_recoveries(&self, w: &mut World) {
        for v in 0..w.voters.len() {
            if let Voter::Recovering(recovery) = &w.voters[v]
                && !w.asleep.contains(&self.voters[v])
            {
                let mut recovery = recovery.clone();
                let (set, from) = self.named(w, Some(v));
                let mut ask = recovery.name(&set, &from);
                ask.extend(recovery.tick());
                self.ask(w, v, &recovery, ask);
                w.voters[v] = Voter::Recovering(recovery);
            }
        }
    }

    /// The recovery of voter `v`, told of the old set, and whom it asks.
    pub(super) fn recovery(&self, v: usize) -> (VoterRecovery, Vec<WorkerId>) {
        let faults = self.config().faults();
        VoterRecovery::start(
            self.voters[v],
            self.from.clone(),
            &self.from,
            faults,
            RESEND,
        )
    }

    pub(super) fn ask(
        &self,
        w: &mut World,
        v: usize,
        recovery: &VoterRecovery,
        ask: Vec<WorkerId>,
    ) {
        for to in ask {
            w.net.insert(Envelope {
                from: self.voters[v],
                to,
                msg: Msg::Recover(w.lives[v], recovery.set().to_vec()),
            });
        }
    }

    /// A recovery read at a voter: it records the recovery, and answers.
    pub(super) fn recover(
        &self,
        w: &mut World,
        from: WorkerId,
        to: WorkerId,
        life: u64,
        asked: Vec<u64>,
    ) {
        let Some(v) = self.voter_index(to) else {
            return;
        };
        let (durable, mut moving, set, awaits) = match &w.voters[v] {
            Voter::Up(v, set) => (v.durable(), v.moving().clone(), set.clone(), Vec::new()),
            Voter::Awaiting { set, from, .. } => {
                let (durable, moving) = Default::default();
                (durable, moving, set.clone(), from.clone())
            }
            _ => return,
        };
        if self.mutant == Mutant::UnreadSeal {
            moving.sealed = None;
        }
        let known = w.recorded[v].entry(from).or_default();
        *known = (*known).max(life);
        let answer = RecoveryAnswer {
            resolved: true,
            durable,
            moving,
            set,
            awaits,
            recorded: Self::names(w, v).1,
        };
        w.net.insert(Envelope {
            from: to,
            to: from,
            msg: Msg::Recovery(life, asked, answer),
        });
    }

    /// The answer to a recovery read.
    pub(super) fn recovered(
        &self,
        w: &mut World,
        from: WorkerId,
        to: WorkerId,
        life: u64,
        asked: &[WorkerId],
        answer: RecoveryAnswer,
    ) {
        let Some(v) = self.voter_index(to).filter(|&v| w.lives[v] == life) else {
            return;
        };
        let Voter::Recovering(recovery) = &w.voters[v] else {
            return;
        };
        let mut recovery = recovery.clone();
        let ask = recovery.handle(from, asked, answer, &Instance::default(), MODEL);
        let Some(done) = recovery.done() else {
            self.ask(w, v, &recovery, ask);
            w.voters[v] = Voter::Recovering(recovery);
            return self.refuse_kept(w);
        };
        for (worker, inc) in done.recorded.into_iter().chain([(to, life)]) {
            let known = w.recorded[v].entry(worker).or_default();
            *known = (*known).max(inc);
        }
        let mut durable = done.durable;
        if self.mutant == Mutant::RecoveredAsFree {
            durable.open.clear();
        }
        if self.mutant == Mutant::CappedTenures {
            durable.open.truncate(1);
        }
        let voter = HoldVoter::from_durable(durable).with_moving(done.moving);
        w.voters[v] = Voter::Up(voter, done.set);
        w.resolved.insert(to);
        w.recovered = true;
        self.answer_kept(w, v);
    }

    /// Whether voter `v` may lose its state: the hold bears one more voter
    /// without state in each set that counts.
    pub(super) fn bears(&self, w: &World, v: WorkerId) -> bool {
        let faults = self.config().faults();
        let lost = |set: &[WorkerId]| {
            let lost =
                |(voter, id): &(&Voter, &WorkerId)| voter.is_recovering() && set.contains(id);
            w.voters.iter().zip(&self.voters).filter(lost).count()
        };
        let installed = |set: &[WorkerId]| {
            let on = |(voter, id): &(&Voter, &WorkerId)| voter.set() == set && set.contains(id);
            w.voters.iter().zip(&self.voters).filter(on).count() >= faults.quorum(set.len())
        };
        let moved = w.targets.iter().find(|set| installed(set));
        let sets: Vec<&Vec<WorkerId>> = match moved {
            Some(set) => vec![set],
            None => self
                .movers
                .iter()
                .map(|(_, to)| to)
                .chain([&self.from])
                .collect(),
        };
        sets.iter()
            .filter(|set| set.contains(&v))
            .all(|set| lost(set) < set.len() - faults.quorum(set.len()))
    }
}
