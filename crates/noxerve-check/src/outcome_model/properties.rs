//! What the properties read of a state, and how a state is shown in a
//! counterexample.

use super::*;

impl OutcomeModel {
    /// First design: whether member `m` serves the key on its first set at
    /// epoch `e`.
    fn serves(&self, w: &World, m: u8, e: usize) -> bool {
        let node = &w.members[m as usize];
        if let Some(j) = node.pin {
            return j as usize == e;
        }
        node.epoch as usize == e
            && (e == 0 || self.place(e - 1) & bit(m) != 0 || node.heard as usize >= e)
    }

    /// Whether the key can be used. Under the first design: a write quorum
    /// of one of its first sets serves it. Under the outcome rules: a write
    /// quorum of the latest first set knows the key is `used` on a set of
    /// which a write quorum is up with its state, or knows it is `void` at
    /// every epoch before and takes a first use.
    pub(super) fn usable(&self, w: &World) -> bool {
        let up = |m: &u8| !w.members[*m as usize].gone();
        if !self.outcomes() {
            return (0..=w.certified as usize).any(|e| {
                let s = self.place(e);
                let serving = members(s)
                    .filter(|m| up(m) && self.serves(w, *m, e))
                    .count();
                (serving as u32) >= write_quorum(s)
            });
        }
        let c = w.certified as usize;
        let s = self.place(c);
        let quorum = |n: usize, set: Set| (n as u32) >= write_quorum(set);
        let used = (0..=c).any(|j| {
            let knowing = members(s)
                .filter(|m| {
                    let n = &w.members[*m as usize];
                    // A member knows it used, or took a first use at the
                    // latest epoch, which it serves on.
                    up(m)
                        && (n.known[j] == Some(Outcome::Used)
                            || (j == c && n.accepted[c] == Some((0, Outcome::Used))))
                })
                .count();
            let set = self.place(j);
            quorum(knowing, s) && quorum(members(set).filter(up).count(), set)
        });
        let void = members(s)
            .filter(|m| {
                let n = &w.members[*m as usize];
                up(m) && n.epoch as usize == c && Self::void_before(n, c)
            })
            .count();
        used || quorum(void, s)
    }

    /// Whether a first set of the key at some epoch has fewer than a write
    /// quorum up with its state, counting a lifetime declared dead that
    /// has not come back as down. A key used there is then lost with them,
    /// as a register is that lost a majority, and one undecided there
    /// waits: a round needs a write quorum of that set (rule 9).
    pub(super) fn lost_a_quorum(&self, w: &World) -> bool {
        (0..=w.certified as usize).any(|j| {
            let s = self.place(j);
            let up = members(s)
                .filter(|m| !w.members[*m as usize].gone())
                .count();
            (up as u32) < write_quorum(s)
        })
    }

    /// A one-line description of a state, for counterexamples.
    pub fn describe(&self, w: &World) -> String {
        let all = self.stems.iter().fold(0, |a, &s| a | s);
        let workers: Vec<String> = members(all)
            .map(|m| {
                let n = &w.members[m as usize];
                format!(
                    "w{m}{}{}{}{}@{} heard {} carried {} done {} promised {:?} acc {:?} known {:?} pin {:?}",
                    if n.alive { "" } else { " dead" },
                    if n.lost.is_some() { " lost" } else { "" },
                    if n.declared { " declared" } else { "" },
                    if n.later { " back" } else { "" },
                    n.epoch,
                    n.heard,
                    n.carried,
                    n.done,
                    n.promised,
                    n.accepted,
                    n.known,
                    n.pin
                )
            })
            .collect();
        format!(
            "{} | certified {} complete {} outs {:?} unreached {:?} | firsts {:?} chosen {:#b} told {:?}",
            workers.join("; "),
            w.certified,
            w.complete,
            w.outs,
            w.unreached,
            w.firsts,
            w.chosen,
            w.told
        )
    }
}
