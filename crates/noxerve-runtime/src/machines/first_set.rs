//! Every order in which three workers, or four, form a group and first use
//! one object, over the real `pins` state machine: no two of them use it on
//! two sets.
//!
//! Worker 1 founds the group; the others join it, through any member.
//! A step is one event at one worker: a question or an answer of a
//! catch-up arrives, a worker enters another's view, a first view is
//! complete, a worker picks the set it uses the object on, or a member of
//! that set grants it. Answers wait any time, so every loss and delay is
//! the prefix of a run; a question changes nothing until it arrives, so it
//! is asked as it arrives. The nightly protocol checks visit every state
//! of three workers; every change runs random walks from fixed seeds over
//! the same steps.
//!
//! Four workers are checked by walks only: walks from fixed seeds on
//! every change, and far walks from a seed of the night in the nightly
//! run. They find the plants of the lists that workers name to each other
//! (`crates/noxerve-check/plants_lists.py`). A search of every state of
//! four does not fit in a runner, even with joins one after another and
//! depth first: it went past 40,000,000 states in an hour with the founder
//! ranked first, and how many there are is not known.
//!
//! A worker enters the view of the member that admitted it first, and
//! another's view from a view it is in, as gossip spreads it. A first view
//! is complete only once the member that admitted the worker has it in
//! view, since the list it joined with comes back from there.
//!
//! The list a worker joins with may name one that went down and that no
//! one has declared dead yet. The first view is complete with it as with
//! any other, or once the worker hears that it is gone.
//!
//! Not modelled: a member's answer to a request arrives as it is asked,
//! for the set the worker asks then, so no answer is in flight once the
//! worker asks another set; and the model counts no set in use that a
//! worker knows of, only the sets used. A late answer for a set asked
//! before, taken for a pin of the set asked now, is so out of its reach:
//! the runtime's hold took one so, and knew two sets in use where one was,
//! until each reply named the set its round asked. The growth sim checks
//! that rule, with a planted bug that breaks it (`NamesByCurrent`).
//!
//! A worker is asked for its pins while the asker holds no whole answer
//! of it, as the runtime asks again only on events: once the machine drops
//! the answer, as when its worker's view is another by then, or the asker
//! asks everyone again, it is asked once more. A link that closes, the
//! other such event, is not modelled: links here do not close, and a cut
//! only keeps steps from being taken.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use super::pins::{
    Digests, Input, List, Object, Output, PinnedSet, Pins, Place, Ranges, leaves_out, loss_tree_of,
};

mod search;
mod tests;

/// How many workers take part, unless a group is there already.
const N: WorkerId = 3;

/// How many replicas an object declares.
const REPLICAS: usize = 3;

/// What a run may do besides, and the bugs planted in it.
#[derive(Clone, Copy)]
struct Rules {
    /// A worker that is asked does not add the asker to its universe.
    forget_asker: bool,
    /// A start that has not caught up asks only whom its own admission
    /// lists, not whom an earlier start that did not catch up asked.
    forget_asking: bool,
    /// An answer names no other worker, and waits for no newcomer.
    name_nobody: bool,
    /// A member that is not pinned grants a first set by placement alone,
    /// also once it used another.
    grant_after_use: bool,
    /// A worker leaves out a set that it is not in, whoever is in its view.
    leave_out: bool,
    /// A worker takes a member's refusal of its epoch, which shows the
    /// member pinned to the set asked, as no sign of that pin: a set it
    /// placed itself it places again.
    ignore_promised: bool,
    /// A worker that asks a set of its own choice gives its attempt up once
    /// too few of its members are in its view to grant it, and places again
    /// if that gives another set, as the runtime's does once membership
    /// declares them gone.
    give_up: bool,
    /// Each worker keeps what it was shown and who was away as it started,
    /// for [`World::item_26_away`]; else those are dropped, and the states
    /// of a search are as many as without them.
    history: bool,
    /// The object is pinned to worker 1 alone, and each worker that has
    /// caught up is to know it: one that does not counts as a split, and is
    /// one step from placing a set of its own. So no worker uses the object
    /// here, and no other set comes up. Workers 3 and 4 do the same steps
    /// then, and 4 joins after 3.
    learn: bool,
    /// How often workers go down, in all: any worker, at any step.
    downs: u8,
    /// A worker that went down may start again, with the state it stored,
    /// and join through any member.
    back: bool,
    /// None joins while another is down. One that is up may go down at any
    /// step, also while another catches up.
    one_at_a_time: bool,
    /// None joins before every other worker caught up, and is in the view
    /// of every other one, as protocol item 26 asks of an operator.
    all_in_view: bool,
    /// The only member that worker 4 joins through, if one is named: a
    /// search of every state is as many of these as there are members.
    through: Option<WorkerId>,
    /// The links between workers 1 and 4 and workers 2 and 3 are cut once,
    /// at any step from the join of worker 4 on, and mended at any later
    /// one, or never.
    cut: bool,
}

/// Any order of joins and first uses, with no fault and no bug.
const ANY: Rules = Rules {
    forget_asker: false,
    forget_asking: false,
    name_nobody: false,
    grant_after_use: false,
    leave_out: false,
    ignore_promised: false,
    give_up: false,
    history: false,
    learn: false,
    downs: 0,
    back: false,
    one_at_a_time: false,
    all_in_view: false,
    through: None,
    cut: false,
};

/// The links between workers 1 and 4 and workers 2 and 3.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Links {
    #[default]
    Whole,
    Cut,
    Mended,
}

/// A member's answer to a question of a worker that catches up.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Answer {
    /// What it names after a place: which set it uses, unless it leaves
    /// that out, and the digests of whom it knows.
    Pins {
        after: Option<Place>,
        set: Option<Box<PinnedSet>>,
        knows: Digests,
        complete: bool,
    },
    /// What it names of whom it knows, in the ranges asked.
    Workers {
        universe: Option<Ranges>,
        view: Option<Ranges>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Node {
    pins: Pins,
    /// The member that admitted it.
    by: WorkerId,
    listed: Vec<WorkerId>,
    complete: bool,
    down: bool,
    pinned: Option<Vec<WorkerId>>,
    /// The set it asks for, and the members that granted it.
    asking: Option<(Vec<WorkerId>, BTreeSet<WorkerId>)>,
    /// The set a member named instead, or named by refusing an epoch.
    named: Option<Vec<WorkerId>>,
    used: Option<Vec<WorkerId>>,
    /// The epoch of its attempt, or the latest it knows a member promised:
    /// in memory, so a start begins again from none.
    epoch: u8,
    /// The latest epoch its member promised, kept with its pin.
    promised: u8,
    /// The sets members showed it they are pinned to: by naming one, or by
    /// refusing an epoch of the one asked.
    shown: BTreeSet<Vec<WorkerId>>,
    /// What it had been shown as it used the object, and the members that
    /// granted it.
    knew: BTreeSet<Vec<WorkerId>>,
    used_by: BTreeSet<WorkerId>,
    /// The workers down, or not listed to it, as it last started without
    /// having caught up: none of them could name a set to it.
    joined_away: BTreeSet<WorkerId>,
    /// Whom its catch-up asks, as the runtime stores it while the worker
    /// has not caught up: those its admissions listed, and those it asked.
    /// A later start that has not caught up either asks them too, also if
    /// its own admission lists them no more.
    asked: Vec<WorkerId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct World {
    up: BTreeMap<WorkerId, Node>,
    net: BTreeSet<(WorkerId, WorkerId, Answer)>,
    /// How often workers went down.
    downs: u8,
    /// How many workers take part.
    workers: WorkerId,
    links: Links,
    /// Each set a worker picked, in order.
    picks: Aside<Vec<Picked>>,
}

/// What a world notes of its past for a test to read, and no step: worlds
/// that differ in it alone are one world.
#[derive(Clone, Debug, Default)]
struct Aside<T>(T);

impl<T> PartialEq for Aside<T> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl<T> Eq for Aside<T> {}

impl<T> std::hash::Hash for Aside<T> {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

/// A set a worker picked to ask for.
#[derive(Clone, Debug)]
struct Picked {
    by: WorkerId,
    set: Vec<WorkerId>,
    /// It placed the set, over a universe without a worker that was
    /// admitted by then.
    blind: bool,
    /// The workers that were down, or out of its view, then.
    away: BTreeSet<WorkerId>,
}

#[derive(Clone, Debug)]
enum Step {
    Join {
        id: WorkerId,
        by: WorkerId,
    },
    Ask {
        from: WorkerId,
        to: WorkerId,
    },
    /// It asks for the workers whose digests an answer gave.
    AskWorkers {
        from: WorkerId,
        to: WorkerId,
    },
    Deliver(WorkerId, WorkerId, Answer),
    Enter {
        at: WorkerId,
        who: WorkerId,
    },
    Leave {
        at: WorkerId,
        who: WorkerId,
    },
    Complete(WorkerId),
    Pick(WorkerId),
    Grant {
        to: WorkerId,
        member: WorkerId,
    },
    /// It gives its attempt up: too few members of the set are in its view
    /// to grant it.
    GiveUp(WorkerId),
    Down(WorkerId),
    Cut,
    Mend,
    /// A worker that went down starts again, and joins through `by`, or is
    /// alone if that is itself.
    Back {
        id: WorkerId,
        by: WorkerId,
    },
}

fn object() -> Object {
    Object::Hold("h".into())
}

/// The first one of one or two workers in the order `rank`, or the first
/// three of more.
fn placed(rank: &[WorkerId], base: &BTreeSet<WorkerId>) -> Vec<WorkerId> {
    let k = if base.len() < REPLICAS { 1 } else { REPLICAS };
    assert!(base.iter().all(|w| rank.contains(w)), "{base:?}");
    let first = rank.iter().copied().filter(|w| base.contains(w)).take(k);
    first.collect::<BTreeSet<_>>().into_iter().collect()
}

impl World {
    fn new() -> Self {
        Self::of(N)
    }

    /// Worker 1 founds the group, and `workers` take part in all: each of
    /// the others joins it at any step, through any member.
    fn of(workers: WorkerId) -> Self {
        let mut w = World {
            workers,
            ..World::default()
        };
        w.start(1, 1, vec![]);
        w
    }

    /// Workers 1, 2 and 3 caught up, all in view of each other, and used
    /// nothing yet; worker 4 takes part besides.
    fn group_of_three(links: Links) -> Self {
        let mut w = World {
            workers: 4,
            links,
            ..World::default()
        };
        for id in [3, 2, 1] {
            w.start(1, 1, vec![]);
            let mut node = w.up.remove(&1).expect("started");
            node.pins = Pins::new(id, 1);
            node.pins.restore([1, 2, 3], false);
            node.by = id;
            w.up.insert(id, node);
        }
        for id in 1..=3 {
            w.input(id, Input::View(vec![1, 2, 3]));
            w.input(id, Input::Complete);
        }
        w
    }

    /// Worker 1 used the object on itself alone and is down; worker 2 is
    /// in its group and knows of that. Workers 3 and 4 take part besides.
    fn pinner_down() -> Self {
        let mut w = Self::group_of_three(Links::Whole);
        w.up.remove(&3);
        for id in [1, 2] {
            let n = w.node(id);
            n.pins = Pins::new(id, 1);
            n.pins.restore([1, 2], false);
            n.pinned = Some(vec![1]);
            n.used = Some(vec![1]);
            w.input(id, Input::View(vec![1, 2]));
            w.input(id, Input::Complete);
        }
        w.node(1).down = true;
        w
    }

    /// Worker 3 used the object on itself alone, at epoch 1, and worker 1,
    /// in its group, caught up before that and knows nothing of it. Worker
    /// 2 joins later. Placement with 3 first gives 1 the same set over the
    /// two of them, and all three over three: the shape of seed 208127638
    /// of the growth runs, in the fewest workers and steps.
    fn one_pinned() -> Self {
        let mut w = World {
            workers: 3,
            ..World::default()
        };
        for id in [3, 1] {
            w.start(1, 1, vec![]);
            let mut node = w.up.remove(&1).expect("started");
            node.pins = Pins::new(id, 1);
            node.pins.restore([1, 3], false);
            node.by = id;
            w.up.insert(id, node);
        }
        for id in [1, 3] {
            w.input(id, Input::View(vec![1, 3]));
            w.input(id, Input::Complete);
        }
        let n = w.node(3);
        n.pinned = Some(vec![3]);
        n.used = Some(vec![3]);
        n.used_by = BTreeSet::from([3]);
        n.promised = 1;
        w
    }

    fn start(&mut self, id: WorkerId, by: WorkerId, listed: Vec<WorkerId>) {
        let mut pins = Pins::new(id, 1);
        pins.restore([], id != 1);
        self.up.insert(
            id,
            Node {
                pins,
                by,
                listed: listed.clone(),
                complete: false,
                down: false,
                pinned: None,
                asking: None,
                named: None,
                used: None,
                epoch: 0,
                promised: 0,
                shown: BTreeSet::new(),
                knew: BTreeSet::new(),
                used_by: BTreeSet::new(),
                joined_away: BTreeSet::new(),
                asked: listed.clone(),
            },
        );
        if id == 1 {
            self.input(1, Input::Complete);
        } else {
            self.input(
                id,
                Input::CatchUp {
                    declares: true,
                    members: listed,
                    lost: false,
                },
            );
        }
    }

    fn node(&mut self, id: WorkerId) -> &mut Node {
        self.up.get_mut(&id).expect("a worker that started")
    }

    fn input(&mut self, id: WorkerId, input: Input) {
        if input == Input::Complete {
            self.node(id).complete = true;
            self.node(id).listed.clear();
        }
        let mut out = Vec::new();
        self.node(id).pins.step(input, &mut out);
        for o in out {
            if let Output::Learned(_) = o {
                let n = self.node(id);
                n.pinned = n.pins.hold_set("h", |_| true).map(|p| p.set);
                self.input(id, Input::Stored);
            }
        }
    }

    /// Whether the links between `a` and `b` hold.
    fn reach(&self, a: WorkerId, b: WorkerId) -> bool {
        let side = |w| w == 1 || w == 4;
        self.links != Links::Cut || side(a) == side(b)
    }

    fn views(&self, at: WorkerId, who: WorkerId) -> bool {
        self.up[&at].pins.sees(who)
    }

    /// Whether the rules let worker `id`, which has not caught up, join.
    fn may_join(&self, id: WorkerId, rules: Rules) -> bool {
        let others = || self.up.iter().filter(move |(w, _)| **w != id);
        let in_turn = !rules.learn || id != 4 || self.up.contains_key(&3);
        let all_up = !rules.one_at_a_time || others().all(|(_, n)| !n.down);
        let caught_up = || others().all(|(_, n)| !n.pins.is_catching_up());
        let in_view = !rules.all_in_view
            || caught_up() && others().all(|(&a, _)| others().all(|(&b, _)| self.views(a, b)));
        in_turn && all_up && in_view
    }

    fn steps(&self, rank: &'static [WorkerId], rules: Rules) -> Vec<Step> {
        let mut steps = Vec::new();
        match self.links {
            Links::Whole if rules.cut && self.up.contains_key(&4) => steps.push(Step::Cut),
            Links::Cut if rules.cut => steps.push(Step::Mend),
            _ => {}
        }
        for id in 2..=self.workers {
            if self.up.contains_key(&id) || !self.may_join(id, rules) {
                continue;
            }
            for (&by, n) in &self.up {
                let let_in = id != 4 || rules.through.is_none_or(|m| m == by);
                if let_in && !n.down && n.complete && self.reach(id, by) {
                    steps.push(Step::Join { id, by });
                }
            }
        }
        for (&id, n) in self.up.iter().filter(|(_, n)| n.down) {
            let joins = n.pins.is_catching_up();
            if !rules.back || (joins && !self.may_join(id, rules)) {
                continue;
            }
            let members = self.up.iter().filter(|(_, n)| !n.down && n.complete);
            steps.extend(members.map(|(&by, _)| Step::Back { id, by }));
            // With nobody to join, it starts a group of its own again: the
            // others that were in it join through it.
            if self.up.values().all(|n| n.down) {
                steps.push(Step::Back { id, by: id });
            }
        }
        for (from, to, m) in self.net.iter().filter(|(_, to, _)| !self.up[to].down) {
            steps.push(Step::Deliver(*from, *to, m.clone()));
        }
        for (&id, n) in self.up.iter().filter(|(_, n)| !n.down) {
            for (&who, other) in &self.up {
                if who == id {
                    continue;
                }
                if !self.reach(id, who) {
                    if self.views(id, who) {
                        steps.push(Step::Leave { at: id, who });
                    }
                    continue;
                }
                let told = self
                    .up
                    .iter()
                    .any(|(&v, _)| v != who && self.views(id, v) && self.views(v, who));
                let joins = other.by == id;
                let answered = n.by == who && self.views(who, id);
                // Workers cut off from each other meet again.
                let met = self.links == Links::Mended && n.pins.universe().contains(&who);
                // Only a list still names one that is down.
                let listed = n.listed.contains(&who);
                let heard = match other.down {
                    true => listed,
                    false => joins || answered || told || met,
                };
                if !self.views(id, who) && heard {
                    steps.push(Step::Enter { at: id, who });
                }
                if other.down && (self.views(id, who) || listed) {
                    steps.push(Step::Leave { at: id, who });
                }
                let waits = n.pins.is_catching_up()
                    && !self.net.iter().any(|(a, b, _)| (*a, *b) == (who, id));
                // A whole answer that waits for a list fetched elsewhere,
                // or not yet, as the first view is not complete, asks
                // nothing of its worker: the runtime asks again on events
                // alone.
                if waits && !other.down && n.pins.asks(who) {
                    match (n.pins.wants(who).is_empty(), n.pins.answered(who)) {
                        (true, false) => steps.push(Step::Ask { from: id, to: who }),
                        (false, _) => steps.push(Step::AskWorkers { from: id, to: who }),
                        (true, true) => {}
                    }
                }
            }
            if !n.complete && n.listed.iter().all(|&w| self.views(id, w)) && self.views(n.by, id) {
                steps.push(Step::Complete(id));
            }
            if n.pins.is_settled() && n.used.is_none() && !rules.learn {
                match &n.asking {
                    None => steps.push(Step::Pick(id)),
                    Some((set, granted)) => {
                        // It places again only a set of its own choice,
                        // and only if that gives another.
                        let out = set.iter().filter(|&&m| m != id && !self.views(id, m));
                        let lost = set.len() - out.count() <= set.len() / 2;
                        // None of them granted it, which names the set.
                        let own = n.named.is_none() && n.pinned.is_none() && granted.is_empty();
                        let other = || placed(rank, &n.pins.base(&[])) != *set;
                        if rules.give_up && lost && own && other() {
                            steps.push(Step::GiveUp(id));
                        }
                        for &m in set {
                            if !granted.contains(&m)
                                && self.reach(id, m)
                                && self
                                    .up
                                    .get(&m)
                                    .is_some_and(|m| !m.down && !m.pins.is_catching_up())
                            {
                                steps.push(Step::Grant { to: id, member: m });
                            }
                        }
                    }
                }
            }
            if self.downs < rules.downs {
                steps.push(Step::Down(id));
            }
        }
        steps
    }

    fn take(&self, step: Step, rank: &'static [WorkerId], rules: Rules) -> World {
        let mut w = self.clone();
        match step {
            Step::Join { id, by } => {
                let listed = w.up[&by].pins.view();
                let away = w.away_from(&listed);
                w.start(id, by, listed);
                w.node(id).joined_away = away;
            }
            Step::Ask { from, to } => {
                // Stored before the question.
                let n = w.node(from);
                if n.pins.is_catching_up() && !n.asked.contains(&to) {
                    n.asked.push(to);
                    n.asked.sort_unstable();
                }
                if !rules.forget_asker {
                    w.input(to, Input::Asked(from));
                }
                let Some((after, all)) = w.up[&from].pins.question(to) else {
                    return w;
                };
                let n = &w.up[&to];
                // One that is not pinned names the set it learned of.
                let learned = n.used.clone().or_else(|| n.named.clone());
                let set = PinnedSet {
                    pinned: n.pinned.is_some(),
                    ..PinnedSet::first(n.pinned.clone().or(learned).unwrap_or_default())
                };
                let in_view = |v| rules.leave_out || (v != from && n.pins.sees(v));
                let out = !all && leaves_out(to, &set.set, &[], in_view);
                let set = Some(set).filter(|s| !s.set.is_empty() && after.is_none() && !out);
                let set = set.map(Box::new);
                let answer = match rules.name_nobody {
                    true => Answer::Pins {
                        after,
                        set,
                        knows: Pins::new(to, 1).digests(from, loss_tree_of([]).digest()),
                        complete: true,
                    },
                    false => Answer::Pins {
                        after,
                        set,
                        knows: n.pins.digests(from, loss_tree_of([]).digest()),
                        complete: n.pins.answers_in_full(from),
                    },
                };
                // Its asker may fetch that view after this worker's
                // changed, as the runtime keeps it.
                if let Answer::Pins {
                    knows,
                    after,
                    complete,
                    ..
                } = &answer
                {
                    let (asker, view, fresh) = (from, knows.view, after.is_none());
                    let whole = *complete;
                    w.input(
                        to,
                        Input::Answered {
                            asker,
                            view,
                            fresh,
                            whole,
                        },
                    );
                }
                w.net.insert((to, from, answer));
            }
            Step::AskWorkers { from, to } => {
                let alone = Pins::new(to, 1);
                let pins = match rules.name_nobody {
                    true => &alone,
                    false => &w.up[&to].pins,
                };
                // Every range still due is asked about: a question that
                // asks for fewer is the prefix of a run.
                let (universe, view, _) = w.up[&from].pins.lists_asked(to);
                let answer = Answer::Workers {
                    universe: universe.map(|a| pins.ranges(List::Universe, from, &a)),
                    view: view.map(|a| pins.ranges(List::View, from, &a)),
                };
                w.net.insert((to, from, answer));
            }
            Step::Deliver(from, to, answer) => {
                w.net.remove(&(from, to, answer.clone()));
                let input = match answer {
                    Answer::Pins {
                        after,
                        set,
                        knows,
                        complete,
                    } => Input::Listed {
                        id: 1,
                        from,
                        start: 1,
                        after,
                        pins: set
                            .map(|s| ((object(), Vec::new()), *s))
                            .into_iter()
                            .collect(),
                        more: false,
                        knows,
                        complete,
                        lost: false,
                    },
                    Answer::Workers { universe, view } => Input::Workers {
                        id: 1,
                        from,
                        universe,
                        view,
                        losses: None,
                    },
                };
                w.input(to, input);
            }
            Step::Enter { at, who } => {
                let mut view = w.up[&at].pins.view();
                view.push(who);
                view.sort_unstable();
                w.input(at, Input::View(view));
            }
            Step::Leave { at, who } => {
                let mut view = w.up[&at].pins.view();
                view.retain(|&v| v != who);
                w.node(at).listed.retain(|&l| l != who);
                w.input(at, Input::Gone(who));
                w.input(at, Input::View(view));
            }
            Step::Complete(id) => w.input(id, Input::Complete),
            Step::Pick(id) => {
                let universe = w.up[&id].pins.universe();
                let admitted = w.up.keys().all(|k| universe.contains(k));
                let away = (w.up.iter())
                    .filter(|&(&k, o)| o.down || !w.views(id, k))
                    .map(|(&k, _)| k)
                    .collect();
                let n = w.node(id);
                let known = n.named.clone().or_else(|| n.pinned.clone());
                let blind = known.is_none() && !admitted;
                let set = known.unwrap_or_else(|| placed(rank, &n.pins.base(&[])));
                n.asking = Some((set.clone(), BTreeSet::new()));
                w.picks.0.push(Picked {
                    by: id,
                    set,
                    blind,
                    away,
                });
            }
            Step::Grant { to, member } => {
                let (set, _) = w.up[&to].asking.clone().expect("a set it asks for");
                let epoch = w.up[&to].epoch.saturating_add(1);
                let m = w.node(member);
                // Not pinned, a member stands on the set it used as on a pin.
                let used = m.used.clone().filter(|_| !rules.grant_after_use);
                if m.pinned.is_none() {
                    let base = m.pins.base(&set);
                    let first = Pins::first_granted(used.clone(), || placed(rank, &base));
                    if first.set() == set {
                        m.pinned = Some(set.clone());
                    }
                }
                let pinned = m.pinned.clone().or(used);
                let promised = m.promised;
                if pinned.as_ref() == Some(&set) && epoch > promised {
                    m.promised = epoch;
                }
                let n = w.node(to);
                // Pinned to the set, it refuses an epoch it promised past,
                // which names the set as a pin of it (rule 3): the worker
                // asks it again, at a later epoch.
                if pinned.as_ref() == Some(&set) && epoch <= promised {
                    n.epoch = n.epoch.max(promised);
                    n.asking = None;
                    n.shown.insert(set.clone());
                    if !rules.ignore_promised {
                        n.named = Some(set);
                    }
                } else if pinned.as_ref() == Some(&set) {
                    let (_, granted) = n.asking.as_mut().expect("a set it asks for");
                    granted.insert(member);
                    if granted.len() > set.len() / 2 {
                        n.used_by = granted.clone();
                        n.knew = n.shown.clone();
                        n.used = Some(set);
                        n.asking = None;
                        n.named = None;
                    }
                } else {
                    n.shown.extend(pinned.clone());
                    n.named = pinned;
                    n.asking = None;
                }
            }
            Step::GiveUp(id) => w.node(id).asking = None,
            Step::Cut => w.links = Links::Cut,
            Step::Mend => w.links = Links::Mended,
            Step::Down(id) => {
                w.node(id).down = true;
                w.downs += 1;
            }
            Step::Back { id, by } => {
                let listed = match by == id {
                    true => Vec::new(),
                    false => w.up[&by].pins.view(),
                };
                let n = w.node(id);
                let catching_up = n.pins.is_catching_up();
                let mut pins = Pins::new(id, 1);
                pins.restore(n.pins.universe(), catching_up);
                n.pins = pins;
                n.by = by;
                n.listed = listed.iter().copied().filter(|&l| l != id).collect();
                n.complete = false;
                n.down = false;
                n.asking = None;
                n.named = None;
                n.epoch = 0;
                n.shown.clear();
                if catching_up {
                    let mut away = w.away_from(&listed);
                    away.remove(&id);
                    let n = w.node(id);
                    n.joined_away = away;
                    let asked = std::mem::take(&mut n.asked);
                    let asked = asked.into_iter().filter(|_| !rules.forget_asking);
                    let members = Pins::catch_up_asks(id, &n.listed, asked);
                    n.asked.clone_from(&members);
                    w.input(
                        id,
                        Input::CatchUp {
                            declares: true,
                            members,
                            lost: false,
                        },
                    );
                }
            }
        }
        w
    }

    /// The world without what no later step reads, so that worlds that
    /// differ only in it are visited once.
    fn reduced(mut self, rules: Rules) -> World {
        let up = &self.up;
        self.net
            .retain(|(from, to, _)| !up[to].down && up[to].pins.asks(*from));
        let done = up.len() == self.workers as usize
            && up.values().all(|n| match n.down {
                true => !n.pins.is_catching_up(),
                false => n.pins.is_settled(),
            });
        let everyone: Vec<WorkerId> = up.keys().copied().collect();
        // From here on the links only keep workers from granting: a world
        // in which they are mended has every step of one in which they are
        // cut, or may be.
        if done && rules.cut {
            self.links = Links::Mended;
        }
        for n in self.up.values_mut() {
            // Only a start that has not caught up reads whom it asked.
            if !n.pins.is_catching_up() {
                n.asked.clear();
            }
            n.pins.forget_catch_up();
            // A worker that used the object asks nothing more.
            if n.used.is_some() {
                n.epoch = 0;
                n.shown.clear();
            }
            if !rules.history {
                n.shown.clear();
                n.knew.clear();
                n.used_by.clear();
                n.joined_away.clear();
            }
            // Views count only while a worker catches up. That every view
            // then holds everyone at once is argued, not tested against a
            // search without it: done is reached by a step of one worker
            // alone, which commutes with the steps of the others, and the
            // views it gives are those that membership gives each worker in
            // the end. No test compares the splits found with and without.
            if done && !n.down {
                n.pins.step(Input::View(everyone.clone()), &mut Vec::new());
            }
        }
        self
    }

    /// Every worker that takes part has done what the rules have it do.
    fn ended(&self, rules: Rules) -> bool {
        let ended = |n: &Node| match rules.learn {
            true => n.pins.is_settled(),
            false => n.used.is_some(),
        };
        self.up.len() == self.workers as usize && self.up.values().all(ended)
    }

    /// Two workers used the object on two sets, or one does not know of
    /// the only one.
    /// Whether the split is the gap that protocol item 26 leaves, which the
    /// agreed stem set closes: a worker placed a set of one over a
    /// universe without a worker admitted by then, and its member was down
    /// or out of the view of the worker that picked the other set.
    fn item_26(&self) -> bool {
        let used: BTreeSet<_> = self.up.values().filter_map(|n| n.used.as_ref()).collect();
        let (Some(one), 2) = (used.iter().find(|s| s.len() == 1), used.len()) else {
            return false;
        };
        let other = used.iter().find(|s| s != &one).expect("two sets");
        let picks = &self.picks.0;
        let blind = picks.iter().any(|p| &&p.set == one && p.blind);
        // Another worker picked the other set while the member was away.
        let away = |p: &Picked| p.by != one[0] && p.away.contains(&one[0]);
        blind && picks.iter().any(|p| &&p.set == other && away(p))
    }

    /// The latest epoch a worker asks or a member promised.
    fn epochs(&self) -> u8 {
        let each = self.up.values().map(|n| n.epoch.max(n.promised));
        each.max().unwrap_or(0)
    }

    /// The workers down, or not in `listed`: none of them can name a set
    /// to a worker that starts with that list.
    fn away_from(&self, listed: &[WorkerId]) -> BTreeSet<WorkerId> {
        (self.up.iter())
            .filter(|(k, n)| n.down || !listed.contains(k))
            .map(|(&k, _)| k)
            .collect()
    }

    /// Whether the split is item 26, case 1, as protocol.md states it: a
    /// set whose members pinned to it were all down, or not listed, as a
    /// worker started that granted the other set, so none of them could
    /// name it to that worker; and no worker used the other set after a
    /// member had shown it the first. A worker that places a set again,
    /// or gives an attempt up and places again, splits only so.
    fn item_26_away(&self) -> bool {
        let used: BTreeSet<_> = self.up.values().filter_map(|n| n.used.clone()).collect();
        let used: Vec<_> = used.into_iter().collect();
        let [a, b] = &used[..] else {
            return false;
        };
        let shape = |one: &Vec<WorkerId>, other: &Vec<WorkerId>| {
            let pinners: BTreeSet<WorkerId> = (one.iter().copied())
                .filter(|m| {
                    self.up
                        .get(m)
                        .is_some_and(|n| n.pinned.as_ref() == Some(one))
                })
                .collect();
            let users = self.up.values().filter(|n| n.used.as_ref() == Some(other));
            let unknowing = users.clone().all(|n| !n.knew.contains(one));
            let granters: BTreeSet<WorkerId> = users.flat_map(|n| n.used_by.clone()).collect();
            let blind = (granters.iter()).any(|g| pinners.is_subset(&self.up[g].joined_away));
            !pinners.is_empty() && unknowing && blind
        };
        shape(a, b) || shape(b, a)
    }

    fn split(&self, rules: Rules) -> bool {
        if rules.learn {
            let knows = |n: &Node| n.pins.is_catching_up() || n.pinned == Some(vec![1]);
            return !self.up.values().all(knows);
        }
        let used: BTreeSet<_> = self.up.values().filter_map(|n| n.used.as_ref()).collect();
        used.len() > 1
    }
}
