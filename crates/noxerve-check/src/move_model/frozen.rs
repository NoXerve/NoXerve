//! A candidate's worker that a voter told of a move under way completes
//! it, as the runtime's does (`noxerve-runtime`, module `hold`,
//! `move_round` and `after_move`): told [`HoldEvent::Moving`], it starts a
//! mover of its own at its next round, from its set, with the moves it
//! knows, under a ballot above every one it saw. The mover completes a
//! move that a voter sealed, and a voter already on another set answers
//! its freeze with the moves that took it there, so the worker learns them
//! even when the moves that another mover sent it were lost. A mover
//! refused or given up waits its rank's rounds and moves again. A worker
//! that starts again moves from nothing, as the runtime's counts its
//! ballots anew.
//!
//! A simplification: the runtime's worker moves to the set that placement
//! over its universe gives (`grown`), and only to a larger one than its
//! own; the model's moves to the first mover's set, on the same terms. The
//! two differ where placement gives a worker another set than the first
//! mover's, as while its universe is behind; a move under way is completed
//! whatever set its mover names, as the voters' promises carry its seal.

use super::*;

/// The rounds a worker waits per rank before it moves again.
const MOVE_STEP: u64 = 2;

/// The move of a candidate's own worker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct OwnMove {
    pub(super) mover: Option<Mover>,
    /// A voter said that it promised a move: the worker moves.
    frozen: bool,
    /// Rounds to wait before it moves again.
    wait: u64,
    /// The largest ballot it used or was refused by.
    seen: Ballot,
}

impl MoveModel {
    /// Candidate `c` heard that a voter of its set promised a move.
    pub(super) fn heard_moving(w: &mut World, c: usize) {
        w.candidates[c].own.frozen = true;
    }

    /// The round of candidate `c`'s own move: one under way ticks, and
    /// else, once its wait is over, it starts one if it heard of a move.
    pub(super) fn own_move_round(&self, w: &mut World, c: usize) {
        let id = self.candidates[c];
        let node = &mut w.candidates[c];
        if let Some(mover) = node.own.mover.as_mut() {
            let out = mover.tick();
            return self.own_outputs(w, c, out);
        }
        if node.own.wait > 0 {
            node.own.wait -= 1;
            return;
        }
        let voters = node.candidate.config().voters().to_vec();
        let first = self.movers.first().map(|(_, to)| to.clone());
        let Some(to) = first.filter(|to| node.own.frozen && to.len() > voters.len()) else {
            return;
        };
        node.own.frozen = false;
        let ballot = Ballot::above(node.own.seen, id);
        node.own.seen = ballot;
        let (mover, out) = Mover::start(
            self.config().instance().clone(),
            Self::config_on(&voters).faults(),
            MODEL,
            ballot,
            voters,
            to,
            node.candidate.moves().to_vec(),
            RESEND,
            ATTEMPT,
        );
        node.own.mover = Some(mover);
        self.own_outputs(w, c, out);
    }

    /// A voter's answer to candidate `c`'s own mover. Returns whether it
    /// had one.
    pub(super) fn own_move_reply(
        &self,
        w: &mut World,
        (c, from): (usize, WorkerId),
        reply: MoveReply,
        life: u64,
        recorded: &Recorded,
    ) -> bool {
        if w.candidates[c].own.mover.is_none() {
            return false;
        }
        if let MoveReply::Refused { promised } = &reply {
            let own = &mut w.candidates[c].own;
            own.seen = own.seen.max(*promised);
        }
        if reply == MoveReply::Installed {
            self.installed(w, c, from);
        }
        let Some(mover) = w.candidates[c].own.mover.as_mut() else {
            return true;
        };
        mover.lifetime_of(from, life, recorded);
        let out = mover.handle(from, reply);
        self.own_outputs(w, c, out);
        true
    }

    /// Carries out what candidate `c`'s own mover asked for, and what its
    /// end says.
    fn own_outputs(&self, w: &mut World, c: usize, out: Vec<(WorkerId, MoveRequest)>) {
        let id = self.candidates[c];
        for (to, r) in out {
            w.net.insert(Envelope {
                from: id,
                to,
                msg: Msg::Move(r),
            });
        }
        let own = &mut w.candidates[c].own;
        let Some(outcome) = own.mover.as_ref().and_then(Mover::outcome) else {
            return;
        };
        own.mover = None;
        let rank = u64::try_from(c).expect("few candidates");
        match outcome {
            MoveOutcome::Moved { chain } => self.follow(w, c, id, chain),
            // A move not made may leave voters frozen, which nothing else
            // ends: the worker moves again after its wait.
            MoveOutcome::Refused { .. } | MoveOutcome::GaveUp => {
                own.wait = 1 + rank * MOVE_STEP;
                own.frozen = true;
            }
        }
    }
}
