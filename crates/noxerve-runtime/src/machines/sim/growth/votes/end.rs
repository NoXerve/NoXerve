//! How a run of a group that grows ended: by the laws, and else whether
//! every worker used the object, or one waits, and for what.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_membership::Status;
use noxerve_placement::WorkerId;

use super::super::super::Bus;
use super::super::placed;
use super::{End, Pinned};

impl Bus {
    /// How the run ended: by the laws, and else whether every worker used
    /// the object, or one waits, and for what.
    pub(in crate::machines::sim) fn end(&self) -> End {
        if let Some(why) = self.workers.values().find_map(|w| w.vote.mistold.clone()) {
            return End::Mistold(why);
        }
        let mut holders: BTreeMap<u64, BTreeSet<(WorkerId, &Vec<WorkerId>)>> = BTreeMap::new();
        let mut grew: BTreeMap<&Vec<WorkerId>, &Vec<WorkerId>> = BTreeMap::new();
        for (&id, w) in &self.workers {
            for (epoch, set, _) in &w.vote.held {
                holders.entry(*epoch).or_default().insert((id, set));
            }
            for (from, to) in &w.vote.moves {
                grew.insert(to, from);
            }
        }
        let first = |set: &Vec<WorkerId>| {
            let mut set = set.clone();
            while let Some(from) = grew.get(&set) {
                set = (*from).clone();
            }
            set
        };
        let firsts: BTreeSet<Vec<WorkerId>> = (holders.values().flatten())
            .map(|(_, set)| first(set))
            .collect();
        let twice: Vec<_> = holders.iter().filter(|(_, h)| h.len() > 1).collect();
        if firsts.len() > 1 || !twice.is_empty() {
            let why = format!("first sets {firsts:?}, epochs {twice:?}");
            // The holders of each first set.
            let of = |f: &Vec<WorkerId>| -> BTreeSet<WorkerId> {
                let held = |(_, s): &&(WorkerId, &Vec<WorkerId>)| first(s) == *f;
                (holders.values().flatten())
                    .filter(held)
                    .map(|(w, _)| *w)
                    .collect()
            };
            // Each epoch held twice is held on the two first sets.
            let apart = twice.iter().all(|(_, h)| {
                let sets: BTreeSet<_> = h.iter().map(|(_, s)| first(s)).collect();
                sets.len() == h.len()
            });
            // Whether sets a worker knew of name `f`, or one grown from it.
            let knows = |heard: &BTreeSet<Vec<WorkerId>>, f: &Vec<WorkerId>| {
                heard.iter().any(|s| first(s) == *f)
            };
            // The first sets voters pinned on a request, by first set.
            let pins = |f: &Vec<WorkerId>| -> Vec<&Pinned> {
                (self.workers.values())
                    .flat_map(|w| &w.vote.pinned)
                    .filter(|p| first(&p.set) == *f)
                    .collect()
            };
            // The cause of case 1, not only its shape: every voter that
            // pinned `f` on a request knew nothing of `x` then. A voter that
            // knew of it and pinned another all the same is no case of
            // item 26.
            let blind =
                |f: &Vec<WorkerId>, x: &Vec<WorkerId>| pins(f).iter().all(|p| !knows(&p.heard, x));
            let item_26 = firsts.len() == 2
                && apart
                && firsts.iter().any(|x| {
                    let only = of(x);
                    let other = firsts.iter().find(|y| *y != x).expect("two sets");
                    only.is_disjoint(&of(other))
                        && blind(other, x)
                        && (self.workers.values()).any(|w| {
                            let knew = w.vote.back.as_ref();
                            let late = w.vote.late.iter();
                            knew.is_some_and(|k| k.is_disjoint(&only))
                                && late.into_iter().any(|(s, down, heard)| {
                                    first(s) == *other && only.is_subset(down) && !knows(heard, x)
                                })
                        })
                });
            // Or a set of one, {m}, beside a set that every voter pinned
            // on a request while m was down or catching up, knowing nothing
            // of {m}: m could name its set to none of them (case 1, the set
            // of one). And m pinned {m} knowing nothing of the other set,
            // on a request of its own that placed a set of one over every
            // worker it knew of, those that asked it as they caught up too:
            // one that asked it is in its universe before it is answered.
            let set_of_one = firsts.len() == 2
                && apart
                && firsts.iter().any(|one| {
                    let [m] = one[..] else {
                        return false;
                    };
                    let other = firsts.iter().find(|y| *y != one).expect("two sets");
                    let alone = |p: &&Pinned| {
                        let known = p.known.iter().copied().chain([m]).collect();
                        !knows(&p.heard, other) && placed(self.salt, &known) == *one
                    };
                    let (others, ones) = (pins(other), pins(one));
                    // Others may hold it too, on m's grant, as a joiner
                    // that learned it from m: none knowing of the other.
                    // The agreed stem set closes this shape too.
                    let held = (self.workers.iter()).flat_map(|(&w, x)| {
                        (x.vote.held.iter())
                            .filter(|h| h.1 == *one)
                            .map(move |h| (w, &h.2))
                    });
                    let held: Vec<_> = held.collect();
                    other.contains(&m)
                        && held.iter().any(|(w, _)| *w == m)
                        && held.iter().all(|(_, heard)| !knows(heard, other))
                        && !others.is_empty()
                        && others.iter().all(|p| p.absent.contains(&m))
                        && blind(other, one)
                        && ones.iter().all(alone)
                });
            // Or the memory-only case: a member of one set, which knew the
            // other in use, started again before its voter answered once
            // since, and then granted or held on the first.
            let forgot = firsts.len() == 2
                && apart
                && firsts.iter().any(|f| {
                    let other = firsts.iter().find(|y| *y != f).expect("two sets");
                    (self.workers.iter()).any(|(id, x)| {
                        let forgot = x.vote.forgot.iter().any(|s| first(s) == *other);
                        let since = x.vote.since.iter().any(|s| first(s) == *f);
                        f.contains(id) && forgot && since
                    })
                });
            // None held on one set while it knew the other in use: a
            // worker never knowingly extends one side of a split (rule 3).
            let knowing = (self.workers.values()).any(|x| {
                (x.vote.knowing.iter()).any(|(s, sets)| {
                    let other =
                        |t: &Vec<WorkerId>| first(t) != first(s) && firsts.contains(&first(t));
                    sets.iter().any(other)
                })
            });
            return if (item_26 || set_of_one || forgot) && !knowing {
                End::Item26(why)
            } else {
                End::Split(why)
            };
        }
        let waiting: Vec<WorkerId> = (self.workers.iter())
            .filter(|(_, w)| w.used.is_none())
            .map(|(&w, _)| w)
            .collect();
        if waiting.is_empty() {
            return End::Whole;
        }
        let used: BTreeMap<_, _> = (self.workers.iter()).map(|(w, x)| (w, &x.used)).collect();
        let what = format!("{used:?}, gone {:?}, waiting {waiting:?}", self.gone);
        // It waits for a worker that never comes back, or on a first set
        // that only a stem set reconciles with the one others hold on.
        // A start that failed to join is over as the gone one is, and its
        // program was told: those that wait for it wait as for that one.
        let over: Vec<WorkerId> = (self.workers.iter())
            .filter(|(_, x)| x.join.failed)
            .map(|(&w, _)| w)
            .chain(self.gone)
            .collect();
        let gone =
            |w: WorkerId| !over.is_empty() && (over.contains(&w) || self.waits_for(w, &over));
        let dead = |w: WorkerId| self.first_sets(w) || self.workers[&w].vote.told;
        // Its catch-up is told of only while it knows no set to ask, as the
        // runtime's `HoldError::CatchingUp` is.
        let catch_up = |w: WorkerId| self.catch_up_blocked(w) && self.set_known(w).is_none();
        let told = |w: &WorkerId| gone(*w) || catch_up(*w) || dead(*w);
        let by = |why: &dyn Fn(WorkerId) -> bool| -> Vec<WorkerId> {
            waiting
                .iter()
                .copied()
                .filter(|&w| !gone(w) && why(w))
                .collect()
        };
        let what = format!(
            "{what}, catching up {:?}, dead set {:?}",
            by(&catch_up),
            by(&dead)
        );
        // Not admitted, as nobody can admit it nor any start it depends
        // on, and none of them may found: its join failed, or it waits as
        // it is set to. Counted apart from those told of, as a worker that
        // its addresses lead to no group.
        let closed = |w: WorkerId| {
            let d = self.depends(w);
            d.closed && !d.founds
        };
        let failed: Vec<WorkerId> = (waiting.iter().copied())
            .filter(|w| self.workers[w].join.failed)
            .collect();
        let stuck: Vec<WorkerId> = (waiting.iter().copied())
            .filter(|&w| self.unadmitted(w) && self.workers[&w].join.waits && closed(w))
            .collect();
        // In limbo on a start of the worker gone for good: no later start
        // of it comes to say that start is gone.
        let limbo = |w: &WorkerId| {
            self.in_limbo(*w) && self.gone.is_some() && self.workers[w].admitted_by == self.gone
        };
        // Not admitted, while only such workers in limbo keep its set
        // open: it waits on them, and is counted with them.
        let on_limbo = |w: WorkerId| {
            let open = self.depends(w).open;
            self.unadmitted(w) && !open.is_empty() && open.iter().all(limbo)
        };
        let apart = |w: &WorkerId| failed.contains(w) || stuck.contains(w) || on_limbo(*w);
        let untold: Vec<_> = (waiting.iter().copied())
            .filter(|w| !apart(w) && !told(w))
            .collect();
        // A member the group declared dead or left, as some worker's
        // membership records it, or one that is down.
        let dead = |m: &WorkerId| {
            let status = |x: &super::super::super::Worker| {
                let view = x.core.machine.view.as_ref();
                view.and_then(|v| v.membership().status(*m))
            };
            let buried = |x| matches!(status(x), Some(Status::Dead | Status::Left));
            !self.workers[m].up || self.workers.values().any(buried)
        };
        // A first view held back by a member buried before the join, of
        // which the program is not told yet: each listed member the
        // membership has no record of was declared dead, or is down.
        let buried = |w: &WorkerId| {
            let x = &self.workers[w];
            let view = x.core.machine.view.as_ref();
            let unrecorded = view.map(|v| v.unrecorded()).unwrap_or_default();
            let held = x.up && !x.pins().is_catching_up() && !x.pins().is_settled();
            held && !unrecorded.is_empty() && unrecorded.iter().all(dead)
        };
        // The founder's second group, and its attempt that asks voters all
        // outside its view. The founder is still in the
        // start that refounded, up: the second group stands at the end. Each
        // untold worker began to wait after the refound.
        let founder = &self.workers[&1];
        let refound = (founder.vote.refounded)
            .filter(|&(_, start)| founder.up && founder.incarnation == start);
        // The refound came before the wait it excuses.
        let after =
            |w: &WorkerId| refound.is_some_and(|(at, _)| at <= self.workers[w].vote.waits_since());
        let apart = |w: &WorkerId| {
            let x = &self.workers[w];
            let view = x.pins().view();
            if *w != 1 {
                // Apart from the founder's group: neither sees the other.
                return !view.contains(&1) && !founder.pins().view().contains(w);
            }
            let set = (x.chosen.as_ref()).filter(|_| x.asking.0.is_empty());
            let set = set.unwrap_or(&x.asking.0);
            !set.is_empty() && set.iter().all(|m| *m == 1 || !view.contains(m))
        };
        let in_limbo: Vec<WorkerId> = (self.workers.keys().copied())
            .filter(|&w| self.workers[&w].used.is_none() && (limbo(&w) || on_limbo(w)))
            .collect();
        let back = self.gone != Some(1);
        if untold.is_empty() && !failed.is_empty() {
            let why = format!("{what}, unadmitted {failed:?}");
            let down = failed.iter().all(|w| self.workers[w].join.set_down);
            End::Unadmitted { back, down, why }
        } else if untold.is_empty() && !stuck.is_empty() {
            let why = format!("{what}, waiting unadmitted {stuck:?}");
            let down = (stuck.iter()).all(|&w| self.depends(w).in_group.is_empty());
            End::Waiting { back, down, why }
        } else if untold.is_empty() && !in_limbo.is_empty() {
            End::Limbo(format!("{what}, in limbo {in_limbo:?}"))
        } else if untold.is_empty() {
            End::Told(what)
        } else if untold.iter().all(|w| after(w) && apart(w)) {
            End::Refounded(format!("{what}, a second group of the founder {untold:?}"))
        } else if untold.iter().all(buried) {
            End::Known(format!("{what}, held back by a buried member {untold:?}"))
        } else {
            End::Untold(format!("{what}, untold {untold:?}"))
        }
    }
}
