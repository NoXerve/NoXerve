//! The moves by which a voter set grows, and the votes of its voters on
//! them (docs/protocol.md, voter set).

use super::*;

impl HoldRt {
    /// The set a move of `voters` goes to: `voters` and the first workers
    /// of the succession order over this worker's base that are not in it,
    /// up to the `k` voters [`HoldRt::placed`] would place; `None` if
    /// `voters` has `k` already, or the base too few others.
    fn grown(&self, mesh: &Mesh, voters: &[WorkerId]) -> Option<Vec<WorkerId>> {
        let placed = self.placed(mesh, voters)?;
        if placed.len() <= voters.len() {
            return None;
        }
        let near = self.in_scope(mesh);
        let base: BTreeSet<WorkerId> = crate::replicas::Replicas::pin_base(mesh, voters)
            .into_iter()
            .filter(|&w| voters.contains(&w) || near(w))
            .collect();
        let order = succession(mesh.salt(), &View::new(0, base), self.name.as_bytes());
        let mut to: Vec<WorkerId> = voters.to_vec();
        to.extend(
            order
                .into_iter()
                .filter(|w| !voters.contains(w))
                .take(placed.len() - voters.len()),
        );
        to.sort_unstable();
        (to.len() == placed.len()).then_some(to)
    }

    /// One round of moves of the voter set. A move under way ticks. Else,
    /// once this worker caught up and its `pins` state machine settled, it
    /// starts one if it holds the hold on fewer voters than placement over
    /// the universe gives now, or if a voter said it promised a move, which
    /// this worker then completes: under a ballot above every one it saw,
    /// after its rank's wait if a larger ballot refused it.
    pub(super) fn move_round(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        if let Some(m) = st.mover.as_mut() {
            let out = m.tick();
            self.send_moves(mesh, out);
            self.after_move(mesh, st);
            return;
        }
        if st.move_wait > 0 {
            st.move_wait -= 1;
            return;
        }
        if mesh.pins(Pins::is_catching_up) || !mesh.pins(Pins::is_settled) {
            return;
        }
        let Some(voters) = st.voters.clone().filter(|_| !st.chosen) else {
            return;
        };
        // A worker that places no larger set leaves a frozen set to one
        // that does: its universe is behind the mover's, and grows.
        let Some(to) = self
            .grown(mesh, &voters)
            .filter(|_| st.frozen || Self::holding(st).is_some())
        else {
            return;
        };
        st.frozen = false;
        let Ok(config) = self.options.config(voters.clone(), self.instance(mesh)) else {
            return;
        };
        st.move_round = st.move_round.saturating_add(1);
        let ballot = Ballot {
            round: st.move_round,
            mover: self.me,
        };
        let (mover, out) = Mover::start(
            config.instance().clone(),
            config.faults(),
            config.scheme(),
            ballot,
            voters,
            to,
            st.moves.clone(),
            MOVE_RESEND,
        );
        st.mover = Some(mover);
        self.send_moves(mesh, out);
    }

    /// Sends a mover's requests: to this worker's own voter in a task, to
    /// the others as frames.
    fn send_moves(&self, mesh: &Arc<Mesh>, out: Vec<(WorkerId, MoveRequest)>) {
        for (to, request) in out {
            self.send_move(mesh, to, request);
        }
    }

    pub(super) fn send_move(&self, mesh: &Arc<Mesh>, to: WorkerId, request: MoveRequest) {
        if to == self.me {
            self.vote_move(mesh, self.me, request);
        } else {
            self.send(mesh, to, HoldMessage::Move(move_request_to_wire(&request)));
        }
    }

    /// Takes a voter's answer to this worker's move.
    pub(super) fn take_move_reply(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        reply: MoveReply,
    ) {
        if let MoveReply::Refused { promised } = &reply {
            st.move_round = st.move_round.max(promised.round);
        }
        if reply == MoveReply::Installed {
            self.installed(mesh, st, from);
        }
        let Some(m) = st.mover.as_mut() else {
            return;
        };
        let out = m.handle(from, reply);
        self.send_moves(mesh, out);
        self.after_move(mesh, st);
    }

    /// Ends a move that ended: its moves are taken; a refused or given-up
    /// mover waits its rank's rounds before it moves again.
    pub(super) fn after_move(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        let Some(outcome) = st.mover.as_ref().and_then(Mover::outcome) else {
            return;
        };
        st.mover = None;
        match outcome {
            MoveOutcome::Moved { chain } => self.take_moves(mesh, st, chain),
            // A move not made may leave voters frozen, which nothing else
            // ends: this worker moves again after its wait.
            MoveOutcome::Refused { promised } => {
                st.move_round = st.move_round.max(promised.round);
                st.move_wait = self.move_wait(st);
                st.frozen = moves_again();
            }
            MoveOutcome::GaveUp => {
                st.move_wait = self.move_wait(st);
                st.frozen = moves_again();
            }
        }
    }

    /// The rounds a worker waits before it moves again: by its rank, so
    /// that the first in the succession order moves first.
    fn move_wait(&self, st: &RtState) -> u64 {
        let rank = st.candidate.as_ref().map_or(0, HoldCandidate::rank);
        1 + u64::from(rank) * MOVE_STEP
    }

    /// Hands a move request from `from` to this worker's voter, in a task:
    /// the voter stores before it answers. A voter whose set the move
    /// installs pins to the new set and advertises it.
    pub(super) fn vote_move(&self, mesh: &Arc<Mesh>, from: WorkerId, request: MoveRequest) {
        let (Some(rt), mesh) = (self.this.upgrade(), mesh.clone()) else {
            return;
        };
        mesh.driver.clone().spawn(async move {
            let instance = rt.instance(&mesh);
            let Ok(config) = rt.options.config(vec![rt.me], instance.clone()) else {
                return;
            };
            // A voter that is pinned to nothing knows no moves to name: an
            // answer without any would be taken for a first set. A voter
            // keeps each ask, one for each asker, and answers it once it is
            // pinned and again as what it is pinned to changes.
            let asks = matches!(&request, MoveRequest::Install { chain } if chain.is_empty());
            if asks {
                let told = rt.told_now();
                let pinned = told.is_some();
                rt.waits(from, |w| w.asks = Some(told));
                if !pinned {
                    return;
                }
            }
            let looks = matches!(request, MoveRequest::Look { .. });
            // Pinned to a first set of another lineage, it takes no part,
            // and names its set: the mover knows one more set in use.
            if let MoveRequest::Look { from: set } = &request
                && let Some(elsewhere) = rt.desk.looks_elsewhere(set)
            {
                let message = match (from == rt.me, elsewhere) {
                    (true, e) => return rt.look_refused(&mesh, &mut rt.lock(), rt.me, e),
                    (false, Elsewhere::First(pin)) => HoldMessage::Voters {
                        set: pin,
                        asked: set.clone(),
                        placed: Vec::new(),
                    },
                    (false, Elsewhere::Moved(chain)) => HoldMessage::Moved(chain_to_wire(&chain)),
                };
                return rt.send(&mesh, from, message);
            }
            if let MoveRequest::Look { from: set } = &request {
                rt.waits(from, |w| w.look = Some(request.clone()));
                if rt.lost_pin() {
                    rt.recovery_round(&mesh, &mut rt.lock(), Some(set.clone()));
                }
            }
            let key = mesh.peer_key().clone();
            let me = rt.me;
            let decided = rt
                .desk
                .step_move(&mesh.driver, |voter, set| {
                    let signer = PeerSigner(&key);
                    let cx = MoveContext {
                        me,
                        instance: &instance,
                        faults: config.faults(),
                        scheme: config.scheme(),
                        trust: 0,
                        signer: &signer,
                    };
                    voter.move_vote(set, &request, &cx)
                })
                .await;
            let (reply, pin) = match decided {
                Ok(Some(d)) => d,
                Ok(None) => return,
                Err(e) => {
                    fault(
                        &mesh,
                        format!("hold {}: cannot store the voter's state: {e}", rt.name),
                    );
                    return;
                }
            };
            if looks {
                rt.waits(from, |w| w.look = None);
            }
            if pin.is_some() {
                mesh.publish_meta();
                let chain = rt.desk.moves();
                let mut st = rt.lock();
                rt.take_moves(&mesh, &mut st, chain);
                drop(st);
                // Installed, a voter that awaited the moves can vote.
                rt.answer_waiting(&mesh);
            }
            if from == rt.me {
                let recorded = rt.desk.recorded();
                let mut st = rt.lock();
                if let Some(m) = st.mover.as_mut() {
                    m.lifetime_of(me, rt.incarnation, &recorded);
                }
                rt.take_move_reply(&mesh, &mut st, me, reply);
            } else {
                rt.send(
                    &mesh,
                    from,
                    HoldMessage::MoveReply {
                        reply: move_reply_to_wire(&reply),
                        recovered: recoveries_to_wire(&rt.desk.recorded()),
                    },
                );
            }
        });
    }

    /// Takes moves of the voter set that a voter named or a move
    /// installed, if they are longer than the ones this worker knows and
    /// pass through its set: its candidate follows them to the set they end
    /// at, and its own voter, pinned to a set they moved on from or not
    /// pinned, is installed, and so keeps them, whether the end set holds it
    /// or not.
    pub(super) fn take_moves(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        chain: Vec<MoveCertificate>,
    ) {
        let Some(first) = chain.first() else {
            return;
        };
        if chain.len() <= st.moves.len() {
            return;
        }
        let through =
            |set: &Vec<WorkerId>| first.from == *set || chain.iter().any(|m| m.to == *set);
        if st
            .voters
            .as_ref()
            .is_some_and(|v| !st.chosen && !through(v))
        {
            let end = chain.last().map(|m| m.to.clone()).unwrap_or_default();
            self.conflict(mesh, st, &end);
            return;
        }
        let Ok(config) = self.options.config(first.from.clone(), self.instance(mesh)) else {
            return;
        };
        let Ok(end) = follow(
            &chain,
            &first.from,
            config.instance(),
            config.faults(),
            config.scheme(),
        ) else {
            return;
        };
        st.moves.clone_from(&chain);
        st.awaits = None;
        st.voters = Some(end.clone());
        st.chosen = false;
        // A refusal for the set the moves left says nothing of the new one.
        st.frozen = false;
        if let Some(c) = st.candidate.as_mut() {
            let out = c.moved(chain.clone());
            if c.config().voters() == end.as_slice() {
                st.cand_voters.clone_from(&end);
                self.run(mesh, st, out);
            } else {
                // A candidate on a set of its own choice: a new one on the
                // set the moves end at goes on from it.
                self.go_on(mesh, st);
            }
        }
        let behind = match self.desk.pinned_moves() {
            Some((set, moves)) => {
                moves.len() < chain.len() && chain.iter().any(|m| m.from == set || m.to == set)
            }
            None => true,
        };
        if behind {
            self.vote_move(mesh, self.me, MoveRequest::Install { chain });
        }
        self.wake.notify_one();
    }

    /// Reports, once, that the voters are pinned to sets that no moves
    /// connect: this worker's and `other`.
    pub(super) fn conflict(&self, mesh: &Arc<Mesh>, st: &mut RtState, other: &[WorkerId]) {
        if st.conflict {
            return;
        }
        st.conflict = true;
        let own = self.desk.pinned().or_else(|| st.voters.clone());
        fault(
            mesh,
            format!(
                "hold {}: voters pinned to different sets: {} and {}",
                self.name,
                ids_text(&own.unwrap_or_default()),
                ids_text(other)
            ),
        );
    }
}
