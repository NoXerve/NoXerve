//! What a member derives from a completion (rule 8), and how it answers a
//! first use.

use super::*;

impl OutcomeModel {
    /// Whether every outcome before epoch `e` is known to be `void`.
    pub(super) fn void_before(node: &Member, e: usize) -> bool {
        (0..e).all(|j| node.known[j] == Some(Outcome::Void))
    }

    /// Member `m`'s answer to a first use at `e`, or `None` while it holds
    /// it.
    pub(super) fn decide(&self, w: &mut World, m: u8, e: u8) -> Option<Answer> {
        let e = e as usize;
        let old = e > 0 && self.place(e - 1) & bit(m) != 0;
        let node = &mut w.members[m as usize];
        let complete = node.heard;
        let frozen = (node.epoch as usize) > e && self.mutant != OutcomeMutant::FirstUseAfterFreeze;
        if !self.outcomes() {
            if let Some(j) = node.pin {
                return Some(if j as usize == e {
                    Answer::Accepted
                } else {
                    Answer::Refused
                });
            }
            if frozen {
                return Some(Answer::Refused);
            }
            if e == 0 || old || complete as usize >= e {
                node.pin = Some(e as u8);
                return Some(Answer::Accepted);
            }
            return None;
        }
        if let Some(j) = node.known.iter().position(|k| *k == Some(Outcome::Used)) {
            return Some(if j == e {
                Answer::Accepted
            } else {
                Answer::Refused
            });
        }
        if node.accepted[e] == Some((0, Outcome::Used)) {
            return Some(Answer::Accepted);
        }
        if frozen || node.accepted[e].is_some() {
            return Some(Answer::Refused);
        }
        let exempt = old && self.mutant == OutcomeMutant::ExemptOldMembers;
        if node.lost.is_none() && (Self::void_before(node, e) || exempt) {
            node.accepted[e] = Some((0, Outcome::Used));
            self.note_chosen(w, e);
            return Some(Answer::Accepted);
        }
        None
    }

    pub(super) fn answer(&self, w: &mut World, client: u8, m: u8, answer: Answer) {
        let i = client as usize;
        let e = self.clients[i];
        let set = self.place(e as usize);
        let Client::Running(accepted) = &mut w.clients[i] else {
            return;
        };
        if answer == Answer::Accepted {
            *accepted |= bit(m);
            if accepted.count_ones() >= write_quorum(set) {
                w.clients[i] = Client::Ended;
                w.firsts.push(e);
                // Its `used` notice, under the outcome rules.
                if self.outcomes() {
                    for to in members(set) {
                        Self::send(w, 10 + client, to, Msg::Know(e, Outcome::Used));
                    }
                }
            }
        }
    }

    /// The outcomes that rule 8 gives member `m` now, if any.
    pub(super) fn conclusion(&self, w: &World, m: u8) -> Option<Vec<(usize, Outcome)>> {
        let node = &w.members[m as usize];
        if !self.outcomes()
            || !node.alive
            || node.lost.is_some()
            || node.known.contains(&Some(Outcome::Used))
        {
            return None;
        }
        let epoch = node.epoch as usize;
        let e = (0..epoch).find(|&e| node.known[e].is_none() && self.place(e + 1) & bit(m) != 0)?;
        // A worker that dropped what was pushed to it there derives
        // nothing from it.
        if (node.heard as usize) < e + 1 || node.pruned & bit(e as u8) != 0 {
            return None;
        }
        // Under the current rules, nor does one that a push of the change
        // to `c` did not reach, at `c - 1` or before.
        if self.current() && self.mutant != OutcomeMutant::UnnamedReceivers {
            let first = (0..=e).find(|&j| node.known[j].is_none()).unwrap_or(e);
            if (first + 1..=e + 1).any(|c| w.unreached[c] & bit(m) != 0) {
                return None;
            }
        }
        let s = self.place(e);
        let few_out = !self.residual(w, e);
        let mut found = Vec::new();
        for (j, k) in node.known.iter().enumerate().take(e) {
            if k.is_some() {
                continue;
            }
            // A member of the set at `e` learned the epochs before when it
            // was in that set; a newcomer to it learns them from the
            // markers that set's members push, and, since the third
            // design, from the undecided epochs whose stems it keeps.
            let region = self.keeps_regions() && self.residual(w, j);
            if s & bit(m) != 0 || node.undecided & bit(j as u8) != 0 || region || !few_out {
                return None;
            }
            found.push((j, Outcome::Void));
        }
        let mut records: Vec<(u8, u8, Outcome)> = node.records[e]
            .iter()
            .filter(|(from, _, _)| s & bit(*from) != 0)
            .copied()
            .collect();
        let own = node.accepted[e];
        if let Some((b, o)) = own
            && s & bit(m) != 0
        {
            records.retain(|(from, _, _)| *from != m);
            records.push((m, b, o));
        }
        let chosen = records.iter().find(|(_, b, o)| {
            let same = records.iter().filter(|(_, x, y)| x == b && y == o).count();
            (same as u32) >= write_quorum(s)
        });
        let outcome = match chosen {
            Some(&(_, _, o)) => o,
            None => {
                // Under the current rules the completion's value is `void`
                // where no lifetime outside the out set pushed a record: a
                // record that one of the out set pushed late counts for
                // nothing (see `decree_value`).
                let out = if self.current() { w.outs[e + 1] } else { 0 };
                let empty = records.iter().all(|(from, _, _)| out & bit(*from) != 0)
                    || (self.mutant == OutcomeMutant::VoidDespitePush && own.is_none());
                if !(empty && few_out) {
                    return None;
                }
                Outcome::Void
            }
        };
        found.push((e, outcome));
        Some(found)
    }
}
