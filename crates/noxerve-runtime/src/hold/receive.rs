//! The hold frames a worker receives from the others of its service.

use super::*;

impl HoldRt {
    /// Handles a hold frame from worker `link` of this service.
    pub(crate) fn receive(&self, mesh: &Arc<Mesh>, link: &Arc<Link>, message: HoldMessage) {
        let from = link.worker;
        if self.lock().stopped {
            return;
        }
        match message {
            HoldMessage::Request { voters, request } => {
                if let Some(request) = request_from_wire(request) {
                    self.answer_on(mesh, link.clone(), voters, request);
                }
                return;
            }
            HoldMessage::Reply {
                reply,
                seal,
                recovered,
            } => {
                // Signed by the key of the link it came on, or not counted.
                let Some(seal) = seal_from_wire(seal) else {
                    return;
                };
                if PeerId::from_public_key(&seal.key) != link.peer_id() {
                    return;
                }
                let signed = SignedReply {
                    reply: reply_from_wire(reply),
                    key: seal.key,
                    trust: seal.trust,
                    incarnation: seal.incarnation,
                    signature: seal.signature,
                };
                let mut st = self.lock();
                if let Some(c) = st.candidate.as_mut() {
                    c.lifetime_of(
                        from,
                        link_incarnation(link),
                        &recoveries_from_wire(&recovered),
                    );
                }
                self.take_reply(mesh, &mut st, from, signed);
            }
            HoldMessage::Voters { set, asked, placed } => {
                // What the voter placed over, this worker places over too.
                mesh.state.learn(mesh, &placed);
                let mut st = self.lock();
                let looked = st
                    .mover
                    .as_ref()
                    .is_some_and(|m| m.from() == asked && m.to().contains(&from));
                match looked {
                    true => self.look_refused(mesh, &mut st, from, Elsewhere::First(set)),
                    false => self.adopt(mesh, &mut st, from, set, &asked),
                }
            }
            HoldMessage::Moved(chain) => {
                if let Some(chain) = chain_from_wire(chain) {
                    let mut st = self.lock();
                    // Moves of another lineage, from a voter of the set a
                    // move of this worker's goes to.
                    let looked = st.mover.as_ref().is_some_and(|m| {
                        let through =
                            |s: &[WorkerId]| chain.iter().any(|c| c.from == s || c.to == s);
                        m.to().contains(&from) && !through(m.from())
                    });
                    match looked {
                        true => self.look_refused(mesh, &mut st, from, Elsewhere::Moved(chain)),
                        false => self.named_moves(mesh, &mut st, from, chain),
                    }
                }
            }
            HoldMessage::Move(request) => {
                if let Some(request) = move_request_from_wire(request) {
                    self.vote_move(mesh, from, request);
                }
                return;
            }
            HoldMessage::MoveReply { reply, recovered } => {
                if let Some(reply) = move_reply_from_wire(reply) {
                    let mut st = self.lock();
                    if let Some(m) = st.mover.as_mut() {
                        m.lifetime_of(
                            from,
                            link_incarnation(link),
                            &recoveries_from_wire(&recovered),
                        );
                    }
                    match reply {
                        MoveReply::Moved { chain } if st.mover.is_none() => {
                            self.told(mesh, &mut st, from, chain);
                        }
                        reply => self.take_move_reply(mesh, &mut st, from, reply),
                    }
                }
            }
            HoldMessage::Recover { voters } => {
                self.answer_recovery(mesh, link, voters);
                return;
            }
            HoldMessage::Recovery(answer) => {
                let asked = answer.asked.clone();
                if let Some(answer) = recovery_answer_from_wire(answer) {
                    self.take_recovery(mesh, from, &asked, answer);
                }
                return;
            }
            HoldMessage::Withdraw { round } => {
                let round = round_from_wire(round);
                self.desk.withdraw((from, link.id), round);
                // A round withdrawn is not decided later.
                self.drop_kept(from, |kept| kept <= round);
                self.answer_waiting(mesh);
            }
            HoldMessage::Peer {
                voters,
                from: grew_from,
                message,
            } => {
                let Some(message) = peer_from_wire(message) else {
                    return;
                };
                let mut st = self.lock();
                // A handover brings the moves with its certificate.
                if let PeerMessage::TakeOver {
                    certificate: Some(c),
                    ..
                } = &message
                {
                    self.take_moves(mesh, &mut st, c.moves.clone());
                }
                if !voters.is_empty() {
                    self.learn_name(&mut st, voters, grew_from);
                }
                if let PeerMessage::TakeOver {
                    token,
                    certificate,
                    back,
                    ..
                } = &message
                {
                    // The hold was handed to this worker: it takes it. One
                    // that has had the hold since is told of an earlier
                    // handover, and does not ask for it again. One that
                    // claimed it with a `back` takes it if its program
                    // still wants it, and else lets it go.
                    let late = (st.candidate.as_ref()).is_some_and(|c| c.has_held(*token));
                    if !late && !*back {
                        st.calls.want();
                    }
                    self.refresh(mesh, &mut st);
                    if let Some(c) = certificate
                        && st.candidate.as_ref().is_some_and(|cand| cand.certified(c))
                    {
                        self.remember(mesh, &mut st, c.clone(), true);
                    }
                }
                if matches!(message, PeerMessage::Back { .. }) {
                    self.refresh(mesh, &mut st);
                }
                self.take_peer(mesh, &mut st, from, message);
            }
            HoldMessage::Holder {
                token,
                holding,
                certificate,
                voters,
            } => {
                let token = token_from_wire(token);
                let mut st = self.lock();
                if !holding {
                    if st.holder == Some((from, token)) {
                        st.holder = None;
                    }
                    if st
                        .unheard
                        .as_ref()
                        .is_some_and(|u| (u.0, u.1) == (from, token))
                    {
                        st.unheard = None;
                    }
                } else if let Some(certificate) = certificate.and_then(certificate_from_wire)
                    && certificate.token == token
                    && certificate.holder.worker == from
                {
                    self.take_holder(mesh, &mut st, from, token, certificate, voters);
                }
            }
            HoldMessage::Proof(proof) => {
                if let Some(proof) = proof_from_wire(self.instance(mesh), proof) {
                    let mut st = self.lock();
                    self.convict(mesh, &mut st, proof);
                }
            }
        }
        self.wake.notify_one();
    }
}
