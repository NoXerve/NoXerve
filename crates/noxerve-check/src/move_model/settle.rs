//! Progress: what a state comes to once nothing fails any more.

use super::*;

/// Rounds in which a run without faults has to settle.
const SETTLES: u64 = 120;

impl MoveModel {
    /// Runs on from `w` with no more faults: voters that are down start
    /// again, those that join catch up, and a candidate that is told of a
    /// move under way runs a mover to complete it, as its worker does,
    /// again after each that ended unmade.
    /// Candidate `wants` alone wants the hold from now on. Returns whether
    /// it gets it, with a certificate that the sink takes; the state at the
    /// end says more.
    pub fn settles(&self, w: &World, wants: WorkerId) -> (bool, World) {
        let mut w = w.clone();
        for v in 0..self.voters.len() {
            if let Voter::Down(d, m, set) = &w.voters[v] {
                let voter = HoldVoter::from_durable(d.clone()).with_moving(m.clone());
                w.voters[v] = Voter::Up(voter, set.clone());
                self.came_back(&mut w, v);
            }
            if w.newcomers.contains(&self.voters[v]) {
                self.catch_up(&mut w, v);
            }
        }
        w.asleep.clear();
        let Some(c) = self.candidate_index(wants) else {
            return (false, w);
        };
        for (i, node) in w.candidates.iter_mut().enumerate() {
            node.candidate.set_wish(match i == c {
                true => Wish::Hold,
                false => Wish::Nothing,
            });
        }
        // As the runtime's worker keeps it: a voter said it promised a
        // move, or its own move ended unmade, and no move was made since.
        let first = &w.movers[0];
        let unmade = !first.seen.is_none() && first.mover.is_none();
        let mut frozen = w.refused_moving || unmade;
        for _ in 0..SETTLES {
            self.new_round(&mut w);
            w.refused_moving = false;
            while let Some(e) = w.net.next().cloned() {
                w.net.remove(&e);
                self.deliver(&mut w, e);
            }
            for i in 0..self.candidates.len() {
                let node = &mut w.candidates[i];
                let active = i == c || !node.candidate.is_idle();
                // One that does not want the hold lets it go, also one that
                // an attempt under way has won since.
                let out = match (node.awaits.is_some(), active) {
                    (true, _) => continue,
                    _ if i != c && node.candidate.holding().is_some() => node.candidate.release(),
                    (false, true) => {
                        let mut out = node.candidate.heartbeat();
                        out.extend(node.candidate.resume());
                        out
                    }
                    (false, false) => node.candidate.release_kept(),
                };
                self.outputs(&mut w, i, out);
            }
            frozen |= w.refused_moving;
            frozen &= !w.movers.iter().any(|n| n.done);
            for m in 0..self.movers.len() {
                if let Some(mover) = w.movers[m].mover.as_mut() {
                    let out = mover.tick();
                    self.mover_outputs(&mut w, m, out);
                    // One that ended unmade moves again, as the runtime's
                    // worker does after its wait.
                    let node = &w.movers[m];
                    frozen |= m == 0 && node.mover.is_none() && !node.done;
                } else if frozen && m == 0 {
                    frozen = false;
                    w.movers[m].starts = 1;
                    self.start_mover(&mut w, m, false);
                }
            }
            if let Some(held) = w.candidates[c].candidate.certificate().cloned() {
                let mut sink = w.sink.clone();
                let token = held.token;
                let taken = sink.accept(token, &held, u64::MAX - w.round).is_ok();
                if taken || w.sink.newest() > Some(token) {
                    return (taken, w);
                }
            }
        }
        (false, w)
    }
}
