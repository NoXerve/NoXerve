//! Voter-set rule 7 (docs/protocol.md, section 9.5): the answers that
//! refuse a first set for good, counted by the worker that asked it. A
//! voter pinned to another first set, one pinned by moves that neither
//! start from the set nor pass through it, and one not pinned whose
//! placement over workers that only grow, the universe or those seen on
//! its node, does not give the set: none ever pins it. Once more than half of the voters of this worker's own
//! first pin refused it so, the voter drops it; once too few are left to
//! grant the set it asks, the program is told, or the worker places again.

use std::collections::BTreeSet;
use std::sync::Arc;

use noxerve_placement::WorkerId;

use super::{HoldRt, MoveCertificate, RtState, fault};
use crate::machines::pins::Input;
use crate::mesh::Mesh;

/// What a voter that dropped its first pin uses next: the set a voter
/// named, the moves to a set that one was pinned to, or, if one named
/// none, the set it places.
pub(super) enum Dropped {
    Set(Vec<WorkerId>),
    Moves(Vec<MoveCertificate>),
    Nothing,
}

impl HoldRt {
    /// Counts voter `from`'s answer to this worker's request for `asked`,
    /// a first set, that names `set` instead, empty if it is not pinned
    /// and placement does not give `asked`: each never grants `asked`.
    /// Once too few of its voters are left to grant it: this worker's own
    /// voter, if pinned to it, drops it on the same answers; if it refused
    /// it, or this worker is no voter of it and places it again, the
    /// program hears that this worker cannot get the hold
    /// ([`super::HoldError::FirstSets`]), unless it knows a first set in
    /// use, which it asks then (rule 3). Else the set is one a voter named,
    /// or one placed over a universe that has grown since: it places again.
    pub(super) fn refusal(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        set: &[WorkerId],
        asked: &[WorkerId],
    ) {
        // Only answers while `asked` is the set this worker uses count. An
        // answer to an earlier request of its candidate for the same set
        // counts too, as one that refuses a set for good never grants it.
        let first = st.moves.is_empty() && st.voters.as_deref() == Some(asked);
        if !first || !asked.contains(&from) || set == asked {
            return;
        }
        let (refusers, instead) = st.refusing.entry(asked.to_vec()).or_default();
        refusers.insert(from);
        if !set.is_empty() {
            *instead = Some(set.to_vec());
        }
        if !st.dead(asked) {
            return;
        }
        // This worker's voter pinned to it drops it on the same answers,
        // and then refuses it (rule 7): the candidate takes a set by rule 3,
        // also on answers that come while the drop is stored.
        let dropping = st.dropping.as_deref() == Some(asked);
        if dropping || self.desk.pinned().as_deref() == Some(asked) {
            return;
        }
        // A set a voter named is dead, and this worker's voter is free:
        // it places again if that gives another set (rule 3). One that is
        // no voter of the set, and places it again, is told: its voter
        // never refuses it, and the same answers prove it dead. It places
        // over every set the refusers placed, which it learned with their
        // answers, so another set would have shown.
        let again = self.placed(mesh, &[]);
        let outside = !asked.contains(&self.me) && again.as_deref() == Some(asked);
        if !self.desk.refuses(asked) && !outside {
            if again.is_some_and(|set| set != asked) {
                st.place_again();
                self.wake.notify_one();
            }
            return;
        }
        self.tell_dead(mesh, st, asked, outside);
    }

    /// The first set `asked` is dead to this worker (rule 7). A first set
    /// in use that it knows it asks instead (rule 3). It is told it cannot
    /// get the hold only if it knows none, and only once it has heard again
    /// each worker of the hold's scope in its view, after a loss of state
    /// or its voter's drop, as one of those may name the set in use; until
    /// then it waits, and [`dead_heard`](Self::dead_heard) judges again.
    pub(super) fn tell_dead(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        asked: &[WorkerId],
        outside: bool,
    ) {
        self.look_in_use(mesh, st);
        if st.voters.as_deref() != Some(asked) {
            self.go_on(mesh, st);
            return;
        }
        if self.unheard(mesh) {
            return;
        }
        let instead = st
            .refusing
            .get(asked)
            .and_then(|(_, instead)| instead.clone());
        let advertised = self.advertised(mesh).into_iter().map(|(_, (s, _))| s);
        let held = advertised.into_iter().find(|s| s != asked);
        st.first_sets = Some((asked.to_vec(), held.or(instead).unwrap_or_default()));
        st.dead_placed = outside && !self.desk.refuses(asked);
        self.changed.notify_waiters();
    }

    /// Judges again, as each change wakes the hold, a set dead to this
    /// worker that it was not told of while it heard the others again. That
    /// is the set it asks, which too many refused, and its own voter refused
    /// too, or which it is no voter of and places again
    /// ([`Self::tell_dead`]).
    pub(super) fn dead_heard(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        let Some(asked) = st.voters.clone() else {
            return;
        };
        let first = st.moves.is_empty() && st.cand_voters == asked;
        if !first || st.first_sets.is_some() || !st.dead(&asked) || self.unheard(mesh) {
            return;
        }
        let placed = || self.placed(mesh, &[]).as_ref() == Some(&asked);
        let outside = !asked.contains(&self.me) && placed();
        if self.desk.refuses(&asked) || outside {
            self.tell_dead(mesh, st, &asked, outside);
        }
    }

    /// Counts voter `from`'s answer to a request for `asked`, that it is
    /// pinned to another first set, against `pinned`, this worker's voter's
    /// pin: `pinned` once more than half of its voters answered so to a
    /// request for it, if it is a first set. Each of them stored that it
    /// never pins it.
    pub(super) fn refused_by_most(
        &self,
        st: &mut RtState,
        from: WorkerId,
        pinned: Vec<WorkerId>,
        asked: &[WorkerId],
    ) -> Option<Vec<WorkerId>> {
        let first = self
            .desk
            .pinned_moves()
            .is_some_and(|(_, moves)| moves.is_empty());
        if !first || !pinned.contains(&from) || asked != pinned.as_slice() {
            return None;
        }
        if st.elsewhere.0 != pinned {
            st.elsewhere = (pinned.clone(), BTreeSet::new());
        }
        st.elsewhere.1.insert(from);
        (st.elsewhere.1.len() > pinned.len() / 2).then_some(pinned)
    }

    /// Drops the voter's first pin `pinned`, in a task, since the voter
    /// stores first. Its worker hears every worker again for the hold
    /// before, so the voter, not pinned, grants no first set until each of
    /// the hold's scope in its view answered; then its candidate uses what
    /// voter `from` named, as one whose voter is not pinned does
    /// (docs/protocol.md, voter set, rule 7).
    pub(super) fn drop_pin(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        pinned: Vec<WorkerId>,
        from: WorkerId,
        then: Dropped,
    ) {
        let Some(rt) = self.this.upgrade() else {
            return;
        };
        st.dropping = Some(pinned.clone());
        let mesh = mesh.clone();
        mesh.driver.clone().spawn(async move {
            // Its worker hears every worker again for the hold before the
            // pin goes, so its voter, once not pinned, grants no first set
            // until each of the scope in its view answered (rule 7).
            mesh.step_pins(Input::Hear(rt.object()));
            let dropped = rt.desk.drop_pin(&mesh.driver, &pinned).await;
            let ended = || rt.lock().dropping = None;
            match dropped {
                Ok(true) => {}
                Ok(false) => return ended(),
                Err(e) => {
                    ended();
                    let what = format!("hold {}: cannot store the voter's state: {e}", rt.name);
                    return fault(&mesh, what);
                }
            }
            mesh.publish_meta();
            let mut st = rt.lock();
            st.dropping = None;
            // The candidate lets the dropped set go, whatever it takes next
            // (rule 3): asked again, it would be told the set is dead.
            if st.voters.as_ref() == Some(&pinned) {
                st.place_again();
            }
            // The refusals counted in this call stay: each is for good.
            st.elsewhere = Default::default();
            st.first_sets = None;
            st.dead_placed = false;
            match then {
                _ if st.stopped => {}
                Dropped::Set(set) => rt.adopt(&mesh, &mut st, from, set, &[]),
                Dropped::Moves(chain) => rt.take_moves(&mesh, &mut st, chain),
                Dropped::Nothing => {
                    st.place_again();
                    rt.wake.notify_one();
                }
            }
        });
    }

    /// Voter `from` said that it is pinned to `set`, a first set, or to
    /// none: use it, unless this worker's own voter is pinned to another
    /// one, or refused it for good. A candidate that goes on with another
    /// set goes on without that voter's vote, if the answer was to the set
    /// it asks: an answer counts only for what it answers, and one to a
    /// set the candidate asked before, that came late, says nothing of the
    /// vote that voter gives the set it asks now.
    pub(super) fn adopt(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        set: Vec<WorkerId>,
        asked: &[WorkerId],
    ) {
        self.take_named(mesh, st, from, set.clone(), asked);
        if st.cand_voters != set
            && st.cand_voters == asked
            && let Some(c) = st.candidate_mut()
        {
            let out = c.abstains(from);
            self.run(mesh, st, out);
        }
    }

    /// What [`adopt`](Self::adopt) makes of the set `from` named.
    fn take_named(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        set: Vec<WorkerId>,
        asked: &[WorkerId],
    ) {
        st.firsts.named(from, &set);
        self.refusal(mesh, st, from, &set, asked);
        if st.voters.as_ref() == Some(&set) {
            return;
        }
        // A voter not pinned, whose placement over workers that only grow
        // does not give the set, never pins it (rule 7).
        if set.is_empty()
            && st.moves.is_empty()
            && let Some(pinned) = self.desk.pinned()
            && let Some(pinned) = self.refused_by_most(st, from, pinned, asked)
        {
            return self.drop_pin(mesh, st, pinned, from, Dropped::Nothing);
        }
        // A voter of this worker's set that missed the moves into it, still
        // pinned to a set they moved on from, or not pinned: it is
        // installed now, and then asked again (see the module `installs`).
        let behind = st.moves.iter().any(|m| m.from == set)
            || (set.is_empty() && st.voters.as_ref().is_some_and(|v| v.contains(&from)));
        if behind {
            if !st.moves.is_empty() {
                self.install_behind(mesh, st, from);
            }
            return;
        }
        if set.is_empty() {
            return;
        }
        if st.awaits.is_some() {
            return;
        }
        if let Some(pinned) = self.desk.pinned().filter(|pinned| *pinned != set) {
            match self.refused_by_most(st, from, pinned.clone(), asked) {
                Some(pinned) => self.drop_pin(mesh, st, pinned, from, Dropped::Set(set)),
                None => self.conflict(mesh, st, &set),
            }
            return;
        }
        // A set its own voter refused for good, or that this call found
        // dead, is not taken again (rule 7).
        if self.desk.refuses(&set) || st.dead(&set) {
            return;
        }
        st.voters = Some(set);
        st.chosen = false;
        self.go_on(mesh, st);
    }

    /// A candidate under way with a set no longer used gives its round up;
    /// a new one with the set used now goes on from it, and asks at once if
    /// the old one was asking: no round of its own starts an attempt that
    /// the member made once. That is what [`refresh`](Self::refresh) does
    /// with a candidate whose set is no longer the one used: the new one
    /// continues from the old one before it can start a round, so no round
    /// it starts reuses the id of one the voters saw.
    pub(super) fn go_on(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        self.refresh(mesh, st);
    }

    /// A worker outside a dead first set was told of it because its own
    /// placement gave that set (rule 7). Once its universe grew, it places
    /// again, whether it contends or not: if that gives another set, the
    /// dead one is not the set it asks any more, and it says so no more;
    /// the calls that wait see it at once.
    pub(super) fn place_dead_again(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        if !st.dead_placed || !st.rechoose || st.firsts.two.is_some() {
            return;
        }
        let Some((dead, _)) = st.first_sets.clone() else {
            return;
        };
        if !mesh.pins(crate::machines::pins::Pins::is_settled) {
            return;
        }
        if self.placed(mesh, &[]).is_some_and(|set| set != dead) {
            st.first_sets = None;
            st.dead_placed = false;
            self.changed.notify_waiters();
        }
    }
}
