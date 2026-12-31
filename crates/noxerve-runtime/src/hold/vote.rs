//! The voter's answer to a request, once any change it makes is stored.

use super::*;

impl HoldRt {
    /// The voter's answer to `request` from `from`, over link `link` (0 for
    /// this worker's own candidate), which names `voters`,
    /// once any change it makes is stored; `None` means no answer.
    pub(super) async fn answer(
        &self,
        mesh: &Arc<Mesh>,
        from: WorkerId,
        link: u64,
        voters: &[WorkerId],
        request: &HoldRequest,
    ) -> Option<Answer> {
        if !voters.contains(&self.me) {
            return None;
        }
        let woken = self.woken.load(std::sync::atomic::Ordering::SeqCst);
        self.seed(mesh);
        // Every answer takes it, as a pin may go before its turn (see
        // [`HoldRt::firsts`]).
        let _first = self.firsts.read().await;
        let unstored = std::sync::atomic::AtomicBool::new(false);
        let agreed = |unpinned: bool| self.agreed(mesh, voters, unpinned, &unstored);
        // A voter that lost its state and is not pinned recovers on the
        // set a request names, if placement over its base gives it.
        if self.desk.is_lost() && self.desk.pinned().is_none() {
            if agreed(true).as_deref() == Some(voters) {
                self.recovery_round(mesh, &mut self.lock(), Some(voters.to_vec()));
            }
            unstored.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        self.look_again(mesh);
        self.desk.rank_by(mesh.salt(), &self.name);
        let proves = |set: &[WorkerId], moves: &[MoveCertificate]| {
            request.shows_certificate()
                && (self.options.config(voters.to_vec(), self.instance(mesh))).is_ok_and(|c| {
                    request.proves(from, c.instance(), set, moves, c.faults(), c.scheme())
                })
        };
        let reaches = |s| mesh.sees_path_from(s);
        let reply = match self
            .desk
            .vote(
                &mesh.driver,
                (from, link),
                voters,
                request,
                &agreed,
                proves,
                reaches,
            )
            .await
        {
            Decision::Reply { reply, pinned, due } => {
                let own = self.post_due(mesh, due);
                if !own.is_empty() {
                    let mut st = self.lock();
                    for reply in own {
                        if !st.stopped {
                            self.take_own(mesh, &mut st, reply);
                        }
                    }
                }
                if let Some(set) = pinned {
                    mesh.publish_meta();
                    let mut st = self.lock();
                    st.chosen = false;
                    if st.voters.as_ref() != Some(&set) {
                        st.voters = Some(set);
                    }
                    drop(st);
                    self.answer_asks(mesh);
                }
                reply
            }
            Decision::Voters(set) => return Some(Answer::Voters(set, Vec::new())),
            Decision::Moved(chain) => return Some(Answer::Moved(chain)),
            // Not pinned: it says so, so that a candidate that knows moves
            // ending at the set it named installs them.
            Decision::Disagree(placed) => return Some(Answer::Voters(Vec::new(), placed)),
            Decision::Copy => return None,
            // Asked again, it would not know more: it decides the request
            // once it can vote, and answers nothing until then.
            // A universe it cannot store is a store that failed.
            Decision::NotYet if unstored.load(std::sync::atomic::Ordering::Relaxed) => {
                recovering(request)
            }
            // Nor would it later, with the workers in reach now: it says so.
            // A release it keeps all the same, and answers once it can vote,
            // as nothing else would tell the candidate that it can; one it
            // refused already it refuses no more.
            Decision::NotYet if self.unable(mesh) => {
                if self.keep_refused(from, link, voters, request) {
                    return None;
                }
                recovering(request)
            }
            Decision::NotYet => {
                self.keep_request(from, link, voters, request);
                if self.woken.load(std::sync::atomic::Ordering::SeqCst) != woken {
                    self.answer_waiting(mesh);
                }
                return None;
            }
            // Told so, the candidate need not wait for this voter.
            Decision::Failed(e) => {
                let what = format!("hold {}: cannot store the voter's state: {e}", self.name);
                fault(mesh, what);
                recovering(request)
            }
        };
        let (instance, signer) = (self.instance(mesh), PeerSigner(mesh.peer_key()));
        Some(Answer::Reply(SignedReply::sign(
            reply,
            from,
            &instance,
            0,
            self.incarnation,
            &signer,
        )))
    }

    /// Posts the answers `due` to waiting pre-votes of other workers, each
    /// on the link its pre-vote came on, and returns those to this
    /// worker's own candidate, signed. One whose link closed is dropped:
    /// its pre-vote waits no more.
    pub(super) fn post_due(
        &self,
        mesh: &Arc<Mesh>,
        due: Vec<(desk::From, HoldReply)>,
    ) -> Vec<SignedReply> {
        let mut own = Vec::new();
        if due.is_empty() {
            return own;
        }
        let (instance, signer) = (self.instance(mesh), PeerSigner(mesh.peer_key()));
        for ((to, link), reply) in due {
            let signed = SignedReply::sign(reply, to, &instance, 0, self.incarnation, &signer);
            if to == self.me {
                own.push(signed);
                continue;
            }
            let Some(link) = mesh.link(link) else {
                continue;
            };
            let message = HoldMessage::Reply {
                reply: reply_to_wire(signed.reply),
                seal: HoldSeal {
                    key: signed.key.to_vec(),
                    trust: signed.trust,
                    incarnation: signed.incarnation,
                    signature: signed.signature.to_vec(),
                },
                recovered: recoveries_to_wire(&self.desk.recorded()),
            };
            // Posting only queues the frame.
            let _ = link.post(&wire::Frame::Hold(HoldFrame {
                name: self.name.clone(),
                key: None,
                message,
            }));
        }
        own
    }

    /// The voter set this worker names to one that catches up, which is in
    /// the universe already: the one its voter is pinned to, or else the one
    /// its candidate learned of another worker. A stopped hold names it too.
    pub(crate) async fn named_set(&self) -> Option<PinnedSet> {
        // A first set checked without the asker in the base is named: its
        // store ends before the pin is read.
        drop(self.firsts.write().await);
        if let Some((set, from)) = self.desk.named_pin() {
            let lost = self.desk.is_lost();
            let rivals = lost.then(|| first_sets(self.desk.named()));
            return Some(PinnedSet {
                from,
                ..PinnedSet::told(set, rivals)
            });
        }
        // A set this worker chose alone is no pin: it places that one
        // again, with the asker in the base. One it awaits the moves to, or
        // a candidate follows, it names by what it knows.
        let st = self.lock();
        let of_candidate = || {
            let set = st.voters.clone().filter(|_| !st.chosen)?;
            Some((set, st.grew_from()))
        };
        let (set, from) = (self.desk.awaits())
            .or_else(|| st.awaits.clone())
            .or_else(of_candidate)?;
        Some(PinnedSet {
            pinned: false,
            from,
            ..PinnedSet::first(set)
        })
    }

    /// Answers `request` from the worker at the other end of `link`, which
    /// names `voters`, on that link, in a task: the voter may have to store
    /// first.
    pub(super) fn answer_on(
        &self,
        mesh: &Arc<Mesh>,
        link: Arc<Link>,
        voters: Vec<WorkerId>,
        request: HoldRequest,
    ) {
        let Some(rt) = self.this.upgrade() else {
            return;
        };
        let (from, mesh) = (link.worker, mesh.clone());
        mesh.driver.clone().spawn(async move {
            let answer = match rt.answer(&mesh, from, link.id, &voters, &request).await {
                Some(Answer::Reply(signed)) => HoldMessage::Reply {
                    reply: reply_to_wire(signed.reply),
                    seal: HoldSeal {
                        key: signed.key.to_vec(),
                        trust: signed.trust,
                        incarnation: signed.incarnation,
                        signature: signed.signature.to_vec(),
                    },
                    recovered: recoveries_to_wire(&rt.desk.recorded()),
                },
                Some(Answer::Voters(set, placed)) => HoldMessage::Voters {
                    set,
                    asked: voters.clone(),
                    placed,
                },
                Some(Answer::Moved(chain)) => HoldMessage::Moved(chain_to_wire(&chain)),
                None => return,
            };
            // Posting only queues the frame.
            let _ = link.post(&wire::Frame::Hold(HoldFrame {
                name: rt.name.clone(),
                key: None,
                message: answer,
            }));
        });
    }
}
