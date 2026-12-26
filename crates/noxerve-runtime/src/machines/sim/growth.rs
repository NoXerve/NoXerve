//! Groups that grow from one worker on the bus, and pin one set for one
//! object: the runs, the part of a hold or a register that uses the set,
//! and the bugs planted in it.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::super::{pins, view};
use super::{Bus, Event, Input, Rng, Worker, blobs};

mod drops;
#[cfg(test)]
mod promised;
mod votes;

pub(super) use votes::{End, Vote, VoterAnswer};

/// The one object the growth runs pin a set for.
pub(super) const HOLD: &str = "h";

/// The voters placement gives over `base`: the first `min(5, n)`, made
/// odd, by a score of each worker alone under `salt`, as rendezvous
/// placement ranks.
fn placed(salt: u64, base: &BTreeSet<WorkerId>) -> Vec<WorkerId> {
    let k = base.len().clamp(1, 5);
    let k = if k.is_multiple_of(2) { k - 1 } else { k };
    let mut set: Vec<WorkerId> = ranked(salt, base).into_iter().take(k).collect();
    set.sort_unstable();
    set
}

/// The workers of `base`, best first, by a score of each worker alone
/// under `salt`.
fn ranked(salt: u64, base: &BTreeSet<WorkerId>) -> Vec<WorkerId> {
    let mut ranked: Vec<WorkerId> = base.iter().copied().collect();
    ranked.sort_by_key(|&w| Rng(w ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5EED).next());
    ranked
}

/// A bug planted in the runs of a group that grows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Plant {
    None,
    /// Workers join while another is down: the operator rule that the
    /// agreed stem set is to replace is broken. What that leads to is the
    /// open case itself, two first sets while a set's only holder is down
    /// (docs/protocol.md, section 13, item 26, case 1), so the sweep counts
    /// it as item 26, not as a split: no shape tells it from a run without
    /// the bug, and seed 1657 ends the same way without it. Only the bound
    /// of item 26 over the sweep, and the tests that pin its seeds, see it.
    BreakRule,
    /// Joiners do not catch up.
    SkipCatchUp,
    /// A worker that is asked does not add the asker to its universe.
    ForgetAsker,
    /// Answers name no other worker and do not wait for newcomers: two
    /// workers that join at once do not hear of each other.
    NameNobody,
    /// A start that has not caught up asks only whom its own admission
    /// lists, not whom an earlier start was listed or asked.
    ForgetAsking,
    /// A candidate takes no answer of a voter pinned by moves as a refusal
    /// of its own first pin.
    IgnoreMoved,
    /// A candidate takes no answer of a voter that is not pinned and does
    /// not place the set as a refusal of its own first pin.
    IgnoreUnplaced,
    /// A candidate takes a voter's refusal of an epoch, which shows the
    /// voter pinned to the first set asked, as no sign of that pin: it
    /// counts no set in use for it, and places the set again as its
    /// universe grows.
    IgnorePromised,
    /// A candidate keeps asking a set a voter named once it is dead.
    KeepDeadNamed,
    /// A worker advertises its voter's pin before a majority granted it.
    AdvertiseUncertified,
    /// A voter keeps a first pin that a majority of its set refused,
    /// each pinned to another first set.
    KeepDeadPin,
    /// A program is told it cannot use the object as soon as most voters
    /// refused its set for good, also while its own voter is pinned to it.
    TellWhilePinned,
    /// An attempt under way goes on asking the voters of the set it began
    /// with once its worker uses another: only an idle candidate is
    /// replaced.
    StaleAttempt,
    /// A worker outside a dead first set, which placement gives it again,
    /// is never told: its voter refuses nothing, and it asks the set for
    /// ever.
    SilentNonVoter,
    /// A worker that knows two first sets in use asks and holds one of
    /// them all the same.
    HoldsKnowingTwoSets,
    /// A candidate takes a voter's late grant or refusal of an epoch, for
    /// a set it asked before, as a pin of the set it asks now: two sets in
    /// use, where one is, and its program is told so.
    NamesByCurrent,
    /// A worker that knows one first set in use asks its own pin all the
    /// same, and its voter grants that pin.
    AsksOwnPastOneInUse,
    /// A pinned voter stands on the set its worker held on or was shown a
    /// certificate of, also one that grew since, and refuses its own pin.
    PinnedStandsOnShown,
    /// A voter pinned to a set of another lineage, first or moved to,
    /// answers a move's `look` with `ready`, and the move goes into a set
    /// of its members.
    MovesIntoAHeldName,
    /// A worker whose answer was not complete never sends the completed
    /// one: the asker waits for it.
    DropPush,
}

impl Bus {
    /// A group that grows: worker 1 starts alone; workers `2..=n` start
    /// later, each at a time the seed picks, two of them often at once, and
    /// join it. Every worker first uses the one object at a time of its
    /// own, from before another joins to long after. Any worker may crash
    /// until `calm`, if `crashes`, and come back soon, much later, or never.
    pub(super) fn growth(seed: u64, n: u64, calm: u64, crashes: bool, plant: Plant) -> Self {
        let mut bus = Bus::new(seed, 0, calm);
        bus.calling = false;
        bus.crashes = crashes;
        bus.lasting = crashes;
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
        // The founder starts a group the first time; started again, it
        // joins through a worker in the group, as an operator starts it with
        // the address of one that runs. If no other is in a group, it starts
        // the group again, as its founding rule says, and the others join it.
        let by = match id {
            1 => self.member_up(id),
            _ => Some(self.admitter(id)),
        };
        // Started again, it starts a second group while others are up in a
        // group of their own that it cannot see, until starting a group is
        // explicit and happens once.
        let again = self.workers[&id].incarnation > 1;
        if id == 1 && by.is_none() && again && self.workers.iter().any(|(&x, w)| x != id && w.up) {
            let (now, w) = (self.now, self.workers.get_mut(&id).expect("a worker"));
            w.vote.refound(now, w.incarnation);
        }
        // Its data directory gives the start its universe and its mark of
        // not having caught up before any admission: a start that waits
        // for one grants as that mark says.
        let skip = self.plant == Plant::SkipCatchUp;
        let w = self.workers.get_mut(&id).expect("a worker");
        w.vote.begin(self.now);
        let (stored, catching_up) = (w.stored.clone(), w.catching_up && !skip);
        if let Some(p) = w.core.machine.pins.as_mut() {
            p.restore(stored, catching_up);
        }
        // Only a worker that runs admits: while the one it joins through is
        // down, it asks again, as a worker's join does.
        if let Some(b) = by.filter(|b| !self.workers[b].up) {
            let w = self.workers.get_mut(&id).expect("a worker");
            w.by = Some(b);
            let start = w.incarnation;
            // Not admitted, it is in no group: its first view is not
            // complete.
            w.core.machine.view = Some(super::view_machine(id, start, Some(vec![b])));
            self.at(50, Event::Admit { id, start });
            return;
        }
        let members = by.map(|by| self.workers[&by].pins().view());
        let w = self.workers.get_mut(&id).expect("a worker");
        w.by = by;
        // As a worker's start does: its first view is complete only once it
        // knows of every member its admission listed.
        if let Some(members) = members.clone().filter(|_| !self.calling) {
            w.core.machine.view = Some(super::view_machine(id, w.incarnation, Some(members)));
        }
        if let Some(members) = members.clone() {
            self.input(id, Input::Pins(pins::Input::Seen(members)));
        }
        if catching_up {
            // Stored before the first question: whom this admission lists,
            // with whom earlier starts were listed and asked.
            let w = self.workers.get_mut(&id).expect("a worker");
            if self.plant == Plant::ForgetAsking {
                w.catch_up_list.clear();
            }
            let listed = members.clone().unwrap_or_default();
            let asked = w.catch_up_list.iter().copied();
            let members = pins::Pins::catch_up_asks(id, &listed, asked);
            w.catch_up_list = members.iter().copied().collect();
            self.input(
                id,
                Input::Pins(pins::Input::CatchUp {
                    declares: true,
                    members,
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

    /// A worker other than `id` that is up and in a group, if any.
    fn member_up(&self, id: WorkerId) -> Option<WorkerId> {
        let joined = |x: &Worker| {
            let view = x.core.machine.view.as_ref();
            view.is_some_and(|v| v.membership().is_joined())
        };
        let mut up = self.workers.iter().filter(|(w, x)| **w != id && x.up);
        up.find(|(_, x)| joined(x) && !self.calling)
            .map(|(w, _)| *w)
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

    /// Whether worker `id`, which has not used the object, waits for worker
    /// `gone`, as the runtime library tells its program: it has not caught
    /// up, and waits for `gone`'s answer; it joins through `gone`, which
    /// went down before its view was complete; or the set it asks has no
    /// majority, and would have one if `gone` and those that wait for it
    /// answered; its program is told which members do not answer. One that has not
    /// started waits for an operator, who starts no worker while another is
    /// down.
    pub(super) fn waits_for(&self, id: WorkerId, gone: WorkerId) -> bool {
        let w = &self.workers[&id];
        if !w.up {
            // Not started: the rule for operators holds it back while
            // `gone` is down.
            return !self.may_join(id);
        }
        let p = w.pins();
        // Started through `gone`, it is not in a group yet.
        if w.by == Some(gone) && !p.is_settled() {
            return true;
        }
        // Catching up, it is told whom it waits for only while it knows no
        // set to ask; one that knows a set asks it.
        if p.is_catching_up() && self.set_known(id).is_none() {
            return self.catch_up_waits(id, gone);
        }
        // The set it asks, or, before it asks, the one its voter is pinned
        // to, which an attempt would ask.
        let pinned = w.chosen.as_ref().filter(|_| w.asking.0.is_empty());
        let set = pinned.unwrap_or(&w.asking.0);
        // Those whose catch-up waits for `gone`, and `gone` itself, answer
        // nothing.
        let blocked =
            |m: &WorkerId| *m == gone || (self.workers[m].up && self.catch_up_waits(*m, gone));
        // Those that grant it: up, waiting for nobody, and pinned to no
        // other set; not pinned, one whose worker used no other set. A
        // voter's pin, not the set its worker used, says what it grants: a
        // worker uses the one first set in use it knows, also while its
        // voter is pinned to another (rule 3).
        let grants = |m: &WorkerId| {
            let x = &self.workers[m];
            let other = x
                .chosen
                .as_ref()
                .or(x.used.as_ref())
                .is_some_and(|s| s != set);
            // Unpinned, it grants only a set it places (rule 1).
            let fits = || placed(self.salt, &x.pins().base(set)) == *set;
            let refused = x.chosen.is_none() && (x.vote.refuses(set) || !fits());
            x.up && !other && !refused && !x.pins().is_catching_up()
        };
        // It has no majority, and would have one if those answered.
        let (granting, waiting) = (
            set.iter().filter(|m| grants(m)).count(),
            set.iter().filter(|m| blocked(m)).count(),
        );
        granting <= set.len() / 2 && granting + waiting > set.len() / 2
    }

    /// Whether worker `id` catches up, and its catch-up waits for `gone`:
    /// its join does, it awaits `gone`'s answer, or it is blocked.
    fn catch_up_waits(&self, id: WorkerId, gone: WorkerId) -> bool {
        let w = &self.workers[&id];
        let p = w.pins();
        let join = w.by == Some(gone) && !p.is_settled();
        p.is_catching_up() && (join || p.awaited().contains(&gone) || self.catch_up_blocked(id))
    }

    /// Whether worker `id` catches up and is told whom its catch-up waits
    /// for, as `Replicas::catch_up_blocked` tells it: each of them is out of
    /// its membership view, or answered in part, as it waits for others
    /// itself.
    pub(super) fn catch_up_blocked(&self, id: WorkerId) -> bool {
        let w = &self.workers[&id];
        let p = w.pins();
        let view = w.core.machine.view.as_ref().map(|v| v.membership().view());
        let seen = |x: &WorkerId| view.as_ref().is_some_and(|v| v.members().contains(x));
        let (awaited, partly) = (p.awaited(), p.cannot_answer());
        let stuck = |x: &WorkerId| !seen(x) || partly.contains(x);
        p.is_catching_up() && !awaited.is_empty() && awaited.iter().all(stuck)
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
                self.workers
                    .get_mut(&id)
                    .expect("a worker")
                    .catch_up_list
                    .insert(to);
                if !self.reaches(id, to) {
                    return self.unsent(id, to);
                }
                if self.lost() {
                    return self.close(id, to);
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
                if !self.reaches(id, to) {
                    return self.unsent(id, to);
                }
                if self.lost() {
                    return self.close(id, to);
                }
                let delay = 1 + self.rng.below(30);
                let asks = Event::WorkersQuery {
                    from: id,
                    to,
                    id: listing,
                };
                self.at(delay, asks);
            }
            // The voter takes the set named, then the worker has caught up.
            pins::Output::Learned(_) => {
                let w = &self.workers[&id];
                let learned = w.pins().hold_set(HOLD, |_| true);
                if let Some(p) = learned.filter(|_| w.chosen.is_none()) {
                    self.learned(id, p.set, p.from);
                }
                let w = self.workers.get_mut(&id).expect("a worker");
                w.catching_up = false;
                self.input(id, Input::Pins(pins::Input::Stored));
            }
            // No worker of this world loses its state.
            pins::Output::Told { .. } | pins::Output::Unheard(_) => {}
            // Caught up: the stored list goes.
            pins::Output::Settled => self
                .workers
                .get_mut(&id)
                .expect("a worker")
                .catch_up_list
                .clear(),
            pins::Output::Grown => {}
            pins::Output::Push(asker) if self.plant != Plant::DropPush => self.push(id, asker),
            pins::Output::Push(_) => {}
        }
    }
}

/// Runs of growth from one worker to `n`; gives the seeds that break a
/// law, or in which a worker never could use the object without a told
/// reason: all of them, or the first one if a bug is planted.
fn grown(seeds: std::ops::Range<u64>, n: u64, crashes: bool, plant: Plant) -> Vec<(u64, String)> {
    swept(seeds, n, crashes, plant).0
}

/// What a sweep gives: the runs that went wrong, and those that split in
/// one of the two shapes of protocol item 26, case 1, without a planted
/// bug, each with its seed.
type Swept = (Vec<(u64, String)>, Vec<(u64, String)>);

/// The seeds a sweep runs: `seeds`, or, without a planted bug,
/// `NOXERVE_SIM_SEEDS` of them from `NOXERVE_SIM_FIRST` on.
fn seeds_run(seeds: std::ops::Range<u64>, plant: Plant) -> std::ops::Range<u64> {
    let number = |name| std::env::var(name).ok().and_then(|s| s.parse().ok());
    match number("NOXERVE_SIM_SEEDS") {
        Some(more) if plant == Plant::None => {
            let first = number("NOXERVE_SIM_FIRST").unwrap_or(0);
            first..first + more
        }
        _ => seeds,
    }
}

/// The runs of [`grown`] that went wrong, and those that split in one of
/// the two shapes of protocol item 26, case 1, without a planted bug.
fn swept(seeds: std::ops::Range<u64>, n: u64, crashes: bool, plant: Plant) -> Swept {
    let (mut wrong, mut item_26) = (Vec::new(), Vec::new());
    for seed in seeds_run(seeds, plant) {
        let end = ended(seed, n, crashes, plant).end();
        if let (Plant::None, End::Item26(why)) = (plant, &end) {
            item_26.push((seed, why.clone()));
        } else if let Some(used) = wrong_end(end, plant) {
            wrong.push((seed, used));
            if plant != Plant::None {
                break;
            }
        }
    }
    (wrong, item_26)
}

/// The most runs of the shapes of item 26, case 1, that a sweep of 10,000
/// seeds of one size may count. The nights so far counted at most six, at
/// three workers that crash, and none at two or five; four thousand seeds
/// of each size from two to five counted one or two. Twice the most seen
/// leaves room for a night of bad luck, while a bug that the two shapes
/// take in, as a worker that forgets its asker was taken in once every
/// sixty seeds, counts many times more.
const ITEM_26_PER_10_000: usize = 12;

/// Every size of a sweep, also once one went wrong: what went wrong, by
/// size, each run of the shapes of item 26, case 1, and, as wrong, more of
/// them than [`ITEM_26_PER_10_000`] allows.
fn sizes(seeds: std::ops::Range<u64>, crashes: bool) -> Vec<(u64, Vec<(u64, String)>)> {
    let mut wrong = Vec::new();
    for n in [2, 3, 5] {
        let (mut bad, item_26) = swept(seeds.clone(), n, crashes, Plant::None);
        for (seed, why) in &item_26 {
            println!("{n} workers, seed {seed}: item 26, {why}");
        }
        let count = seeds_run(seeds.clone(), Plant::None).count();
        let most = (count * ITEM_26_PER_10_000).div_ceil(10_000);
        println!(
            "{n} workers: wrong {}, known, item 26 {} of at most {most}",
            bad.len(),
            item_26.len()
        );
        if item_26.len() > most {
            let seeds: Vec<u64> = item_26.iter().map(|(seed, _)| *seed).collect();
            let many = format!(
                "{} runs of item 26, more than {most}: {seeds:?}",
                seeds.len()
            );
            bad.push((seeds[0], many));
        }
        if !bad.is_empty() {
            wrong.push((n, bad));
        }
    }
    wrong
}

/// One run, to its end.
fn ended(seed: u64, n: u64, crashes: bool, plant: Plant) -> Bus {
    let mut bus = Bus::growth(seed, n, 4_000, crashes, plant);
    // A joiner may catch up late, and a worker come back late: they have
    // several times as long as any needs, and one that never ends is still
    // found.
    for times in 1..=8 {
        bus.run(4_000 + times * 6 * 20 * view::ROUND_TICKS);
        if bus.used().values().all(Option::is_some) {
            break;
        }
    }
    bus
}

/// One run: how it broke a law, or why a worker waits without a reason
/// its program is told. A bug planted that only stalls is found by such a
/// wait, one that splits by a broken law.
fn run_one(seed: u64, n: u64, crashes: bool, plant: Plant) -> Option<String> {
    wrong_end(ended(seed, n, crashes, plant).end(), plant)
}

/// What is wrong with a run that ended so, if anything.
fn wrong_end(end: End, plant: Plant) -> Option<String> {
    match end {
        End::Split(why) | End::Item26(why) | End::Mistold(why) => Some(why),
        End::Untold(why) if matches!(plant, Plant::None | Plant::DropPush) => Some(why),
        End::Told(why) | End::Untold(why) if plant == Plant::KeepDeadPin => Some(why),
        _ => None,
    }
}

/// A group grows from one worker to two, three and five, through lost,
/// duplicated and delayed messages, with joiners that start together or
/// apart and first uses of the one object on every side: before a worker
/// joins, after it was answered, or at once. Every worker uses it on one
/// set.
#[test]
fn a_group_that_grows_pins_one_set() {
    assert_eq!(sizes(0..30, false), []);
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

/// The same with workers that crash at any time, also while others catch
/// up, and come back soon, much later, or, one of a run, never. None joins
/// while one is down. Where one never comes back, every worker that has not
/// used the object waits for it, for a reason its program is told.
#[test]
fn a_group_that_grows_through_crashes_pins_one_set() {
    assert_eq!(sizes(0..20, true), []);
}

/// Without that rule, a worker joins while the only worker pinned to a set
/// is down, and places a second set. Seed 1657, the one run here that
/// splits, splits the same way without the bug: item 26, case 1.
#[test]
fn a_group_that_breaks_the_rule_for_crashes_pins_two_sets() {
    assert!(!grown(1_600..1_700, 3, true, Plant::BreakRule).is_empty());
}

/// Joiners that settle without catching up place sets of their own: in
/// seed 208080034 of three, [1] and [1, 2, 3].
#[test]
fn joiners_that_skip_the_catch_up_place_sets_of_their_own() {
    assert!(!grown(208_080_034..208_080_035, 3, true, Plant::SkipCatchUp).is_empty());
}

/// A worker that answers without adding the asker to its universe later
/// pins a set placed without it: it may use the object before the asker
/// enters its view. It does once a worker crashes while others catch up.
#[test]
fn a_worker_that_forgets_its_asker_pins_a_second_set() {
    assert!(!grown(0..60, 3, true, Plant::ForgetAsker).is_empty());
}

/// A worker whose answer was not complete and that never sends the
/// completed one leaves its asker waiting, untold: the asker does not ask
/// again, as no event says the answer is lost.
#[test]
fn an_answer_not_complete_is_completed_by_a_push() {
    assert!(!grown(0..40, 3, false, Plant::DropPush).is_empty());
}

/// Two workers that join at once and do not hear of each other pin two
/// sets, once one crashes while the other catches up.
#[test]
fn joiners_that_do_not_hear_of_each_other_pin_two_sets() {
    let seeds = 208_071_081..208_071_082;
    assert!(!grown(seeds, 3, true, Plant::NameNobody).is_empty());
}

/// Two workers join at once, and the one that admitted them goes down
/// before it gave the second the first one's address. The first settles
/// on a universe without the second and uses a set of one, [2], then goes
/// down for good. The second had not caught up when it crashed, comes back
/// knowing nothing of 2, and uses [1, 2, 3] with 1: protocol item 26,
/// case 1, which the agreed stem set closes. The sweeps count this shape,
/// and the set of one alone (below), apart.
#[test]
fn a_joiner_that_comes_back_knowing_nothing_of_a_set_of_one_pins_a_second() {
    let end = ended(208_071_005, 3, true, Plant::None).end();
    assert!(matches!(end, End::Item26(_)), "{end:?}");
}

/// Case 1 with a set of one alone: in seed 208081015 of three workers, 2
/// and 3 join at once, and 3 goes down before it caught up. Workers 1 and
/// 2 pin [1, 2, 3] and hold on it while 3 is down, then go down for good.
/// Worker 3 comes back knowing nothing of their pin, and uses [3]. It
/// counts apart, as item 26; had the member of the set of one been there
/// as the other set was pinned, the split would count as one.
#[test]
fn a_set_of_one_beside_a_set_pinned_while_its_member_was_away_is_case_1() {
    let mut bus = ended(208_081_015, 3, true, Plant::None);
    let end = bus.end();
    assert!(matches!(end, End::Item26(_)), "{end:?}");
    bus.place_at_pins(3);
    let end = bus.end();
    assert!(matches!(end, End::Split(_)), "{end:?}");
}

/// A worker started again joins through a member whose view still lists
/// one that then goes down for good; the group buries it before the
/// worker's membership joins, which then has no record of it, and the
/// worker's first view waits for it, untold: worker 4 in seed 208070141.
/// Until the program is told of such a member, the sweep counts this
/// shape, and only this one, apart.
#[test]
fn a_member_buried_before_a_join_holds_the_first_view_back() {
    let end = ended(208_070_141, 4, true, Plant::None).end();
    assert!(matches!(end, End::Known(_)), "{end:?}");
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

/// Worker 3 alone pins a set of one, [3], and worker 1 uses the object on
/// it. Worker 5, admitted with a list that names 3, crashes before it has
/// caught up; then 3 crashes, and 5 comes back while 3 is down, admitted
/// with a list that names 3 no more. 5 asks 3 all the same, as its first
/// start stored, and 1 names [3] to whoever asks it for another set: none
/// grants a second set.
#[test]
fn a_joiner_that_comes_back_while_the_only_holder_is_down_waits_for_it() {
    assert_eq!(run_one(166, 5, true, Plant::None), None);
}

/// Seed 208080101 of four: worker 4 holds [4] alone while 1 is down, and
/// goes down; 1 and 3 hold [1, 3, 4] while it is down (item 26, case 1).
/// Worker 2 joins through 4 once it is back, takes [4] from its answer as
/// it catches up, and learns [1, 3, 4] from 1 and 3: knowing two first
/// sets in use, it holds neither, and its program is told (rule 3).
/// Holding [4] all the same, it would extend one side of the split.
#[test]
fn a_worker_that_knows_two_first_sets_in_use_holds_neither() {
    let end = ended(208_080_101, 4, true, Plant::None).end();
    assert!(matches!(end, End::Item26(_)), "{end:?}");
    let end = ended(208_080_101, 4, true, Plant::HoldsKnowingTwoSets).end();
    assert!(matches!(end, End::Split(_)), "{end:?}");
}

/// Counts of a sweep, per size and planted bug: the runs that split, those
/// where a worker waits for a told reason, those where one waits without
/// in a known shape (item 26, a buried member, a second group), and those where one waits
/// without, with their seeds, and the runs in which a voter dropped a
/// first pin (rule 7). `NOXERVE_SIM_FIRST` and `NOXERVE_SIM_SEEDS` give
/// the seeds. Without a planted bug, none may split, wait untold or be
/// told too soon, nor more than [`ITEM_26_PER_10_000`] end in item 26.
///
/// The nightly sweep runs in shards, and the bound of item 26 is one of the
/// whole sweep: a shard of 250 seeds would round it up to one run. With
/// `NOXERVE_SIM_ITEM_26_TO` set, each shard writes there, per size, its
/// seeds, its runs of item 26 and the bound per 10,000 seeds, one line
/// each, and leaves the bound to the job that adds the shards up.
#[test]
#[ignore = "a sweep of thousands of seeds"]
fn growth_counts() {
    let number = |name| std::env::var(name).ok().and_then(|s| s.parse::<u64>().ok());
    let first = number("NOXERVE_SIM_FIRST").unwrap_or(1_000);
    let seeds = first..first + number("NOXERVE_SIM_SEEDS").unwrap_or(4_000);
    let shard_to = std::env::var("NOXERVE_SIM_ITEM_26_TO").ok();
    let mut item_26_lines = String::new();
    let plants = [
        Plant::None,
        Plant::BreakRule,
        Plant::SkipCatchUp,
        Plant::ForgetAsker,
        Plant::NameNobody,
        Plant::ForgetAsking,
        Plant::IgnoreMoved,
        Plant::IgnoreUnplaced,
        Plant::IgnorePromised,
        Plant::KeepDeadNamed,
        Plant::AdvertiseUncertified,
        Plant::KeepDeadPin,
        Plant::TellWhilePinned,
        Plant::StaleAttempt,
        Plant::SilentNonVoter,
        Plant::HoldsKnowingTwoSets,
        Plant::NamesByCurrent,
        Plant::AsksOwnPastOneInUse,
        Plant::PinnedStandsOnShown,
        Plant::MovesIntoAHeldName,
    ];
    let mut wrong = Vec::new();
    // Groups of seven and nine, where first sets can outlive a drop,
    // without planted bugs.
    let runs = (2..=5).flat_map(|n| plants.map(|p| (n, p)));
    for (n, plant) in runs.chain([(7, Plant::None), (9, Plant::None)]) {
        let (mut split, mut told, mut known, mut untold) = (Vec::new(), 0, Vec::new(), Vec::new());
        let (mut item_26, mut refounded) = (Vec::new(), Vec::new());
        let (mut dropped, mut mistold) = (0, Vec::new());
        // Seeds told for a catch-up, and for a dead set, apart from a
        // worker gone for good: some of each, to pin in tests.
        let (mut catching_up, mut dead) = (Vec::new(), Vec::new());
        for seed in seeds.clone() {
            let bus = ended(seed, n, true, plant);
            dropped += usize::from(bus.drops() > 0);
            match bus.end() {
                End::Whole => {}
                End::Split(_) => split.push(seed),
                End::Item26(_) => item_26.push(seed),
                End::Told(what) => {
                    told += 1;
                    let some = |w: &str| !what.contains(&format!("{w} []"));
                    if some("catching up") && catching_up.len() < 10 {
                        catching_up.push(seed);
                    }
                    if some("dead set") && dead.len() < 10 {
                        dead.push(seed);
                    }
                }
                End::Known(_) => known.push(seed),
                End::Refounded(_) => refounded.push(seed),
                End::Untold(_) => untold.push(seed),
                End::Mistold(_) => mistold.push(seed),
            }
        }
        println!(
            "COUNTS n {n} {plant:?}: split {} {split:?} split, known (item 26) {} {item_26:?} \
             told {told} untold, known (buried) {} {known:?} known (refounded) {} {refounded:?} \
             untold {} {untold:?}, runs with a dropped pin {dropped}, mistold {} {mistold:?}, \
             told for a catch-up {catching_up:?}, for a dead set {dead:?}",
            split.len(),
            item_26.len(),
            known.len(),
            refounded.len(),
            untold.len(),
            mistold.len()
        );
        if plant == Plant::None {
            let count = seeds.clone().count();
            let most = (count * ITEM_26_PER_10_000).div_ceil(10_000);
            let many = (shard_to.is_none() && item_26.len() > most)
                .then(|| format!("item 26 {item_26:?}"));
            item_26_lines.push_str(&format!(
                "{n} {count} {} {ITEM_26_PER_10_000}\n",
                item_26.len()
            ));
            let bad = [(split, "split"), (untold, "untold"), (mistold, "mistold")];
            let bad = bad.into_iter().filter(|(s, _)| !s.is_empty());
            let bad = bad.map(|(s, what)| format!("{what} {s:?}")).chain(many);
            wrong.extend(bad.map(|what| format!("{n} workers: {what}")));
        }
    }
    if let Some(to) = shard_to {
        std::fs::write(&to, item_26_lines).expect("the counts of item 26 are written");
    }
    assert!(wrong.is_empty(), "without a planted bug: {wrong:?}");
}

/// A voter not pinned, whose placement does not give the set asked, never
/// pins it, and its answer counts as a refusal of the candidate's first
/// pin. Counting no such voter, a candidate in seed 208130164 of five
/// waits for ever on a set its voters will not pin, and its program is not
/// told; without the bug the run ends right.
#[test]
fn a_first_set_every_voter_refused_for_good_is_told() {
    let end = ended(208_130_164, 5, true, Plant::None).end();
    assert!(matches!(end, End::Whole | End::Told(_)), "{end:?}");
    let end = ended(208_130_164, 5, true, Plant::IgnoreUnplaced).end();
    assert!(matches!(end, End::Untold(_)), "{end:?}");
}

/// A voter still pinned to the set that the asked one grew from missed
/// the move: the candidate installs it (rule 6), as the runtime's does.
/// Without that, seed 4499 asks for ever.
#[test]
fn a_voter_left_behind_by_a_move_is_installed() {
    assert_eq!(run_one(4_499, 4, true, Plant::None), None);
}

/// A start takes its stored universe and its mark of not having caught up
/// before anything else, as a worker's start does (the mesh restores the
/// pins before the first step): also one that waits to be admitted while
/// the member it joins through is down.
#[test]
fn a_start_takes_its_stored_pins_before_it_is_admitted() {
    let mut bus = Bus::growth(0, 2, 4_000, false, Plant::None);
    let mut t = 0;
    while !(bus.workers[&2].up && bus.workers[&2].catching_up && !bus.workers[&2].stored.is_empty())
    {
        t += 10;
        assert!(t < 4_000, "worker 2 never catches up");
        bus.run(t);
    }
    let stored = bus.workers[&2].stored.clone();
    bus.handle(Event::Crash(1));
    bus.handle(Event::Crash(2));
    bus.handle(Event::Restart(2));
    assert!(!bus.workers[&1].up && bus.workers[&2].by == Some(1));
    let p = bus.workers[&2].pins();
    assert!(p.is_catching_up());
    assert_eq!(p.universe(), stored);
}

/// A candidate whose voter is not pinned asks a set that a voter named,
/// and that its voters now refuse for good: it places again, and is told
/// once that gives the dead set too. In seed 208071911 every worker's
/// program is told so; asking the named set for ever, workers 1 and 4
/// never are.
#[test]
fn a_candidate_places_again_once_a_set_named_to_it_is_dead() {
    let end = ended(208_071_911, 4, true, Plant::None).end();
    assert!(matches!(end, End::Told(_)), "{end:?}");
    let end = ended(208_071_911, 4, true, Plant::KeepDeadNamed).end();
    assert!(matches!(end, End::Untold(_)), "{end:?}");
}

/// In seed 208080017 of four, most voters of worker 3's first set
/// [1, 2, 3] refuse it for good while worker 3's own voter is still pinned
/// to it, and its program hears nothing then: the voter drops the set on
/// the same answers, and all use one set. Told at once, as the runtime
/// once did, it would hear that it cannot use the object until a person
/// forces it, while the drop heals it.
#[test]
fn a_program_is_not_told_while_its_voter_still_holds_the_set() {
    assert_eq!(run_one(208_080_017, 4, true, Plant::None), None);
    let end = ended(208_080_017, 4, true, Plant::TellWhilePinned).end();
    assert!(matches!(end, End::Mistold(_)), "{end:?}");
}

/// A candidate that uses another set while its attempt is under way: the
/// runtime's `refresh` replaces the attempt, and the new one asks the
/// voters of the set used now. An attempt that went on asking the voters
/// it began with, under the new set's name, counts a majority of them as
/// one of the new set: in seed 208080207 of three, worker 2 holds [2],
/// with voter 3 of the set its attempt began with counted for it, beside
/// [1, 2, 3].
#[test]
fn an_attempt_asks_the_voters_of_the_set_its_worker_uses_now() {
    assert_eq!(ended(208_080_207, 3, true, Plant::None).end(), End::Whole);
    let end = ended(208_080_207, 3, true, Plant::StaleAttempt).end();
    assert!(matches!(end, End::Split(_)), "{end:?}");
}

/// Each of these plants is found as the nightly sweep counts: as a split,
/// or a program told wrongly. That sweep counts the two shapes of item 26,
/// case 1, apart, while the plant tests above count them as found; a plant
/// found only as item 26 would pass the sweep. A worker that forgets its
/// asker was found only so, as a set of one its member placed without the
/// workers that had asked it, until the shape asked that the member placed
/// it over every worker it knew of. Breaking the rule for crashes is not
/// here: seed 1657, the one its test finds, ends as item 26 without the
/// bug too.
#[test]
fn plants_are_found_as_the_nightly_sweep_counts() {
    let cases = [
        (Plant::SkipCatchUp, 3, 208_080_034..208_080_035, true),
        (Plant::ForgetAsker, 3, 50..60, true),
        (Plant::NameNobody, 3, 208_071_081..208_071_082, true),
        (Plant::StaleAttempt, 3, 208_080_207..208_080_208, true),
    ];
    for (plant, n, seeds, crashes) in cases {
        let mut item_26 = Vec::new();
        let found = seeds.clone().any(|seed| {
            let end = ended(seed, n, crashes, plant).end();
            if matches!(end, End::Item26(_)) {
                item_26.push(seed);
            }
            matches!(end, End::Split(_) | End::Mistold(_))
        });
        assert!(
            found,
            "{plant:?}: no split in {seeds:?}, item 26 in {item_26:?}"
        );
    }
}

/// Plants that only `growth_counts` ran, which asserts nothing: a worker
/// that advertises its voter's pin before a majority granted it leaves a
/// worker of seed 208073818 of five asking that set untold, where without
/// the bug it is told (one seed in 10,000 since a refusal for an epoch
/// names the set; the scripted tests of `votes` show it directly, and a
/// move into the set of another lineage, which the sweep no longer
/// reaches). A voter that keeps a first pin a majority of its
/// set refused leaves seed 208080156's workers 1 and 2 of four waiting
/// untold, where without the bug they are told of a worker gone for good.
/// A start that has not caught up and asks only whom its own admission
/// lists, not whom its earlier start asked, splits seed 208072460 of four;
/// and joins while a worker is down end seed 208070180 of four as item 26.
/// Each of the others ends whole without the bug.
#[test]
fn plants_only_counted_are_found() {
    assert_eq!(ended(208_072_460, 4, true, Plant::None).end(), End::Whole);
    let end = ended(208_072_460, 4, true, Plant::ForgetAsking).end();
    assert!(matches!(end, End::Split(_)), "{end:?}");
    assert_eq!(ended(208_070_180, 4, true, Plant::None).end(), End::Whole);
    let end = ended(208_070_180, 4, true, Plant::BreakRule).end();
    assert!(matches!(end, End::Item26(_)), "{end:?}");
    let end = ended(208_073_818, 5, true, Plant::None).end();
    assert!(matches!(end, End::Told(_)), "{end:?}");
    let end = ended(208_073_818, 5, true, Plant::AdvertiseUncertified).end();
    assert!(matches!(end, End::Untold(_)), "{end:?}");
    let end = ended(208_080_156, 4, true, Plant::None).end();
    assert!(matches!(end, End::Told(_)), "{end:?}");
    let end = ended(208_080_156, 4, true, Plant::KeepDeadPin).end();
    assert!(matches!(end, End::Untold(_)), "{end:?}");
}
