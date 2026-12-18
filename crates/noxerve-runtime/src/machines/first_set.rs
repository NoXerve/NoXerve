//! Every order in which three workers form a group and first use one
//! object, over the real `pins` state machine: no two of them use it on
//! two sets.
//!
//! Worker 1 founds the group; workers 2 and 3 join it, through any member.
//! A step is one event at one worker: a question or an answer of a
//! catch-up arrives, a worker enters another's view, a first view is
//! complete, a worker picks the set it uses the object on, or a member of
//! that set grants it. Answers wait any time, so every loss and delay is
//! the prefix of a run; a question changes nothing until it arrives, so it
//! is asked as it arrives. The search visits every state.
//!
//! A worker enters the view of the member that admitted it first, and
//! another's view from a view it is in, as gossip spreads it. A first view
//! is complete only once the member that admitted the worker has it in
//! view, since the list it joined with comes back from there.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use noxerve_replication::sets::digest;

use super::pins::{Digests, Input, Object, Output, PinnedSet, Pins, Place, leaves_out};

/// How many workers take part, unless a group is there already.
const N: WorkerId = 3;

/// How many replicas an object declares.
const REPLICAS: usize = 3;

/// What a run may do besides, and the bugs planted in it.
#[derive(Clone, Copy, Default)]
struct Rules {
    /// A worker that is asked does not add the asker to its universe.
    forget_asker: bool,
    /// An answer names no other worker, and waits for no newcomer.
    name_nobody: bool,
    /// A worker leaves out a set that it is not in, whoever is in its view.
    leave_out: bool,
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
    /// No worker goes down while another catches up, and none joins while
    /// one is down.
    one_at_a_time: bool,
    /// None joins before every worker that caught up is in the view of
    /// every other one that did.
    all_in_view: bool,
    /// The links between workers 1 and 4 and workers 2 and 3 are cut once,
    /// at any step from the join of worker 4 on, and mended at any later
    /// one, or never.
    cut: bool,
}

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
        set: Option<PinnedSet>,
        knows: Digests,
        complete: bool,
    },
    /// Whom it knows.
    Workers {
        universe: Vec<WorkerId>,
        view: Vec<WorkerId>,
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
    /// The set a member named instead.
    named: Option<Vec<WorkerId>>,
    used: Option<Vec<WorkerId>>,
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
    assert!(rank.len() == N as usize || k == REPLICAS, "{base:?}");
    let first = rank.iter().copied().filter(|w| base.contains(w)).take(k);
    first.collect::<BTreeSet<_>>().into_iter().collect()
}

impl World {
    fn new() -> Self {
        let mut w = World {
            workers: N,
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
                n.pinned = n.pins.hold_set("h", |_| true);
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
        let caught_up = || others().filter(|(_, n)| !n.pins.is_catching_up());
        let in_turn = !rules.learn || id != 4 || self.up.contains_key(&3);
        let all_up = !rules.one_at_a_time || others().all(|(_, n)| !n.down);
        let in_view = !rules.all_in_view
            || caught_up().all(|(&a, _)| caught_up().all(|(&b, _)| self.views(a, b)));
        in_turn && all_up && in_view
    }

    fn steps(&self, rules: Rules) -> Vec<Step> {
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
                if !n.down && n.complete && self.reach(id, by) {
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
                if !other.down && !self.views(id, who) && (joins || answered || told || met) {
                    steps.push(Step::Enter { at: id, who });
                }
                if other.down && self.views(id, who) {
                    steps.push(Step::Leave { at: id, who });
                }
                let waits = n.pins.is_catching_up()
                    && !self.net.iter().any(|(a, b, _)| (*a, *b) == (who, id));
                if waits && !other.down && n.pins.asks(who) {
                    steps.push(match n.pins.wants(who).is_empty() {
                        true => Step::Ask { from: id, to: who },
                        false => Step::AskWorkers { from: id, to: who },
                    });
                }
            }
            if !n.complete && n.listed.iter().all(|&w| self.views(id, w)) && self.views(n.by, id) {
                steps.push(Step::Complete(id));
            }
            if n.pins.is_settled() && n.used.is_none() && !rules.learn {
                match &n.asking {
                    None => steps.push(Step::Pick(id)),
                    Some((set, granted)) => {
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
            let another_joins = self
                .up
                .iter()
                .any(|(&w, n)| w != id && n.pins.is_catching_up());
            if self.downs < rules.downs && !(rules.one_at_a_time && another_joins) {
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
                w.start(id, by, listed);
            }
            Step::Ask { from, to } => {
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
                let answer = match rules.name_nobody {
                    true => Answer::Pins {
                        after,
                        set,
                        knows: Pins::new(to, 1).digests(from, digest([])),
                        complete: true,
                    },
                    false => Answer::Pins {
                        after,
                        set,
                        knows: n.pins.digests(from, digest([])),
                        complete: !n.pins.awaits_newcomer(from),
                    },
                };
                w.net.insert((to, from, answer));
            }
            Step::AskWorkers { from, to } => {
                let alone = Pins::new(to, 1);
                let pins = match rules.name_nobody {
                    true => &alone,
                    false => &w.up[&to].pins,
                };
                let answer = Answer::Workers {
                    universe: pins.universe(),
                    view: pins.view_with(from).into_iter().collect(),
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
                        after,
                        pins: set
                            .map(|s| ((object(), Vec::new()), s))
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
                        universe: Some(universe),
                        view: Some(view),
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
                w.input(at, Input::Gone(who));
                w.input(at, Input::View(view));
            }
            Step::Complete(id) => w.input(id, Input::Complete),
            Step::Pick(id) => {
                let n = w.node(id);
                let set = n
                    .named
                    .clone()
                    .or_else(|| n.pinned.clone())
                    .unwrap_or_else(|| placed(rank, &n.pins.base(&[])));
                n.asking = Some((set, BTreeSet::new()));
            }
            Step::Grant { to, member } => {
                let (set, _) = w.up[&to].asking.clone().expect("a set it asks for");
                let m = w.node(member);
                if m.pinned.is_none() && placed(rank, &m.pins.base(&set)) == set {
                    m.pinned = Some(set.clone());
                }
                let pinned = m.pinned.clone();
                let n = w.node(to);
                if pinned.as_ref() == Some(&set) {
                    let (_, granted) = n.asking.as_mut().expect("a set it asks for");
                    granted.insert(member);
                    if granted.len() > set.len() / 2 {
                        n.used = Some(set);
                        n.asking = None;
                        n.named = None;
                    }
                } else {
                    n.named = pinned;
                    n.asking = None;
                }
            }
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
                if catching_up {
                    let members = n.listed.clone();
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
        let met: Vec<WorkerId> = up
            .iter()
            .filter(|(id, n)| n.complete && self.views(n.by, **id) && self.views(**id, n.by))
            .map(|(&id, _)| id)
            .collect();
        // From here on the links only keep workers from granting: a world
        // in which they are mended has every step of one in which they are
        // cut, or may be.
        if done && rules.cut {
            self.links = Links::Mended;
        }
        for (id, n) in &mut self.up {
            n.pins.forget_catch_up();
            if met.contains(id) {
                n.by = *id;
            }
            // Views count only while a worker catches up.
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
    fn split(&self, rules: Rules) -> bool {
        if rules.learn {
            let knows = |n: &Node| n.pins.is_catching_up() || n.pinned == Some(vec![1]);
            return !self.up.values().all(knows);
        }
        let used: BTreeSet<_> = self.up.values().filter_map(|n| n.used.as_ref()).collect();
        used.len() > 1
    }
}

/// What a search of every state found.
#[derive(Debug, Default)]
struct Found {
    states: usize,
    /// The steps to a world in which two workers used two sets.
    split: Option<Vec<Step>>,
    /// The steps to a world from which none lead to every worker having
    /// used the object.
    stuck: Option<Vec<Step>>,
    /// Every worker used it, or learned of it, in some world.
    all_used: bool,
}

/// Every world seen, by its fingerprint: how it was first reached, and
/// from which worlds.
struct Seen {
    by: BTreeMap<u64, u32>,
    /// The world before, and which of its steps led here.
    first: Vec<(u32, u32)>,
    /// Every world before, if the test asks which worlds are stuck.
    before: Vec<Vec<u32>>,
    rank: &'static [WorkerId],
    rules: Rules,
    start: World,
}

impl Seen {
    /// The steps that first led to world `at`.
    fn way(&self, at: u32) -> Vec<Step> {
        let mut picks = Vec::new();
        let mut i = at;
        while i != 0 {
            let (before, pick) = self.first[i as usize];
            picks.push(pick);
            i = before;
        }
        let mut world = self.start.clone();
        let mut way = Vec::new();
        for pick in picks.into_iter().rev() {
            let step = world.steps(self.rules).swap_remove(pick as usize);
            world = world
                .take(step.clone(), self.rank, self.rules)
                .reduced(self.rules);
            way.push(step);
        }
        way
    }
}

/// What a search is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Aim {
    /// The shortest way to a split, and whether a world is stuck: it keeps
    /// every world that it has still to visit.
    Ways,
    /// Whether there is a split, among many millions of worlds. It goes
    /// deep first, and so keeps few whole worlds at a time.
    Split,
}

fn search(rank: &'static [WorkerId], rules: Rules) -> Found {
    search_from(World::new(), rank, rules, Aim::Ways)
}

fn search_from(first: World, rank: &'static [WorkerId], rules: Rules, aim: Aim) -> Found {
    let print = |w: &World| {
        let mut h = DefaultHasher::new();
        w.hash(&mut h);
        h.finish()
    };
    let ways = aim == Aim::Ways;
    let mut seen = Seen {
        by: BTreeMap::from([(print(&first), 0)]),
        first: vec![(0, 0)],
        before: vec![Vec::new()],
        rank,
        rules,
        start: first.clone(),
    };
    let mut queue = VecDeque::from([(0, first)]);
    let mut done: Vec<u32> = Vec::new();
    let mut found = Found::default();
    while let Some((at, w)) = match aim {
        Aim::Ways => queue.pop_front(),
        Aim::Split => queue.pop_back(),
    } {
        found.states += 1;
        if found.states % 10_000_000 == 0 {
            eprintln!(
                "{rank:?}: {} states, {} to go on from",
                found.states,
                queue.len()
            );
        }
        if w.split(rules) {
            found.split = Some(seen.way(at));
            return found;
        }
        if w.ended(rules) {
            found.all_used = true;
            done.extend(ways.then_some(at));
        }
        for (pick, step) in (0..).zip(w.steps(rules)) {
            let next = w.take(step, rank, rules).reduced(rules);
            let to = match seen.by.entry(print(&next)) {
                Entry::Occupied(e) => *e.get(),
                Entry::Vacant(e) => {
                    let to = seen.first.len() as u32;
                    e.insert(to);
                    seen.first.push((at, pick));
                    seen.before.extend(ways.then(Vec::new));
                    queue.push_back((to, next));
                    to
                }
            };
            if ways {
                seen.before[to as usize].push(at);
            }
        }
    }
    if !ways {
        return found;
    }
    let mut ends = vec![false; seen.first.len()];
    while let Some(w) = done.pop() {
        if !std::mem::replace(&mut ends[w as usize], true) {
            done.extend(&seen.before[w as usize]);
        }
    }
    found.stuck = (0..)
        .zip(&ends)
        .find(|(_, e)| !**e)
        .map(|(i, _)| seen.way(i));
    found
}

fn downs() -> u8 {
    std::env::var("NOXERVE_FIRST_SET_DOWNS").map_or(2, |n| n.parse().expect("a number"))
}

/// Whom placement ranks first, second and third. Workers 2 and 3 do the
/// same steps, so their places are not exchanged.
const RANKS: [&[WorkerId]; 3] = [&[1, 2, 3], &[2, 1, 3], &[2, 3, 1]];

fn one_set_in_every_order(rank: &'static [WorkerId]) {
    let found = search(rank, Rules::default());
    assert!(found.split.is_none(), "two sets: {:#?}", found.split);
    assert!(found.stuck.is_none(), "stuck: {:#?}", found.stuck);
    assert!(found.all_used && found.states > 100_000, "{}", found.states);
}

/// Whatever the order of joins and first uses, the three workers use the
/// object on one set. A joiner ranks first here, and the founder second.
#[test]
fn one_set_in_every_order_if_a_joiner_ranks_first() {
    one_set_in_every_order(&[2, 1, 3]);
}

/// The same for every other placement. Runs with the nightly protocol
/// checks.
#[test]
#[ignore = "hundreds of thousands of states each"]
fn one_set_in_every_order_if_the_founder_ranks_first_or_last() {
    one_set_in_every_order(&[1, 2, 3]);
    one_set_in_every_order(&[2, 3, 1]);
}

/// A planted bug: a worker that answers without adding the asker to its
/// universe.
#[test]
fn a_worker_that_forgets_its_asker_is_found() {
    let rules = Rules {
        forget_asker: true,
        ..Rules::default()
    };
    assert!(search(&[2, 1, 3], rules).split.is_some());
}

/// A planted bug: joiners that do not hear of each other.
#[test]
fn joiners_that_do_not_hear_of_each_other_are_found() {
    let rules = Rules {
        name_nobody: true,
        ..Rules::default()
    };
    assert!(search(&[2, 1, 3], rules).split.is_some());
}

/// Workers that join learn a set from a worker outside it, if the only one
/// in it is down: that one names it, since its answer gives nobody who
/// does. Runs with the nightly protocol checks.
#[test]
#[ignore = "millions of states"]
fn a_set_whose_workers_are_down_is_named_by_another() {
    let rules = Rules {
        learn: true,
        ..Rules::default()
    };
    let first = World::pinner_down();
    let found = search_from(first, &[2, 3, 4, 1], rules, Aim::Split);
    eprintln!("{} states", found.states);
    assert!(found.split.is_none(), "{:#?}", found.split);
    assert!(found.all_used);
}

/// The planted bug of the next test, found by the same search.
#[test]
fn a_worker_that_leaves_out_what_nobody_else_names_is_found() {
    let rules = Rules {
        learn: true,
        leave_out: true,
        ..Rules::default()
    };
    let first = World::pinner_down();
    let found = search_from(first, &[2, 3, 4, 1], rules, Aim::Ways);
    assert!(found.split.is_some(), "{} states", found.states);
}

/// One order of the same: worker 3 joins through 2, and 4 through 3, and
/// then both use the object, with each other's grants alone. A planted bug:
/// worker 2 leaves the set out all the same. With three workers one of any
/// two knows of the set, so it takes four to show.
#[test]
fn a_worker_that_leaves_out_what_nobody_else_names_splits_a_set() {
    let run = |leave_out| {
        let rules = Rules {
            leave_out,
            ..Rules::default()
        };
        let mut w = World::pinner_down();
        let turn = |step: &Step| match step {
            Step::Leave { .. } => Some(0),
            Step::Join { id: 3, by: 2 } => Some(1),
            Step::Ask { .. } | Step::AskWorkers { .. } | Step::Deliver(..) => Some(2),
            Step::Enter { .. } | Step::Complete(_) => Some(3),
            Step::Join { id: 4, by: 3 } => Some(4),
            Step::Pick(3 | 4) | Step::Grant { member: 3 | 4, .. } => Some(5),
            _ => None,
        };
        for _ in 0..100 {
            let next = (w.steps(rules).into_iter())
                .filter_map(|s| turn(&s).map(|t| (t, s)))
                .min_by_key(|(t, _)| *t);
            let Some((_, step)) = next else {
                return w;
            };
            w = w.take(step, &[2, 3, 4, 1], rules);
        }
        panic!("it does not end: {w:#?}");
    };
    let right = run(false);
    for id in [3, 4] {
        assert_eq!(right.up[&id].pinned, Some(vec![1]), "worker {id}");
    }
    assert!(!right.split(Rules::default()));
    assert!(run(true).split(Rules::default()));
}

/// What stays open (protocol.md, section 13, item 26): a worker uses the
/// object on itself alone and goes down before any other worker used it;
/// one joins then, hears of no set, and uses another.
#[test]
fn a_worker_that_joins_while_the_only_pinner_is_down_is_the_gap_left() {
    let rules = Rules {
        downs: 1,
        ..Rules::default()
    };
    let way = search(&[2, 1, 3], rules).split.expect("the gap");
    assert!(way.iter().any(|s| matches!(s, Step::Down(2))), "{way:#?}");
}

/// The same gap, with a worker that went down and is up again: until it is
/// back in the view of the member that admits another, that one is not told
/// of it. So the rule asks for more than that every other worker is up.
#[test]
fn a_worker_that_joins_before_another_is_back_in_view_is_not_told_of_it() {
    let rules = Rules {
        downs: 1,
        back: true,
        one_at_a_time: true,
        ..Rules::default()
    };
    let way = search(&[2, 1, 3], rules).split.expect("the gap");
    let back = way.iter().position(|s| matches!(s, Step::Back { .. }));
    let join = way.iter().rposition(|s| matches!(s, Step::Join { .. }));
    assert!(back.is_some() && back < join, "{way:#?}");
}

/// The gap needs the join: if no worker goes down while another joins, and
/// none joins while one is down, or not yet back in the view of every other,
/// no two sets are used, whoever goes down, the newcomer included, for good
/// or not, as often as `NOXERVE_FIRST_SET_DOWNS` says (twice by default).
/// Takes minutes, so it runs with the nightly protocol checks.
#[test]
#[ignore = "millions of states"]
fn no_worker_down_splits_a_set_if_none_joins_meanwhile() {
    let rules = Rules {
        downs: downs(),
        back: true,
        one_at_a_time: true,
        all_in_view: true,
        ..Rules::default()
    };
    for rank in RANKS {
        let found = search_from(World::new(), rank, rules, Aim::Split);
        eprintln!("{rank:?}: {} states", found.states);
        assert!(found.split.is_none(), "{rank:?}: {:#?}", found.split);
    }
}

/// Three workers do not close the gap. Workers 2 and 3 are cut off, and
/// worker 4 joins through worker 1, which no longer has them in view: 1
/// and 4 are a quorum of the set placed over all four, and 2 and 3 one of
/// the set placed over the three they know of.
#[test]
fn a_worker_that_joins_the_smaller_side_of_a_cut_splits_a_set() {
    let first = World::group_of_three(Links::Cut);
    let found = search_from(first, &[1, 4, 2, 3], Rules::default(), Aim::Ways);
    let way = found.split.expect("the gap");
    let leaves = way
        .iter()
        .filter(|s| matches!(s, Step::Leave { at: 1, .. }));
    assert_eq!(leaves.count(), 2, "{way:#?}");
}

/// The rule closes it: if every worker had every other one in view as the
/// fourth joined, all use one set, wherever placement ranks whom, also when
/// the links are cut at any step, for good or until any later step.
///
/// The search starts cuts at the join: before it, the three only change
/// their views, and at the join the views are whole. And two of the 24
/// orders of placement stand for all. The set placed over three workers is
/// all of them, and over four it leaves out the last one, so orders with
/// the same worker last give the same steps. With worker 4 last, both sets
/// are the same one; and workers 2 and 3 do the same steps, so either
/// stands for both. Runs with the nightly protocol checks.
#[test]
#[ignore = "millions of states"]
fn a_cut_splits_no_set_if_all_were_in_view_as_the_fourth_joined() {
    const RANKS: [&[WorkerId]; 2] = [&[4, 2, 3, 1], &[4, 1, 2, 3]];
    for rank in RANKS {
        let rules = Rules {
            cut: true,
            all_in_view: true,
            ..Rules::default()
        };
        let found = search_from(World::group_of_three(Links::Whole), rank, rules, Aim::Split);
        eprintln!("{rank:?}: {} states", found.states);
        assert!(found.split.is_none(), "{rank:?}: {:#?}", found.split);
        assert!(found.all_used, "{rank:?}");
    }
}
