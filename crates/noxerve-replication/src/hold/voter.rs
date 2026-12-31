//! A voter's decisions: on each request, on membership's verdicts and on
//! the lifetimes its links show, and the state it keeps for them.

use super::*;

impl HoldVoter {
    /// A voter that has never granted anything.
    pub fn new() -> Self {
        Self::default()
    }

    /// A voter restarted with the durable state it stored. It goes on at
    /// once; it learns membership's verdicts again from its caller.
    pub fn from_durable(durable: VoterDurable) -> Self {
        Self {
            durable,
            ..Self::default()
        }
    }

    /// The state stored.
    pub fn durable(&self) -> VoterDurable {
        self.durable.clone()
    }

    /// A voter restarted with the move state it stored as well.
    pub fn with_moving(mut self, moving: MoveDurable) -> Self {
        self.moving = moving;
        self
    }

    /// The move state stored.
    pub fn moving(&self) -> &MoveDurable {
        &self.moving
    }

    /// Takes in a move state that was stored: the `moving` of a
    /// [`MoveVote`], once it is on stable storage.
    pub fn stored_moving(&mut self, moving: MoveDurable) {
        self.moving = moving;
    }

    /// Decides on a move request, as [`decide`] says, for this voter pinned
    /// to `set`. Changes nothing.
    pub fn move_vote(
        &self,
        set: &[WorkerId],
        request: &MoveRequest,
        cx: &MoveContext<'_>,
    ) -> MoveVote {
        decide(&self.durable, &self.moving, set, request, cx)
    }

    /// Decides on a move request and stores at once; returns the answer
    /// and the set the voter is pinned to from now on, if it changes: for
    /// callers whose storage cannot fail, such as simulations.
    pub fn handle_move(
        &mut self,
        set: &[WorkerId],
        request: &MoveRequest,
        cx: &MoveContext<'_>,
    ) -> (MoveReply, Option<Vec<WorkerId>>) {
        let vote = self.move_vote(set, request, cx);
        if let Some(d) = vote.store {
            self.stored(d);
        }
        if let Some(m) = vote.moving {
            self.moving = m;
        }
        (vote.reply, vote.pin)
    }

    /// Takes in a state that was stored: the `store` of a [`Vote`], or of
    /// [`observe_version`](Self::observe_version), once it is on stable
    /// storage.
    pub fn stored(&mut self, durable: VoterDurable) {
        let before = std::mem::replace(&mut self.durable, durable);
        self.waiting.stored(&self.durable, &before);
    }

    /// The state to store if the voter learns of state version `version`
    /// on its own; `None` if it knows it already.
    pub fn observe_version(&self, version: u64) -> Option<VoterDurable> {
        (version > self.durable.version).then(|| VoterDurable {
            version,
            ..self.durable.clone()
        })
    }

    /// Takes in a verdict on `member` from a membership that names no
    /// lifetime: one on the lifetime the voter knows the member runs, by
    /// its link's handshake ([`lifetime`](Self::lifetime)), or else the
    /// newest it has heard of from it, as holder or as a pre-vote that waits
    /// here. That is a guess, right only where a member never starts again,
    /// as in models of one start per member: news of an old start's death
    /// that comes after the new start's handshake would end the new one.
    /// A caller whose membership knows which start a verdict is on, as the
    /// runtime's does, uses [`verdict_on`](Self::verdict_on), and takes no
    /// verdict that names no start.
    pub fn verdict(&mut self, member: WorkerId, verdict: Verdict) {
        let Some(incarnation) = self.known_lifetime(member) else {
            let holding = self.holding();
            match verdict {
                Verdict::Dead => {
                    self.dead.insert(member, None);
                }
                Verdict::Alive | Verdict::Suspect => {
                    self.dead.remove(&member);
                }
            }
            self.after_verdict(member, holding);
            return;
        };
        self.verdict_on(member, incarnation, verdict);
    }

    /// Takes in membership's verdict on lifetime `incarnation` of `member`.
    /// A dead one ends that lifetime and every older one, never a newer
    /// one: a member that comes back runs a new lifetime, alive until a
    /// verdict on it says otherwise. An alive one takes back a death of
    /// that same lifetime, declared by mistake, and makes it the lifetime
    /// the voter knows of the member, if it is newer.
    pub fn verdict_on(&mut self, member: WorkerId, incarnation: Incarnation, verdict: Verdict) {
        let holding = self.holding();
        match verdict {
            Verdict::Dead => {
                let newest = match self.dead.get(&member) {
                    Some(&Some(d)) if crate::starts_after(d, incarnation) => d,
                    _ => incarnation,
                };
                self.dead.insert(member, Some(newest));
            }
            Verdict::Alive | Verdict::Suspect => {
                if self
                    .dead
                    .get(&member)
                    .is_some_and(|d| d.is_none_or(|d| d == incarnation))
                {
                    self.dead.remove(&member);
                }
                if (self.lifetimes.get(&member))
                    .is_none_or(|&i| crate::starts_after(incarnation, i))
                {
                    self.lifetime(member, incarnation);
                }
            }
        }
        self.after_verdict(member, holding);
    }

    /// A verdict on `member` came, where the voter took `holding` to hold
    /// before it. A holder taken for dead by mistake holds again here: it
    /// comes to hold as by a grant, for the naming and the waiters.
    pub(super) fn after_verdict(&mut self, member: WorkerId, holding: Option<Holder>) {
        if holding.is_none()
            && let Some(h) = self.holding()
            && h.worker == member
        {
            self.waiting.held_again(member, self.durable.highest);
        }
    }

    /// The lifetime of `member` that a verdict without one is about: the
    /// one its link's handshake showed, or else the newest the voter heard
    /// of from it.
    pub(super) fn known_lifetime(&self, member: WorkerId) -> Option<Incarnation> {
        if let Some(&i) = self.lifetimes.get(&member) {
            return Some(i);
        }
        let held = (self.durable.holder)
            .filter(|h| h.worker == member)
            .map(|h| h.incarnation);
        let latest = |a: Incarnation, b: Incarnation| if crate::starts_after(b, a) { b } else { a };
        held.into_iter()
            .chain(self.waiting.rounds_of(member))
            .reduce(latest)
    }

    /// Whether this voter takes lifetime `incarnation` of `member` for
    /// over by membership's verdict. A verdict on one lifetime says
    /// nothing of a newer one.
    pub fn takes_for_dead(&self, member: WorkerId, incarnation: Incarnation) -> bool {
        self.dead.get(&member).is_some_and(|d| {
            d.is_none_or(|d| d == incarnation || crate::starts_after(d, incarnation))
        })
    }

    /// Takes in that `member` runs incarnation `incarnation` now, as its
    /// link's handshake shows: a holder of record with another incarnation
    /// is a lifetime that is over.
    pub fn lifetime(&mut self, member: WorkerId, incarnation: Incarnation) {
        self.lifetimes.insert(member, incarnation);
        self.waiting.forget_withdrawn(member, incarnation);
    }

    /// The member this voter granted the hold to, if it holds it still:
    /// not released, and its lifetime not over as far as the voter knows.
    pub fn holding(&self) -> Option<Holder> {
        let d = &self.durable;
        d.holder.filter(|&h| !d.released && !self.over(h))
    }

    /// Whether `holder`'s lifetime is over, as far as this voter knows.
    pub(super) fn over(&self, holder: Holder) -> bool {
        self.takes_for_dead(holder.worker, holder.incarnation)
            || self
                .lifetimes
                .get(&holder.worker)
                .is_some_and(|&i| i != holder.incarnation)
    }

    /// Whether the voter would grant `candidate` a new token now.
    pub(super) fn check(&self, candidate: WorkerId, version: u64) -> Result<(), Refusal> {
        let d = &self.durable;
        if version < d.version {
            return Err(Refusal::Behind { version: d.version });
        }
        if !d.released
            && let Some(h) = d.holder
            && h.worker != candidate
            && !self.over(h)
        {
            return Err(Refusal::Held { holder: h.worker });
        }
        match self.blocks(candidate) {
            Some(t) => Err(Refusal::Held {
                holder: t.holder.worker,
            }),
            None => Ok(()),
        }
    }

    /// The newest open tenure of another worker than `candidate` whose
    /// lifetime is not over. Each is named in turn: a candidate refused for
    /// it tells that worker, which holds the epoch or releases it.
    pub(super) fn blocks(&self, candidate: WorkerId) -> Option<Tenure> {
        let open = self.durable.open.iter().map(|o| o.tenure);
        let mut alive = open.filter(|t| t.holder.worker != candidate && !self.over(t.holder));
        alive.next()
    }

    /// Whether `token` from this lifetime of `from` is the one this voter
    /// last granted.
    pub(super) fn of_record(&self, from: WorkerId, round: RoundId, token: Stamp) -> bool {
        self.durable.highest == token
            && self.durable.holder
                == Some(Holder {
                    worker: from,
                    incarnation: round.incarnation,
                })
    }

    /// The decision on a grant of a token this voter has not granted: a
    /// voter that names a better-ranked member grants only that one, as a
    /// yes it gave before binds nobody, and the member it refuses makes
    /// way; otherwise [`grant`](Self::grant).
    pub(super) fn grant_unless_named(
        &self,
        from: WorkerId,
        round: RoundId,
        token: Stamp,
        version: u64,
    ) -> Vote {
        if let Some(holder) = self.named_before(from)
            && self.check(from, version).is_ok()
        {
            return Vote {
                reply: HoldReply::Refused {
                    round,
                    refusal: Refusal::Named { holder },
                    highest: self.durable.highest,
                },
                store: None,
            };
        }
        self.grant(from, round, token, version)
    }

    /// The decision on a grant of `token` to `from`, which the voter has not
    /// granted before.
    pub(super) fn grant(&self, from: WorkerId, round: RoundId, token: Stamp, version: u64) -> Vote {
        let d = &self.durable;
        let refused = |refusal| Vote {
            reply: HoldReply::Refused {
                round,
                refusal,
                highest: d.highest,
            },
            store: None,
        };
        if let Err(r) = self.check(from, version) {
            return refused(r);
        }
        if token <= d.highest {
            return refused(Refusal::Stale);
        }
        self.granted(from, round, token, version)
    }

    /// The vote for `token`, newer than every token this voter granted.
    fn granted(&self, from: WorkerId, round: RoundId, token: Stamp, version: u64) -> Vote {
        let holder = Holder {
            worker: from,
            incarnation: round.incarnation,
        };
        Vote {
            reply: HoldReply::Granted {
                round,
                token,
                holder,
            },
            store: Some(VoterDurable {
                highest: token,
                holder: Some(holder),
                released: false,
                version: self.durable.version.max(version),
                open: Vec::new(),
            }),
        }
    }

    /// The decision on a confirm of a token that is not this voter's vote.
    /// `shown` says whether the request carries a certificate, and whether
    /// it is valid: one that is not proves nothing, and is not asked for
    /// again.
    fn confirm(
        &self,
        from: WorkerId,
        round: RoundId,
        token: Stamp,
        version: u64,
        shown: Option<bool>,
    ) -> Vote {
        let d = &self.durable;
        let proven = shown == Some(true);
        let unproven = match shown {
            None => Refusal::Unproven,
            Some(_) => Refusal::Superseded,
        };
        let refused = |refusal| Vote {
            reply: HoldReply::Refused {
                round,
                refusal,
                highest: d.highest,
            },
            store: None,
        };
        let holder = Holder {
            worker: from,
            incarnation: round.incarnation,
        };
        if token > d.highest {
            // A grant that a majority gave without this voter: the confirm
            // asks for it, under the same checks as a grant that arrives
            // late, the naming's included. One that comes after the member
            // released that epoch here, over a link that closed, would hold
            // it again. With the certificate, whatever an older epoch
            // stands for is over, and the naming binds nobody: a quorum
            // granted the token already.
            if proven && version >= d.version {
                return self.granted(from, round, token, version);
            }
            let hidden = self.holding_besides(from).is_none() && self.blocks(from).is_some();
            return match hidden && version >= d.version {
                true => refused(unproven),
                false => self.grant_unless_named(from, round, token, version),
            };
        }
        let tenure = Tenure { token, holder };
        let Some(&kept) = d.open.iter().find(|o| o.tenure == tenure) else {
            return refused(Refusal::Superseded);
        };
        // A newer epoch that was granted ends it: one this voter voted
        // for, or one whose certificate it saw.
        let newer = d.highest > token && self.holding().is_some()
            || (d.open.iter())
                .any(|o| o.proven && o.tenure.token > token && !self.over(o.tenure.holder));
        if newer {
            return refused(Refusal::Superseded);
        }
        if version < d.version {
            return refused(Refusal::Behind { version: d.version });
        }
        if !(kept.proven || proven) {
            return refused(unproven);
        }
        // The epoch was granted to this lifetime: every other tenure of it,
        // and every older one, is over, this voter's own vote as well.
        let newer = d.open.iter().filter(|o| o.tenure.token > token).copied();
        let next = VoterDurable {
            version,
            open: newer
                .chain([OpenTenure {
                    proven: true,
                    ..kept
                }])
                .collect(),
            released: d.released || d.highest <= token,
            ..d.clone()
        };
        let reply = match kept.signs {
            true => HoldReply::Granted {
                round,
                token,
                holder,
            },
            false => HoldReply::Confirmed {
                round,
                token,
                holder,
            },
        };
        Vote {
            reply,
            store: (next != *d).then_some(next),
        }
    }

    /// The worker other than `candidate` that this voter granted the hold
    /// to, if it holds it still.
    fn holding_besides(&self, candidate: WorkerId) -> Option<Holder> {
        self.holding().filter(|h| h.worker != candidate)
    }

    /// The decision on a grant or confirm of the token this voter granted
    /// to `from` already: yes, and the version raised, unless the holder's
    /// state is behind or it released the hold.
    pub(super) fn again(&self, from: WorkerId, round: RoundId, token: Stamp, version: u64) -> Vote {
        let d = &self.durable;
        let refusal = if d.released {
            Some(Refusal::Superseded)
        } else if version < d.version {
            Some(Refusal::Behind { version: d.version })
        } else {
            None
        };
        match refusal {
            Some(refusal) => Vote {
                reply: HoldReply::Refused {
                    round,
                    refusal,
                    highest: d.highest,
                },
                store: None,
            },
            None => Vote {
                reply: HoldReply::Granted {
                    round,
                    token,
                    holder: Holder {
                        worker: from,
                        incarnation: round.incarnation,
                    },
                },
                store: self.observe_version(version),
            },
        }
    }

    /// Decides on `request` from candidate `from`, as a voter that sees a
    /// path from every member, with `proven` as
    /// [`vote_seeing`](Self::vote_seeing) takes it. Changes nothing: the
    /// [`Vote`] says what to store before the reply leaves.
    pub fn vote(&self, from: WorkerId, request: &HoldRequest, proven: bool) -> Vote {
        self.vote_seeing(from, request, proven, |_| true)
    }

    /// Decides on `request` from candidate `from`, where `reaches` says
    /// whether the voter sees a path from a member to itself, by the
    /// `via` records it has now: it votes for the successor of a handover
    /// only if it sees one. Changes nothing: the [`Vote`] says what to
    /// store before the reply leaves. A voter that promised a move of its
    /// set refuses everything with [`Refusal::Moving`]: no quorum of the
    /// set grants, confirms or releases anything once a quorum froze.
    ///
    /// `proven` says that the request is a confirm with a certificate of
    /// its token and its sender, and that the certificate is valid for the
    /// voter's set ([`Certificate::verify_along`]).
    pub fn vote_seeing(
        &self,
        from: WorkerId,
        request: &HoldRequest,
        proven: bool,
        reaches: impl Fn(WorkerId) -> bool,
    ) -> Vote {
        let d = &self.durable;
        if self.moving.frozen() {
            let reply = match *request {
                HoldRequest::PreVote { round, .. } => HoldReply::PreVote {
                    round,
                    refusal: Some(Refusal::Moving),
                    highest: d.highest,
                },
                _ => HoldReply::Refused {
                    round: request.round(),
                    refusal: Refusal::Moving,
                    highest: d.highest,
                },
            };
            return Vote { reply, store: None };
        }
        match *request {
            HoldRequest::PreVote { round, version, .. } => {
                // A voter that named a better-ranked member waits for it.
                let named = self
                    .named()
                    .filter(|&n| n != from && self.ranks_before(n, from));
                // A successor behind the state version handed over with the
                // hold hears that the voter keeps the epoch for it: it asks
                // for that epoch, is refused, and releases it.
                let handed = Holder {
                    worker: from,
                    incarnation: round.incarnation,
                };
                let kept = d.holder == Some(handed) && !d.released;
                // A lifetime taken for over waits nowhere: it hears so
                // first, and nothing of it is kept.
                let refusal = match self.check(from, version) {
                    _ if self.takes_for_dead(from, round.incarnation) => Some(Refusal::Dead),
                    Ok(()) => named.map(|holder| Refusal::Named { holder }),
                    Err(Refusal::Behind { .. }) if kept => Some(Refusal::Held { holder: from }),
                    Err(r) => Some(r),
                };
                Vote {
                    reply: HoldReply::PreVote {
                        round,
                        refusal,
                        highest: d.highest,
                    },
                    store: None,
                }
            }
            // A grant or confirm of a lifetime taken for over is refused as
            // its pre-vote would be, before any check.
            HoldRequest::Grant { round, .. } | HoldRequest::Confirm { round, .. }
                if self.takes_for_dead(from, round.incarnation) =>
            {
                Vote {
                    reply: HoldReply::Refused {
                        round,
                        refusal: Refusal::Dead,
                        highest: d.highest,
                    },
                    store: None,
                }
            }
            HoldRequest::Grant {
                round,
                token,
                version,
            } => {
                if self.of_record(from, round, token) {
                    // A copy of a grant already given.
                    self.again(from, round, token, version)
                } else {
                    self.grant_unless_named(from, round, token, version)
                }
            }
            HoldRequest::Confirm {
                round,
                token,
                version,
                ref certificate,
            } => match self.of_record(from, round, token) {
                true => self.again(from, round, token, version),
                false => {
                    let shown = certificate.as_ref().map(|_| proven);
                    self.confirm(from, round, token, version, shown)
                }
            },
            HoldRequest::Release {
                round,
                token,
                successor,
                version,
                ..
            } => {
                let seen = successor.is_none_or(|s| reaches(s.worker));
                self.release(from, round, token, successor, version, seen)
            }
        }
    }

    /// The decision on a release of `token` by `from`, which hands the hold
    /// to `successor` if it names one.
    ///
    /// A handover grants the next epoch to the successor at once, unless
    /// its lifetime is over: then the voter only takes the release. A
    /// voter that knows a newer state version than the holder's refuses
    /// the handover, as it would refuse that version a grant, and keeps the
    /// hold as it is: the holder then releases it instead. A voter that
    /// sees no path from the successor (`seen` false) takes the release
    /// and refuses the handover with [`Refusal::NoPath`]: an epoch it kept
    /// for that successor, the successor's release might never reach, and
    /// with too few votes the holder releases plainly. A token
    /// this voter never granted, which a grant could still bring, it takes
    /// as granted and released, so that the grant, should it arrive, finds
    /// the token used.
    pub(super) fn release(
        &self,
        from: WorkerId,
        round: RoundId,
        token: Stamp,
        successor: Option<Holder>,
        version: u64,
        seen: bool,
    ) -> Vote {
        let d = &self.durable;
        let next = next_token(token);
        // A copy of a handover this voter applied: the same vote again.
        if let Some(s) = successor
            && d.highest == next
            && d.holder == Some(s)
            && !d.released
        {
            return Vote {
                reply: HoldReply::Granted {
                    round,
                    token: next,
                    holder: s,
                },
                store: None,
            };
        }
        let refused = |refusal| Vote {
            reply: HoldReply::Refused {
                round,
                refusal,
                highest: d.highest,
            },
            store: None,
        };
        let me = Holder {
            worker: from,
            incarnation: round.incarnation,
        };
        // The open tenures it lets go of: up to the token, as of a grant.
        let ends = |o: &OpenTenure| o.tenure.holder == me && o.tenure.token <= token;
        let open: Vec<OpenTenure> = d.open.iter().filter(|o| !ends(o)).copied().collect();
        let ended = open.len() < d.open.len();
        let kept = d.open.iter().any(|o| ends(o) && o.tenure.token == token);
        let voted = self.of_record(from, round, token)
            || (token > d.highest && self.check(from, u64::MAX).is_ok());
        if !voted && !ended {
            return refused(Refusal::Superseded);
        }
        let handing = successor.filter(|_| voted || kept);
        if handing.is_some() && version < d.version {
            return refused(Refusal::Behind { version: d.version });
        }
        // A voter that names a member ranking before the sender refused it
        // a grant of an epoch newer than it knows: it keeps nothing for the
        // sender, and the release changes nothing there but the open
        // tenures it ends. Stored, it would void a grant of the same epoch
        // to the member named, which chose its epoch from what the same
        // voters said.
        if successor.is_none() && token > d.highest && self.named_before(from).is_some() {
            return Vote {
                reply: HoldReply::Released { round },
                store: ended.then(|| VoterDurable {
                    open: open.clone(),
                    ..d.clone()
                }),
            };
        }
        let released = match voted {
            true => VoterDurable {
                highest: token,
                holder: Some(me),
                released: true,
                version: d.version,
                open,
            },
            false => VoterDurable { open, ..d.clone() },
        };
        let store = (released != *d).then_some(released);
        match handing.filter(|&s| !self.over(s)) {
            Some(_) if !seen => Vote {
                reply: HoldReply::Refused {
                    round,
                    refusal: Refusal::NoPath,
                    highest: token,
                },
                store,
            },
            Some(s) => {
                // The next epoch is a grant like any other: it needs every
                // other tenure to be over.
                let blocks = self
                    .holding_besides(from)
                    .or_else(|| self.blocks(from).map(|t| t.holder));
                if let Some(h) = blocks {
                    return refused(Refusal::Held { holder: h.worker });
                }
                if next <= d.highest {
                    return refused(Refusal::Superseded);
                }
                Vote {
                    reply: HoldReply::Granted {
                        round,
                        token: next,
                        holder: s,
                    },
                    // The successor holds under the state version handed
                    // over with the hold, or not at all.
                    store: Some(VoterDurable {
                        highest: next,
                        holder: Some(s),
                        released: false,
                        version: d.version.max(version),
                        open: Vec::new(),
                    }),
                }
            }
            None => Vote {
                reply: HoldReply::Released { round },
                store,
            },
        }
    }

    /// Decides on `request`, keeps a pre-vote that waits, stores at once
    /// and returns the reply: for callers whose storage cannot fail, such
    /// as simulations. A late answer that the store made due is for
    /// [`due`](Self::due).
    pub fn handle(&mut self, from: WorkerId, request: &HoldRequest) -> HoldReply {
        self.handle_on(from, 0, request, false, |_| true)
    }

    /// As [`handle`](Self::handle), with `proven` as
    /// [`vote_seeing`](Self::vote_seeing) takes it.
    pub fn handle_proven(
        &mut self,
        from: WorkerId,
        request: &HoldRequest,
        proven: bool,
    ) -> HoldReply {
        self.handle_on(from, 0, request, proven, |_| true)
    }

    /// [`handle`](Self::handle), for a request that came on `from`'s link
    /// `link`, to a voter that sees a path from a member only where
    /// `reaches` says so, with `proven` as
    /// [`vote_seeing`](Self::vote_seeing) takes it.
    pub fn handle_on(
        &mut self,
        from: WorkerId,
        link: u64,
        request: &HoldRequest,
        proven: bool,
        reaches: impl Fn(WorkerId) -> bool,
    ) -> HoldReply {
        let vote = self.vote_seeing(from, request, proven, reaches);
        self.take_pre_vote(from, link, request, &vote.reply);
        if let Some(durable) = vote.store {
            self.stored(durable);
        }
        vote.reply
    }
}
