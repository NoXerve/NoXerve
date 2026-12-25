//! What a member says and hears: joining and leaving, its rounds, the
//! messages it handles, and the gossip it puts on them.

use noxerve_placement::WorkerId;
use noxerve_placement::draw::Purpose;

use super::probe::{Forward, NACK_ROUNDS, RELAY_ROUNDS};
use super::record::{Joining, Record};
use super::rumors::Class;
use super::{Membership, Outgoing, Output};
use crate::wire::{DecodeError, Message, Meta, Status, Update, decode};

impl Membership {
    /// Joins a cluster through any of `seeds`, the link addresses of members
    /// (any members: none has a special role). They are tried one at a time,
    /// starting with a random one, until one answers. The join is sent
    /// again to the same address every `join_rounds` rounds, and goes on to
    /// the next one only once the caller reports the current one
    /// [`unreachable`](Self::unreachable). With no seeds, this member
    /// starts a new cluster on its own.
    pub fn join(&mut self, seeds: impl IntoIterator<Item = String>) -> Output {
        self.begin_join(seeds, true)
    }

    /// The same, trying `seeds` in their order: a newcomer that was admitted
    /// names the member that admitted it first.
    pub fn join_in_order(&mut self, seeds: impl IntoIterator<Item = String>) -> Output {
        self.begin_join(seeds, false)
    }

    fn begin_join(&mut self, seeds: impl IntoIterator<Item = String>, shuffle: bool) -> Output {
        self.init();
        let seeds: Vec<String> = seeds.into_iter().filter(|s| *s != self.addr).collect();
        // Announce this member through its own gossip too, not only through
        // the member that lets it in.
        self.rumors.push(self.self_update(), Class::News);
        if seeds.is_empty() {
            self.joined = true;
            self.join = None;
        } else {
            let next = match shuffle {
                true => self.stream(Purpose::JoinOrder).index(seeds.len()),
                false => 0,
            };
            self.join = Some(Joining {
                seeds,
                next,
                last: None,
                retry_at: self.round,
            });
            self.send_join(true);
        }
        self.take_output()
    }

    /// The caller could not reach `addr`: its link driver failed to open a
    /// link there. A join waiting on that address tries the next one at
    /// once. Nothing else depends on it: probes find out by themselves.
    pub fn unreachable(&mut self, addr: &str) -> Output {
        self.init();
        if self
            .join
            .as_ref()
            .is_some_and(|j| j.last.as_deref() == Some(addr) && j.seeds.len() > 1)
        {
            self.send_join(true);
        }
        self.take_output()
    }

    /// Leaves the cluster: tells `indirect_checks` members directly and
    /// lets the announcement spread with gossip. The member stops probing,
    /// but those it [`watch`](Self::watch)es, and keeps answering probes
    /// (which carry the announcement) until the caller stops driving it.
    pub fn leave(&mut self) -> Output {
        self.init();
        if self.left {
            return self.take_output();
        }
        self.left = true;
        self.incarnation += 1;
        self.view_changed(self.id);
        self.probes.clear();
        self.ended.clear();
        self.join = None;
        self.suspects.clear();
        self.urgent.clear();
        self.confirm.clear();
        self.lost.clear();
        let me = self.self_update();
        self.rumors.push(me.clone(), Class::Failure);
        for helper in self.pick_alive(self.config.indirect_checks.max(1), None) {
            self.send(
                helper,
                Message::Gossip {
                    heartbeat: 0,
                    gossip: vec![me.clone()],
                },
            );
        }
        self.take_output()
    }

    /// Announces new metadata, with a new incarnation.
    pub fn set_meta(&mut self, meta: Meta) -> Output {
        self.init();
        if !self.left && meta != self.meta {
            self.meta = meta;
            self.incarnation += 1;
            self.rumors.push(self.self_update(), Class::News);
        }
        self.take_output()
    }

    /// Runs one round: raises the heartbeat, moves running probes on
    /// (unanswered direct probes ask helpers, helpers that waited a full
    /// round nack, probes that got no controls end inconclusive), starts
    /// the round's probe, retries a join and starts the periodic full-list
    /// exchange. Call it once per round of the caller's loop, after
    /// handing over every message that arrived before it.
    pub fn tick(&mut self) -> Output {
        self.init();
        self.round += 1;
        let before = self.round - 1;
        self.recent.retain(|_, &mut round| round >= before);
        if self.join.as_ref().is_some_and(|j| self.round >= j.retry_at) {
            self.send_join(false);
        }
        self.send_nacks();
        if !self.left {
            self.own_progress();
            let suspects: Vec<WorkerId> = self.suspects.keys().copied().collect();
            for id in suspects {
                self.verdict(id);
            }
            for s in self.suspects.values_mut() {
                s.counted = false;
            }
            self.ask_witnesses();
            self.run_probes();
            self.start_probes();
            self.rejoin();
            // Only a member in the group gives its list: one that is not
            // has none to give, and its list would make a group of its own.
            if self.joined && self.round >= self.next_sync {
                self.next_sync = self.round + u64::from(self.config.sync_rounds_for(self.len()));
                if let Some(peer) = self.pick_alive(1, None).pop() {
                    let members = self.full_state();
                    self.send(
                        peer,
                        Message::Sync {
                            heartbeat: 0,
                            members,
                            reply: true,
                        },
                    );
                }
            }
        } else if !self.watching.is_empty() {
            self.watch_round();
        }
        let round = self.round;
        self.forwards
            .retain(|_, f| round < f.received + NACK_ROUNDS + RELAY_ROUNDS);
        let keep = u64::from(self.config.max_probe_rounds) + NACK_ROUNDS + RELAY_ROUNDS;
        self.ended.retain(|_, &mut (_, sent)| round < sent + keep);
        self.collect_graves();
        self.take_output()
    }

    /// Handles a message from worker `from`. `from` is the peer ID the link
    /// authenticated, not a claim inside the message.
    pub fn receive(&mut self, from: WorkerId, message: Message) -> Output {
        self.init();
        if from == self.id {
            return self.take_output();
        }
        let heartbeat = message.heartbeat();
        let ack = matches!(message, Message::Ack { .. });
        // A newcomer's own record and a full list come first: then its
        // heartbeat counts as one of a known member's.
        let late = matches!(message, Message::Join { .. } | Message::Sync { .. });
        let mut fresh = !late && self.heard(from, heartbeat, ack);
        match message {
            Message::Ping {
                seq,
                target,
                digest,
                gossip,
                ..
            } => {
                if target == self.id {
                    // A prober that believes something old about this
                    // member (typically a suspicion it already refuted)
                    // gets the current record straight back.
                    let outdated = gossip.iter().any(|u| {
                        u.id == self.id
                            && (u.incarnation < self.incarnation || u.status != Status::Alive)
                    });
                    let corrections = self.corrections(&doubts(&gossip));
                    self.apply_all(gossip);
                    let mut reply = self.gossip_after(corrections, Some(from));
                    if outdated && !self.left && !reply.iter().any(|u| u.id == self.id) {
                        reply.insert(0, self.self_update());
                    }
                    // A prober that this member holds dead or gone, such
                    // as one from the other side of a healed partition,
                    // learns so, and refutes it.
                    if let Some(r) = self.members.get(&from)
                        && !r.status.in_view()
                    {
                        reply.insert(0, self.update_of(from, r));
                    }
                    let own = self.digest;
                    self.send(
                        from,
                        Message::Ack {
                            heartbeat: 0,
                            seq,
                            digest: own,
                            gossip: reply,
                        },
                    );
                    self.compare_digest(from, digest);
                }
            }
            Message::PingReq {
                seq,
                target,
                target_addr,
                gossip,
                ..
            } => {
                let doubts = doubts(&gossip);
                self.apply_all(gossip);
                if target != self.id {
                    let own = self.next_seq();
                    self.forwards.insert(
                        own,
                        Forward {
                            requester: from,
                            seq,
                            target,
                            received: self.round,
                            nacked: false,
                            doubts,
                        },
                    );
                    let gossip = self.gossip(Some(target));
                    self.out.messages.push(Outgoing {
                        to: Some(target),
                        addr: Some(target_addr),
                        message: Message::Ping {
                            heartbeat: 0,
                            seq: own,
                            target,
                            digest: self.digest,
                            gossip,
                        },
                    });
                }
            }
            Message::Ack {
                seq,
                digest,
                gossip,
                ..
            } => {
                let was_in = self.in_view(from);
                self.apply_all(gossip);
                if !was_in && self.in_view(from) && !self.left && self.joined {
                    // An ack brought its sender back: it answered an
                    // attempt at a lost member. The two lists may differ
                    // in many members, as after a partition: exchange
                    // them in full at once.
                    let members = self.full_state();
                    self.send(
                        from,
                        Message::Sync {
                            heartbeat: 0,
                            members,
                            reply: true,
                        },
                    );
                }
                self.compare_digest(from, digest);
                if let Some(p) = self.probes.get(&seq) {
                    // A direct answer measures the rounds an ack takes to
                    // the target's cluster, whether or not helpers were asked
                    // meanwhile: their answers carry their own numbers.
                    let sample = (from == p.target).then(|| self.round - p.sent);
                    let target = p.target;
                    if let Some(rounds) = sample {
                        self.learn_rounds(target, rounds);
                    }
                    self.answered(seq);
                } else if self
                    .ended
                    .get(&seq)
                    .is_some_and(|&(target, _)| target == from)
                {
                    let (target, sent) = self.ended.remove(&seq).expect("an ended probe");
                    self.learn_rounds(target, self.round - sent);
                } else if let Some(f) = self.forwards.remove(&seq) {
                    self.vouch(f);
                }
            }
            Message::Nack { seq, .. } => {
                let concluded = self.probes.get_mut(&seq).and_then(|p| {
                    let ind = p.indirect.as_mut()?;
                    if !ind.helpers.contains(&from) {
                        return None;
                    }
                    ind.nacks.insert(from);
                    (ind.nacks.len() >= ind.need).then_some((p.target, ind.check))
                });
                if let Some((target, check)) = concluded {
                    // The controls answered and the target did not: it
                    // missed the probe.
                    self.end_probe(seq);
                    self.miss(target, check);
                }
            }
            // A member not in the group yet answers no join: its answer
            // would put the newcomer in a group that nobody else knows.
            Message::Join { member, .. } => {
                if !self.left && self.joined && member.id == from && member.status == Status::Alive
                {
                    let addr = member.addr.clone();
                    self.apply(member);
                    let members = self.full_state();
                    self.out.messages.push(Outgoing {
                        to: Some(from),
                        addr: Some(addr),
                        message: Message::Sync {
                            heartbeat: 0,
                            members,
                            reply: false,
                        },
                    });
                }
            }
            Message::Sync { members, reply, .. } => {
                // The list a newcomer receives repeats what everyone else
                // knows: it passes on only the failure news in it.
                self.quiet = !self.joined;
                self.apply_list(from, members);
                self.quiet = false;
                if !self.left {
                    self.joined = true;
                    self.join = None;
                    if reply {
                        let members = self.full_state();
                        self.send(
                            from,
                            Message::Sync {
                                heartbeat: 0,
                                members,
                                reply: false,
                            },
                        );
                    }
                }
            }
            Message::Gossip { gossip, .. } => self.apply_all(gossip),
        }
        if late {
            fresh = self.heard(from, heartbeat, false);
        }
        // A helper that waits on `from` for another member vouches for it,
        // now that it knows what the message said.
        if fresh {
            let waiting = |_: &u64, f: &mut Forward| f.target == from;
            let vouched: Vec<Forward> = self
                .forwards
                .extract_if(.., waiting)
                .map(|(_, f)| f)
                .collect();
            for f in vouched {
                self.vouch(f);
            }
        }
        self.take_output()
    }

    /// Probes `member` now, out of turn, because this member waits for an
    /// answer of it: who waits need not wait for a turn, nor for the news
    /// from another. It is a probe like any other, but asks twice as many
    /// helpers. Nothing is sent while one runs already, or to a suspect,
    /// which its observers probe.
    pub fn check_on(&mut self, member: WorkerId) -> Output {
        let alive = self.members.get(&member);
        if !self.left && alive.is_some_and(|r| r.status == Status::Alive) {
            self.probe(member, true);
        }
        self.take_output()
    }

    /// Decodes `bytes` and handles the message, as [`receive`](Self::receive).
    pub fn receive_bytes(&mut self, from: WorkerId, bytes: &[u8]) -> Result<Output, DecodeError> {
        let message = decode(bytes)?;
        Ok(self.receive(from, message))
    }

    pub(super) fn init(&mut self) {
        if !self.started {
            self.started = true;
            self.last_fresh = self.round;
            // A random phase keeps members from exchanging lists in
            // lockstep.
            let sync = u64::from(self.config.sync_rounds.max(1));
            self.next_sync = self.round + sync + self.stream(Purpose::SyncPhase).below(sync);
        }
    }

    /// Ends a call: hands out what it produced, every message stamped with
    /// this member's heartbeat.
    pub(super) fn take_output(&mut self) -> Output {
        self.settle_first();
        self.tell_reach();
        let mut out = std::mem::take(&mut self.out);
        for o in &mut out.messages {
            o.message.set_heartbeat(self.round);
        }
        out
    }

    pub(super) fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    pub(super) fn self_update(&self) -> Update {
        Update {
            id: self.id,
            incarnation: self.incarnation,
            status: if self.left {
                Status::Left
            } else {
                Status::Alive
            },
            addr: self.addr.clone(),
            meta: self.meta.clone(),
            accuser: None,
        }
    }

    pub(super) fn update_of(&self, id: WorkerId, r: &Record) -> Update {
        Update {
            id,
            incarnation: r.incarnation,
            status: r.status,
            addr: r.addr.clone(),
            meta: r.meta.clone(),
            accuser: None,
        }
    }

    pub(super) fn full_state(&self) -> Vec<Update> {
        let mut all = Vec::with_capacity(self.members.len() + 1);
        all.push(self.self_update());
        all.extend(self.members.iter().map(|(&id, r)| self.update_of(id, r)));
        all
    }

    /// The message that gives this member's whole list, as a newcomer gets
    /// it in answer to its `Join`.
    pub fn list(&self) -> Message {
        Message::Sync {
            heartbeat: self.round,
            members: self.full_state(),
            reply: false,
        }
    }

    pub(super) fn send(&mut self, to: WorkerId, message: Message) {
        let addr = self.members.get(&to).map(|r| r.addr.clone());
        self.out.messages.push(Outgoing {
            to: Some(to),
            addr,
            message,
        });
    }

    /// Sends the join: to the next address if `next`, else to the one tried
    /// last.
    fn send_join(&mut self, next: bool) {
        let member = self.self_update();
        let round = self.round;
        let wait = u64::from(self.config.join_rounds.max(1));
        let Some(j) = &mut self.join else { return };
        let addr = match j.last.clone().filter(|_| !next) {
            Some(last) => last,
            None => {
                let addr = j.seeds[j.next].clone();
                j.next = (j.next + 1) % j.seeds.len();
                addr
            }
        };
        j.retry_at = round + wait;
        j.last = Some(addr.clone());
        self.out.messages.push(Outgoing {
            to: None,
            addr: Some(addr),
            message: Message::Join {
                heartbeat: 0,
                member,
            },
        });
    }

    /// Rumors for one message. A message to a suspected member carries the
    /// suspicion first, so the member can refute it at once. Then comes
    /// this member's news about itself (its arrival, a refutation, new
    /// metadata), which nobody else can vouch for and which must not be
    /// crowded out when many members join at once.
    pub(super) fn gossip(&mut self, to: Option<WorkerId>) -> Vec<Update> {
        self.gossip_after(Vec::new(), to)
    }

    /// As [`gossip`](Self::gossip), with the updates `gossip` before the
    /// rumors and in place of as many.
    pub(super) fn gossip_after(
        &mut self,
        mut gossip: Vec<Update>,
        to: Option<WorkerId>,
    ) -> Vec<Update> {
        gossip.truncate(self.config.max_piggyback / 2);
        if let Some(r) = to.and_then(|id| self.members.get(&id).map(|r| (id, r)))
            && r.1.status == Status::Suspect
        {
            gossip.push(self.update_of(r.0, r.1));
        }
        let max = self.config.max_piggyback.saturating_sub(gossip.len());
        let limit = self.config.retransmit_limit(self.len());
        self.rumors.take(max, limit, self.id, &mut gossip);
        gossip
    }

    /// Tells the requester of `f` that the target answered, and what the
    /// requester has missed.
    fn vouch(&mut self, f: Forward) {
        let corrections = self.corrections(&f.doubts);
        let gossip = self.gossip_after(corrections, Some(f.requester));
        let digest = self.digest;
        self.send(
            f.requester,
            Message::Ack {
                heartbeat: 0,
                seq: f.seq,
                digest,
                gossip,
            },
        );
    }

    /// What this member knows better than one with these `doubts`: the
    /// records of the members that refuted the suspicion or the death since.
    /// The answer to a ping brings them back, directly or through a helper,
    /// so that a refutation also reaches those that the rumor missed.
    fn corrections(&self, doubts: &[(WorkerId, u64)]) -> Vec<Update> {
        doubts
            .iter()
            .filter_map(|&(id, incarnation)| {
                let r = self.members.get(&id)?;
                (r.status == Status::Alive && r.incarnation > incarnation)
                    .then(|| self.update_of(id, r))
            })
            .collect()
    }

    /// A message from `from` carried heartbeat `heartbeat`. A fresh one is
    /// progress: it counts for every running suspicion of another member,
    /// and it is evidence of life for `from` itself. `ack` says whether the
    /// message is an ack, which ends its probe by itself. Returns whether
    /// the heartbeat was fresh.
    fn heard(&mut self, from: WorkerId, heartbeat: u64, ack: bool) -> bool {
        let round = self.round;
        let Some(r) = self.members.get_mut(&from) else {
            return false;
        };
        if !r.status.in_view() || (r.beat_at == r.incarnation && heartbeat <= r.beat) {
            return false;
        }
        r.beat = heartbeat;
        r.beat_at = r.incarnation;
        self.progress += 1;
        self.last_fresh = round;
        self.recent.insert(from, round);
        self.last_heard = Some(from);
        self.note_heard(from);
        self.unanswered = 0;
        self.missed = 0;
        self.hears_nobody = false;
        // The target of a running probe made progress: it is alive, whether
        // or not its ack arrives.
        if !ack {
            let running: Vec<u64> = self
                .probes
                .iter()
                .filter(|(_, p)| p.target == from)
                .map(|(&seq, _)| seq)
                .collect();
            for seq in running {
                self.answered(seq);
            }
        }
        let q = self.config.witnesses;
        let round = self.round;
        for (&id, s) in &mut self.suspects {
            if id == from {
                s.restart();
                continue;
            }
            if !s.counted {
                s.progress += 1;
                s.counted = true;
            }
            s.witnessed(from, round, q);
        }
        // A suspect that talks to this member hears of its suspicion.
        if let Some(r) = self.members.get(&from)
            && r.status == Status::Suspect
        {
            let update = self.update_of(from, r);
            self.send(
                from,
                Message::Gossip {
                    heartbeat: 0,
                    gossip: vec![update],
                },
            );
        }
        true
    }
}

/// The members that `gossip` holds suspected or dead, and at which
/// incarnation.
fn doubts(gossip: &[Update]) -> Vec<(WorkerId, u64)> {
    gossip
        .iter()
        .filter(|u| matches!(u.status, Status::Suspect | Status::Dead))
        .map(|u| (u.id, u.incarnation))
        .collect()
}
