//! How the waits model's messages go: what candidates send, what voters
//! answer of waiting pre-votes, and what each message does where it comes.

use super::*;

impl WaitsModel {
    /// Sends what candidate `c` asked for.
    pub(super) fn outputs(&self, w: &mut World, c: usize, out: Vec<Output>) {
        let from = CANDIDATES[c];
        let mut queue: VecDeque<Output> = out.into();
        while let Some(o) = queue.pop_front() {
            // A member that tells a better-ranked one that it is back
            // knows that one will not hand it the hold: it releases the
            // epoch it kept at once, as the runtime does, past the voters
            // where it made way.
            if let Output::Peer(to, PeerMessage::Back { .. }) = &o
                && (Self::index(*to))
                    .is_some_and(|i| w.candidates[i].rank() < w.candidates[c].rank())
            {
                let made_way = !w.candidates[c].made_way_at().is_empty();
                let kept = w.candidates[c].release_kept();
                w.released_past_way |= made_way && !kept.is_empty();
                queue.extend(kept);
            }
            let by = &mut w.by[c];
            let (to, msg) = match o {
                Output::Request(to, r) => {
                    by.request(&r);
                    if let HoldRequest::PreVote {
                        round, probe: true, ..
                    } = r
                    {
                        w.probed.insert((from, round));
                    }
                    if let HoldRequest::PreVote { round, .. } = r
                        && let Some(v) = VOTERS.iter().position(|&v| v == to)
                        && w.voters[v]
                            .withdrawn(from)
                            .is_some_and(|gone| gone >= round)
                    {
                        w.late_pre_vote = true;
                    }
                    (to, Msg::Request(r))
                }
                Output::Peer(to, m) => {
                    by.peers = by.peers.saturating_add(1);
                    (to, Msg::Peer(m))
                }
                Output::Withdraw(to, round) => {
                    by.withdraws = by.withdraws.saturating_add(1);
                    (to, Msg::Withdraw(round))
                }
                Output::Event(_) => continue,
            };
            send(w, from, to, msg);
        }
    }

    /// Sends what voter `v` answers waiting pre-votes now.
    pub(super) fn due(&self, w: &mut World, v: usize) {
        let id = VOTERS[v];
        while let Some((to, reply)) = w.voters[v].due() {
            if let Some(c) = Self::index(to) {
                w.second[c] = w.second[c].saturating_add(1);
            }
            say(w, id, to, &reply);
            let signed = SignedReply::sign(reply, to, &Instance::default(), 0, 0, &ModelKey(id));
            send(w, id, to, Msg::Reply(signed, 0, Vec::new()));
        }
    }

    pub(super) fn deliver(&self, w: &mut World, e: Envelope) {
        let Envelope { from, to, msg } = e;
        match msg {
            Msg::Request(request) => {
                let Some(c) = Self::index(from) else { return };
                let v = VOTERS.iter().position(|&v| v == to);
                let Some(v) = v.filter(|_| self.reaches(from, to)) else {
                    let out = w.candidates[c].unreachable(to, request.round());
                    self.outputs(w, c, out);
                    return;
                };
                // Kept only when older pre-votes may come late, as each
                // record makes states apart that are alike otherwise.
                if self.lates > 0
                    && let HoldRequest::PreVote {
                        round,
                        probe: false,
                        ..
                    } = request
                {
                    let newest = w.newest.get(&(from, to)).map(HoldRequest::round);
                    if newest.is_none_or(|n| n < round) {
                        let before = w.newest.insert((from, to), request.clone());
                        if let Some(before) = before {
                            w.older.insert((from, to), before);
                        }
                    }
                }
                if self.reopens > 0 {
                    w.reached.insert((from, to), request.round());
                }
                let link = u64::from(w.link.get(&(from, to)).copied().unwrap_or_default());
                let voter = &mut w.voters[v];
                voter.lifetime(from, 1);
                // The voter sees a path from a member exactly where one
                // reaches it: the model's links never change.
                let reply = voter.handle_on(from, link, &request, false, |m| self.reaches(m, to));
                say(w, to, from, &reply);
                let signed =
                    SignedReply::sign(reply, from, &Instance::default(), 0, 0, &ModelKey(to));
                send(w, to, from, Msg::Reply(signed, 0, Vec::new()));
                self.due(w, v);
            }
            Msg::Withdraw(round) => {
                let Some(v) = VOTERS.iter().position(|&v| v == to) else {
                    return;
                };
                if self.reaches(from, to) {
                    w.voters[v].withdraw(from, round);
                    self.due(w, v);
                }
            }
            Msg::Reply(reply, ..) => {
                let Some(c) = Self::index(to) else { return };
                if let Some(heard) = w.heard.get_mut(&(to, from)) {
                    *heard = Some(match reply.reply {
                        HoldReply::PreVote {
                            refusal: Some(Refusal::Held { holder }),
                            ..
                        }
                        | HoldReply::Refused {
                            refusal: Refusal::Held { holder },
                            ..
                        } => Some(holder),
                        _ => None,
                    });
                }
                let out = w.candidates[c].handle(from, reply);
                self.outputs(w, c, out);
            }
            Msg::Peer(m) => {
                // The dead holder takes nothing, and a member that no way
                // reaches hears nothing; the sender of a claim hears that
                // no way took it.
                let reached = Self::index(to).filter(|_| self.reaches(from, to));
                let Some(c) = reached else {
                    if let (PeerMessage::Back { claims: true, .. }, Some(s)) =
                        (&m, Self::index(from))
                    {
                        let out = w.candidates[s].back_lost(to);
                        self.outputs(w, s, out);
                    }
                    return;
                };
                if let PeerMessage::Unreleased { voter, .. } = &m {
                    w.heard.insert((to, *voter), None);
                }
                let waited = w.candidates[c].is_attempting();
                let out = w.candidates[c].handle_peer(from, m);
                let releases = (out.iter())
                    .any(|o| matches!(o, Output::Request(_, HoldRequest::Release { .. })));
                if waited && releases {
                    let claimer = Self::index(from).expect("a candidate");
                    w.made_way |= 1 << (3 * c + claimer);
                }
                self.outputs(w, c, out);
            }
            Msg::Effect(_) | Msg::Recover | Msg::Recovery(_) => {}
        }
    }
}

/// Takes in what voter `voter` says to `candidate`: of a pre-vote, its
/// round and its refusal.
/// Records `reply` as the last word of `voter` to `candidate`, unless it
/// answers a pre-vote other than the one the voter keeps for it: a probe,
/// or a late or a refused pre-vote, says nothing of the one that waits
/// there.
pub(super) fn say(w: &mut World, voter: WorkerId, candidate: WorkerId, reply: &HoldReply) {
    if let &HoldReply::PreVote { round, refusal, .. } = reply {
        let kept = (VOTERS.iter().position(|&v| v == voter))
            .and_then(|i| w.voters[i].kept_round(candidate));
        if kept.is_some_and(|k| k != round) {
            return;
        }
        w.said.insert((voter, candidate), (round, refusal));
    }
}

/// Whether `refusal`, of a pre-vote of `candidate`, makes it wait: `held`
/// naming another member, or `named`.
pub fn makes_wait(candidate: WorkerId, refusal: Option<Refusal>) -> bool {
    matches!(refusal, Some(Refusal::Held { holder }) if holder != candidate)
        || matches!(refusal, Some(Refusal::Named { .. }))
}

/// Sends `msg` from `from` to `to`, after what that link carries already.
pub(super) fn send(w: &mut World, from: WorkerId, to: WorkerId, msg: Msg) {
    w.sent += 1;
    w.links.entry((from, to)).or_default().push_back(msg);
}
