//! The candidate's rounds, with the links to its voters, the replies it
//! takes, the certificates it keeps, and what it tells of the holder.

use super::*;

impl HoldRt {
    /// A contender wants a direct link to each of its voters, so that its
    /// frames take one hop and each voter sees a path from it, as a
    /// handover to it needs; the mesh's links machine dials them, and
    /// nobody waits for that.
    pub(super) fn link_voters(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        let voters = st.voters.as_deref().unwrap_or_default();
        let want: BTreeSet<WorkerId> = match st.contends() {
            true => voters.iter().copied().filter(|&v| v != self.me).collect(),
            false => BTreeSet::new(),
        };
        if want != st.linked {
            st.linked = want.clone();
            mesh.want_direct(&self.name, want);
        }
    }

    /// Hands a request of this worker's candidate to its own voter, in a
    /// task: the voter may have to store first.
    pub(super) fn ask_self(&self, mesh: &Arc<Mesh>, voters: Vec<WorkerId>, request: HoldRequest) {
        let Some(rt) = self.this.upgrade() else {
            return;
        };
        let mesh = mesh.clone();
        mesh.driver.clone().spawn(async move {
            let Some(answer) = rt.answer(&mesh, rt.me, 0, &voters, &request).await else {
                return;
            };
            let mut st = rt.lock();
            if st.stopped {
                return;
            }
            match answer {
                Answer::Reply(reply) => rt.take_own(&mesh, &mut st, reply),
                Answer::Voters(set, _) => rt.adopt(&mesh, &mut st, rt.me, set, &voters),
                Answer::Moved(chain) => rt.take_moves(&mesh, &mut st, chain),
            }
        });
    }

    /// Takes an answer of this worker's own voter: its candidate learns
    /// first the recoveries that voter recorded, as with any voter's.
    pub(super) fn take_own(&self, mesh: &Arc<Mesh>, st: &mut RtState, reply: SignedReply) {
        let recorded = self.desk.recorded();
        if let Some(c) = st.candidate.as_mut() {
            c.lifetime_of(self.me, self.incarnation, &recorded);
        }
        self.take_reply(mesh, st, self.me, reply);
    }

    pub(super) fn take_reply(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        reply: SignedReply,
    ) {
        split::shows_pin(st, from, &reply.reply);
        match st.candidate_mut() {
            Some(c) => {
                let out = c.handle(from, reply);
                self.run(mesh, st, out);
                // A hold just certified may be the second first set in use
                // that this worker knows: it then holds neither, and its
                // program is never handed the token (rule 3).
                self.look_in_use(mesh, st);
            }
            None => self.after(st),
        }
    }

    /// Asks the voters whose keys this worker does not know yet, every
    /// [`PROBE_ROUNDS`] rounds, until it knows them all.
    pub(super) fn probe(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        if self.voter_set(mesh, st).is_some() || st.candidate.is_none() {
            return;
        }
        if st.probe_in > 0 {
            st.probe_in -= 1;
            return;
        }
        st.probe_in = PROBE_ROUNDS;
        #[cfg(test)]
        self.probes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let out = st.candidate_mut().map(HoldCandidate::probe);
        self.run(mesh, st, out.unwrap_or_default());
    }

    /// Takes in a certificate shown by another worker or a sink: kept if
    /// valid, checked against the others for its epoch, and passed to the
    /// candidate, which stops holding an older epoch.
    pub(super) fn take_certificate(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        certificate: Certificate,
        of: Option<&[WorkerId]>,
    ) {
        if !st
            .candidate
            .as_ref()
            .is_some_and(|c| c.certified(&certificate))
        {
            return;
        }
        let ours = of.is_some_and(|of| st.cand_voters == of);
        self.remember(mesh, st, certificate.clone(), ours);
        if let Some(c) = st.candidate_mut() {
            let out = c.observe_certified(&certificate);
            self.run(mesh, st, out);
        }
    }

    /// Keeps `certificate`, already checked, among those of recent epochs;
    /// one for an epoch that another certificate gave another holder
    /// convicts the voters that signed both. It certifies the set of this
    /// worker's candidate, which the certificate checks against, if `ours`:
    /// this worker held on it, or the holder named it.
    /// A quorum of another set may share a quorum with it, as a vote names
    /// no set, so a certificate that only checks against it certifies
    /// nothing of it (docs/protocol.md, voter set, rule 4).
    pub(super) fn remember(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        certificate: Certificate,
        ours: bool,
    ) {
        let voters = &st.cand_voters;
        if ours && !voters.is_empty() {
            self.desk.shown(voters);
            let mut certified = self.certified.lock().expect("certified lock");
            if certified.as_ref() != Some(voters) {
                *certified = Some(voters.clone());
                drop(certified);
                mesh.publish_meta();
            }
        }
        let instance = self.instance(mesh);
        let seen = st.known.entry(certificate.token).or_default();
        let proofs: Vec<Proof> = seen
            .iter()
            .flat_map(|c| Proof::between(&instance, c, &certificate))
            .collect();
        if seen.iter().all(|c| c.holder != certificate.holder) {
            seen.push(certificate);
        }
        while st.known.len() > KNOWN_EPOCHS {
            st.known.pop_first();
        }
        for proof in proofs {
            self.convict(mesh, st, proof);
        }
    }

    /// Takes in a proof against a voter: once valid and new, its answers no
    /// longer count, it is kept and sent to the hold's members, and the
    /// program hears of it.
    pub(super) fn convict(&self, mesh: &Arc<Mesh>, st: &mut RtState, proof: Proof) {
        // A proof across incarnations counts a vote in a certificate, which
        // this worker checks as any it is shown.
        let certified = |c: &Certificate| (st.candidate.as_ref()).is_some_and(|k| k.certified(c));
        if proof.instance != self.instance(mesh) || !proof.verify(Scheme::ED25519, certified) {
            return;
        }
        let key = proof.liar();
        if !st.evicted.insert(key) {
            return;
        }
        let liar = worker_of_key(&key);
        if let Some(c) = st.candidate_mut() {
            let out = c.evict(key);
            self.run(mesh, st, out);
        }
        let wire = proof_to_wire(&proof);
        if let Some(dir) = &self.evidence {
            let record = Evidence {
                hold: self.name.clone(),
                instance: proof.instance.as_bytes().to_vec(),
                proof: wire.clone(),
            };
            let file = dir.join(hex(&key));
            let bytes = wire::to_cbor(&record);
            drop(mesh.driver.block(move || file.write(&bytes)));
        }
        for w in self.scoped(mesh).members() {
            if *w != self.me {
                self.send(mesh, *w, HoldMessage::Proof(wire.clone()));
            }
        }
        let _ = self.events.send(HoldEvent::Evicted(liar));
        fault(
            mesh,
            format!(
                "hold {}: voter {liar} signed grants of epoch {} to two holders; its answers no longer count",
                self.name, proof.first.token.epoch
            ),
        );
    }

    /// Notes the end of attempts and wakes whoever waits.
    pub(super) fn after(&self, st: &mut RtState) {
        let (attempting, holding) = match st.candidate.as_ref() {
            Some(c) => (c.is_attempting(), c.holding().is_some()),
            None => (false, false),
        };
        if attempting && !st.attempting {
            st.refusals.clear();
        }
        if st.attempting && !attempting && !holding {
            st.failures += 1;
            st.last_failure = most_telling(&st.refusals);
        }
        st.attempting = attempting;
        self.changed.notify_waiters();
    }

    pub(super) fn event(&self, mesh: &Arc<Mesh>, st: &mut RtState, event: MachineEvent) {
        match event {
            MachineEvent::Acquired { token, certificate } => {
                st.held = Some(token);
                st.calls.granted(token);
                self.remember(mesh, st, certificate.clone(), true);
                let _ = self.events.send(HoldEvent::Held(token));
                let voters = st.cand_voters.clone();
                self.announce(mesh, token, Some((&certificate, &voters)));
            }
            MachineEvent::Confirmed { token } => {
                st.confirmed += 1;
                let _ = self.events.send(HoldEvent::Confirmed(token));
                // A confirm on a set that a move made brings a certificate
                // that no member has seen: it is told to all once, as an
                // acquisition is. Other confirms tell nobody.
                let fresh = Some(&st.cand_voters)
                    != self.certified.lock().expect("certified lock").as_ref();
                let certificate = st.candidate.as_ref().and_then(|c| c.certificate().cloned());
                if let Some(certificate) = certificate.filter(|_| fresh) {
                    self.remember(mesh, st, certificate.clone(), true);
                    let voters = st.cand_voters.clone();
                    self.announce(mesh, token, Some((&certificate, &voters)));
                }
            }
            MachineEvent::Unconfirmed { token } => {
                let _ = self.events.send(HoldEvent::Unconfirmed(token));
            }
            MachineEvent::Stopped { token, reason } => {
                self.lost(st, reason.into());
                self.announce(mesh, token, None);
            }
            MachineEvent::Released { .. } => st.let_go += 1,
            MachineEvent::HandedOver { certificate, .. } => {
                st.let_go += 1;
                st.handed += 1;
                self.remember(mesh, st, certificate, true);
            }
            MachineEvent::NotHandedOver { .. } => st.not_handed += 1,
            MachineEvent::Moving => st.frozen = true,
            MachineEvent::Refused { refusal, highest } => st.refusals.push((refusal, highest)),
        }
    }

    /// The epoch this worker held has ended.
    pub(super) fn lost(&self, st: &mut RtState, why: LostReason) {
        if let Some(token) = st.held.take() {
            st.ended = Some((token, why));
            st.calls.ended(why);
            let _ = self.events.send(HoldEvent::Lost(token, why));
        }
    }

    /// Tells every other member in scope that this worker holds the hold
    /// under `token`, by `certificate` of `voters`, or, without one, that it
    /// stopped. One that comes later, or whose link was down, is told when
    /// it is [back](Self::back).
    fn announce(&self, mesh: &Arc<Mesh>, token: Token, shown: Option<(&Certificate, &[WorkerId])>) {
        for w in self.scoped(mesh).members() {
            if *w != self.me {
                self.tell_holder(mesh, *w, token, shown);
            }
        }
    }

    /// Tells `worker` what [`announce`](Self::announce) tells all.
    pub(super) fn tell_holder(
        &self,
        mesh: &Arc<Mesh>,
        worker: WorkerId,
        token: Token,
        shown: Option<(&Certificate, &[WorkerId])>,
    ) {
        let message = HoldMessage::Holder {
            token: token_to_wire(token),
            holding: shown.is_some(),
            certificate: shown.map(|(c, _)| certificate_to_wire(c)),
            voters: shown.map(|(_, v)| v.to_vec()),
        };
        self.send(mesh, worker, message);
    }
}
