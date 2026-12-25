//! What a member holds about the others' status: misses, accusations and
//! dead verdicts, the updates it applies, and the members it lost.

use noxerve_placement::WorkerId;
use noxerve_replication::starts_after;

use super::probe::{CHECKS, tries};
use super::record::{FRESH_ROUNDS, First, Lost, Record, Suspicion};
use super::rumors::Class;
use super::{Event, Membership, Outgoing, mix, start_of};
use crate::wire::{Message, START_KEY, Status, Update};

impl Membership {
    /// Moves a known member to `status` at `incarnation`, keeping the view
    /// count, the epoch, the suspicions and the tombstones right.
    fn set_status(&mut self, id: WorkerId, incarnation: u64, status: Status) {
        let r = self
            .members
            .get_mut(&id)
            .expect("set_status on a known member");
        let was_in = r.status.in_view();
        r.status = status;
        r.incarnation = incarnation;
        if was_in != status.in_view() {
            if was_in {
                self.in_view -= 1;
                let arrival = r.arrival;
                for first in self.suspects.values_mut().filter_map(|s| s.first.as_mut()) {
                    first.members -= usize::from(arrival <= first.arrivals);
                }
            } else {
                self.in_view += 1;
                self.arrivals += 1;
                self.grown = self.round;
                r.arrival = self.arrivals;
                self.add_to_order(id);
            }
            self.view_changed(id);
        }
        if status != Status::Suspect {
            self.suspects.remove(&id);
        }
        if !status.in_view() {
            self.alone.remove(&id);
            let start = start_of(&self.members[&id].meta);
            self.graves
                .push_back((self.progress, id, incarnation, start));
        }
        match status {
            Status::Dead if was_in => {
                let r = &self.members[&id];
                // Each member starts at a phase of its own, so the attempts
                // at one lost member spread over the rounds.
                let every = u64::from(self.config.rejoin_rounds.max(1));
                let lost = Lost {
                    addr: r.addr.clone(),
                    meta: r.meta.clone(),
                    incarnation,
                    since: self.round,
                    next: self.round + 1 + mix(mix(id) ^ self.id) % every,
                };
                self.lost.insert(id, lost);
            }
            Status::Dead => {}
            Status::Alive | Status::Suspect | Status::Left => {
                self.lost.remove(&id);
            }
        }
    }

    /// `id` missed a probe of this member's: this member accuses it, tells
    /// its observers, or counts a failed check of its own. A probe that went
    /// out before the check began asked other helpers: it is no `check`, and
    /// the check follows it.
    pub(super) fn miss(&mut self, id: WorkerId, check: bool) {
        let Some(r) = self.members.get(&id) else {
            return;
        };
        if !r.status.in_view() {
            return;
        }
        if let Some(s) = self.suspects.get_mut(&id)
            && s.checking
        {
            s.checks -= u32::from(check);
            if s.checks == 0 {
                self.confirm_dead(id);
            } else {
                self.urgent.push_back(id);
            }
            return;
        }
        let incarnation = r.incarnation;
        let first = r.status == Status::Alive;
        if !self.accuse(id, incarnation, Some(self.id)) {
            return;
        }
        let update = Update {
            accuser: Some(self.id),
            ..self.update_of(id, &self.members[&id])
        };
        self.rumors.push(update.clone(), Class::Failure);
        // The first accuser tells the suspect's observers directly; later
        // confirmations reach them as rumors.
        if first {
            for observer in self.observers_of(id) {
                if observer != self.id {
                    self.send(
                        observer,
                        Message::Gossip {
                            heartbeat: 0,
                            gossip: vec![update.clone()],
                        },
                    );
                }
            }
        }
    }

    /// Records that `accuser` suspects member `id` at `incarnation`: starts
    /// a suspicion, or adds a confirmation to the running one. Returns
    /// whether anything changed, so that the news is passed on.
    fn accuse(&mut self, id: WorkerId, incarnation: u64, accuser: Option<WorkerId>) -> bool {
        let Some(r) = self.members.get(&id) else {
            return false;
        };
        let (status, current) = (r.status, r.incarnation);
        let fresh = match status {
            Status::Alive => incarnation >= current,
            Status::Suspect => incarnation > current,
            Status::Dead | Status::Left => false,
        };
        if fresh {
            self.set_status(id, incarnation, Status::Suspect);
            self.out.suspicions.push((id, incarnation));
            let mut s = Suspicion::new(accuser);
            s.inherited = !self.joined;
            self.suspects.insert(id, s);
            self.unsettled = true;
            if status == Status::Alive {
                let start = start_of(&self.members[&id].meta);
                self.out.events.push(Event::Suspected(id, start));
            }
            if accuser != Some(self.id) && self.joined {
                self.maybe_observe(id);
            }
            return true;
        }
        if status != Status::Suspect || incarnation != current {
            return false;
        }
        let (Some(accuser), Some(s)) = (accuser, self.suspects.get_mut(&id)) else {
            return false;
        };
        s.accusers.insert(accuser)
    }

    /// Gives the verdict on suspect `id`, at this member's own round.
    ///
    /// Due and confirmed in the view of now, with the accusers that are
    /// still in it, the suspect is dead. Otherwise the verdict is also due
    /// once the progress is enough for the suspicion's first members alone,
    /// so that those that join during a suspicion do not hold it up. Then
    /// this member probes the suspect itself first, once if the first
    /// members confirm the suspicion and [`CHECKS`] times in a row if not,
    /// and as many members as a verdict needs witnesses have to find it
    /// silent as well: see [`check`](Self::check). A suspect that refuted the
    /// suspicion answers the probe with its new incarnation, which reaches
    /// members that missed the refutation.
    pub(super) fn verdict(&mut self, id: WorkerId) {
        let n = self.len();
        let Some(s) = self.suspects.get(&id) else {
            return;
        };
        let accusers = self.accusers_of(s);
        let due_now = s.due_now(n, accusers, self.witnesses_of(s), &self.config);
        if due_now && !s.inherited && accusers >= self.config.confirmations_in(n) {
            self.confirm_dead(id);
            return;
        }
        let first = s.first.map_or(n, |f| f.members);
        let due_first = first < n && s.waited_in(first, accusers, &self.config);
        if s.checking || !(due_now || due_first) {
            return;
        }
        let confirmed =
            due_first && !s.inherited && accusers >= self.config.confirmations_in(first);
        let s = self.suspects.get_mut(&id).expect("a suspicion");
        s.checking = true;
        s.checks = if confirmed { 1 } else { CHECKS };
        self.urgent.push_back(id);
    }

    /// Asks the witnesses about the suspects whose verdict is due after one
    /// more round of progress. The question is a ping that carries the
    /// suspicion: a witness that knows of a refutation brings it back in its
    /// ack, and the suspicion ends. The verdict does not wait for answers,
    /// so witnesses that crashed delay nothing.
    ///
    /// All verdicts that are due in one round share the questions, one to
    /// each witness, so their number does not grow with that of the
    /// suspects. More suspects than one message holds are divided among
    /// them; a suspect that finds no room gets its verdict unasked.
    pub(super) fn ask_witnesses(&mut self) {
        let n = self.len();
        let mut due: Vec<(u64, WorkerId)> = Vec::new();
        for (&id, s) in self.suspects.iter().filter(|(_, s)| !s.asked) {
            let accusers = self.accusers_of(s);
            let first = s.first.map_or(n, |f| f.members.min(n));
            let left = s.rounds_left(first, accusers, &self.config);
            if left <= 1 {
                due.push((left, id));
            }
        }
        due.sort_unstable();
        let mut witnesses: Vec<WorkerId> = Vec::new();
        for (_, id) in &due {
            for &w in self.suspects[id].witnesses.keys() {
                let alive = |r: &Record| r.status == Status::Alive;
                if !witnesses.contains(&w) && self.members.get(&w).is_some_and(alive) {
                    witnesses.push(w);
                }
            }
        }
        witnesses.truncate(self.config.witnesses);
        let room = self.config.max_piggyback.max(1);
        for (i, witness) in witnesses.into_iter().enumerate() {
            let from = if due.len() > room { i * room } else { 0 };
            let mut gossip = Vec::new();
            for &(_, id) in due.iter().skip(from).take(room) {
                gossip.push(self.update_of(id, &self.members[&id]));
                self.suspects.get_mut(&id).expect("a suspicion").asked = true;
            }
            if gossip.is_empty() {
                break;
            }
            let seq = self.next_seq();
            let digest = self.digest;
            self.send(
                witness,
                Message::Ping {
                    heartbeat: 0,
                    seq,
                    target: witness,
                    digest,
                    gossip,
                },
            );
        }
    }

    /// The witnesses of a suspicion that count now: those in the view, not
    /// suspected, and heard in the last [`FRESH_ROUNDS`] rounds. Evidence of
    /// a member that left, or that went silent since, counts no more.
    fn witnesses_of(&self, s: &Suspicion) -> usize {
        let fresh = |(id, &r): (&WorkerId, &u64)| {
            r + FRESH_ROUNDS >= self.round
                && self
                    .members
                    .get(id)
                    .is_some_and(|m| m.status == Status::Alive)
        };
        s.witnesses.iter().filter(|&w| fresh(w)).count()
    }

    /// The accusers of a suspicion among its first members. One that left
    /// meanwhile cannot tell that it found the suspect since, and the
    /// suspect may not know a newcomer yet, and so not answer it.
    fn accusers_of(&self, s: &Suspicion) -> usize {
        let arrivals = s.first.map_or(u64::MAX, |f| f.arrivals);
        let here = |&&id: &&WorkerId| {
            id == self.id
                || self
                    .members
                    .get(&id)
                    .is_some_and(|r| r.status.in_view() && r.arrival <= arrivals)
        };
        s.accusers.iter().filter(here).count()
    }

    /// Who has to find suspect `id` silent besides this member, while this
    /// member checks it before a verdict: how many, and the last arrival
    /// that counts. As many as a verdict needs witnesses, at least one:
    /// any members if the verdict is due in the view of now, and only first
    /// members otherwise. A member that is cut off and lets a newcomer in
    /// would otherwise decide with it about all the others.
    pub(super) fn check(&self, id: WorkerId) -> Option<(usize, u64)> {
        let s = self.suspects.get(&id).filter(|s| s.checking)?;
        let n = self.len();
        if s.due_now(n, self.accusers_of(s), self.witnesses_of(s), &self.config) {
            return Some((self.config.witnesses_in(n).max(1), u64::MAX));
        }
        let first = s.first?;
        Some(match self.config.witnesses_in(first.members) {
            0 => (1, u64::MAX),
            need => (need, first.arrivals),
        })
    }

    /// Whether a member that is not suspected is in the view besides this
    /// one.
    pub(super) fn others_to_hear(&self) -> bool {
        self.in_view > self.suspects.len()
    }

    /// Settles the first members of the suspicions that began in the call
    /// that ends: all that are in the view now, so that a member list that
    /// is half applied is no view. A newcomer has no view before it has the
    /// list.
    pub(super) fn settle_first(&mut self) {
        if !self.unsettled || !self.joined {
            return;
        }
        self.unsettled = false;
        let first = First {
            arrivals: self.arrivals,
            members: self.len(),
        };
        for s in self.suspects.values_mut() {
            s.first.get_or_insert(first);
        }
    }

    /// Declares a suspect dead.
    fn confirm_dead(&mut self, id: WorkerId) {
        let Some(r) = self.members.get(&id) else {
            return;
        };
        if r.status != Status::Suspect {
            return;
        }
        let incarnation = r.incarnation;
        self.set_status(id, incarnation, Status::Dead);
        let update = self.update_of(id, &self.members[&id]);
        self.rumors.push(update, Class::Failure);
        let start = start_of(&self.members[&id].meta);
        self.out.events.push(Event::Died(id, start));
    }

    /// Merges gossip. The end of a member this one never knew is passed on
    /// as any other: members that just joined would otherwise swallow the
    /// news that the others wait for.
    pub(super) fn apply_all(&mut self, updates: Vec<Update>) {
        for u in updates {
            if u.id != self.id && !u.status.in_view() && !self.members.contains_key(&u.id) {
                self.rumors.push(u.clone(), Class::Failure);
            }
            self.apply(u);
        }
    }

    /// Merges a full member list from `from`. A list may come from the
    /// other side of a healed partition, whose dead verdicts were given
    /// without this member's side. A member that this one holds alive is
    /// only suspected on the list's word, accused by `from`, when the list
    /// declares dead the start held at its incarnation or a higher one, or
    /// a later start at any incarnation. If it is alive it
    /// refutes, which both sides accept; if not, the suspicion ends in a
    /// verdict as any other. Gossip, unlike a list, carries verdicts as
    /// they are given, and they apply at once.
    pub(super) fn apply_list(&mut self, from: WorkerId, updates: Vec<Update>) {
        for u in updates {
            let alive = self
                .members
                .get(&u.id)
                .is_some_and(|r| r.status == Status::Alive && reaches(r, &u));
            if u.status == Status::Dead && alive {
                self.apply(Update {
                    status: Status::Suspect,
                    accuser: Some(from),
                    ..u
                });
            } else {
                self.apply(u);
            }
        }
    }

    /// Whether member `id` is in this member's view.
    pub(super) fn in_view(&self, id: WorkerId) -> bool {
        self.members.get(&id).is_some_and(|r| r.status.in_view())
    }

    /// Tries one lost member that is due, if this member is one of those
    /// that try it: about `observers` of the members of each view, chosen
    /// by a fixed hash of both ids, so that the attempts at one lost member
    /// stay few however large the view. The attempt is a ping that carries
    /// what this member believes about the target (dead), so that a target
    /// that is alive refutes it in its ack, and this member's own record.
    /// Lost members are forgotten after `lost_rounds` rounds.
    pub(super) fn rejoin(&mut self) {
        if self.lost.is_empty() || !self.joined {
            return;
        }
        let round = self.round;
        let keep = self.config.lost_rounds;
        self.lost
            .retain(|_, l| round < l.since.saturating_add(keep));
        let every = u64::from(self.config.rejoin_rounds.max(1));
        let (me, n, k) = (self.id, self.len(), self.config.observers);
        let mut pick: Option<(u64, WorkerId)> = None;
        for (&id, l) in &mut self.lost {
            if round < l.next {
                continue;
            }
            if !tries(me, id, k, n) {
                l.next = round + every;
                continue;
            }
            if pick.is_none_or(|p| (l.next, id) < p) {
                pick = Some((l.next, id));
            }
        }
        let Some((_, id)) = pick else { return };
        let l = self.lost.get_mut(&id).expect("a lost member");
        l.next = round + every;
        let (addr, meta, incarnation) = (l.addr.clone(), l.meta.clone(), l.incarnation);
        let belief = match self.members.get(&id) {
            Some(r) => self.update_of(id, r),
            None => Update {
                id,
                incarnation,
                status: Status::Dead,
                addr: addr.clone(),
                meta,
                accuser: None,
            },
        };
        let seq = self.next_seq();
        let gossip = vec![belief, self.self_update()];
        self.out.messages.push(Outgoing {
            to: Some(id),
            addr: Some(addr),
            message: Message::Ping {
                heartbeat: 0,
                seq,
                target: id,
                digest: self.digest,
                gossip,
            },
        });
    }

    /// Merges one update into the member list. Updates that change
    /// anything are passed on as rumors.
    pub(super) fn apply(&mut self, u: Update) {
        if u.id == self.id {
            self.apply_about_me(u);
            return;
        }
        let Some(r) = self.members.get(&u.id) else {
            match u.status {
                Status::Alive | Status::Suspect => {
                    self.arrivals += 1;
                    self.grown = self.round;
                    let mut r = Record::new(&Update {
                        status: Status::Alive,
                        ..u.clone()
                    });
                    r.arrival = self.arrivals;
                    self.members.insert(u.id, r);
                    self.lost.remove(&u.id);
                    self.in_view += 1;
                    self.view_changed(u.id);
                    self.add_to_order(u.id);
                    self.out.events.push(Event::Joined(u.id, start_of(&u.meta)));
                    // A suspect is in every view until its verdict, so also
                    // in that of a member that first hears of it now: with a
                    // smaller view than the others it would decide too soon.
                    if u.status == Status::Suspect {
                        self.accuse(u.id, u.incarnation, u.accuser);
                        self.rumors.push(u, Class::Failure);
                    } else if !self.quiet {
                        self.rumors.push(u, Class::News);
                    }
                }
                Status::Dead | Status::Left => {
                    // Remember the verdict, so older gossip cannot add it.
                    let start = start_of(&u.meta);
                    self.graves
                        .push_back((self.progress, u.id, u.incarnation, start));
                    if u.status == Status::Left {
                        self.lost.remove(&u.id);
                    }
                    self.members.insert(u.id, Record::new(&u));
                }
            }
            return;
        };
        let (old_status, old_incarnation) = (r.status, r.incarnation);
        // Of two records of a worker that name different starts, the one of
        // the start that comes after wins, whatever their incarnations: a
        // suspicion, death or departure of an earlier start never ends a
        // later one, which stays in the view, is probed, and is declared
        // dead itself if it dies.
        //
        // This order is the one of `reaches`. It is one order only among
        // records that all name a start or all name none. A worker of the
        // runtime names its start in every record it makes, and the records
        // others make of it copy that metadata, so no correct worker sends
        // the mix. Over a mix it is not transitive (start 20 at incarnation
        // 1 loses to none at 5, which loses to start 10 at 9, which loses to
        // start 20), and the view then takes the records as they come.
        let by_start = match (start_of(&r.meta), start_of(&u.meta)) {
            (Some(held), Some(heard)) if held != heard => Some(starts_after(heard, held)),
            _ => None,
        };
        if by_start == Some(false) {
            return;
        }
        // A raise of the same start; its other metadata may be new.
        let raise =
            u.status == Status::Alive && u.incarnation > old_incarnation && same_start(r, &u);
        if matches!(u.status, Status::Suspect | Status::Dead) {
            let end = self.round + self.config.suspicion_rounds(self.len());
            let at = self.accused.entry(u.id).or_default();
            *at = (*at).max(end);
        }
        if u.status == Status::Suspect {
            // A suspicion of a later start is one of the start it names. The
            // record held, of an earlier start and in the view, takes that
            // start's address and metadata and its incarnation, alive, and
            // the suspicion is then on it, and names it. A suspicion of the
            // earlier start that it replaces ends with no `Recovered`, unlike
            // one that an alive record of a later start ends. That event
            // says the start it names is alive, and here neither start is
            // known to be. The earlier one did not refute, and the later one is
            // suspected, which the `Suspected` event that follows tells.
            if by_start == Some(true) && old_status.in_view() {
                let r = self.members.get_mut(&u.id).expect("known member");
                r.addr.clone_from(&u.addr);
                r.meta.clone_from(&u.meta);
                self.set_status(u.id, u.incarnation, Status::Alive);
                self.out.events.push(Event::Updated(u.id));
            }
            if self.accuse(u.id, u.incarnation, u.accuser) {
                self.rumors.push(u, Class::Failure);
            } else {
                self.answer_stale(&u);
            }
            return;
        }
        let wins = by_start == Some(true)
            || u.incarnation > old_incarnation
            || (u.incarnation == old_incarnation && u.status.rank() > old_status.rank());
        if !wins {
            if u.status == Status::Dead {
                self.answer_stale(&u);
            }
            return;
        }
        // A raise over a suspicion held refutes it, whatever its metadata or
        // start: the worker refutes with what it holds now, and a change of
        // its metadata may not have reached this member yet; a new start
        // ends the suspicion as well. A death held is refuted only by the
        // same start: a new one after a real crash is a rejoin, and goes
        // with the rest. Where this member heard a suspicion or a death
        // lately, a raise of the same start refutes it too. Elsewhere it is
        // news, so that a member that raises its incarnation at will gains
        // no room in others' messages. Lately is one suspicion period, as
        // long as this member's view was when it heard it: a suspicion that
        // waits longer for confirmations is still passed on by the members
        // that hold it, and those correct their peers' stale copies
        // (`answer_stale`).
        let refutes = old_status == Status::Suspect
            || (raise
                && (old_status == Status::Dead
                    || self
                        .accused
                        .get(&u.id)
                        .is_some_and(|&end| end >= self.round)));
        let was_in = old_status.in_view();
        match u.status {
            Status::Alive => {
                let r = self.members.get_mut(&u.id).expect("known member");
                let changed = r.addr != u.addr || r.meta != u.meta;
                r.addr.clone_from(&u.addr);
                r.meta.clone_from(&u.meta);
                self.set_status(u.id, u.incarnation, Status::Alive);
                if !was_in {
                    self.out.events.push(Event::Joined(u.id, start_of(&u.meta)));
                } else {
                    if old_status == Status::Suspect {
                        self.out
                            .events
                            .push(Event::Recovered(u.id, start_of(&u.meta)));
                    }
                    if changed {
                        self.out.events.push(Event::Updated(u.id));
                    }
                }
            }
            Status::Suspect => unreachable!("handled above"),
            Status::Dead => {
                self.take_start(&u);
                self.set_status(u.id, u.incarnation, Status::Dead);
                if was_in {
                    // The start the news declares dead: the one its record
                    // names, which may come after the one held.
                    self.out.events.push(Event::Died(u.id, start_of(&u.meta)));
                }
            }
            Status::Left => {
                self.take_start(&u);
                self.set_status(u.id, u.incarnation, Status::Left);
                if was_in {
                    self.out.events.push(Event::Left(u.id, start_of(&u.meta)));
                }
            }
        }
        let class = match u.status {
            Status::Alive if refutes => Class::Refutation,
            Status::Alive => Class::News,
            _ => Class::Failure,
        };
        if class != Class::News || !self.quiet {
            self.rumors.push(u, class);
        }
    }

    /// A suspicion or a death of `u.id` older than the alive record this
    /// member holds, of the same start, is still spreading: the record goes
    /// ahead of failure news again, so that the refutation catches up with
    /// it. Once per incarnation: it is then sent as often as any rumor,
    /// however many stale copies come.
    fn answer_stale(&mut self, u: &Update) {
        let Some(r) = self.members.get(&u.id) else {
            return;
        };
        if r.status == Status::Alive
            && r.incarnation > u.incarnation
            && same_start(r, u)
            && self.rumors.class_of(u.id) != Some(Class::Refutation)
            && self.renewed.get(&u.id) != Some(&r.incarnation)
        {
            self.renewed.insert(u.id, r.incarnation);
            let update = self.update_of(u.id, r);
            self.rumors.push(update, Class::Refutation);
        }
    }

    fn apply_about_me(&mut self, u: Update) {
        if self.left {
            return;
        }
        match u.status {
            Status::Alive => {
                // An alive update from an earlier life of this worker.
                let stale_info = u.addr != self.addr || u.meta != self.meta;
                if u.incarnation > self.incarnation
                    || (u.incarnation == self.incarnation && stale_info)
                {
                    self.incarnation = u.incarnation + 1;
                    self.rumors.push(self.self_update(), Class::News);
                }
            }
            Status::Suspect | Status::Dead | Status::Left => {
                if u.incarnation >= self.incarnation {
                    self.incarnation = u.incarnation + 1;
                    // Being suspected while alive hints that this member
                    // is slow to answer.
                    self.adjust_health(1);
                    self.rumors.push(self.self_update(), Class::Refutation);
                    self.out.events.push(Event::Refuted {
                        incarnation: self.incarnation,
                    });
                }
            }
        }
    }

    /// Takes the start that a death or departure `u` names, if it names one,
    /// into the record it wins over, which keeps its other strings. A death
    /// or departure only wins over a record of its own start or an earlier
    /// one, so the record names the start that ended, and no record of an
    /// earlier start wins over it.
    fn take_start(&mut self, u: &Update) {
        if let Some(start) = u.meta.get(START_KEY)
            && let Some(r) = self.members.get_mut(&u.id)
        {
            r.meta.insert(START_KEY.into(), start.clone());
        }
    }

    /// Forgets dead and left members once this member has observed
    /// `tombstone_heartbeats` fresh heartbeats since their burial.
    pub(super) fn collect_graves(&mut self) {
        let round = self.round;
        self.accused.retain(|_, &mut end| end >= round);
        let members = &self.members;
        self.renewed
            .retain(|id, i| members.get(id).is_some_and(|r| r.incarnation == *i));
        while let Some(&(at, id, incarnation, start)) = self.graves.front() {
            if self.progress < at + self.config.tombstone_heartbeats {
                break;
            }
            self.graves.pop_front();
            // The grave of an earlier start, at the same incarnation, does
            // not forget the record of a later one before its own time.
            let buried = |r: &Record| {
                !r.status.in_view() && r.incarnation == incarnation && start_of(&r.meta) == start
            };
            if self.members.get(&id).is_some_and(buried) {
                self.members.remove(&id);
                self.rumors.remove(id);
            }
        }
    }
}

/// Whether `u` is news to `r` by start first: of a later start than the one
/// `r` names, whatever its incarnation, or, where both name the same start
/// or one names none, at `r`'s incarnation or a higher one.
fn reaches(r: &Record, u: &Update) -> bool {
    match (start_of(&r.meta), start_of(&u.meta)) {
        (Some(held), Some(heard)) if held != heard => starts_after(heard, held),
        _ => u.incarnation >= r.incarnation,
    }
}

/// Whether `u` is of the start this member holds in `r`: the same address,
/// and the same [`START_KEY`] entry or none.
fn same_start(r: &Record, u: &Update) -> bool {
    r.addr == u.addr && r.meta.get(START_KEY) == u.meta.get(START_KEY)
}
