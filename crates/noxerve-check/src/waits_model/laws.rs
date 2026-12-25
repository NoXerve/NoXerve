//! What the waits model checks of every state it reaches.

use stateright::Property;

use super::*;

impl WaitsModel {
    pub(super) fn checked(&self) -> Vec<Property<Self>> {
        vec![
            // Every step sends a message, or uses up one in flight or a
            // budget ([`World::left`]): the states form no cycle, and
            // every run ends where nothing can happen any more. So a
            // holder comes on every run exactly when every such end has
            // one, a property of states alone, checked without a search
            // for cycles. By then every voter knows the holder dead, as a
            // voter that does not can still learn it.
            Property::always(
                "once the holder is dead, a candidate that reaches a quorum leads to a holder",
                |m: &Self, w: &World| {
                    // A candidate that let go wants the hold no more.
                    let wants = |(i, &c): (usize, &WorkerId)| {
                        w.let_go & (1 << i) == 0 && m.reaches_quorum(c)
                    };
                    w.sent > m.allowance(w)
                        || !CANDIDATES.iter().enumerate().any(wants)
                        || !Self::holders(w).is_empty()
                        || !m.is_end(w)
                },
            ),
            Property::always(
                "the messages stay within the bound",
                |m: &Self, w: &World| w.sent <= m.allowance(w),
            ),
            Property::always(
                "no pre-vote goes out of a round withdrawn at its voter",
                |_, w: &World| !w.late_pre_vote,
            ),
            Property::always(
                "a voter counts out of reach on a report only until the candidate hears from it otherwise",
                |_, w: &World| {
                    (CANDIDATES.iter().zip(&w.candidates)).all(|(&c, cand)| {
                        (cand.unreleased().iter()).all(|(&v, &m)| match w.heard.get(&(c, v)) {
                            Some(None) => true,
                            Some(Some(named)) => *named == Some(m),
                            None => false,
                        })
                    })
                },
            ),
            Property::always(
                "no voter keeps an epoch for a candidate that does not reach it",
                |m: &Self, w: &World| {
                    (VOTERS.iter().zip(&w.voters)).all(|(&v, voter)| {
                        voter
                            .holding()
                            .is_none_or(|h| h.worker == DEAD || m.reaches(h.worker, v))
                    })
                },
            ),
            Property::always(
                "a voter's naming moves from a member that still waits there only to a better-ranked one, within an epoch",
                |_, w: &World| !w.named_worse,
            ),
            Property::always(
                "a candidate waits at a voter only while the voter keeps its pre-vote or told it otherwise",
                |_, w: &World| w.waits_kept(),
            ),
            Property::always(
                "a candidate waits for the word of a voter where it made way only while the voter keeps its pre-vote or that word is on its way",
                |_, w: &World| w.made_way_kept(),
            ),
            Property::always(
                "a waiter that ranks before a voter's holder heard last that it holds there",
                |_, w: &World| w.waiters_told(),
            ),
            Property::always(
                "a candidate that lets go of an epoch sends the release to every voter that keeps it or that a request of it is on the way to",
                |_, w: &World| !w.skipped_keeper,
            ),
            Property::always("no two candidates hold at once", |_, w: &World| {
                Self::holders(w).len() <= 1
            }),
            Property::always(
                "a voter names nobody while another member holds there",
                |_, w: &World| {
                    w.voters.iter().all(|v| match (v.named(), v.holding()) {
                        (Some(n), Some(h)) => h.worker == n,
                        _ => true,
                    })
                },
            ),
            Property::always(
                "a voter names only a candidate that asked to wait",
                |_, w: &World| {
                    (VOTERS.iter().zip(&w.voters)).all(|(_, v)| {
                        v.named().is_none_or(|n| {
                            v.kept_round(n).is_none_or(|r| !w.probed.contains(&(n, r)))
                        })
                    })
                },
            ),
            Property::always(
                "a voter keeps the newest pre-vote of each candidate",
                |_, w: &World| {
                    w.newest.iter().all(|(&(c, v), newest)| {
                        let v = VOTERS.iter().position(|&x| x == v).expect("a voter");
                        let kept = w.voters[v].kept_round(c);
                        kept.is_none_or(|r| r >= newest.round())
                    })
                },
            ),
            Property::sometimes("an older pre-vote comes late", |_, w: &World| w.came_late),
            Property::sometimes("a link opens again", |_, w: &World| w.reopened),
            Property::sometimes("a grant comes late", |_, w: &World| w.came_delayed),
            Property::sometimes("a candidate holds", |_, w: &World| {
                !Self::holders(w).is_empty()
            }),
            Property::sometimes(
                "a waiting candidate makes way for a better-ranked claim",
                |_, w: &World| w.made_way != 0,
            ),
            Property::sometimes(
                "a candidate releases a kept epoch while it waits where it made way",
                |_, w: &World| w.released_past_way,
            ),
            Property::sometimes("20 and 30 make way for each other", |_, w: &World| {
                // 20 for 30, and 30 for 20.
                w.made_way & (1 << 5) != 0 && w.made_way & (1 << 7) != 0
            }),
        ]
    }

    /// A voter that a candidate counts out of reach anew, as on a report,
    /// counts as reported now, for the law that it counts out only until
    /// the voter answers otherwise.
    pub(super) fn note_counted_out(before: &World, w: &mut World) {
        for (c, (old, new)) in before.candidates.iter().zip(&w.candidates).enumerate() {
            for (&v, &m) in new.unreleased() {
                if old.unreleased().get(&v) != Some(&m) {
                    w.heard.insert((CANDIDATES[c], v), None);
                }
            }
        }
    }
}

impl World {
    /// The waiting law: if a candidate believes that its pre-vote of round
    /// `r` waits at voter `v`, then `v` keeps that pre-vote, waiting or
    /// named, or the last that `v` said of it was no refusal that makes it
    /// wait, or a copy of it is on its way to `v` over the next link. What
    /// the voter said may still be on its way: the candidate is told either
    /// way. (The model's candidates hear of a link that closes at once; an
    /// answer the voter gave over the link that closed may come after, as
    /// one relayed would, while the copy sent again is under way.)
    pub fn waits_kept(&self) -> bool {
        (CANDIDATES.iter().zip(&self.candidates)).all(|(&c, cand)| {
            let Some((round, waits)) = cand.waits_at() else {
                return true;
            };
            waits.iter().all(|&v| {
                let Some(i) = VOTERS.iter().position(|&x| x == v) else {
                    return true;
                };
                let on_its_way = self.links.get(&(c, v)).is_some_and(|queue| {
                    queue.iter().any(|m| {
                        matches!(m, Msg::Request(HoldRequest::PreVote { round: r, .. }) if *r == round)
                    })
                });
                self.voters[i].kept_round(c) == Some(round)
                    || on_its_way
                    || !matches!(self.said.get(&(v, c)), Some(&(r, refusal)) if r == round && super::makes_wait(c, refusal))
            })
        })
    }

    /// The made-way law: a candidate that made way at voter `v` starts no
    /// attempt until `v` says more of its pre-vote, so, once its grant
    /// round has failed and while it asks nothing, `v` keeps that
    /// pre-vote, waiting or named, or its word is on its way to the
    /// candidate, or the close of the link that took it is yet to come to
    /// `v`. A release that ended the pre-vote there would leave the
    /// candidate waiting for a word that never comes.
    pub fn made_way_kept(&self) -> bool {
        (CANDIDATES.iter().zip(&self.candidates)).all(|(&c, cand)| {
            // Within the grant round, a refusal `named` only notes where it
            // may make way: a voter that spoke again meanwhile makes it
            // make way nowhere once the round fails.
            cand.is_attempting()
                || cand.made_way_at().iter().all(|&v| {
                let Some(i) = VOTERS.iter().position(|&x| x == v) else {
                    return true;
                };
                let word = self.links.get(&(v, c)).is_some_and(|queue| {
                    queue.iter().any(|m| matches!(m, Msg::Reply(r, ..) if matches!(r.reply, HoldReply::PreVote { .. })))
                });
                self.voters[i].kept_round(c).is_some()
                    || word
                    || self.closes.iter().any(|&(a, b, _)| a == c && b == v)
            })
        })
    }

    /// The let-go law, of the step from `before` to `w`: a candidate
    /// that held an epoch in `before` and lets it go in `w`, without a
    /// successor, sent its release to every voter that kept that epoch for
    /// it, unreleased, and to every voter that a grant or confirm of that
    /// epoch was on the way to, which may still come to keep it. Skipped,
    /// such a voter keeps the epoch for a member that let go: it names that
    /// member as holder to every other until its lifetime ends.
    pub(super) fn released_everywhere(before: &World, w: &mut World) {
        for (c, (old, new)) in before.candidates.iter().zip(&w.candidates).enumerate() {
            let Some(token) = old.holding() else {
                continue;
            };
            if new.holding() == Some(token) || new.is_handing_over() {
                continue;
            }
            let carries =
                |links: &BTreeMap<_, VecDeque<Msg>>, v, kind: fn(&HoldRequest) -> Option<Stamp>| {
                    links
                        .get(&(CANDIDATES[c], v))
                        .is_some_and(|queue: &VecDeque<Msg>| {
                            queue
                                .iter()
                                .any(|m| matches!(m, Msg::Request(r) if kind(r) == Some(token)))
                        })
                };
            for (&v, voter) in VOTERS.iter().zip(&before.voters) {
                let d = voter.durable();
                let keeps = !d.released && d.highest == token && d.holder == Some(old.lifetime());
                let coming = carries(&before.links, v, |r| match r {
                    HoldRequest::Grant { token, .. } | HoldRequest::Confirm { token, .. } => {
                        Some(*token)
                    }
                    _ => None,
                });
                let released = carries(&w.links, v, |r| match r {
                    HoldRequest::Release { token, .. } => Some(*token),
                    _ => None,
                });
                if (keeps || coming) && !released {
                    w.skipped_keeper = true;
                }
            }
        }
    }

    /// The told law: each candidate whose pre-vote waits at a voter where
    /// a member that it ranks before holds heard last from that voter, of
    /// that pre-vote, that this member holds, or the voter is yet to take
    /// in the close of its link. It then claims the hold, and the holder
    /// makes way, also one that only keeps an epoch there; told nothing,
    /// it may wait there for good.
    pub fn waiters_told(&self) -> bool {
        (VOTERS.iter().zip(&self.voters)).all(|(&v, voter)| {
            let Some(holder) = voter.holding().map(|h| h.worker) else {
                return true;
            };
            voter.waiting().all(|c| {
                !voter.ranks_before(c, holder)
                    || self.said.get(&(v, c))
                        == Some(&(
                            voter.kept_round(c).expect("kept"),
                            Some(Refusal::Held { holder }),
                        ))
                    || self.closes.iter().any(|&(a, b, _)| a == c && b == v)
            })
        })
    }
}
