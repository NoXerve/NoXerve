//! The checks of the `join` state machine: unit tests, and composites of
//! several joining workers, some next to a member of an existing group.
//!
//! [`explore`] runs the real machines of three or four workers through
//! every order of events, for every way to hand them each other's
//! addresses. It checks, at each founding, the law of foundations.md,
//! section 13: if a member of a group can still admit any worker in the
//! founder's closed set, nobody founds; and, where no event is left, that
//! nobody who can reach a group waits outside it. Frames that wait on one
//! link are delivered as one, as their union is what the receiver keeps.
//! [`random_runs`] keeps the frames apart, with more workers, several
//! crashes, and workers that are admitted but not in the group yet.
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
}

impl Rule {
    pub(crate) fn closed(self, closed: bool, me: Start, known: &Reports) -> bool {
        let on = |s: Start| known.get(&s).and_then(|r| r.on.clone());
        match self {
            Rule::Closed => closed,
            Rule::Joining => on(me).is_some(),
            Rule::Waiting => on(me).is_some_and(|w| w.into_iter().all(|s| on(s).is_some())),
        }
    }
}

fn config(worker: u64, founding: Founding) -> Config {
    Config {
        me: start(worker, 1),
        founding,
        attempts: ATTEMPTS,
        rule: Rule::Closed,
    }
}

fn start(worker: u64, incarnation: u64) -> Start {
    Start {
        worker,
        incarnation,
    }
}

fn report(worker: u64, number: u64, on: Option<&[u64]>) -> Report {
    Report {
        of: start(worker, 1),
        number,
        founds: false,
        on: on.map(|on| on.iter().map(|&w| start(w, 1)).collect()),
    }
}

fn step(join: &mut Join, input: Input) -> Vec<Output> {
    let mut out = Vec::new();
    join.step(input, &mut out);
    out
}

fn silent(i: usize) -> Input {
    Input::Unanswered(i, "no answer".into())
}

/// Runs a join that nobody else asks, over `n` addresses whose workers
/// answer by `answer`: the addresses asked, and the last output. A worker
/// that only waits ends after 100 asks, without one.
fn run(
    n: usize,
    founding: Founding,
    mut answer: impl FnMut(usize) -> Input,
) -> (Vec<usize>, Option<Output>) {
    let mut join = Join::new(config(1, founding), (0..n).collect());
    let mut asked = Vec::new();
    let mut inputs = VecDeque::from([Input::Start]);
    while let Some(input) = inputs.pop_front() {
        for o in step(&mut join, input) {
            match o {
                Output::Ask(i) => {
                    asked.push(i);
                    if asked.len() > 100 {
                        return (asked, None);
                    }
                    inputs.push_back(answer(i));
                }
                Output::Pause(i) => inputs.push_back(Input::Paused(i)),
                end => return (asked, Some(end)),
            }
        }
    }
    (asked, None)
}

#[test]
fn a_join_nobody_answers_ends_after_every_address_had_its_attempts() {
    let (asked, end) = run(2, Founding::Fail, silent);
    assert_eq!(asked, [0, 1, 0, 1, 0, 1]);
    let why = "no answer".to_string();
    assert_eq!(
        end,
        Some(Output::Unreachable(vec![(0, why.clone()), (1, why)]))
    );
    assert_eq!(
        run(2, Founding::Found, silent),
        (vec![0, 1, 0, 1, 0, 1], Some(Output::Found))
    );
    // A worker set to wait keeps asking.
    let (asked, end) = run(2, Founding::Wait, silent);
    assert_eq!((asked.len(), end), (101, None));
    // Without an address, nobody can admit the worker.
    assert_eq!(
        run(0, Founding::Found, silent),
        (vec![], Some(Output::Found))
    );
}

#[test]
fn a_refusal_settles_its_address_and_a_denial_the_join() {
    let answer = |i| match i {
        0 => Input::Refused {
            at: 0,
            denied: false,
        },
        _ => silent(i),
    };
    let (asked, end) = run(2, Founding::Fail, answer);
    assert_eq!(asked, [0, 1, 0, 1, 0, 1]);
    assert_eq!(end, Some(Output::Refused(0)));
    assert_eq!(run(2, Founding::Found, answer).1, Some(Output::Found));
    for founding in [Founding::Fail, Founding::Wait, Founding::Found] {
        let (_, end) = run(2, founding, |at| Input::Refused { at, denied: true });
        assert_eq!(end, Some(Output::Refused(0)));
    }
}

#[test]
fn a_member_that_answers_a_later_attempt_admits() {
    let mut left = 5;
    let (asked, end) = run(3, Founding::Found, |i| {
        left -= 1;
        if left == 0 {
            Input::Admitted(i)
        } else {
            silent(i)
        }
    });
    assert_eq!((asked.len(), end), (6, Some(Output::Joined(1))));
}

#[test]
fn only_a_few_addresses_are_asked_at_once() {
    let mut join = Join::new(config(1, Founding::Found), (0..20).collect());
    let asks = |out: &[Output]| {
        out.iter()
            .filter_map(|o| match o {
                Output::Ask(i) => Some(*i),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        asks(&step(&mut join, Input::Start)),
        (0..ASKS).collect::<Vec<_>>()
    );
    // One that answers that it is joining makes place for the next, and
    // so does one that does not answer.
    let joining = Input::Joining {
        at: 3,
        from: start(4, 1),
        reports: vec![report(4, 1, None)],
    };
    assert_eq!(asks(&step(&mut join, joining)), [ASKS]);
    assert_eq!(asks(&step(&mut join, silent(0))), [ASKS + 1]);
}

#[test]
fn a_worker_tells_those_that_ask_what_it_depends_on() {
    let mut join = Join::new(config(1, Founding::Wait), vec![0, 1]);
    let me = |number, on| report(1, number, on);
    assert_eq!(
        step(&mut join, Input::Asked(7)),
        [Output::Answer(7, vec![me(1, None)])]
    );
    step(&mut join, Input::Start);
    step(&mut join, silent(1));
    step(&mut join, Input::Paused(1));
    step(&mut join, silent(1));
    step(&mut join, Input::Paused(1));
    step(&mut join, silent(1));
    // Every address is settled or joining: it passes on what it knows.
    let joining = |reports| Input::Joining {
        at: 0,
        from: start(2, 1),
        reports,
    };
    assert_eq!(
        step(&mut join, joining(vec![report(2, 4, Some(&[3]))])),
        [Output::Answer(
            7,
            vec![me(2, Some(&[2])), report(2, 4, Some(&[3]))]
        )]
    );
    // Only what changed goes out, and an older report changes nothing.
    assert_eq!(
        step(
            &mut join,
            joining(vec![report(2, 3, None), report(3, 1, Some(&[]))])
        ),
        [Output::Answer(7, vec![report(3, 1, Some(&[]))])]
    );
    assert_eq!(step(&mut join, joining(vec![report(2, 4, None)])), []);
    // A link that closed leaves the address open again, and its reports
    // with it.
    assert_eq!(
        step(&mut join, silent(0)),
        [Output::Pause(0), Output::Answer(7, vec![me(3, None)])]
    );
}

#[test]
fn beyond_the_bound_a_worker_reports_that_anyone_may_admit_it() {
    let mut join = Join::new(config(1, Founding::Wait), vec![0, 1]);
    step(&mut join, Input::Asked(7));
    step(&mut join, Input::Start);
    // Two workers, each of which depends on many that the other does not.
    let many = |from: u64| -> Vec<Report> {
        let on: Vec<u64> = (1..=MAX_REPORTS as u64 / 2)
            .map(|n| from * 1000 + n)
            .collect();
        on.iter()
            .map(|&w| report(w, 1, Some(&[])))
            .chain([report(from, 1, Some(&on))])
            .collect()
    };
    let joining = |at: usize| Input::Joining {
        at,
        from: start(at as u64 + 2, 1),
        reports: many(at as u64 + 2),
    };
    step(&mut join, joining(0));
    assert_eq!(step(&mut join, joining(1)), []);
    assert_eq!(join.report.on, None);
    // A link that carries more than the bound is closed.
    let mut too_many = many(2);
    too_many.extend(many(3));
    too_many.push(report(2, 2, Some(&[3])));
    let mut on: Vec<u64> = (1..=MAX_REPORTS as u64 / 2).map(|n| 2000 + n).collect();
    on.push(3);
    too_many.push(report(2, 3, Some(&on)));
    let out = step(
        &mut join,
        Input::Joining {
            at: 0,
            from: start(2, 1),
            reports: too_many,
        },
    );
    assert_eq!(out[..2], [Output::Drop(0), Output::Pause(0)]);
}

// ----- the composite --------------------------------------------------------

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
    /// Whether an admitted worker is in the group only after a while.
    limbo: bool,
    /// Whether the frames that wait on a link are delivered one by one.
    frames: bool,
}

/// One worker of the composite.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Worker {
    /// Its join runs.
    Joining(Join),
    /// It was admitted, and is not in the group yet.
    Admitted(Join),
    /// It is in a group.
    Member,
    /// Its start failed.
    Failed,
    /// It crashed, and will start again.
    Down,
}

/// The link of a worker that asks to one it asks.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Link {
    /// The request is on its way.
    Asked,
    /// The worker asked is joining, or was; the frames on their way.
    Open(VecDeque<Vec<Report>>),
    /// Its worker is gone.
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct World {
    workers: Vec<Worker>,
    incarnations: Vec<u64>,
    /// By the worker that asks, then the one asked.
    links: BTreeMap<(usize, usize), Link>,
    /// The addresses to be asked again after a pause.
    paused: BTreeSet<(usize, usize)>,
    crashes: u32,
    /// The workers an address answered after they had settled it, and told
    /// the others so, and those they admitted: only a crash brings that
    /// about.
    revived: BTreeSet<usize>,
    /// The inputs the first start of worker 0 took, if frames are kept
    /// apart.
    taken: Vec<Input>,
}

/// One event of the composite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    /// The link from the first to the second worker moves on: the request
    /// arrives, or what the second sent does, or that it closed.
    Link(usize, usize),
    Paused(usize, usize),
    Enters(usize),
    Crash(usize),
    Restart(usize),
}

impl Setting {
    fn can_reach(&self, i: usize, j: usize) -> bool {
        !self.cut.contains(&(i, j))
    }

    fn join(&self, i: usize, incarnation: u64) -> Join {
        let config = Config {
            me: start(i as u64, incarnation),
            founding: self.founding[i].expect("a joining worker"),
            attempts: self.attempts,
            rule: self.rule,
        };
        Join::new(config, (0..self.addresses[i].len()).collect())
    }

    /// The place of worker `j` in the addresses of `i`.
    fn place(&self, i: usize, j: usize) -> usize {
        self.addresses[i]
            .iter()
            .position(|&a| a == j)
            .expect("an address")
    }

    fn world(&self) -> World {
        let n = self.founding.len();
        let mut world = World {
            workers: (0..n)
                .map(|i| match self.founding[i] {
                    Some(_) => Worker::Joining(self.join(i, 1)),
                    None => Worker::Member,
                })
                .collect(),
            incarnations: vec![1; n],
            links: BTreeMap::new(),
            paused: BTreeSet::new(),
            crashes: self.crashes,
            revived: BTreeSet::new(),
            taken: Vec::new(),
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
        !matches!(self.workers[i], Worker::Failed | Worker::Down)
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
            for (place, &j) in s.addresses[i].iter().enumerate() {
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
            .find(|&i| matches!(self.workers[i], Worker::Member | Worker::Admitted(_)))
    }

    fn founder(&self, s: &Setting, workers: &BTreeSet<usize>) -> Option<usize> {
        workers.iter().copied().find(|&i| {
            s.founding[i] == Some(Founding::Found) && matches!(self.workers[i], Worker::Joining(_))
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
    }

    /// Worker `i` closes its link to `j`.
    fn hang_up(&mut self, i: usize, j: usize) {
        if let Some(Link::Open(_)) = self.links.remove(&(i, j))
            && let Worker::Joining(join) | Worker::Admitted(join) = &mut self.workers[j]
        {
            join.step(Input::Gone(i as u64), &mut Vec::new());
        }
    }

    /// Hands `input` to the machine of worker `i` and carries out what it
    /// gives; an error is a broken law.
    fn input(&mut self, s: &Setting, i: usize, input: Input) -> Result<(), String> {
        let (Worker::Joining(join) | Worker::Admitted(join)) = &mut self.workers[i] else {
            return Ok(());
        };
        if s.frames && i == 0 && self.incarnations[0] == 1 {
            self.taken.push(input.clone());
        }
        let mut out = Vec::new();
        join.step(input, &mut out);
        for o in out {
            let to = |place: usize| *s.addresses[i].iter().nth(place).expect("an address");
            match o {
                Output::Ask(place) => {
                    self.links.insert((i, to(place)), Link::Asked);
                }
                Output::Drop(place) => {
                    self.hang_up(i, to(place));
                }
                Output::Pause(place) => {
                    self.paused.insert((i, to(place)));
                }
                Output::Answer(link, reports) => {
                    let link = self.links.get_mut(&(link as usize, i)).expect("a link");
                    match link {
                        Link::Open(frames) if s.frames => frames.push_back(reports),
                        Link::Open(frames) => {
                            let mut union = Reports::new();
                            merge(&mut union, frames.iter().flatten().chain(&reports));
                            *frames = VecDeque::from([union.into_values().collect()]);
                        }
                        link => *link = Link::Open(VecDeque::from([reports])),
                    }
                }
                Output::Joined(_) | Output::Found => {
                    if o == Output::Found {
                        let others = self.admitters(s, i, false);
                        if let Some(m) = self.in_a_group(&others) {
                            return Err(format!("{i} founds, and {m} can still admit it"));
                        }
                    }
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
                    self.workers[i] = match std::mem::replace(&mut self.workers[i], Worker::Member)
                    {
                        Worker::Joining(join) if s.limbo && o != Output::Found => {
                            Worker::Admitted(join)
                        }
                        _ => Worker::Member,
                    };
                    if self.workers[i] == Worker::Member {
                        // Its answers to those that asked follow.
                        return Ok(());
                    }
                }
                Output::Refused(_) | Output::Unreachable(_) => {
                    let others = self.admitters(s, i, false);
                    if let Some(m) = self
                        .in_a_group(&others)
                        .or_else(|| self.founder(s, &others).filter(|&f| f != i))
                    {
                        return Err(format!("{i} fails, and {m} can still admit it"));
                    }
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
                Link::Open(frames) => !frames.is_empty() || self.workers[j] == Worker::Member,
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
        }
        for &(i, j) in &self.paused {
            // Asking a settled address that still does not answer changes
            // nothing.
            let settled = match &self.workers[i] {
                Worker::Joining(join) => join.is_settled(s.place(i, j)),
                _ => true,
            };
            if !settled || (s.can_reach(i, j) && self.is_up(j)) {
                events.push(Event::Paused(i, j));
            }
        }
        for (i, w) in self.workers.iter().enumerate() {
            match w {
                Worker::Joining(_) if self.crashes > 0 => events.push(Event::Crash(i)),
                Worker::Admitted(_) => events.push(Event::Enters(i)),
                Worker::Down => events.push(Event::Restart(i)),
                _ => {}
            }
        }
        events
    }

    fn take(&mut self, s: &Setting, event: Event) -> Result<(), String> {
        match event {
            Event::Paused(i, j) => {
                self.paused.remove(&(i, j));
                self.input(s, i, Input::Paused(s.place(i, j)))
            }
            Event::Enters(i) => {
                self.workers[i] = Worker::Member;
                Ok(())
            }
            Event::Crash(i) => {
                self.crashes -= 1;
                self.workers[i] = Worker::Down;
                self.close(i);
                Ok(())
            }
            Event::Restart(i) => {
                self.incarnations[i] += 1;
                self.revived.remove(&i);
                self.workers[i] = Worker::Joining(s.join(i, self.incarnations[i]));
                self.input(s, i, Input::Start)
            }
            Event::Link(i, j) => {
                let at = s.place(i, j);
                let up = s.can_reach(i, j) && self.is_up(j);
                let link = self.links.get_mut(&(i, j)).expect("a link");
                match link {
                    Link::Asked if up && self.workers[j] != Worker::Member => {
                        return self.input(s, j, Input::Asked(i as u64));
                    }
                    Link::Open(frames) if !frames.is_empty() => {
                        let reports = frames.pop_front().expect("a frame");
                        let from = start(j as u64, self.incarnations[j]);
                        self.answered(i, at);
                        return self.input(s, i, Input::Joining { at, from, reports });
                    }
                    _ => {}
                }
                let link = self.links.remove(&(i, j)).expect("a link");
                if link == Link::Closed || !up {
                    self.input(s, i, Input::Unanswered(at, String::new()))
                } else {
                    self.answered(i, at);
                    if self.revived.contains(&j) {
                        self.revived.insert(i);
                    }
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
    /// that may found one, waits outside it, and nobody set to fail waits.
    fn settled(&self, s: &Setting) -> Result<(), String> {
        for (i, w) in self.workers.iter().enumerate() {
            if !matches!(w, Worker::Joining(_)) {
                continue;
            }
            let others = self.admitters(s, i, true);
            if let Some(j) = self
                .in_a_group(&others)
                .or_else(|| self.founder(s, &others))
            {
                return Err(format!("{i} waits for ever, and can reach {j}"));
            }
            if s.founding[i] == Some(Founding::Fail) {
                return Err(format!("{i} is set to fail, and waits for ever"));
            }
        }
        Ok(())
    }

    /// Calls `f` with every report in the world.
    fn reports(&mut self, mut f: impl FnMut(&mut Report)) {
        for w in &mut self.workers {
            if let Worker::Joining(join) | Worker::Admitted(join) = w {
                f(&mut join.report);
                let asked = join.askers.values_mut();
                let asks = join.addresses.iter_mut().filter_map(|a| match &mut a.at {
                    At::Waiting(_, reports) => Some(reports),
                    _ => None,
                });
                asked
                    .chain(asks)
                    .flat_map(Reports::values_mut)
                    .for_each(&mut f);
            }
        }
        for link in self.links.values_mut() {
            if let Link::Open(frames) = link {
                frames.iter_mut().flatten().for_each(&mut f);
            }
        }
    }

    /// Numbers the reports of each start from 1 on. Only their order
    /// counts, so that worlds that differ in the numbers are one.
    fn renumber(&mut self) {
        let mut numbers: Vec<(Start, u64)> = Vec::new();
        self.reports(|r| numbers.push((r.of, r.number)));
        numbers.sort_unstable();
        numbers.dedup();
        self.reports(|r| {
            let first = numbers.partition_point(|n| n.0 < r.of);
            let at = numbers.binary_search(&(r.of, r.number)).expect("a number");
            r.number = (at - first) as u64 + 1;
        });
    }

    fn fingerprint(&self) -> u128 {
        let mut h = Fingerprint(0x9E37_79B9_7F4A_7C15, 0xC2B2_AE3D_27D4_EB4F);
        self.hash(&mut h);
        u128::from(h.0) << 64 | u128::from(h.finish())
    }
}

/// A fast hash of 128 bits.
struct Fingerprint(u64, u64);

impl Hasher for Fingerprint {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u64(&mut self, word: u64) {
        self.0 = (self.0 ^ word)
            .wrapping_mul(0xFF51_AFD7_ED55_8CCD)
            .rotate_left(31);
        self.1 = (self.1.rotate_left(27) ^ word).wrapping_mul(0xC4CE_B9FE_1A85_EC53);
        self.1 ^= self.1 >> 29;
    }

    fn write_u8(&mut self, n: u8) {
        self.write_u64(n.into());
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(n.into());
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }

    fn finish(&self) -> u64 {
        self.1
    }
}

/// Runs `s` through every order of events: the states, or the first law
/// that broke, with the events that led there.
fn explore(s: &Setting) -> Result<usize, String> {
    walk(s, false).map_err(|_| walk(s, true).expect_err("the same order of events"))
}

/// Walks the states of `s`, with the events that led to each if `paths`.
fn walk(s: &Setting, paths: bool) -> Result<usize, String> {
    let first = s.world();
    let mut seen = HashSet::from([first.fingerprint()]);
    let mut todo = vec![(first, Vec::new())];
    while let Some((world, path)) = todo.pop() {
        let events = world.events(s);
        if events.is_empty() {
            world
                .settled(s)
                .map_err(|e| format!("{e}\n{s:?}\n{path:?}"))?;
        }
        for event in events {
            let mut next = world.clone();
            let mut path = path.clone();
            if paths {
                path.push(event);
            }
            next.take(s, event)
                .map_err(|e| format!("{e}\n{s:?}\n{path:?}"))?;
            next.renumber();
            if seen.insert(next.fingerprint()) {
                todo.push((next, path));
            }
        }
    }
    Ok(seen.len())
}

/// Every way to give each of `n` workers but the members up to `most` of
/// the others' addresses.
fn graphs(founding: &[Option<Founding>], most: usize) -> Vec<Vec<BTreeSet<usize>>> {
    let n = founding.len();
    let mut graphs = vec![Vec::new()];
    for (i, f) in founding.iter().enumerate() {
        let sets: Vec<BTreeSet<usize>> = (0..1usize << n)
            .map(|bits| (0..n).filter(|j| bits >> j & 1 == 1).collect())
            .filter(|set: &BTreeSet<usize>| {
                !set.contains(&i) && set.len() <= most && (f.is_some() || set.is_empty())
            })
            .collect();
        graphs = graphs
            .into_iter()
            .flat_map(|g| {
                sets.iter().map(move |set| {
                    let mut g = g.clone();
                    g.push(set.clone());
                    g
                })
            })
            .collect();
    }
    graphs
}

/// Whether `g` comes first among the graphs that differ from it only in
/// which of the workers with one setting is which.
fn is_canonical(g: &[BTreeSet<usize>], founding: &[Option<Founding>]) -> bool {
    let n = g.len();
    let mut orders: Vec<Vec<usize>> = vec![Vec::new()];
    for i in 0..n {
        orders = orders
            .into_iter()
            .flat_map(|o| {
                (0..n)
                    .filter(|&j| !o.contains(&j) && founding[i] == founding[j])
                    .map(|j| [o.clone(), vec![j]].concat())
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    orders.iter().all(|order| {
        let mut renamed = vec![BTreeSet::new(); n];
        for (i, set) in g.iter().enumerate() {
            renamed[order[i]] = set.iter().map(|&j| order[j]).collect();
        }
        g <= &renamed[..]
    })
}

const WAIT: Option<Founding> = Some(Founding::Wait);
const FOUND: Option<Founding> = Some(Founding::Found);
const FAIL: Option<Founding> = Some(Founding::Fail);
const MEMBER: Option<Founding> = None;

/// What a sweep found.
#[derive(Debug, Default)]
struct Swept {
    settings: usize,
    states: usize,
    broken: Vec<(Setting, String)>,
}

/// Explores `founding` over every graph with up to `most` addresses each,
/// with every link as it is and, with `cut`, with each one cut; graphs
/// that differ in names alone are taken once if `once`.
fn sweep(
    founding: &[Option<Founding>],
    most: usize,
    cut: bool,
    crashes: u32,
    rule: Rule,
    once: bool,
) -> Swept {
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
            limbo: false,
            frames: false,
        }));
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let swept = std::sync::Mutex::new(Swept {
        settings: settings.len(),
        ..Swept::default()
    });
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(s) =
                    settings.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    let result = explore(s);
                    let mut swept = swept.lock().unwrap();
                    match result {
                        Ok(states) => swept.states += states,
                        Err(e) => swept.broken.push((s.clone(), e)),
                    }
                }
            });
        }
    });
    let swept = swept.into_inner().unwrap();
    eprintln!(
        "{founding:?}, up to {most} addresses, cut {cut}, {crashes} crashes, {rule:?}: \
         {} settings, {} states, {} broken",
        swept.settings,
        swept.states,
        swept.broken.len()
    );
    swept
}

fn holds(swept: &Swept) {
    if let Some((_, e)) = swept.broken.iter().min_by_key(|(_, e)| e.len()) {
        panic!("{} settings break the laws; {e}", swept.broken.len());
    }
}

/// Whether the sweeps of the nightly run are asked for.
fn full() -> bool {
    std::env::var("NOXERVE_JOIN_SWEEP").is_ok_and(|v| v == "full")
}

#[test]
fn three_workers_found_one_group_whatever_their_addresses() {
    for founding in [
        [FOUND, WAIT, WAIT],
        [FOUND, WAIT, MEMBER],
        [FOUND, FAIL, FAIL],
        [FOUND, FAIL, WAIT],
        [FAIL, FAIL, FAIL],
        [FAIL, FAIL, MEMBER],
        [FOUND, FOUND, WAIT],
        [FOUND, FOUND, FOUND],
        [FOUND, FOUND, MEMBER],
    ] {
        holds(&sweep(&founding, 2, true, 0, Rule::Closed, false));
    }
}

/// Three joining workers next to a member of an existing group: all 512
/// ways to hand out their addresses.
#[test]
fn no_worker_founds_next_to_a_group_that_can_admit_it() {
    let swept = sweep(
        &[FOUND, WAIT, WAIT, MEMBER],
        3,
        false,
        0,
        Rule::Closed,
        false,
    );
    assert_eq!(swept.settings, 512);
    holds(&swept);
}

/// The planted rules: a founder that looks at its own addresses alone, and
/// one that looks one worker further. The sweep finds the second group
/// each starts.
#[test]
fn a_founder_that_does_not_look_all_the_way_is_found() {
    let settings = [FOUND, WAIT, WAIT, MEMBER];
    let joining = sweep(&settings, 3, false, 0, Rule::Joining, false);
    let waiting = sweep(&settings, 3, false, 0, Rule::Waiting, false);
    assert!(joining.broken.len() > waiting.broken.len());
    let (chain, broken) = waiting
        .broken
        .iter()
        .min_by_key(|(s, _)| s.addresses.iter().map(BTreeSet::len).sum::<usize>())
        .expect("a second group");
    assert_eq!(
        chain.addresses,
        [vec![1], vec![2], vec![3], vec![]].map(BTreeSet::from_iter),
        "{broken}"
    );
}

/// One joining worker crashes and starts again, at any point.
#[test]
fn a_crash_of_a_joining_worker_starts_no_second_group() {
    for founding in [[FOUND, WAIT, MEMBER], [FOUND, FAIL, MEMBER]] {
        holds(&sweep(&founding, 2, true, 1, Rule::Closed, false));
    }
}

/// The sweeps of protocol.yml.
#[test]
fn the_nightly_sweeps_hold() {
    if !full() {
        return;
    }
    let one = [FOUND, WAIT, WAIT, MEMBER];
    let two = [FOUND, FOUND, WAIT, MEMBER];
    for founding in [[FOUND, WAIT, WAIT], [FOUND, FAIL, WAIT], [FAIL, FAIL, FAIL]] {
        holds(&sweep(&founding, 2, true, 1, Rule::Closed, true));
    }
    holds(&sweep(&one, 3, true, 0, Rule::Closed, true));
    holds(&sweep(&two, 3, true, 0, Rule::Closed, true));
    holds(&sweep(&one, 3, false, 1, Rule::Closed, true));
    let alone = [FOUND, WAIT, WAIT, WAIT];
    holds(&sweep(&alone, 2, true, 0, Rule::Closed, true));
}

/// A run of events in a random order.
fn random_run(seed: u64) -> Result<(Setting, World), String> {
    let mut x = seed;
    let mut below = move |n: usize| {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    };
    let n = 3 + below(4);
    let crashes = below(3) as u32;
    let founding: Vec<Option<Founding>> = (0..n)
        .map(|i| match (i, below(6)) {
            (0, _) => FOUND,
            (_, 0) => MEMBER,
            (_, 1) if crashes == 0 => FOUND,
            (_, 1..=3) => FAIL,
            _ => WAIT,
        })
        .collect();
    let many = 1 + below(3);
    let addresses: Vec<BTreeSet<usize>> = (0..n)
        .map(|i| {
            if founding[i].is_none() {
                return BTreeSet::new();
            }
            (0..many).map(|_| below(n)).filter(|&j| j != i).collect()
        })
        .collect();
    let cut = (0..below(3)).map(|_| (below(n), below(n))).collect();
    let s = Setting {
        addresses,
        cut,
        founding,
        rule: Rule::Closed,
        attempts: ATTEMPTS,
        crashes,
        limbo: true,
        frames: true,
    };
    let mut world = s.world();
    let mut path = Vec::new();
    loop {
        let events = world.events(&s);
        if events.is_empty() {
            break;
        }
        let event = events[below(events.len())];
        path.push(event);
        assert!(path.len() < 100_000, "seed {seed} does not end: {s:?}");
        world
            .take(&s, event)
            .map_err(|e| format!("seed {seed}: {e}\n{s:?}\n{path:?}"))?;
    }
    world
        .settled(&s)
        .map_err(|e| format!("seed {seed}: {e}\n{s:?}\n{path:?}"))?;
    Ok((s, world))
}

#[test]
fn random_orders_of_events_hold_the_laws() {
    let runs = if full() { 1_000_000 } else { 5_000 };
    for seed in 0..runs {
        let (s, world) = random_run(seed).unwrap_or_else(|e| panic!("{e}"));
        if seed % 50 == 0 {
            law::determinism(|| s.join(0, 1), &world.taken).unwrap();
            law::whole_state(s.join(0, 1), &world.taken).unwrap();
        }
    }
}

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
            inputs.push(match below(12) {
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
                7 | 8 => Input::Asked(below(3)),
                9 => Input::Gone(below(3)),
                _ => Input::Paused(at),
            });
        }
        let join = || Join::new(config(1, Founding::Found), vec![2, 0, 1]);
        law::determinism(join, &inputs).unwrap();
        law::whole_state(join(), &inputs).unwrap();
    }
}
