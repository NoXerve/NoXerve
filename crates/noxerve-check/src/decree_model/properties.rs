//! What the properties read of a state, and how a state is shown in a
//! counterexample.

use super::*;

impl DecreeModel {
    /// Whether `v` is safe at `b`, as Vertical Paxos defines it: no other
    /// value is choosable at any ballot below `b`. A value is choosable
    /// at a ballot if some write quorum of its configuration voted for it
    /// there or may still: alive, with its state, not voted there, and
    /// promised at most that ballot; one that knows the decision votes
    /// for nothing else (rule 9). The ballots below `b` that nobody voted
    /// in stand for each other within an epoch, and the largest of them
    /// lets the most acceptors vote: the top of each earlier epoch, and
    /// just below `b` in its own.
    ///
    /// A vote for a value already chosen counts as safe. A decision found
    /// in a reply is such a value (rules 7 and 8), and an acceptor that has
    /// promised nothing above may still leave it choosable-looking in the
    /// definition. It adds no value: once `v` is chosen, the definition
    /// makes every other value unsafe at every higher ballot, so a vote for
    /// a second value is still found.
    pub(super) fn safe(&self, w: &World, b: Ballot, v: Set) -> bool {
        self.chosen(w).contains(&v) || self.safe_by_definition(w, b, v)
    }

    fn safe_by_definition(&self, w: &World, b: Ballot, v: Set) -> bool {
        (0..=b.epoch).all(|j| {
            let s = self.place(j as usize);
            let mut used: Vec<Ballot> = w
                .cast
                .iter()
                .map(|x| x.0)
                .filter(|c| c.epoch == j && *c < b)
                .collect();
            used.dedup();
            let at_used = used.into_iter().all(|c| {
                !self.choosable_other(w, s, Some(c), |n: &Member| n.promised_at_most(c), v)
            });
            let unused = if j < b.epoch {
                let top = Ballot::top(j);
                !self.choosable_other(w, s, None, |n: &Member| n.promised_at_most(top), v)
            } else {
                b.kind == 0
                    || !self.choosable_other(
                        w,
                        s,
                        None,
                        |n: &Member| n.promise.is_none_or(|p| p < b),
                        v,
                    )
            };
            at_used && unused
        })
    }

    /// Whether a value other than `v` is choosable among `s` at ballot
    /// `c`, or at a ballot nobody voted in if `c` is `None`, where `can`
    /// says whose promise lets it vote there.
    fn choosable_other(
        &self,
        w: &World,
        s: Set,
        c: Option<Ballot>,
        can: impl Fn(&Member) -> bool,
        v: Set,
    ) -> bool {
        let voted = |a: u8, x: Option<Set>| {
            c.is_some_and(|c| {
                w.cast
                    .iter()
                    .any(|y| y.0 == c && y.1 == a && x.is_none_or(|x| y.2 == x))
            })
        };
        // The values voted there, those decided, and any other: 0 names
        // none of the first sets, which are never empty.
        let mut values: Vec<Set> = w
            .cast
            .iter()
            .filter(|y| Some(y.0) == c)
            .map(|y| y.2)
            .chain(members(s).filter_map(|a| w.members[a as usize].decision))
            .collect();
        values.push(0);
        values.into_iter().filter(|&x| x != v).any(|x| {
            let support = members(s)
                .filter(|&a| {
                    let n = &w.members[a as usize];
                    let free =
                        n.acts() && !voted(a, None) && can(n) && n.decision.is_none_or(|d| d == x);
                    voted(a, Some(x)) || free
                })
                .count();
            support as u32 >= write_quorum(s)
        })
    }

    /// The values chosen: voted by a write quorum of a configuration in
    /// one ballot.
    pub(super) fn chosen(&self, w: &World) -> Vec<Set> {
        let mut out: Vec<Set> = w
            .cast
            .iter()
            .filter(|(c, _, v)| {
                let s = self.place(c.epoch as usize);
                let n = w
                    .cast
                    .iter()
                    .filter(|y| y.0 == *c && y.2 == *v && s & bit(y.1) != 0)
                    .count();
                n as u32 >= write_quorum(s)
            })
            .map(|y| y.2)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The first sets the key may have: values chosen, learned by clients
    /// or stored as decisions.
    pub fn first_sets(&self, w: &World) -> Vec<Set> {
        let mut out = self.chosen(w);
        out.extend(w.learned.iter().copied());
        out.extend(
            w.members
                .iter()
                .filter(|n| n.acts())
                .filter_map(|n| n.decision),
        );
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The epochs whose first ballot is settled by the decrees so far.
    pub fn settled_first_ballots(&self, w: &World) -> Set {
        self.settled_by_definition(w, w.complete)
    }

    /// The lifetimes the decree of the change to `c` names as having
    /// reported, and those it names as not reached.
    pub fn decree(w: &World, c: u8) -> (Set, Set) {
        (w.reported[c as usize], w.unreached[c as usize])
    }

    /// Whether every client has ended.
    pub fn ended(w: &World) -> bool {
        w.clients.iter().all(|c| *c == Client::Ended)
    }

    /// The members that voted `v` at `b`.
    pub fn voters(w: &World, b: Ballot, v: Set) -> Set {
        w.cast
            .iter()
            .filter(|y| y.0 == b && y.2 == v)
            .fold(0, |a, y| a | bit(y.1))
    }

    /// Whether every ballot has one value voted in it.
    pub(super) fn one_value_per_ballot(w: &World) -> bool {
        w.cast
            .windows(2)
            .all(|p| p[0].0 != p[1].0 || p[0].2 == p[1].2)
    }

    /// Whether every worker computed as settled what the definition gives
    /// for the decrees it knows.
    pub(super) fn settled_as_defined(&self, w: &World) -> bool {
        w.members
            .iter()
            .filter(|n| n.acts())
            .all(|n| n.settled == self.settled_by_definition(w, n.heard))
    }

    /// Whether a first set of the key at some epoch has fewer than a write
    /// quorum up with its state, counting a lifetime declared dead that
    /// has not come back as down. The key then waits, as a register that
    /// lost a majority does.
    pub(super) fn lost_a_quorum(&self, w: &World) -> bool {
        (0..=w.certified as usize).any(|j| {
            let s = self.place(j);
            let up = members(s).filter(|&m| w.members[m as usize].up()).count();
            (up as u32) < write_quorum(s)
        })
    }

    /// A one-line description of a state, for counterexamples.
    pub fn describe(&self, w: &World) -> String {
        let workers: Vec<String> = members(self.all())
            .map(|m| {
                let n = &w.members[m as usize];
                format!(
                    "w{m}{}{}{}{}@{} heard {} carried {} done {} promise {:?} votes {:?} decision {:?} settled {:#b} transfer {:?} held {:?}",
                    if n.alive { "" } else { " dead" },
                    if n.lost { " lost" } else { "" },
                    if n.declared { " declared" } else { "" },
                    if n.later { " back" } else { "" },
                    n.epoch,
                    n.heard,
                    n.carried,
                    n.done,
                    n.promise,
                    n.votes,
                    n.decision,
                    n.settled,
                    n.transfer,
                    n.held,
                )
            })
            .collect();
        format!(
            "{} | certified {} complete {} reported {:?} unreached {:?} | clients {:?} | rounds {} open {:?} | in flight {} | cast {:?} learned {:?} broken {}",
            workers.join("; "),
            w.certified,
            w.complete,
            w.reported,
            w.unreached,
            w.clients,
            w.rounds,
            w.open,
            w.net.len(),
            w.cast,
            w.learned,
            w.broken,
        )
    }
}
