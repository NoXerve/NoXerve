//! Groups that grow from one worker on the bus, and pin one set for one
//! object: the runs, the part of a hold or a register that uses the set,
//! and the bugs planted in it.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::super::{pins, view};
use super::{Bus, Event, Input, Rng, Worker, blobs};

/// The one object the growth runs pin a set for.
pub(super) const HOLD: &str = "h";

/// The voters placement gives over `base`: the first `min(5, n)`, made
/// odd, by a score of each worker alone under `salt`, as rendezvous
/// placement ranks.
fn placed(salt: u64, base: &BTreeSet<WorkerId>) -> Vec<WorkerId> {
    let mut ranked: Vec<WorkerId> = base.iter().copied().collect();
    ranked.sort_by_key(|&w| Rng(w ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5EED).next());
    let k = base.len().clamp(1, 5);
    let k = if k.is_multiple_of(2) { k - 1 } else { k };
    let mut set: Vec<WorkerId> = ranked.into_iter().take(k).collect();
    set.sort_unstable();
    set
}

/// A bug planted in the runs of a group that grows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Plant {
    None,
    /// Workers join while another is down.
    BreakRule,
    /// Joiners do not catch up.
    SkipCatchUp,
    /// A worker that is asked does not add the asker to its universe.
    ForgetAsker,
    /// Answers name no other worker and do not wait for newcomers: two
    /// workers that join at once do not hear of each other.
    NameNobody,
}

impl Bus {
    /// A group that grows: worker 1 starts alone; workers `2..=n` start
    /// later, each at a time the seed picks, two of them often at once, and
    /// join it. Every worker first uses the one object at a time of its
    /// own, from before another joins to long after. Any worker may crash
    /// until `calm`, if `crashes`.
    pub(super) fn growth(seed: u64, n: u64, calm: u64, crashes: bool, plant: Plant) -> Self {
        let mut bus = Bus::new(seed, 0, calm);
        bus.calling = false;
        bus.crashes = crashes;
        bus.plant = plant;
        bus.blobs = blobs::Field::new(seed, n);
        let spread = [1, 40, 800][bus.rng.below(3) as usize];
        for id in 1..=n {
            let pace = 1 + bus.rng.below(3);
            let mut w = Worker::new(id, 1, pace, bus.blobs.open(id));
            w.up = false;
            w.catching_up = id != 1;
            bus.workers.insert(id, w);
            let start = if id == 1 {
                0
            } else {
                500 + bus.rng.below(spread)
            };
            bus.at(start, Event::Start(id));
            // As often as not, worker 1 uses it first around the joins, and
            // a joiner as soon as it has settled.
            let first = match (id, bus.rng.below(2) == 0) {
                (1, true) => 480 + bus.rng.below(120),
                (_, true) => 0,
                (_, false) => bus.rng.below(1_500),
            };
            bus.at(start + first, Event::Use(id));
        }
        bus
    }

    /// The worker that admits `id`: any that is up and in the group, or
    /// worker 1.
    pub(super) fn admitter(&mut self, id: WorkerId) -> WorkerId {
        let up: Vec<WorkerId> = self
            .workers
            .iter()
            .filter(|&(&w, x)| !self.calling && w != id && x.up && x.pins().view().len() > 1)
            .map(|(&w, _)| w)
            .collect();
        match up.len() {
            0 => 1,
            n => up[self.rng.below(n as u64) as usize],
        }
    }

    /// Starts worker `id`, or starts it again: as a worker that starts
    /// without state, it catches up on the pins of the workers it hears
    /// of, from those its admitter listed on; then it joins.
    pub(super) fn join(&mut self, id: WorkerId) {
        let by = (id != 1).then(|| self.admitter(id));
        let members = by.map(|by| self.workers[&by].pins().view());
        let skip = self.plant == Plant::SkipCatchUp;
        let w = self.workers.get_mut(&id).expect("a worker");
        w.by = by;
        // As a worker's start does: its first view is complete only once it
        // knows of every member its admission listed.
        if let Some(members) = members.clone().filter(|_| !self.calling) {
            w.core.machine.view = Some(super::view_machine(id, w.incarnation, Some(members)));
        }
        let (stored, catching_up) = (w.stored.clone(), w.catching_up && !skip);
        if let Some(p) = w.core.machine.pins.as_mut() {
            p.restore(stored, catching_up);
        }
        if let Some(members) = members.clone() {
            self.input(id, Input::Pins(pins::Input::Seen(members)));
        }
        if catching_up {
            self.input(
                id,
                Input::Pins(pins::Input::CatchUp {
                    declares: true,
                    members: members.unwrap_or_default(),
                    lost: false,
                }),
            );
        }
        // Its questions and its membership join are sent by two tasks, over
        // links that open each at a time of its own: a member may be asked
        // long before it has the asker in view.
        let after = match self.calling {
            true => 0,
            false => self.rng.below(200),
        };
        let start = self.workers[&id].incarnation;
        self.at(after, Event::EnterGroup { id, by, start });
    }

    /// Whether the group keeps the rule of docs/runbook.md, "Growing the
    /// group": none joins while one is down. A worker may crash at any time,
    /// also while another catches up.
    pub(super) fn keeps_rule(&self) -> bool {
        !self.calling && self.plant != Plant::BreakRule
    }

    /// Whether worker `from` has a link to `to` or can open one: to the
    /// worker that admitted it, and to one in its view, whose address it
    /// knows; and the other way, over the link the other opened. A worker's
    /// admission gives it the ids of the others, not their addresses.
    fn reaches(&self, from: WorkerId, to: WorkerId) -> bool {
        let knows = |a: &Worker, b| a.by == Some(b) || a.pins().view().contains(&b);
        let (a, b) = (&self.workers[&from], &self.workers[&to]);
        knows(a, to) || (b.up && knows(b, from))
    }

    /// Whether the rule lets worker `id`, which has not caught up, join now:
    /// every other that caught up is up, and in the view of every other one
    /// that did.
    pub(super) fn may_join(&self, id: WorkerId) -> bool {
        let others = || {
            let caught_up = |(w, x): &(&WorkerId, &Worker)| **w != id && !x.catching_up;
            self.workers.iter().filter(caught_up)
        };
        !self.keeps_rule()
            || others().all(|(w, x)| x.up && others().all(|(_, by)| by.pins().view().contains(w)))
    }

    pub(super) fn start_worker(&mut self, id: WorkerId) {
        if !self.may_join(id) {
            self.at(50, Event::Start(id));
            return;
        }
        let w = self.workers.get_mut(&id).expect("a worker");
        w.up = true;
        let pace = w.pace;
        self.join(id);
        let first = self.rng.below(pace) + 1;
        self.at(first, Event::Tick(id));
    }

    /// Worker `id` asks the members of a set to grant it the object: of
    /// the one it knows pinned, or of the one it places, once it settled.
    pub(super) fn try_use(&mut self, id: WorkerId) {
        let w = &self.workers[&id];
        if w.used.is_some() {
            return;
        }
        self.at(60, Event::Use(id));
        let w = &self.workers[&id];
        if !w.up || !w.pins().is_settled() {
            return;
        }
        let set = w
            .named
            .clone()
            .or_else(|| w.chosen.clone())
            .unwrap_or_else(|| placed(self.salt, &w.pins().base(&[])));
        let w = self.workers.get_mut(&id).expect("a worker");
        if w.asking.0 != set {
            w.asking = (set.clone(), BTreeSet::new());
        }
        for &to in &set {
            for _ in 0..self.copies() {
                let delay = self.rng.below(30);
                let set = set.clone();
                self.at(delay, Event::Propose { from: id, to, set });
            }
        }
    }

    /// A member of `set` decides, as a voter or a replica does: pinned, it
    /// grants its own set; else the one placement over its universe and
    /// the set's members gives, once its worker caught up.
    pub(super) fn propose(&mut self, from: WorkerId, to: WorkerId, set: Vec<WorkerId>) {
        let salt = self.salt;
        if !self.workers[&to].up || self.workers[&to].pins().is_catching_up() {
            return;
        }
        let w = self.workers.get_mut(&to).expect("a worker");
        let base = w.pins().base(&set);
        if w.chosen.is_none() && placed(salt, &base) == set {
            w.chosen = Some(set.clone());
        }
        let pinned = w.chosen.clone();
        let granted = pinned.as_ref() == Some(&set);
        for _ in 0..self.copies() {
            let delay = self.rng.below(30);
            let (set, pinned) = (set.clone(), pinned.clone());
            self.at(
                delay,
                Event::Proposed {
                    from: to,
                    to: from,
                    set,
                    granted,
                    pinned,
                },
            );
        }
    }

    pub(super) fn proposed(
        &mut self,
        from: WorkerId,
        to: WorkerId,
        set: Vec<WorkerId>,
        granted: bool,
        pinned: Option<Vec<WorkerId>>,
    ) {
        let w = self.workers.get_mut(&to).expect("a worker");
        if !w.up || w.asking.0 != set || w.used.is_some() {
            return;
        }
        if granted {
            w.asking.1.insert(from);
            if w.asking.1.len() > set.len() / 2 {
                w.used = Some(set);
            }
        } else {
            w.named = pinned;
        }
    }

    /// The set each worker used the one object on.
    pub(super) fn used(&self) -> BTreeMap<WorkerId, Option<Vec<WorkerId>>> {
        self.workers
            .iter()
            .map(|(&id, w)| (id, w.used.clone()))
            .collect()
    }

    /// Carries out what worker `id`'s `pins` machine gave, as a worker's
    /// driver and its hold do.
    pub(super) fn pins_output(&mut self, id: WorkerId, o: pins::Output) {
        match o {
            pins::Output::Store(universe) => {
                self.workers.get_mut(&id).expect("a worker").stored = universe;
            }
            pins::Output::Ask {
                id: listing,
                to,
                after,
                all,
            } => {
                if !self.reaches(id, to) || self.lost() {
                    return;
                }
                let delay = 1 + self.rng.below(30);
                self.at(
                    delay,
                    Event::PinQuery {
                        from: id,
                        to,
                        id: listing,
                        after,
                        all,
                    },
                );
            }
            pins::Output::AskWorkers {
                id: listing, to, ..
            } => {
                if self.reaches(id, to) && !self.lost() {
                    let delay = 1 + self.rng.below(30);
                    let asks = Event::WorkersQuery {
                        from: id,
                        to,
                        id: listing,
                    };
                    self.at(delay, asks);
                }
            }
            // The voter takes the set named, then the worker has caught up.
            pins::Output::Learned(_) => {
                let w = self.workers.get_mut(&id).expect("a worker");
                if w.chosen.is_none() {
                    w.chosen = w.pins().hold_set(HOLD, |_| true).map(|p| p.set);
                }
                w.catching_up = false;
                self.input(id, Input::Pins(pins::Input::Stored));
            }
            // No worker of this world loses its state.
            pins::Output::Told { .. } | pins::Output::Unheard(_) => {}
            pins::Output::Settled | pins::Output::Grown => {}
        }
    }
}

/// Runs of growth from one worker to `n`; gives the seeds in which two
/// workers used the object on different sets, or a worker never could: all
/// of them, or the first one if a bug is planted.
fn grown(seeds: std::ops::Range<u64>, n: u64, crashes: bool, plant: Plant) -> Vec<(u64, String)> {
    let mut wrong = Vec::new();
    // `NOXERVE_SIM_SEEDS` runs more of them, from `NOXERVE_SIM_FIRST` on.
    let number = |name| std::env::var(name).ok().and_then(|s| s.parse().ok());
    let seeds = match number("NOXERVE_SIM_SEEDS") {
        Some(more) if plant == Plant::None => {
            let first = number("NOXERVE_SIM_FIRST").unwrap_or(0);
            first..first + more
        }
        _ => seeds,
    };
    for seed in seeds {
        if let Some(used) = run_one(seed, n, crashes, plant) {
            wrong.push((seed, used));
            if plant != Plant::None {
                break;
            }
        }
    }
    wrong
}

/// One run: what each worker used, if that is not one set for all.
fn run_one(seed: u64, n: u64, crashes: bool, plant: Plant) -> Option<String> {
    let mut bus = Bus::growth(seed, n, 4_000, crashes, plant);
    // A joiner may catch up late: it has several times as long as any needs,
    // and one that never ends is still found.
    let mut used = BTreeMap::new();
    for times in 1..=8 {
        bus.run(4_000 + times * 6 * 20 * view::ROUND_TICKS);
        used = bus.used();
        if plant != Plant::None || used.values().all(Option::is_some) {
            break;
        }
    }
    let sets: BTreeSet<_> = used.values().collect();
    (sets.len() != 1 || sets.contains(&None)).then(|| format!("{used:?}"))
}

/// A group grows from one worker to two, three and five, through lost,
/// duplicated and delayed messages, with joiners that start together or
/// apart and first uses of the one object on every side: before a worker
/// joins, after it was answered, or at once. Every worker uses it on one
/// set.
#[test]
fn a_group_that_grows_pins_one_set() {
    for n in [2, 3, 5] {
        assert_eq!(grown(0..30, n, false, Plant::None), [], "{n} workers");
    }
}

/// In one seed a worker catches up late. In two, a worker caught up through
/// one that goes down before anyone else has it in view: it waits for that
/// one, and all use one set once it is back.
#[test]
fn a_worker_whose_member_went_down_enters_once_it_is_back() {
    for (seed, n, crashes) in [(7_459, 5, false), (3_216, 3, true), (10_499, 3, true)] {
        let wrong = run_one(seed, n, crashes, Plant::None);
        assert_eq!(wrong, None, "seed {seed}");
    }
}

/// The same with workers that crash and restart, also while others catch up.
/// None joins while one is down.
#[test]
fn a_group_that_grows_through_crashes_pins_one_set() {
    for n in [2, 3, 5] {
        assert_eq!(grown(0..20, n, true, Plant::None), [], "{n} workers");
    }
}

/// Without that rule, a worker joins while the only worker pinned to a set
/// is down, and places a second set.
#[test]
fn a_group_that_breaks_the_rule_for_crashes_pins_two_sets() {
    assert!(!grown(0..400, 3, true, Plant::BreakRule).is_empty());
}

/// Joiners that settle without catching up place sets of their own.
#[test]
fn joiners_that_skip_the_catch_up_place_sets_of_their_own() {
    assert!(!grown(0..40, 3, false, Plant::SkipCatchUp).is_empty());
}

/// A worker that answers without adding the asker to its universe later
/// pins a set placed without it: it may use the object before the asker
/// enters its view.
#[test]
fn a_worker_that_forgets_its_asker_pins_a_second_set() {
    for n in [2, 3] {
        assert!(!grown(0..40, n, false, Plant::ForgetAsker).is_empty());
    }
}

/// Two workers that join at once and do not hear of each other pin two
/// sets.
#[test]
fn joiners_that_do_not_hear_of_each_other_pin_two_sets() {
    assert!(!grown(0..40, 3, false, Plant::NameNobody).is_empty());
}

#[test]
fn one_seed_gives_one_trace_of_a_growth() {
    for seed in 0..3 {
        let run = || {
            let mut bus = Bus::growth(seed, 3, 4_000, true, Plant::None);
            bus.run(8_000);
            bus.trace()
        };
        assert_eq!(run(), run(), "seed {seed}");
    }
}
