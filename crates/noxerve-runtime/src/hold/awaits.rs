//! A voter set that a move made is never known without its moves.
//!
//! Workers name a hold's set to each other by its members alone: as one
//! catches up, in membership metadata, in a message between candidates. For
//! a first set that is all there is to know. A set that a move made says
//! nothing by itself of the epochs granted before the move, which its
//! voters vote above and which may be held still, and a certificate that
//! its voters sign shows nothing to a sink without the moves. So every name
//! says which set this one grew from, and a worker that knows no more
//! **awaits** the moves: its voter votes on nothing
//! ([`Desk::learn`](super::desk::Desk::learn)), and its candidate asks for
//! nothing. It asks the voters of the set, those of the set before it and
//! the workers that named it for the moves they know, with an install that
//! carries none. It asks each once, and again only once the link to it
//! closed, or, if no way took the ask, once it is back. A voter keeps the
//! ask, one for each asker, and answers it once it is pinned and again as
//! what it is pinned to changes: pinned to no set, or awaiting the moves
//! itself, it answers nothing yet, as an answer without moves would say
//! that it is pinned to a first set. It drops the ask once a link to the
//! asker closes or membership declares the asker dead or gone, and the
//! asker asks again then if it still awaits.
//!
//! The move may never have been completed: a mover that stopped halfway
//! installed it on some voters only, and those may be down. Then a voter of
//! the set before answers that it knows no moves, or fewer. A candidate goes
//! on with that set: the voters refuse it there, since they promised the
//! move, and it completes the move as any other contender does.

use std::collections::BTreeSet;
use std::sync::Arc;

use noxerve_placement::WorkerId;
use noxerve_replication::hold::{MoveCertificate, MoveRequest};
use noxerve_replication::sets::precedes;

use super::desk::NamedSet;
use super::refusals::Dropped;
use super::{HoldMessage, HoldRt, RtState, ids_text, move_request_to_wire, parse_ids};
use crate::mesh::Mesh;
use crate::wire;

/// The asks for the moves to the set a worker awaits.
#[derive(Debug, Default)]
pub(super) struct Asks {
    /// The set they are for.
    set: Vec<WorkerId>,
    /// The workers asked whose link to this worker has not closed since.
    sent: BTreeSet<WorkerId>,
    /// Those that no way took the ask to: asked again once back.
    unreached: BTreeSet<WorkerId>,
}

/// What a worker advertises of the set its voter is pinned to: its members,
/// and those of the set it grew from.
pub(super) fn set_text((set, from): &NamedSet) -> String {
    match from.is_empty() {
        true => ids_text(set),
        false => format!("{} < {}", ids_text(set), ids_text(from)),
    }
}

/// A set that a worker advertises; `None` if the text is not one.
pub(super) fn parse_set(text: &str) -> Option<NamedSet> {
    match text.split_once('<') {
        None => Some((parse_ids(text)?, Vec::new())),
        Some((set, from)) => Some((parse_ids(set)?, parse_ids(from)?)),
    }
}

impl HoldRt {
    /// The sets that other workers in scope advertise, by worker.
    pub(super) fn advertised(&self, mesh: &Mesh) -> Vec<(WorkerId, NamedSet)> {
        let key = format!("{}{}", wire::META_HOLD, self.name);
        let ranked = self.ranked(mesh);
        mesh.peer_meta_of(&key)
            .into_iter()
            .filter(|(w, _)| ranked.view.contains(*w))
            .filter_map(|(w, text)| Some((w, parse_set(&text)?)))
            .collect()
    }

    /// Takes in that others said the hold is on `set`, which grew from
    /// `from` (empty for a first set), if this worker knows no set but one
    /// of its own choice: it uses a first set, and awaits the moves to one
    /// that a move made.
    pub(super) fn learn_name(&self, st: &mut RtState, set: Vec<WorkerId>, from: Vec<WorkerId>) {
        if st.voters.is_some() && !st.chosen {
            return;
        }
        if !from.is_empty() {
            let older = |(known, _): &NamedSet| precedes(known, &set);
            if st.awaits.as_ref().is_none_or(older) {
                st.awaits = Some((set, from));
            }
        } else if st.awaits.is_none() {
            st.voters = Some(set);
            st.chosen = false;
        }
    }

    /// The set whose moves this worker's candidate awaits.
    #[cfg(test)]
    pub(crate) fn awaited_set(&self) -> Option<Vec<WorkerId>> {
        self.lock().awaits.clone().map(|(set, _)| set)
    }

    /// A worker whose voter or candidate awaits moves asks for them those
    /// it has not asked yet, which the workers that name the set add to, or
    /// installs on its voter those it has. It runs each round, and asks
    /// nobody again: that is for a link that closed
    /// ([`asks_closed`](Self::asks_closed)) or a worker back
    /// ([`asks_back`](Self::asks_back)).
    pub(super) fn ask_for_moves(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        let voter = || self.desk.awaits().filter(|_| !self.desk.is_lost());
        let Some((set, from)) = st.awaits.clone().or_else(voter) else {
            st.asks = Asks::default();
            return;
        };
        if st.asks.set != set {
            st.asks = Asks {
                set: set.clone(),
                ..Asks::default()
            };
        }
        if st.moves.iter().any(|m| m.to == set) {
            if st.asks.sent.insert(self.me) {
                let chain = st.moves.clone();
                self.vote_move(mesh, self.me, MoveRequest::Install { chain });
            }
            return;
        }
        let mut of: BTreeSet<WorkerId> = set.iter().chain(&from).copied().collect();
        of.extend(mesh.pins(|p| p.hold_namers(&self.name, &set)));
        let advertised = self.advertised(mesh).into_iter();
        of.extend(advertised.filter(|(_, s)| s.0 == set).map(|(w, _)| w));
        let asks = &mut st.asks;
        let new: Vec<WorkerId> = (of.into_iter())
            .filter(|&w| w != self.me && !asks.unreached.contains(&w) && asks.sent.insert(w))
            .collect();
        for to in new {
            self.ask_moves(mesh, to, set.clone());
        }
    }

    /// Asks `to` for the moves it knows. If no way takes the ask, `to` is
    /// asked again once it is back.
    fn ask_moves(&self, mesh: &Arc<Mesh>, to: WorkerId, set: Vec<WorkerId>) {
        let rt = self.this.clone();
        let failed = move || {
            if let Some(rt) = rt.upgrade() {
                let mut st = rt.lock();
                if st.asks.set == set && st.asks.sent.remove(&to) {
                    st.asks.unreached.insert(to);
                }
            }
        };
        let request = MoveRequest::Install { chain: Vec::new() };
        let message = HoldMessage::Move(move_request_to_wire(&request));
        self.send_or(mesh, to, message, Some(Box::new(failed)));
    }

    /// The link to `worker` closed: an ask for moves it carried is asked
    /// again.
    pub(super) fn asks_closed(&self, mesh: &Arc<Mesh>, st: &mut RtState, worker: WorkerId) {
        if st.asks.sent.remove(&worker) {
            self.ask_for_moves(mesh, st);
        }
    }

    /// There may be a way to `worker` again: an ask for moves that no way
    /// took is asked again.
    pub(super) fn asks_back(&self, mesh: &Arc<Mesh>, st: &mut RtState, worker: WorkerId) {
        if st.asks.unreached.remove(&worker) {
            self.ask_for_moves(mesh, st);
        }
    }

    /// `from` answered what moves it knows to a worker that asked for them.
    pub(super) fn told(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        chain: Vec<MoveCertificate>,
    ) {
        if !chain.is_empty() {
            self.take_moves(mesh, st, chain);
            return;
        }
        // Its voter is pinned to a first set. If that is the set before the
        // one awaited, the move was not completed everywhere: the candidate
        // goes on from there.
        if st.awaits.as_ref().is_some_and(|(_, b)| b.contains(&from)) {
            st.voters = st.awaits.take().map(|(_, before)| before);
            st.chosen = false;
        }
    }

    /// The voter of `from`, asked about another set than its own, named the
    /// moves to its own: this worker follows them, or, if it knows more of
    /// them, installs that voter. If this worker's voter is pinned to a
    /// first set that the moves do not start from, the voter of `from`
    /// never pins it (docs/protocol.md, voter set, rule 7).
    pub(super) fn named_moves(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        chain: Vec<MoveCertificate>,
    ) {
        let end = chain.last().map(|m| &m.to);
        if end.is_some_and(|set| st.moves.iter().any(|m| m.from == *set)) {
            // Behind, it put aside what the candidate asked of it, if
            // anything: that is asked again once it is installed (see the
            // module `installs`).
            if let Some(c) = st.candidate_mut() {
                let out = c.abstains(from);
                self.run(mesh, st, out);
            }
            self.install_behind(mesh, st, from);
            return;
        }
        // Pinned to a first set the moves do not start from, this worker's
        // voter counts that one as refusing it for good (rule 7).
        let first = self
            .desk
            .pinned_moves()
            .filter(|(_, moves)| moves.is_empty());
        let elsewhere = first.map(|(pinned, _)| pinned).filter(|pinned| {
            let through = chain.iter().any(|m| m.from == *pinned || m.to == *pinned);
            !through && st.voters.as_ref() == Some(pinned)
        });
        let (Some(pinned), Some(end)) = (elsewhere, end) else {
            return self.take_moves(mesh, st, chain);
        };
        let end = end.clone();
        self.refusal(mesh, st, from, &end, &pinned);
        if let Some(pinned) = self.refused_by_most(st, from, pinned.clone(), &pinned) {
            self.drop_pin(mesh, st, pinned, from, Dropped::Moves(chain));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_is_advertised_with_the_one_it_grew_from() {
        let first = (vec![1, 2, 3], Vec::new());
        let grown = (vec![1, 2, 3], vec![2]);
        assert_eq!(set_text(&first), "1 2 3");
        assert_eq!(set_text(&grown), "1 2 3 < 2");
        for set in [first, grown] {
            assert_eq!(parse_set(&set_text(&set)), Some(set));
        }
        assert_eq!(parse_set("1 2 <"), None);
        assert_eq!(parse_set(""), None);
    }
}
