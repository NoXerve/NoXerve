//! The recovery of a voter that lost its state, and the requests it keeps
//! while it cannot answer them yet (docs/protocol.md, recovery).

use super::*;

impl HoldRt {
    /// One round of the recovery of this worker's voter, if it lost its
    /// state: once the worker caught up, it starts on the set the voter is
    /// pinned to, or, if it is not pinned, on `asked`, a set that a request
    /// named; it asks again those that have not answered. It ends when
    /// enough voters answered, and never otherwise: a set none of whose
    /// other voters keeps state, such as a set of one that holds this
    /// worker, cannot recover, and the voter answers `recovering` until an
    /// operator gives it a new identity.
    pub(super) fn recovery_round(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        asked: Option<Vec<WorkerId>>,
    ) {
        if !self.desk.is_lost() || st.storing_recovery || mesh.pins(Pins::is_catching_up) {
            return;
        }
        let ask = match st.recovery.as_mut() {
            Some(r) => {
                if asked.is_some() {
                    return;
                }
                // A worker heard since may have named another set.
                let mut ask: Vec<WorkerId> = Vec::new();
                for (set, from) in self.desk.named() {
                    ask.extend(r.name(&set, &from));
                }
                ask.extend(r.places(&self.placed_first(mesh, r.sets())));
                ask.extend(r.tick());
                ask
            }
            None => {
                let awaited = || self.desk.awaits().map(|(set, _)| set);
                let Some(set) = self.desk.pinned().or_else(awaited).or(asked) else {
                    return;
                };
                let Ok(config) = self.options.config(set.clone(), self.instance(mesh)) else {
                    return;
                };
                let (mut r, _) =
                    VoterRecovery::start(self.me, set, &[], config.faults(), RECOVERY_RESEND);
                for (set, from) in self.desk.named() {
                    r.name(&set, &from);
                }
                r.places(&self.placed_first(mesh, r.sets()));
                let ask = r.unanswered();
                st.recovery = Some(r);
                // It may wait only for voters out of reach from the start:
                // the requests kept meanwhile are answered so, once this
                // round has let go of the state.
                if let (Some(rt), mesh) = (self.this.upgrade(), mesh.clone()) {
                    mesh.driver
                        .clone()
                        .spawn(async move { rt.refuse_kept_if_unable(&mesh) });
                }
                ask
            }
        };
        self.ask_recovery(mesh, st, ask);
    }

    /// The first set that placement gives the hold over everyone this worker
    /// knows, with the members of `sets`.
    fn placed_first(&self, mesh: &Mesh, sets: Vec<&[WorkerId]>) -> Vec<WorkerId> {
        self.placed(mesh, &sets.concat()).unwrap_or_default()
    }

    /// Lets the voter's recovery start over if it could not tell which set
    /// the voter belongs to: the view changed, or a candidate asks for a
    /// vote, so the others may have settled on one.
    pub(crate) fn look_again(&self, mesh: &Arc<Mesh>) {
        if !self.desk.is_lost() {
            return;
        }
        let mut st = self.lock();
        if st.recovery.as_ref().is_some_and(VoterRecovery::is_stuck) {
            st.recovery = None;
            self.recovery_round(mesh, &mut st, None);
        }
    }

    fn ask_recovery(&self, mesh: &Arc<Mesh>, st: &RtState, ask: Vec<WorkerId>) {
        let Some(voters) = st.recovery.as_ref().map(|r| r.set().to_vec()) else {
            return;
        };
        for to in ask {
            self.send(
                mesh,
                to,
                HoldMessage::Recover {
                    voters: voters.clone(),
                },
            );
        }
    }

    /// Answers a recovery read from the worker at the other end of `link`,
    /// in a task: the voter records the recovery, stored, before it
    /// answers.
    pub(super) fn answer_recovery(&self, mesh: &Arc<Mesh>, link: &Arc<Link>, asked: Vec<WorkerId>) {
        let (Some(rt), mesh, link) = (self.this.upgrade(), mesh.clone(), link.clone()) else {
            return;
        };
        mesh.driver.clone().spawn(async move {
            // Kept before the state is read, so that a recovery that ends
            // in between answers it.
            let again = Some((Arc::downgrade(&link), asked.clone()));
            rt.waits(link.worker, |w| w.recovery = again);
            let incarnation = link_incarnation(&link);
            let answer = match rt
                .desk
                .answer_recovery(&mesh.driver, link.worker, incarnation, &asked)
                .await
            {
                Ok(Some(a)) => a,
                Ok(None) => return,
                Err(e) => {
                    fault(
                        &mesh,
                        format!("hold {}: cannot store the voter's state: {e}", rt.name),
                    );
                    return;
                }
            };
            if answer.resolved {
                rt.waits(link.worker, |w| w.recovery = None);
            }
            let _ = link.post(&wire::Frame::Hold(HoldFrame {
                name: rt.name.clone(),
                key: None,
                message: HoldMessage::Recovery(recovery_answer_to_wire(asked, &answer)),
            }));
        });
    }

    /// Changes what `from` waits for.
    pub(super) fn waits(&self, from: WorkerId, change: impl FnOnce(&mut Unanswered)) {
        let mut waiting = self.waiting.lock().expect("waiting lock");
        let of = waiting.entry(from).or_default();
        change(of);
        if of.recovery.is_none() && of.look.is_none() && of.request.is_none() && of.asks.is_none() {
            waiting.remove(&from);
        }
    }

    /// Whether the voter, which cannot vote yet, cannot come to vote with
    /// the workers in reach now (docs/protocol.md, section 7.5): its
    /// worker's first view is complete, and its catch-up waits for a
    /// worker out of that view, or its recovery only for voters that
    /// membership has out of reach. It then answers `recovering`, which
    /// ends the candidate's round, where one that may still come to vote
    /// answers nothing yet and keeps the request. A release it keeps all the
    /// same, and answers once it can vote ([`answered_once_recovered`]).
    pub(super) fn unable(&self, mesh: &Mesh) -> bool {
        // Before the first view is complete, a worker out of it may be one
        // still to enter it.
        if !mesh.pins(|p| p.is_view_complete()) {
            return false;
        }
        if mesh.state.catch_up_cannot_end(mesh) {
            return true;
        }
        if !self.desk.is_lost() {
            return false;
        }
        let recovery = self.lock().recovery.clone();
        let Some(r) = recovery else {
            return false;
        };
        let out = |w: WorkerId| mesh.with_membership(|ms| ms.is_out_of_reach(w));
        !r.may_end(|w| out(w) != Some(true))
    }

    /// Answers the requests the voter keeps, if it cannot come to vote with
    /// the workers in reach now ([`HoldRt::unable`]): each is decided again
    /// and refused as `recovering`, but a release refused so already, which
    /// waits on. Called on the events that may change
    /// that, never on a timer: the view and its first completion, a link
    /// that closes, an answer to the catch-up or the recovery, and a
    /// recovery that starts. Only a request not refused yet calls for it:
    /// a release refused already would only wait on again, and the
    /// answers that would give could bring this event back, as the
    /// voter's answer to its own recovery does.
    pub(crate) fn refuse_kept_if_unable(&self, mesh: &Arc<Mesh>) {
        let kept = (self.waiting.lock().expect("waiting lock").values())
            .any(|w| w.request.as_ref().is_some_and(|k| !k.refused));
        if kept && self.unable(mesh) {
            self.answer_waiting(mesh);
        }
    }

    /// Keeps `request` of `from`, over link `link`, which names `voters`,
    /// for the voter to decide once it can vote, unless it keeps another
    /// of that candidate that `request` does not take the place of
    /// ([`takes_the_place`]): one request each.
    pub(super) fn keep_request(
        &self,
        from: WorkerId,
        link: u64,
        voters: &[WorkerId],
        request: &HoldRequest,
    ) {
        self.keep(from, link, voters, request, false);
    }

    /// Keeps `request` as [`keep_request`](Self::keep_request) does, as
    /// one the voter refuses now as `recovering`, if it decides it once it
    /// can vote all the same ([`answered_once_recovered`]). Returns whether
    /// the voter refused it already, and so need not again.
    pub(super) fn keep_refused(
        &self,
        from: WorkerId,
        link: u64,
        voters: &[WorkerId],
        request: &HoldRequest,
    ) -> bool {
        #[cfg(test)]
        if self
            .forgets_refused
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        if !answered_once_recovered(request) {
            return false;
        }
        let mut refused = false;
        self.waits(from, |w| {
            refused = (w.request.as_ref()).is_some_and(|k| k.refused && k.request == *request);
        });
        self.keep(from, link, voters, request, true);
        refused
    }

    fn keep(
        &self,
        from: WorkerId,
        link: u64,
        voters: &[WorkerId],
        request: &HoldRequest,
        refused: bool,
    ) {
        self.waits(from, |w| {
            if w.request
                .as_ref()
                .is_none_or(|k| takes_the_place(&k.request, request))
            {
                let (voters, request) = (voters.to_vec(), request.clone());
                w.request = Some(Kept {
                    link,
                    voters,
                    request,
                    refused,
                });
            }
        });
    }

    /// Whether the voter lost its state and has not recovered yet.
    #[cfg(test)]
    pub(crate) fn is_lost(&self) -> bool {
        self.desk.is_lost()
    }

    /// The candidates whose request the voter keeps.
    #[cfg(test)]
    pub(crate) fn kept_requests(&self) -> Vec<WorkerId> {
        let waiting = self.waiting.lock().expect("waiting lock");
        let kept = waiting.iter().filter(|(_, w)| w.request.is_some());
        kept.map(|(&from, _)| from).collect()
    }

    /// The candidates whose release the voter refused as `recovering` and
    /// keeps.
    #[cfg(test)]
    pub(crate) fn refused_kept(&self) -> Vec<WorkerId> {
        let waiting = self.waiting.lock().expect("waiting lock");
        let refused = |w: &Unanswered| w.request.as_ref().is_some_and(|k| k.refused);
        let kept = waiting.iter().filter(|(_, w)| refused(w));
        kept.map(|(&from, _)| from).collect()
    }

    /// How many times the voter answered those that wait for it.
    #[cfg(test)]
    pub(crate) fn woken(&self) -> u64 {
        self.woken.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Drops the request of `from` that the voter keeps, if `drops` says
    /// so of its round.
    pub(super) fn drop_kept(&self, from: WorkerId, drops: impl FnOnce(RoundId) -> bool) {
        self.waits(from, |w| {
            if w.request.as_ref().is_some_and(|k| drops(k.request.round())) {
                w.request = None;
            }
        });
    }

    /// Decides a request the voter kept, now that it may vote, and sends
    /// the answer on the link the request came on, if it is still open;
    /// this worker's own candidate takes it at once.
    fn answer_kept(&self, mesh: &Arc<Mesh>, from: WorkerId, kept: Kept) {
        let Kept {
            link,
            voters,
            request,
            ..
        } = kept;
        if from == self.me {
            return self.ask_self(mesh, voters, request);
        }
        if let Some(link) = mesh.link(link) {
            self.answer_on(mesh, link, voters, request);
        }
    }

    /// Answers those that wait for the voter: the pre-votes whose answers
    /// are due now, and those that asked it what it did not know then.
    /// Called when that may have changed; a message that is lost is made up
    /// for by the one who asked.
    pub(crate) fn answer_waiting(&self, mesh: &Arc<Mesh>) {
        self.woken.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.answer_due(mesh);
        let waiting = std::mem::take(&mut *self.waiting.lock().expect("waiting lock"));
        for (
            from,
            Unanswered {
                recovery,
                look,
                request,
                asks,
            },
        ) in waiting
        {
            // A release refused already waits on while the voter still
            // cannot come to vote, unless the link it came on closed.
            let open = |k: &Kept| from == self.me || mesh.link(k.link).is_some();
            let unable =
                request.as_ref().is_some_and(|k| k.refused && open(k)) && self.unable(mesh);
            match request {
                Some(kept) if unable => self.waits(from, |w| {
                    w.request.get_or_insert(kept);
                }),
                Some(kept) => self.answer_kept(mesh, from, kept),
                None => {}
            }
            if let Some((link, asked)) = recovery
                && let Some(link) = link.upgrade()
            {
                self.answer_recovery(mesh, &link, asked);
            }
            if let Some(look) = look {
                self.vote_move(mesh, from, look);
            }
            if let Some(told) = asks {
                self.waits(from, |w| w.asks = Some(told));
            }
        }
        self.answer_asks(mesh);
    }

    /// What the voter answers an ask for moves with now.
    pub(super) fn told_now(&self) -> Told {
        let pinned = self.desk.pinned_moves();
        pinned.map(|(set, moves)| (set, moves.len()))
    }

    /// Answers again the asks for moves that the voter keeps whose answer
    /// changed: it was pinned to no set and is pinned now, or to another
    /// set, or knows more moves.
    pub(super) fn answer_asks(&self, mesh: &Arc<Mesh>) {
        let now = self.told_now();
        let asked: Vec<WorkerId> = (self.waiting.lock().expect("waiting lock").iter())
            .filter(|(_, w)| w.asks.as_ref().is_some_and(|told| *told != now))
            .map(|(&from, _)| from)
            .collect();
        for from in asked {
            let chain = Vec::new();
            self.vote_move(mesh, from, MoveRequest::Install { chain });
        }
    }

    /// Takes a voter's answer to this worker's recovery; once enough
    /// answered, stores the state recovered, in a task, and the voter
    /// votes again.
    pub(super) fn take_recovery(
        &self,
        mesh: &Arc<Mesh>,
        from: WorkerId,
        asked: &[WorkerId],
        answer: RecoveryAnswer,
    ) {
        let mut st = self.lock();
        let Some(r) = st.recovery.as_mut() else {
            return;
        };
        let Ok(config) = self.options.config(r.set().to_vec(), self.instance(mesh)) else {
            return;
        };
        let ask = r.handle(from, asked, answer, config.instance(), config.scheme());
        let done = r.done();
        self.ask_recovery(mesh, &st, ask);
        let Some(recovered) = done else {
            // It may wait only for voters out of reach now.
            drop(st);
            return self.refuse_kept_if_unable(mesh);
        };
        st.recovery = None;
        st.storing_recovery = true;
        drop(st);
        let (Some(rt), mesh) = (self.this.upgrade(), mesh.clone()) else {
            return;
        };
        mesh.driver.clone().spawn(async move {
            let set = recovered.set.clone();
            let moves = recovered.moving.moves.clone();
            let stored = rt
                .desk
                .recovered(&mesh.driver, recovered, rt.incarnation)
                .await;
            if !stored {
                fault(
                    &mesh,
                    format!("hold {}: cannot store the voter's recovered state", rt.name),
                );
            }
            mesh.publish_meta();
            let mut st = rt.lock();
            st.storing_recovery = false;
            if stored {
                if !set.is_empty() && (st.voters.is_none() || st.chosen) {
                    st.voters = Some(set);
                    st.chosen = false;
                }
                rt.take_moves(&mesh, &mut st, moves);
                drop(st);
                rt.answer_waiting(&mesh);
                mesh.state.note_restored(&mesh);
            }
        });
    }
}
