//! The checks of the `join` state machine in composites of several joining
//! workers, some next to a member of an existing group.
//!
//! [`explore`] runs the real machines of three or four workers through
//! every order of events, for every way to hand them each other's
//! addresses. It checks, at each founding, the law of foundations.md,
//! section 13: if a member of a group can still admit any worker in the
//! founder's closed set, nobody founds; and, where no event is left, that
//! nobody who can reach a group waits outside it. Frames that wait on one
//! link are delivered as one, as their union is what the receiver keeps.
//! [`random`] keeps the frames apart, with more workers, several crashes,
//! and workers that are admitted but not in the group yet; [`raised`] has
//! members come to know a later start of a worker, one or two past the one
//! that asked, and refuse it, crash and come back, or answer late;
//! [`rejoin`] has members crash and come back as starts that join, through
//! workers that are admitted and not in the group yet. Where no event is
//! left, no worker waits to enter the group unless the worker that admitted
//! it is down for good, or waits for ever as its setting says.
//!
//! A crash is checked with one founder alone: when a worker between two of
//! them stops, one may found by what it settled meanwhile, and the other by
//! what it heard before.
//!
//! `NOXERVE_JOIN_SWEEP=full` runs the sweeps of protocol.yml.

// The states seen are only looked up, never listed.
#![allow(clippy::disallowed_types)]

use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use noxerve_machine::{Machine, law};

use super::*;

/// The rule a worker takes its set for closed by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Rule {
    /// The machine's own.
    Closed,
    /// Planted: every address of its own is settled or joining.
    Joining,
    /// Planted: so are those of each worker it waits for itself, and no
    /// further.
    Waiting,
    /// Planted: a worker that goes on as a later start leaves what it asked
    /// as the start before.
    Unasked,
    /// Planted: a worker that goes on as a later start takes an admission
    /// before every request made as the start before has been answered.
    Unwaited,
    /// Planted: a worker counts an address that the start before asked,
    /// whose answer it waits for, as settled, as it counts any other.
    Unawaited,
    /// Planted: a worker that is admitted, and not in the group yet, keeps
    /// waiting for the start that admitted it when that start is gone.
    Limbo,
    /// Planted: such a worker admits whoever asks, and the workers it
    /// admitted take its list for the group's.
    Island,
    /// Planted: such a worker takes the start that admitted it for gone
    /// while it is away, as when its link breaks for a while.
    Hasty,
    /// Planted: such a worker takes no word of a member that the start
    /// that admitted it is gone.
    Deaf,
    /// Planted: such a worker does not ask a member again whose watch on
    /// that start ended without a word.
    NoRewatch,
    /// Planted: a later start of the worker that admitted it does not
    /// answer its watch.
    NoSuccessor,
    /// Planted: a joining start that a watch names an earlier start of its
    /// own with the same count takes no later one.
    Untaught,
    /// Planted: the founding rule before giving way: of two founders that
    /// depend on each other, the smaller founds, by what each knows.
    Eager,
    /// Planted: a founder that gives way says still that it founds.
    Loud,
    /// Planted: a founder gives way to the smallest other start that says
    /// it founds, smaller than its own or not.
    Either,
    /// Planted: a founder does not tell the program what its founding
    /// waits on.
    Untold,
    /// Planted: a start that holds stored membership of its group does as
    /// its founding says, as one without: it fails or waits.
    Unresumed,
    /// Planted: a start that holds stored membership resumes while another
    /// start of its set still says that it resumes.
    Twice,
    /// Planted: a give-way to a start that resumes holds for good, also
    /// once that start is passed or gone from the set.
    Sticky,
    /// Planted: a start leaves out the addresses its record of the group
    /// holds.
    Unremembered,
    /// Planted: a start that holds stored membership takes no census of
    /// its record: it decides by its set alone.
    Uncounted,
    /// Planted: a start that holds stored membership follows nobody: it
    /// claims, and resumes once every address of its record answered.
    Following,
}

impl Rule {
    pub(crate) fn closed(self, closed: bool, me: Start, known: &Reports) -> bool {
        let on = |s: Start| known.get(&s).and_then(|r| r.on.clone());
        match self {
            Rule::Closed
            | Rule::Unasked
            | Rule::Unwaited
            | Rule::Unawaited
            | Rule::Limbo
            | Rule::Island
            | Rule::Hasty
            | Rule::Deaf
            | Rule::NoRewatch
            | Rule::NoSuccessor
            | Rule::Untaught
            | Rule::Eager
            | Rule::Loud
            | Rule::Either
            | Rule::Untold
            | Rule::Unresumed
            | Rule::Twice
            | Rule::Sticky
            | Rule::Unremembered
            | Rule::Uncounted
            | Rule::Following => closed,
            Rule::Joining => on(me).is_some(),
            Rule::Waiting => on(me).is_some_and(|w| w.into_iter().all(|s| on(s).is_some())),
        }
    }
}

/// The placement seed of the group in the composite.
pub(super) const SEED: &[u8] = b"model";

pub(super) fn config(worker: u64, founding: Founding) -> Config {
    Config {
        me: start(worker, 1),
        founding,
        stored: false,
        record: Vec::new(),
        given: usize::MAX,
        seed: SEED.to_vec(),
        bound: crate::wire::MAX_REPORTS,
        attempts: ATTEMPTS,
        rule: Rule::Closed,
    }
}

pub(super) fn start(worker: u64, incarnation: u64) -> Start {
    Start {
        worker,
        incarnation,
    }
}

pub(super) fn report(worker: u64, number: u64, on: Option<&[u64]>) -> Report {
    Report {
        of: start(worker, 1),
        number,
        founds: false,
        resumes: false,
        holds: false,
        on: on.map(|on| on.iter().map(|&w| start(w, 1)).collect()),
    }
}

pub(super) fn step(join: &mut Join, input: Input) -> Vec<Output> {
    let mut out = Vec::new();
    join.step(input, &mut out);
    out
}

pub(super) fn silent(i: usize) -> Input {
    Input::Unanswered(i, "no answer".into())
}

/// A setting the composite is run in.
#[derive(Clone, Debug)]
struct Setting {
    /// The addresses of each worker, as workers.
    addresses: Vec<BTreeSet<usize>>,
    /// The links that cannot be opened.
    cut: BTreeSet<(usize, usize)>,
    /// What each worker does once its set is closed; `None` for a member
    /// of an existing group.
    founding: Vec<Option<Founding>>,
    rule: Rule,
    /// The attempts that settle an address.
    attempts: u32,
    /// The crashes of joining workers, each followed by a restart.
    crashes: u32,
    /// The times a member that a worker asks comes to know a later start
    /// of it, one or two past the start that asked.
    raises: u32,
    /// The crashes of members, each followed by a restart.
    falls: u32,
    /// The requests that are late: past [`ASK_TICKS`] without an answer.
    lates: u32,
    /// Whether an admitted worker is in the group only after a while: once
    /// the worker that admitted it answers its gossip.
    limbo: bool,
    /// How a member that crashed comes back: as a member at once (`None`),
    /// or as a start that joins through its addresses, set so.
    rising: Option<Founding>,
    /// Whether such a start lost its state: it takes the count it had,
    /// which the workers that knew it refuse.
    amnesia: bool,
    /// Whether the frames that wait on a link are delivered one by one.
    frames: bool,
    /// The watches of workers in limbo that end without a word: the word
    /// is lost, or the link closes.
    losses: u32,
    /// The crashes of joining workers that stay down.
    downs: u32,
    /// Whether the addresses of every worker lead to every other: then no
    /// worker resumes or founds a group while another is in one.
    one: bool,
    /// The members of each worker's record that are not among the addresses
    /// it is given: the census alone asks them, and they come after the
    /// given ones. A subset of its addresses; none if empty.
    remembered: Vec<BTreeSet<usize>>,
    /// The members of each worker's record among the addresses it is
    /// given; if empty, every worker's record holds all its addresses.
    recorded: Vec<BTreeSet<usize>>,
    /// The most reports a set holds, below [`crate::wire::MAX_REPORTS`] to
    /// try the bound in a small group.
    bound: Option<usize>,
    /// Whether the whole group restarts: every member begins fallen, and
    /// comes back with its data directory unless `amnesia` or `lost` say
    /// otherwise.
    whole: bool,
    /// The one member that loses its data directory as it crashes.
    lost: Option<usize>,
}

/// One worker of the composite.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Worker {
    /// Its join runs.
    Joining(Join),
    /// It was admitted, and is not in the group yet: the worker that
    /// admitted it, which it gossips through.
    Admitted(Join, usize),
    /// It is in a group.
    Member,
    /// Its start failed.
    Failed,
    /// It crashed, and will start again.
    Down,
    /// A member that crashed, and will start again.
    Fallen,
    /// It crashed, and stays down.
    Dead,
}

/// The link of a worker that asks to one it asks.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Link {
    /// The request is on its way.
    Asked,
    /// The worker asked is joining, or was; the frames on their way, each
    /// with the incarnation that sent it.
    Open(VecDeque<(u64, Vec<Report>)>),
    /// Its worker is gone.
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct World {
    workers: Vec<Worker>,
    incarnations: Vec<u64>,
    /// By the worker that asks, then the one asked.
    links: BTreeMap<(usize, usize), Link>,
    /// The incarnation that asked on each link.
    askers: BTreeMap<(usize, usize), u64>,
    /// The addresses to be asked again after a pause.
    paused: BTreeSet<(usize, usize)>,
    crashes: u32,
    raises: u32,
    falls: u32,
    lates: u32,
    /// The starts each worker has had.
    starts: Vec<u64>,
    /// The worker that admitted each one that was in limbo, and its start
    /// and incarnation then, until the admitted one crashes.
    admitted_by: BTreeMap<usize, (usize, u64, u64)>,
    /// The newest start of each joining worker that each member knows, by
    /// the member, then the worker.
    known: BTreeMap<(usize, usize), u64>,
    /// The admissions of its start that each worker has in hand, by the
    /// worker, then the member: the start of the member that gave it, and
    /// its incarnation.
    held: BTreeMap<(usize, usize), (u64, u64)>,
    /// The workers an address answered after they had settled it, and told
    /// the others so, and those they admitted: only a crash brings that
    /// about.
    revived: BTreeSet<usize>,
    /// While an admission of a start before is handed over: the worker and
    /// the address. `None` at rest.
    stale: Option<(usize, usize)>,
    /// The inputs the first join of worker 0 took, if frames are kept
    /// apart.
    taken: Vec<Input>,
    /// Whether worker 0 crashed, which ended that join.
    restarted: bool,
    /// The newest start of the second worker that the first heard of on a
    /// link of a join.
    learned: BTreeMap<(usize, usize), u64>,
    /// The watches of workers in limbo, by the worker, then the member
    /// asked: whether it is under way, or ended without a word.
    watches: BTreeMap<(usize, usize), bool>,
    losses: u32,
    downs: u32,
    /// How recent each worker's stored membership is, if it holds one
    /// ([`World::entered`]).
    stored: Vec<Option<u64>>,
    /// The workers that entered the group so far.
    entries: u64,
}

/// One event of the composite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    /// The link from the first to the second worker moves on: the request
    /// arrives, or what the second sent does, or that it closed.
    Link(usize, usize),
    Paused(usize, usize),
    Enters(usize),
    /// The start that admitted this worker, which is not in the group yet,
    /// is gone: it joins again.
    Orphaned(usize),
    /// The first worker, not in the group yet, asks the second to say
    /// once the start that admitted it is gone.
    Watch(usize, usize),
    /// That watch ends without a word.
    Lost(usize, usize),
    /// The second worker, a member or a later start of the worker that
    /// admitted the first, tells the first, which watches through it, that
    /// the start that admitted it is gone: it joins again.
    Verdict(usize, usize),
    Crash(usize),
    Restart(usize),
    /// The second worker, a member, comes to know the start of the first
    /// that is this many past the one that asked it.
    Raise(usize, usize, u64),
    /// A member crashes.
    Fall(usize),
    /// A member that crashed is back.
    Rise(usize),
    /// The request of the first worker to the second is late.
    Late(usize, usize),
    /// A joining worker crashes, and stays down.
    Dies(usize),
    /// The program forces the founding of a worker set to found, which
    /// told it what that founding waits on, once nothing else happens and
    /// a worker is down for good.
    Force(usize),
}

impl Setting {
    fn can_reach(&self, i: usize, j: usize) -> bool {
        !self.cut.contains(&(i, j))
    }

    /// The setting of worker `i` when it joins: its own, or, for a member
    /// that comes back, the one it comes back with. One that comes back
    /// with no address starts a group, as a worker given none does.
    fn founding(&self, i: usize) -> Option<Founding> {
        match (self.founding[i], self.addresses[i].is_empty()) {
            (Some(founding), _) => Some(founding),
            (None, true) => self.rising.map(|_| Founding::Found),
            (None, false) => self.rising,
        }
    }

    /// The join of worker `i` as the start `incarnation`, with stored
    /// membership of the group if `stored`.
    fn join(&self, i: usize, incarnation: u64, stored: Option<u64>) -> Join {
        let record = self.record(i).into_iter();
        let config = Config {
            me: start(i as u64, incarnation),
            founding: self.founding(i).expect("a joining worker"),
            stored: stored.is_some(),
            record: record.map(|j| (self.place(i, j), j as u64)).collect(),
            given: self.addresses[i].len() - self.census(i).count(),
            seed: SEED.to_vec(),
            bound: self.bound.unwrap_or(crate::wire::MAX_REPORTS),
            attempts: self.attempts,
            rule: self.rule,
        };
        Join::new(config, (0..self.addresses[i].len()).collect())
    }

    /// The members of worker `i`'s record: its addresses, unless the
    /// setting gives records.
    pub(super) fn record(&self, i: usize) -> BTreeSet<usize> {
        if self.recorded.is_empty() {
            return self.addresses[i].clone();
        }
        let of = |v: &Vec<BTreeSet<usize>>| v.get(i).cloned().unwrap_or_default();
        &of(&self.remembered) | &of(&self.recorded)
    }

    /// The addresses of worker `i` that the census alone asks.
    fn census(&self, i: usize) -> impl Iterator<Item = &usize> {
        self.remembered.get(i).into_iter().flatten()
    }

    /// The worker at place `place` of the addresses of `i`: those it is
    /// given first, then those the census alone asks, each by worker.
    fn at(&self, i: usize, place: usize) -> usize {
        let census = self.remembered.get(i);
        let is_census = |j: &&usize| census.is_some_and(|c| c.contains(j));
        let given = self.addresses[i].iter().filter(|j| !is_census(j));
        *given
            .chain(self.addresses[i].iter().filter(|j| is_census(j)))
            .nth(place)
            .expect("an address")
    }

    /// Whether member `j` comes back without its data directory.
    fn forgets(&self, j: usize) -> bool {
        self.amnesia || self.lost == Some(j)
    }

    /// The place of worker `j` in the addresses of `i` ([`Setting::at`]).
    fn place(&self, i: usize, j: usize) -> usize {
        (0..self.addresses[i].len())
            .find(|&p| self.at(i, p) == j)
            .expect("an address")
    }

    fn world(&self) -> World {
        let n = self.founding.len();
        let mut world = World {
            workers: (0..n)
                .map(|i| match self.founding[i] {
                    Some(_) => Worker::Joining(self.join(i, 1, None)),
                    None if self.whole => Worker::Fallen,
                    None => Worker::Member,
                })
                .collect(),
            incarnations: vec![1; n],
            links: BTreeMap::new(),
            askers: BTreeMap::new(),
            stale: None,
            paused: BTreeSet::new(),
            crashes: self.crashes,
            raises: self.raises,
            falls: self.falls,
            starts: vec![1; n],
            admitted_by: BTreeMap::new(),
            lates: self.lates,
            known: BTreeMap::new(),
            held: BTreeMap::new(),
            revived: BTreeSet::new(),
            taken: Vec::new(),
            restarted: false,
            learned: BTreeMap::new(),
            watches: BTreeMap::new(),
            losses: self.losses,
            downs: self.downs,
            stored: (self.founding.iter())
                .map(|f| f.is_none().then_some(0))
                .collect(),
            entries: 0,
        };
        for i in 0..n {
            if self.founding[i].is_some() {
                world.input(self, i, Input::Start).expect("nobody is there");
            }
        }
        world
    }
}

impl World {
    fn is_up(&self, i: usize) -> bool {
        !matches!(
            self.workers[i],
            Worker::Failed | Worker::Down | Worker::Fallen | Worker::Dead
        )
    }

    /// The workers that could still admit `i`, directly or through others
    /// that they admit first: along addresses that are not settled, and not
    /// through a worker that an address it had settled answered, which the
    /// law leaves out; or, if `settled`, along all.
    fn admitters(&self, s: &Setting, i: usize, settled: bool) -> BTreeSet<usize> {
        let (mut seen, mut todo) = (BTreeSet::from([i]), vec![i]);
        while let Some(i) = todo.pop() {
            let Worker::Joining(join) = &self.workers[i] else {
                continue;
            };
            for &j in &s.addresses[i] {
                let place = s.place(i, j);
                if s.can_reach(i, j)
                    && self.is_up(j)
                    && (settled || !(join.is_settled(place) || self.revived.contains(&j)))
                    && seen.insert(j)
                {
                    todo.push(j);
                }
            }
        }
        seen
    }

    fn in_a_group(&self, workers: &BTreeSet<usize>) -> Option<usize> {
        workers
            .iter()
            .copied()
            .find(|&i| matches!(self.workers[i], Worker::Member | Worker::Admitted(..)))
    }

    /// Whether worker `j` admits a worker as soon as it asks: it is in the
    /// group. One that is admitted, and not in it yet, does not.
    fn admits(&self, s: &Setting, j: usize) -> bool {
        match &self.workers[j] {
            Worker::Member => true,
            Worker::Admitted(..) => s.rule == Rule::Island,
            _ => false,
        }
    }

    /// Whether the start that worker `through` admitted a worker as is in
    /// the group, and so answers its gossip with the group's list.
    fn lists(&self, s: &Setting, through: usize) -> bool {
        match self.workers[through] {
            Worker::Member => true,
            Worker::Admitted(..) => s.rule == Rule::Island,
            _ => false,
        }
    }

    /// One of `workers` that may found a group: set to, and joining, with
    /// no address that only an answer settles left unsettled.
    fn founder(&self, s: &Setting, workers: &BTreeSet<usize>) -> Option<usize> {
        workers.iter().copied().find(|&i| {
            s.founding(i) == Some(Founding::Found)
                && matches!(&self.workers[i], Worker::Joining(join) if !join.keeps())
        })
    }

    /// Closes the links of worker `i`: those it opened at once, and those
    /// opened to it as their events.
    fn close(&mut self, i: usize) {
        let opened: Vec<usize> = self
            .links
            .keys()
            .filter(|&&(from, _)| from == i)
            .map(|&(_, to)| to)
            .collect();
        for to in opened {
            self.hang_up(i, to);
        }
        for (&(_, to), link) in &mut self.links {
            if to == i {
                *link = Link::Closed;
            }
        }
        self.paused.retain(|&(from, _)| from != i);
        self.end_watches(i);
    }

    /// Worker `i` closes its link to `j`.
    fn hang_up(&mut self, i: usize, j: usize) {
        if let Some(Link::Open(_)) = self.links.remove(&(i, j))
            && let Worker::Joining(join) | Worker::Admitted(join, ..) = &mut self.workers[j]
        {
            join.step(Input::Gone(i as u64), &mut Vec::new());
        }
    }

    /// Hands `input` to the machine of worker `i` and carries out what it
    /// gives; an error is a broken law.
    fn input(&mut self, s: &Setting, i: usize, input: Input) -> Result<(), String> {
        let (Worker::Joining(join) | Worker::Admitted(join, ..)) = &mut self.workers[i] else {
            return Ok(());
        };
        if s.frames && i == 0 && !self.restarted {
            self.taken.push(input.clone());
        }
        let mut out = Vec::new();
        join.step(input, &mut out);
        for o in out {
            let to = |place: usize| s.at(i, place);
            match o {
                Output::Ask(place) => {
                    self.links.insert((i, to(place)), Link::Asked);
                    self.askers.insert((i, to(place)), self.incarnations[i]);
                }
                Output::Drop(place) => {
                    self.hang_up(i, to(place));
                }
                Output::Pause(place) => {
                    self.paused.insert((i, to(place)));
                }
                Output::Answer(link, reports) => {
                    let link = self.links.get_mut(&(link as usize, i)).expect("a link");
                    let of = self.incarnations[i];
                    match link {
                        Link::Open(frames) => match frames.back_mut() {
                            Some((from, last)) if !s.frames && *from == of => {
                                let mut union = Reports::new();
                                merge(&mut union, last.iter().chain(&reports));
                                *last = union.into_values().collect();
                            }
                            _ => frames.push_back((of, reports)),
                        },
                        link => *link = Link::Open(VecDeque::from([(of, reports)])),
                    }
                }
                Output::Joined(_) | Output::Found | Output::Resumed => {
                    if let Output::Joined(place) = o
                        && self.stale == Some((i, place))
                    {
                        let j = to(place);
                        let now = self.incarnations[i];
                        return Err(format!("{j} admits the start before of {i}, now {now}"));
                    }
                    match o {
                        Output::Found => self.starts_group(s, i, "founds")?,
                        Output::Resumed => self.starts_group(s, i, "resumes")?,
                        _ => self.unpassed(s, i)?,
                    }
                    let by = |place| self.held.get(&(i, to(place))).copied();
                    let by = match o {
                        Output::Joined(place) => by(place),
                        _ => None,
                    };
                    self.held.retain(|&(w, _), _| w != i);
                    let opened: Vec<usize> = self
                        .links
                        .keys()
                        .filter(|&&(from, _)| from == i)
                        .map(|&(_, to)| to)
                        .collect();
                    for to in opened {
                        self.hang_up(i, to);
                    }
                    self.paused.retain(|&(from, _)| from != i);
                    let through = match o {
                        Output::Joined(place) if s.limbo => Some(to(place)),
                        _ => None,
                    };
                    let was = std::mem::replace(&mut self.workers[i], Worker::Member);
                    if let (Worker::Joining(join), Some(through)) = (was, through) {
                        self.workers[i] = Worker::Admitted(join, through);
                        let now = (self.starts[through], self.incarnations[through]);
                        let (start, incarnation) = by.unwrap_or(now);
                        self.admitted_by.insert(i, (through, start, incarnation));
                    }
                    if self.workers[i] == Worker::Member {
                        self.entered(i);
                        // Its answers to those that asked follow.
                        return Ok(());
                    }
                }
                Output::Waits(_) => {}
                Output::Refused(_) | Output::Unreachable(_) => {
                    self.in_hand(i, "fails")?;
                    self.unawaited(i, "fails")?;
                    self.abandons(s, i, "fails")?;
                    let others = self.admitters(s, i, false);
                    if let Some(m) = self
                        .in_a_group(&others)
                        .or_else(|| self.founder(s, &others).filter(|&f| f != i))
                    {
                        return Err(format!("{i} fails, and {m} can still admit it"));
                    }
                    self.fails(i, &others)?;
                    self.workers[i] = Worker::Failed;
                    self.close(i);
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// The events that can come next.
    fn events(&self, s: &Setting) -> Vec<Event> {
        let mut events = Vec::new();
        for (&(i, j), link) in &self.links {
            let moves = match link {
                Link::Asked | Link::Closed => true,
                Link::Open(frames) => !frames.is_empty() || self.admits(s, j),
            };
            // A request that reaches a joining worker commutes with every
            // other event, as the frames that wait on its link are
            // delivered as one: it goes first.
            if !s.frames
                && *link == Link::Asked
                && s.can_reach(i, j)
                && matches!(self.workers[j], Worker::Joining(_))
            {
                return vec![Event::Link(i, j)];
            }
            if moves {
                events.push(Event::Link(i, j));
            }
            if self.raises > 0
                && self.workers[j] == Worker::Member
                && s.can_reach(i, j)
                && match link {
                    Link::Asked => true,
                    Link::Open(frames) => frames.is_empty(),
                    Link::Closed => false,
                }
            {
                events.extend([Event::Raise(i, j, 1), Event::Raise(i, j, 2)]);
            }
            if self.lates > 0 && *link == Link::Asked {
                events.push(Event::Late(i, j));
            }
        }
        for &(i, j) in &self.paused {
            // Asking a settled address that still does not answer changes
            // nothing.
            let settled = match &self.workers[i] {
                Worker::Joining(join) => join.is_quiet(s.place(i, j)),
                _ => true,
            };
            if !settled || (s.can_reach(i, j) && self.is_up(j)) {
                events.push(Event::Paused(i, j));
            }
        }
        for (i, w) in self.workers.iter().enumerate() {
            match w {
                Worker::Joining(_) => {
                    if self.crashes > 0 {
                        events.push(Event::Crash(i));
                    }
                    if self.downs > 0 {
                        events.push(Event::Dies(i));
                    }
                }
                // Once the worker that admitted it answers its gossip with
                // the group's list; once it knows that start is gone, it
                // joins again.
                Worker::Admitted(_, through) => {
                    if self.lists(s, *through) {
                        events.push(Event::Enters(i));
                    }
                    if self.orphaned_now(s, i) {
                        events.push(Event::Orphaned(i));
                    }
                    self.watch_events(s, i, &mut events);
                }
                Worker::Down => events.push(Event::Restart(i)),
                Worker::Member if self.falls > 0 && s.founding[i].is_none() => {
                    events.push(Event::Fall(i));
                }
                Worker::Fallen => events.push(Event::Rise(i)),
                _ => {}
            }
        }
        self.forcings(s, &mut events);
        events
    }

    fn take(&mut self, s: &Setting, event: Event) -> Result<(), String> {
        match event {
            Event::Paused(i, j) => {
                self.paused.remove(&(i, j));
                self.input(s, i, Input::Paused(s.place(i, j)))
            }
            Event::Enters(i) => self.enters(i),
            Event::Orphaned(i) => self.orphaned(s, i, None),
            Event::Watch(i, j) => self.watch(s, i, j),
            Event::Lost(i, j) => {
                self.losses -= 1;
                self.watches.insert((i, j), false);
                Ok(())
            }
            Event::Verdict(i, j) => self.verdict(s, i, j),
            Event::Crash(i) => {
                self.restarted |= i == 0;
                self.admitted_by.remove(&i);
                self.crashes -= 1;
                self.held.retain(|&(w, _), _| w != i);
                self.workers[i] = Worker::Down;
                self.close(i);
                Ok(())
            }
            Event::Restart(i) => {
                self.incarnations[i] += 1;
                self.starts[i] += 1;
                self.revived.remove(&i);
                let stored = self.stored[i];
                self.workers[i] = Worker::Joining(s.join(i, self.incarnations[i], stored));
                self.input(s, i, Input::Start)
            }
            Event::Raise(i, j, past) => {
                self.raises -= 1;
                let start = self.askers[&(i, j)] + past;
                let known = self.known.entry((j, i)).or_default();
                *known = start.max(*known);
                Ok(())
            }
            Event::Fall(j) => {
                self.falls -= 1;
                self.admitted_by.remove(&j);
                // Whoever is in the group knows the start that crashed.
                for k in 0..self.workers.len() {
                    if s.forgets(j) && k != j && self.in_a_group(&BTreeSet::from([k])).is_some() {
                        let known = self.known.entry((k, j)).or_default();
                        *known = self.incarnations[j].max(*known);
                    }
                }
                self.workers[j] = Worker::Fallen;
                self.close(j);
                Ok(())
            }
            Event::Rise(j) if s.rising.is_some() => {
                self.incarnations[j] += u64::from(!s.forgets(j));
                self.starts[j] += 1;
                if s.forgets(j) {
                    self.stored[j] = None;
                }
                let stored = self.stored[j];
                self.workers[j] = Worker::Joining(s.join(j, self.incarnations[j], stored));
                self.input(s, j, Input::Start)
            }
            Event::Rise(j) => {
                self.workers[j] = Worker::Member;
                Ok(())
            }
            Event::Late(i, j) => {
                self.lates -= 1;
                self.input(s, i, Input::Late(s.place(i, j)))
            }
            Event::Dies(i) => {
                self.downs -= 1;
                self.held.retain(|&(w, _), _| w != i);
                self.workers[i] = Worker::Dead;
                self.close(i);
                Ok(())
            }
            Event::Force(i) => self.input(s, i, Input::Force),
            Event::Link(i, j) => {
                let at = s.place(i, j);
                let up = s.can_reach(i, j) && self.is_up(j);
                let admits = self.admits(s, j);
                let link = self.links.get_mut(&(i, j)).expect("a link");
                match link {
                    Link::Asked if up && !admits => {
                        self.learn(j, i);
                        // One that holds the group's state says which worker
                        // it is; one the record of the start it asks does
                        // not hold is counted by that start's census.
                        let holder = self.holds_state(i).then(|| Holder {
                            worker: i as u64,
                            at: (!s.record(j).contains(&i) && s.addresses[j].contains(&i))
                                .then(|| s.place(j, i)),
                        });
                        return self.input(s, j, Input::Asked(i as u64, holder));
                    }
                    Link::Open(frames) if !frames.is_empty() => {
                        let (from, reports) = frames.pop_front().expect("a frame");
                        let from = start(j as u64, from);
                        self.answered(i, at);
                        self.learn(i, j);
                        return self.input(s, i, Input::Joining { at, from, reports });
                    }
                    _ => {}
                }
                let link = self.links.remove(&(i, j)).expect("a link");
                if link == Link::Closed || !up {
                    self.input(s, i, Input::Unanswered(at, String::new()))
                } else {
                    self.learn(i, j);
                    let (asked, now) = (self.askers[&(i, j)], self.incarnations[i]);
                    if let Some(&known) = self.known.get(&(j, i)).filter(|&&k| k >= asked) {
                        return self.refuse(s, i, j, known);
                    }
                    if asked != now {
                        // It must not take that admission.
                        self.stale = Some((i, at));
                        let taken = self.input(s, i, Input::Admitted(at));
                        self.stale = None;
                        return taken;
                    }
                    if let Worker::Admitted(join, ..) = &mut self.workers[j] {
                        join.step(Input::Gone(i as u64), &mut Vec::new());
                    }
                    self.answered(i, at);
                    if self.revived.contains(&j) {
                        self.revived.insert(i);
                    }
                    self.held
                        .insert((i, j), (self.starts[j], self.incarnations[j]));
                    self.input(s, i, Input::Admitted(at))
                }
            }
        }
    }

    /// The address at `at` of worker `i` gives an answer.
    fn answered(&mut self, i: usize, at: usize) {
        if matches!(&self.workers[i], Worker::Joining(join) if join.is_settled(at)) {
            self.revived.insert(i);
        }
    }

    /// Where no event is left, nobody that can reach a group, or a worker
    /// that may found one, waits outside it, and nobody set to fail waits
    /// but for an address that only an answer settles, or for a start that
    /// holds its group's state; and [`World::resumes_where_it_can`]. A worker still in
    /// limbo then waits as [`World::waits_to_enter`] allows, for a group it
    /// cannot enter: it is in none.
    fn settled(&self, s: &Setting) -> Result<(), String> {
        if let Some(i) = (0..self.workers.len()).find(|&i| self.waits_to_enter(s, i)) {
            return Err(format!("a cycle of joining waits: {}", self.waits(i)));
        }
        for (i, w) in self.workers.iter().enumerate() {
            let Worker::Joining(join) = w else {
                continue;
            };
            let others = self.admitters(s, i, true);
            let member = others
                .iter()
                .copied()
                .find(|&j| self.workers[j] == Worker::Member);
            if let Some(j) = member.or_else(|| self.founder(s, &others)) {
                return Err(format!("{i} waits for ever, and can reach {j}"));
            }
            let state = others.iter().any(|&j| self.holds_state(j));
            if s.founding[i] == Some(Founding::Fail) && !join.keeps() && !state {
                return Err(format!("{i} is set to fail, and waits for ever"));
            }
        }
        self.resumes_where_it_can(s)
    }
}

const WAIT: Option<Founding> = Some(Founding::Wait);
const FOUND: Option<Founding> = Some(Founding::Found);
const FAIL: Option<Founding> = Some(Founding::Fail);
const MEMBER: Option<Founding> = None;

/// Explores `founding` over every graph with up to `most` addresses each,
/// with every link as it is and, with `cut`, with each one cut; graphs
/// that differ in names alone are taken once if `once`.
fn sweep(
    founding: &[Option<Founding>],
    most: usize,
    cut: bool,
    (crashes, raises): (u32, u32),
    rule: Rule,
    once: bool,
) -> Swept {
    let settings = sweep_settings(founding, most, cut, (crashes, raises), rule, once);
    let label = format!(
        "{founding:?}, up to {most} addresses, cut {cut}, {crashes} crashes, {raises} raises, {rule:?}"
    );
    run(&settings, &label)
}

/// The settings [`sweep`] explores.
fn sweep_settings(
    founding: &[Option<Founding>],
    most: usize,
    cut: bool,
    (crashes, raises): (u32, u32),
    rule: Rule,
    once: bool,
) -> Vec<Setting> {
    let mut settings = Vec::new();
    for addresses in graphs(founding, most) {
        if once && !is_canonical(&addresses, founding) {
            continue;
        }
        let mut cuts = vec![BTreeSet::new()];
        if cut {
            for (i, set) in addresses.iter().enumerate() {
                cuts.extend(set.iter().map(|&j| BTreeSet::from([(i, j)])));
            }
        }
        settings.extend(cuts.into_iter().map(|cut| Setting {
            addresses: addresses.clone(),
            cut,
            founding: founding.to_vec(),
            rule,
            attempts: 1,
            crashes,
            raises,
            falls: 0,
            lates: 0,
            limbo: false,
            rising: None,
            amnesia: false,
            frames: false,
            losses: 0,
            downs: 0,
            one: false,
            remembered: Vec::new(),
            lost: None,
            recorded: Vec::new(),
            bound: None,
            whole: false,
        }));
    }
    settings
}

mod found;
mod raised;
mod random;
mod rejoin;
mod resume;
mod search;
mod sweeps;
mod watch;

use search::*;

#[test]
fn the_join_machine_obeys_the_laws_of_state_machines() {
    let mut x = 3u64;
    let mut below = |n: u64| {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (x >> 40) % n
    };
    for _ in 0..50 {
        let mut inputs = vec![Input::Start];
        for _ in 0..40 {
            let at = below(3) as usize;
            inputs.push(match below(13) {
                0 => Input::Admitted(at),
                1 => Input::Refused { at, denied: true },
                2 => Input::Refused { at, denied: false },
                3..=5 => Input::Joining {
                    at,
                    from: start(at as u64 + 2, 1),
                    reports: (0..3)
                        .map(|_| {
                            let on: Vec<u64> = (0..below(3)).map(|_| 1 + below(6)).collect();
                            report(2 + below(5), below(4), (below(4) > 0).then_some(&on))
                        })
                        .collect(),
                },
                6 => silent(at),
                7 => Input::Asked(below(3), None),
                8 => {
                    let (link, worker, at) = (below(3), 2 + below(4), below(4) as usize);
                    let at = (at < 3).then_some(at);
                    Input::Asked(link, Some(Holder { worker, at }))
                }
                9 => Input::Gone(below(3)),
                10 => Input::Raised {
                    at: (below(4) > 0).then_some(at),
                    incarnation: 2 + below(5),
                },
                _ => Input::Paused(at),
            });
        }
        let join = || Join::new(config(1, Founding::Found), vec![2, 0, 1]);
        law::determinism(join, &inputs).unwrap();
        law::whole_state(join(), &inputs).unwrap();
    }
}
