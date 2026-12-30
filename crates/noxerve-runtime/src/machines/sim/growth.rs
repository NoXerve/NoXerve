//! Groups that grow from one worker on the bus, and pin one set for one
//! object: the runs, the part of a hold or a register that uses the set,
//! and the bugs planted in it.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::super::{pins, view};
use super::{Bus, Event, Input, Rng, Worker, blobs};

mod drops;
mod join;
mod votes;

pub(super) use join::Joining;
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
    /// the bug, which may end the same way. Only the bound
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

    /// Whether worker `id`, which has not used the object, waits for the
    /// workers `gone`, whose starts are over for good, as the runtime
    /// library tells its program: it has not caught up, and waits for an
    /// answer of one of them; it joins through one of them, which went down
    /// before its view was complete; or the set it asks has no majority,
    /// and would have one if they and those that wait for them answered;
    /// its program is told which members do not answer. One that has not
    /// started waits for an operator, who starts no worker while another is
    /// down.
    pub(super) fn waits_for(&self, id: WorkerId, gone: &[WorkerId]) -> bool {
        let w = &self.workers[&id];
        if !w.up {
            // Not started: the rule for operators holds it back while
            // `gone` is down.
            return !self.may_join(id);
        }
        let p = w.pins();
        // Started through one of them, it is not in a group yet.
        if self.joins_through(id, gone) {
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
        // Those whose catch-up or join waits for them, and they themselves,
        // answer nothing.
        let blocked = |m: &WorkerId| {
            let waits = || self.catch_up_waits(*m, gone) || self.joins_through(*m, gone);
            gone.contains(m) || (self.workers[m].up && waits())
        };
        // Those that grant it: up and let in by its door, waiting for
        // nobody, and pinned to no other set; not pinned, one whose worker
        // used no other set. A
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
            x.up && x.let_in && !other && !refused && !x.pins().is_catching_up()
        };
        // It has no majority, and would have one if those answered.
        let (granting, waiting) = (
            set.iter().filter(|m| grants(m)).count(),
            set.iter().filter(|m| blocked(m)).count(),
        );
        granting <= set.len() / 2 && granting + waiting > set.len() / 2
    }

    /// Whether worker `id` catches up, and its catch-up waits for one of
    /// `gone`: its join does, it awaits an answer of one, or it is blocked.
    fn catch_up_waits(&self, id: WorkerId, gone: &[WorkerId]) -> bool {
        let p = self.workers[&id].pins();
        let awaits = p.awaited().iter().any(|a| gone.contains(a));
        p.is_catching_up() && (self.joins_through(id, gone) || awaits || self.catch_up_blocked(id))
    }

    /// Whether worker `id` started through one of `gone`, and is not in a
    /// group yet.
    fn joins_through(&self, id: WorkerId, gone: &[WorkerId]) -> bool {
        let w = &self.workers[&id];
        w.by.is_some_and(|b| gone.contains(&b)) && !w.pins().is_settled()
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
            pins::Output::Store(grown) => {
                let stored = &mut self.workers.get_mut(&id).expect("a worker").stored;
                stored.extend(grown);
                stored.sort_unstable();
                stored.dedup();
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
                    return self.break_link(id, to);
                }
                let delay = 1 + self.rng.below(30);
                let ask = Event::PinQuery {
                    from: id,
                    to,
                    id: listing,
                    after,
                    all,
                    pushed: false,
                    life: self.life(id, to),
                };
                self.post(id, to, delay, ask);
            }
            pins::Output::AskWorkers {
                id: listing,
                to,
                universe,
                view,
                ..
            } => {
                if !self.reaches(id, to) {
                    return self.unsent(id, to);
                }
                if self.lost() {
                    return self.break_link(id, to);
                }
                let delay = 1 + self.rng.below(30);
                let asks = Event::WorkersQuery {
                    from: id,
                    to,
                    id: listing,
                    universe,
                    view,
                    life: self.life(id, to),
                };
                self.post(id, to, delay, asks);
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
        End::Untold(why)
        | End::Unadmitted {
            back: true,
            down: false,
            why,
        }
        | End::Waiting {
            back: true,
            down: false,
            why,
        } if matches!(plant, Plant::None | Plant::DropPush) => Some(why),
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
/// is down, and places a second set: in seed 8457 of three, [3] beside
/// [1, 2, 3], in the shape of item 26, case 1. Without the bug the run
/// ends right.
#[test]
fn a_group_that_breaks_the_rule_for_crashes_pins_two_sets() {
    assert!(!grown(8_457..8_458, 3, true, Plant::BreakRule).is_empty());
    assert_eq!(run_one(8_457, 3, true, Plant::None), None);
}

/// Joiners that settle without catching up place sets of their own: in
/// seed 16 of three, [1] and [3].
#[test]
fn joiners_that_skip_the_catch_up_place_sets_of_their_own() {
    assert!(!grown(16..17, 3, true, Plant::SkipCatchUp).is_empty());
}

/// A worker that answers without adding the asker to its universe later
/// pins a set placed without it: it may use the object before the asker
/// enters its view. It does once a worker crashes while others catch up.
#[test]
fn a_worker_that_forgets_its_asker_pins_a_second_set() {
    assert!(!grown(2_152..2_153, 3, true, Plant::ForgetAsker).is_empty());
}

/// A worker whose answer was not complete and that never sends the
/// completed one leaves its asker waiting, untold: the asker does not ask
/// again, as no event says the answer is lost.
#[test]
fn an_answer_not_complete_is_completed_by_a_push() {
    assert!(!grown(62..63, 3, false, Plant::DropPush).is_empty());
}

/// Two workers that join at once and do not hear of each other pin two
/// sets, once one crashes while the other catches up.
#[test]
fn joiners_that_do_not_hear_of_each_other_pin_two_sets() {
    assert!(!grown(20_811..20_812, 3, true, Plant::NameNobody).is_empty());
}

/// Seed 5119 of three ends with [2] beside [1, 2, 3], in protocol item
/// 26, case 1 (`End::Item26`), which the agreed stem set closes. In its
/// first shape, one set is held only by workers that were down when a worker
/// held the other, which had come back before it caught up and knew
/// nothing of them. The sweeps count this shape, and the set of one alone
/// (below), apart. About one seed in 6,000 ends in either shape (8 of the
/// first 49,000, searched December 2026, and 3 of the first 7,309 once
/// links kept their order).
#[test]
fn a_joiner_that_comes_back_knowing_nothing_of_a_set_of_one_pins_a_second() {
    let end = ended(5_119, 3, true, Plant::None).end();
    assert!(matches!(end, End::Item26(_)), "{end:?}");
}

/// Case 1 with a set of one alone: seed 47283 of three workers ends with
/// [3] beside [1, 2, 3], which every voter of it pinned while worker 3 was
/// down or catching up. It counts apart, as item 26; had the member of the
/// set of one been there as the other set was pinned, the split would
/// count as one, and placing worker 3's set at the place of the pins shows
/// that. Two of the eight seeds of item 26 in the first 49,000 are of this
/// shape.
#[test]
fn a_set_of_one_beside_a_set_pinned_while_its_member_was_away_is_case_1() {
    let mut bus = ended(47_283, 3, true, Plant::None);
    let end = bus.end();
    assert!(matches!(end, End::Item26(_)), "{end:?}");
    bus.place_at_pins(3);
    let end = bus.end();
    assert!(matches!(end, End::Split(_)), "{end:?}");
}

/// A worker joins through another, which crashes once it admitted it,
/// before the list came, so the worker is in limbo. It learns from the
/// other's later start that the one that admitted it is gone, joins again,
/// and the group of two ends whole, in seed 9 of two, one of 3 of the first
/// 50 seeds that join again so, searched once links kept their order.
#[test]
fn a_worker_in_limbo_learns_from_a_later_start_of_its_admitter_and_joins_again() {
    assert_eq!(ended(9, 2, true, Plant::None).end(), End::Whole);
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

/// In each of these runs a worker that caught up once waited for ever, as
/// a push came before the answer it completes, which went before it on one
/// link. The bus let frames of one link overtake each other, which a link
/// never does (docs/protocol.md, section 3). The asker ignored the push,
/// whose place was not yet the last it had, and then took the answer as
/// one still to be completed. Found by the nightly sweep of 29 December
/// 2026, at five, seven and nine workers. Each run ends whole now, as the
/// bus keeps the order of a link. An asker would also ask again for a push
/// past its place (docs/protocol.md, section 9.5), so these runs no longer
/// show a bus that reorders, which `the_frames_of_one_link_arrive_in_the_order_they_went`
/// checks.
#[test]
fn the_runs_where_a_push_overtook_its_answer_end_whole() {
    let runs = [
        (208_161_152, 5, false),
        (208_169_654, 5, false),
        (208_167_273, 5, true),
        (208_160_687, 7, true),
        (208_160_618, 7, true),
        (208_160_573, 9, true),
        (208_160_392, 9, true),
    ];
    for (seed, n, crashes) in runs {
        let wrong = run_one(seed, n, crashes, Plant::None);
        assert_eq!(wrong, None, "{n} workers, seed {seed}");
    }
}

/// Worker 7 starts again while the founder, which admitted it before, is
/// gone for good, and none of its addresses can admit it. Worker 8, in a
/// group with its earlier start, still has it alive, and its gossip came
/// to the new start, which took it as the group's list. In a group with no
/// admission, it never caught up, and its program was told nothing. A
/// start's door lets no frame in before it is admitted (`joining.rs`), and
/// `join::a_start_nobody_admitted_takes_no_gossip_in` shows it of itself,
/// as links that keep their order took this run another way.
#[test]
fn gossip_takes_no_start_into_a_group_before_it_is_admitted() {
    assert_eq!(run_one(208_163_100, 9, true, Plant::None), None);
}

/// Seed 114324 of four: workers 1 and 3 pin [1, 2, 3] while 2 is down,
/// and then 2, 3 and 1 crash in turn. Worker 1 comes back and holds on
/// [1, 2, 3]; worker 2 comes back much later, places [2] and holds on it
/// (item 26, case 1). Worker 3 comes back through 2, and worker 4 joins
/// through 3 and learns both sets: knowing two first sets in use, it holds
/// neither, and its program is told (rule 3). Holding [2] all the same, it
/// would extend one side of the split.
#[test]
fn a_worker_that_knows_two_first_sets_in_use_holds_neither() {
    let end = ended(114_324, 4, true, Plant::None).end();
    assert!(matches!(end, End::Item26(_)), "{end:?}");
    let end = ended(114_324, 4, true, Plant::HoldsKnowingTwoSets).end();
    assert!(matches!(end, End::Split(_)), "{end:?}");
}

/// Counts of a sweep, per size and planted bug: the runs that split, those
/// where a worker waits for a told reason, those where one waits without
/// in a known shape (item 26, a buried member, a second group), those
/// where nobody admits one, as its join is set to fail or wait, and those
/// where one waits without, with their seeds, and the runs in which a
/// voter dropped a first pin (rule 7). `NOXERVE_SIM_FIRST` and
/// `NOXERVE_SIM_SEEDS` give the seeds. Without a planted bug, none may
/// split, wait untold, be told too soon, or go unadmitted while its set
/// reached a group, nor more than [`ITEM_26_PER_10_000`] end in item 26.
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
        let (mut item_26, mut refounded, mut limbo) = (Vec::new(), Vec::new(), Vec::new());
        let (mut dropped, mut mistold) = (0, Vec::new());
        // Not admitted while the founder is gone for good, failed or
        // waiting as set; so with every start of its set down, while the
        // founder came back; and the rest, which is wrong.
        let (mut unadmitted, mut waits, mut back) = (Vec::new(), Vec::new(), Vec::new());
        let (mut down, mut waits_down) = (Vec::new(), Vec::new());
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
                End::Limbo(_) => limbo.push(seed),
                End::Untold(_) => untold.push(seed),
                End::Unadmitted { back: false, .. } => unadmitted.push(seed),
                End::Unadmitted { down: true, .. } => down.push(seed),
                End::Waiting { back: false, .. } => waits.push(seed),
                End::Waiting { down: true, .. } => waits_down.push(seed),
                End::Unadmitted { .. } | End::Waiting { .. } => back.push(seed),
                End::Mistold(_) => mistold.push(seed),
            }
        }
        println!(
            "COUNTS n {n} {plant:?}: split {} {split:?} split, known (item 26) {} {item_26:?} \
             told {told} untold, known (buried) {} {known:?} known (refounded) {} {refounded:?} \
             known (limbo) {} {limbo:?} unadmitted {} {unadmitted:?} \
             unadmitted with the set down {} {down:?} waiting {} {waits:?} \
             waiting with the set down {} {waits_down:?} \
             untold {} {untold:?}, not admitted by a group its set reached {} {back:?}, \
             runs with a dropped pin {dropped}, mistold {} {mistold:?}, \
             told for a catch-up {catching_up:?}, for a dead set {dead:?}",
            split.len(),
            item_26.len(),
            known.len(),
            refounded.len(),
            limbo.len(),
            unadmitted.len(),
            down.len(),
            waits.len(),
            waits_down.len(),
            untold.len(),
            back.len(),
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
            let bad = [
                (split, "split"),
                (untold, "untold"),
                (back, "not admitted by a group its set reached"),
                (mistold, "mistold"),
            ];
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
/// pin. Counting no such voter, the candidates in seed 1329 of five wait
/// for ever on a set their voters will not pin, and their programs are not
/// told; without the bug the run ends right. The seed breaks easily: about
/// one in 480 caught the bug, 8 of the first 3,811 seeds, searched
/// December 2026, and 3 of the first 1,749 once links kept their order.
#[test]
fn a_first_set_every_voter_refused_for_good_is_told() {
    let end = ended(1_329, 5, true, Plant::None).end();
    assert!(matches!(end, End::Whole | End::Told(_)), "{end:?}");
    let end = ended(1_329, 5, true, Plant::IgnoreUnplaced).end();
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
    // What it stored are the others it knows of; it knows itself.
    let mut known = stored;
    known.push(2);
    known.sort_unstable();
    known.dedup();
    assert_eq!(p.universe(), known);
}

/// A candidate whose voter is not pinned asks a set that a voter named,
/// and that its voters now refuse for good: it places again, and is told
/// once that gives the dead set too. In seed 7909 of four every worker's
/// program is told so; asking the named set for ever, some never are. The
/// seed is rare and breaks easily: one of 10,000 seeds caught the bug,
/// searched when pinned, December 2026.
#[test]
fn a_candidate_places_again_once_a_set_named_to_it_is_dead() {
    let end = ended(7_909, 4, true, Plant::None).end();
    assert!(matches!(end, End::Told(_)), "{end:?}");
    let end = ended(7_909, 4, true, Plant::KeepDeadNamed).end();
    assert!(matches!(end, End::Untold(_)), "{end:?}");
}

/// In seed 181 of four, most voters of a worker's first set refuse it for
/// good while the worker's own voter is still pinned to it, and its
/// program hears nothing then. The voter drops the set on the same
/// answers, and all use one set. Told at once, as the runtime once did, it
/// would hear that it cannot use the object until a person forces it,
/// while the drop heals it. About one seed in 100 shows it (8 of the first
/// 770, searched December 2026).
#[test]
fn a_program_is_not_told_while_its_voter_still_holds_the_set() {
    assert_eq!(run_one(181, 4, true, Plant::None), None);
    let end = ended(181, 4, true, Plant::TellWhilePinned).end();
    assert!(matches!(end, End::Mistold(_)), "{end:?}");
}

/// A candidate that uses another set while its attempt is under way: the
/// runtime's `refresh` replaces the attempt, and the new one asks the
/// voters of the set used now. An attempt that went on asking the voters
/// it began with, under the new set's name, counts a majority of them as
/// one of the new set: in seed 638 of three, two workers hold [1, 2, 3]
/// at one epoch.
#[test]
fn an_attempt_asks_the_voters_of_the_set_its_worker_uses_now() {
    assert_eq!(ended(638, 3, true, Plant::None).end(), End::Whole);
    let end = ended(638, 3, true, Plant::StaleAttempt).end();
    assert!(matches!(end, End::Split(_)), "{end:?}");
}

/// Each of these plants is found as the nightly sweep counts: as a split,
/// or a program told wrongly. That sweep counts the two shapes of item 26,
/// case 1, apart, while the plant tests above count them as found; a plant
/// found only as item 26 would pass the sweep. A worker that forgets its
/// asker was found only so, as a set of one its member placed without the
/// workers that had asked it, until the shape asked that the member placed
/// it over every worker it knew of. Breaking the rule for crashes is not
/// here: its test finds it only as item 26, in seed 8457. Joiners that do
/// not hear of each other split as the sweep counts in about one seed in
/// 100,000 (3 of the first 295,000, searched December 2026, and 3 of the
/// first 320,000 once links kept their order), and as item 26 more often.
#[test]
fn plants_are_found_as_the_nightly_sweep_counts() {
    let cases = [
        (Plant::SkipCatchUp, 3, 16..17, true),
        (Plant::ForgetAsker, 3, 2_152..2_153, true),
        (Plant::NameNobody, 3, 207_034..207_035, true),
        (Plant::StaleAttempt, 3, 638..639, true),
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

/// Plants that only `growth_counts` ran, which asserts nothing. A worker
/// that advertises its voter's pin before a majority granted it, and a
/// voter that keeps a first pin a majority of its set refused, are shown
/// by scripted worlds of `votes` on every run
/// (`a_pin_no_majority_granted_is_not_advertised` and
/// `a_first_pin_a_majority_of_its_set_refused_is_dropped`), as the seeds
/// that reached them are rare and move with every change of the order of
/// events. A start that has not caught up and asks only whom its own
/// admission lists, not whom its earlier start asked, splits seed 13780 of
/// three, where its program is told without the bug (1 of the first 30,000
/// seeds of three once links kept their order, and none of the first
/// 320,000 of four, where it split 1 of the first 245,000 before); and
/// joins while a worker is down end seed 10312 of four as item 26 (2 of
/// the first 28,549 seeds, searched December 2026, and 1 of the first
/// 30,000 once links kept their order), which ends whole without the bug.
#[test]
fn plants_only_counted_are_found() {
    assert_eq!(run_one(13_780, 3, true, Plant::None), None);
    let end = ended(13_780, 3, true, Plant::ForgetAsking).end();
    assert!(matches!(end, End::Split(_)), "{end:?}");
    assert_eq!(ended(10_312, 4, true, Plant::None).end(), End::Whole);
    let end = ended(10_312, 4, true, Plant::BreakRule).end();
    assert!(matches!(end, End::Item26(_)), "{end:?}");
}
