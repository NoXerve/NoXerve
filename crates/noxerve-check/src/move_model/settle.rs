//! Progress: what a state comes to once nothing fails any more.

use super::*;

/// Rounds in which a run without faults has to settle.
const SETTLES: u64 = 120;

impl MoveModel {
    /// Runs on from `w` with no more faults: voters that are down start
    /// again, those that join catch up, and a candidate that is told of a
    /// move under way completes it with a mover of its own, as its worker
    /// does (`frozen`), again after each that ended unmade.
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
        for _ in 0..SETTLES {
            self.new_round(&mut w);
            w.refused_moving = false;
            while let Some(e) = w.net.next().cloned() {
                w.net.remove(&e);
                self.deliver(&mut w, e);
            }
            for i in 0..self.candidates.len() {
                let node = &mut w.candidates[i];
                if node.awaits.is_some() {
                    continue;
                }
                // Membership's heartbeat comes to every worker's candidate,
                // as in the runtime. One that does not want the hold lets it
                // go each round, as the runtime's worker does
                // (`let_go_unwanted`): a hold, one that an attempt under way
                // has won since, or else the attempt, the epoch it kept and
                // the place it kept.
                let mut out = node.candidate.heartbeat();
                out.extend(match i == c {
                    true => node.candidate.resume(),
                    false if node.candidate.holding().is_some() => node.candidate.release(),
                    false => node.candidate.abandon(),
                });
                self.outputs(&mut w, i, out);
                self.own_move_round(&mut w, i);
            }
            // A mover under way goes on; one that ended does not start
            // again: the workers that a voter told of a move complete it.
            for m in 0..self.movers.len() {
                if let Some(mover) = w.movers[m].mover.as_mut() {
                    let out = mover.tick();
                    self.mover_outputs(&mut w, m, out);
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
