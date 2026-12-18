//! What a member holds about the others' status: misses, accusations and
//! dead verdicts, the updates it applies, and the members it lost.

use noxerve_placement::WorkerId;

use super::probe::{CHECKS, tries};
use super::record::{Lost, Record, Suspicion};
use super::rumors::Class;
use super::{Event, Membership, Outgoing, mix};
use crate::wire::{Message, Status, Update};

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
            } else {
                self.in_view += 1;
                self.add_to_order(id);
            }
            self.view_changed(id);
        }
        if status != Status::Suspect {
            self.suspects.remove(&id);
        }
        if !status.in_view() {
            self.alone.remove(&id);
            self.graves.push_back((self.progress, id, incarnation));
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
    /// its observers, or counts a failed check of its own.
    pub(super) fn miss(&mut self, id: WorkerId) {
        let Some(r) = self.members.get(&id) else {
            return;
        };
        if !r.status.in_view() {
            return;
        }
        if let Some(s) = self.suspects.get_mut(&id)
            && s.checking
        {
            s.failed_checks += 1;
            if s.failed_checks >= CHECKS {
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
            self.suspects.insert(
                id,
                Suspicion {
                    accusers: accuser.into_iter().collect(),
                    ..Suspicion::default()
                },
            );
            if status == Status::Alive {
                self.out.events.push(Event::Suspected(id));
            }
            if accuser != Some(self.id) {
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

    /// Gives the verdict on suspect `id`, at this member's own round, once
    /// the others made enough progress while the suspicion stood: dead if it is confirmed;
    /// otherwise this member probes the suspect itself first, and declares
    /// it dead only if [`CHECKS`] such probes in a row miss. A suspect that
    /// refuted the suspicion answers the probe with its new incarnation,
    /// which reaches members that missed the refutation.
    pub(super) fn verdict(&mut self, id: WorkerId) {
        let n = self.len();
        let Some(s) = self.suspects.get(&id) else {
            return;
        };
        if s.checking || s.witnesses.len() < self.config.witnesses_in(n) {
            return;
        }
        let confirmations = s.accusers.len().saturating_sub(1);
        if s.progress < self.config.suspicion_rounds_after(n, confirmations) {
            return;
        }
        if s.accusers.len() >= self.config.confirmations_in(n) {
            self.confirm_dead(id);
            return;
        }
        let s = self.suspects.get_mut(&id).expect("a suspicion");
        s.checking = true;
        s.failed_checks = 0;
        self.urgent.push_back(id);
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
        self.out.events.push(Event::Died(id));
    }

    pub(super) fn apply_all(&mut self, updates: Vec<Update>) {
        for u in updates {
            self.apply(u);
        }
    }

    /// Merges a full member list from `from`. A list may come from the
    /// other side of a healed partition, whose dead verdicts were given
    /// without this member's side: a member that this one holds alive, at
    /// the incarnation the list declares dead or a higher one, is only
    /// suspected on the list's word, accused by `from`. If it is alive it
    /// refutes, which both sides accept; if not, the suspicion ends in a
    /// verdict as any other. Gossip, unlike a list, carries verdicts as
    /// they are given, and they apply at once.
    pub(super) fn apply_list(&mut self, from: WorkerId, updates: Vec<Update>) {
        for u in updates {
            let alive = self
                .members
                .get(&u.id)
                .is_some_and(|r| r.status == Status::Alive && u.incarnation >= r.incarnation);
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
                Status::Alive => {
                    self.members.insert(u.id, Record::new(&u));
                    self.lost.remove(&u.id);
                    self.in_view += 1;
                    self.view_changed(u.id);
                    self.add_to_order(u.id);
                    self.out.events.push(Event::Joined(u.id));
                    if !self.quiet {
                        self.rumors.push(u, Class::News);
                    }
                }
                Status::Dead | Status::Left => {
                    // Remember the verdict, so older gossip cannot add it.
                    self.graves.push_back((self.progress, u.id, u.incarnation));
                    if u.status == Status::Left {
                        self.lost.remove(&u.id);
                    }
                    self.members.insert(u.id, Record::new(&u));
                }
                // Not enough to add a member; its alive update or the next
                // full-list exchange will bring it.
                Status::Suspect => {}
            }
            return;
        };
        let (old_status, old_incarnation) = (r.status, r.incarnation);
        if u.status == Status::Suspect {
            if self.accuse(u.id, u.incarnation, u.accuser) {
                self.rumors.push(u, Class::Failure);
            }
            return;
        }
        let wins = u.incarnation > old_incarnation
            || (u.incarnation == old_incarnation && u.status.rank() > old_status.rank());
        if !wins {
            return;
        }
        let was_in = old_status.in_view();
        match u.status {
            Status::Alive => {
                let r = self.members.get_mut(&u.id).expect("known member");
                let changed = r.addr != u.addr || r.meta != u.meta;
                r.addr.clone_from(&u.addr);
                r.meta.clone_from(&u.meta);
                self.set_status(u.id, u.incarnation, Status::Alive);
                if !was_in {
                    self.out.events.push(Event::Joined(u.id));
                } else {
                    if old_status == Status::Suspect {
                        self.out.events.push(Event::Recovered(u.id));
                    }
                    if changed {
                        self.out.events.push(Event::Updated(u.id));
                    }
                }
            }
            Status::Suspect => unreachable!("handled above"),
            Status::Dead => {
                self.set_status(u.id, u.incarnation, Status::Dead);
                if was_in {
                    self.out.events.push(Event::Died(u.id));
                }
            }
            Status::Left => {
                self.set_status(u.id, u.incarnation, Status::Left);
                if was_in {
                    self.out.events.push(Event::Left(u.id));
                }
            }
        }
        let class = match u.status {
            Status::Alive if old_status == Status::Suspect => Class::Refutation,
            Status::Alive => Class::News,
            _ => Class::Failure,
        };
        if class != Class::News || !self.quiet {
            self.rumors.push(u, class);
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

    /// Forgets dead and left members once this member has observed
    /// `tombstone_heartbeats` fresh heartbeats since their burial.
    pub(super) fn collect_graves(&mut self) {
        while let Some(&(at, id, incarnation)) = self.graves.front() {
            if self.progress < at + self.config.tombstone_heartbeats {
                break;
            }
            self.graves.pop_front();
            if self
                .members
                .get(&id)
                .is_some_and(|r| !r.status.in_view() && r.incarnation == incarnation)
            {
                self.members.remove(&id);
                self.rumors.remove(id);
            }
        }
    }
}
