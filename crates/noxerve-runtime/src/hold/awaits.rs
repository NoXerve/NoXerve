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
//! carries none, round after round, until one answers.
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
use super::{HoldRt, RECOVERY_RESEND, RtState, ids_text, parse_ids};
use crate::mesh::Mesh;
use crate::wire;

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

    /// One round of a worker whose voter or candidate awaits moves: it asks
    /// for them, or installs on its voter those it has.
    pub(super) fn awaits_round(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        let voter = || self.desk.awaits().filter(|_| !self.desk.is_lost());
        let Some((set, from)) = st.awaits.clone().or_else(voter) else {
            st.ask_in = 0;
            return;
        };
        if st.ask_in > 0 {
            st.ask_in -= 1;
            return;
        }
        st.ask_in = RECOVERY_RESEND;
        if st.moves.iter().any(|m| m.to == set) {
            let chain = st.moves.clone();
            self.vote_move(mesh, self.me, MoveRequest::Install { chain });
            return;
        }
        let mut of: BTreeSet<WorkerId> = set.iter().chain(&from).copied().collect();
        of.extend(mesh.pins(|p| p.hold_namers(&self.name, &set)));
        let advertised = self.advertised(mesh).into_iter();
        of.extend(advertised.filter(|(_, s)| s.0 == set).map(|(w, _)| w));
        for to in of.into_iter().filter(|&w| w != self.me) {
            let chain = Vec::new();
            self.send_move(mesh, to, MoveRequest::Install { chain });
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
