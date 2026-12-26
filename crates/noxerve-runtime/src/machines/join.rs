//! The `join` state machine: whom a starting worker asks to admit it, what
//! it answers to the workers that ask it meanwhile, and when its join ends.
//!
//! A join ends on an event, never on a clock. The worker asks several
//! addresses at once, at most [`ASKS`] that have not answered yet, and the
//! first admission wins. An address is **settled** once its worker refused
//! or [`ATTEMPTS`] attempts got no answer; a settled address is still asked
//! again, every [`PAUSE_TICKS`], as long as the join lasts. A worker that
//! is joining itself answers `joining` at once, and admits or refuses on
//! the same link once its own join ends: until then the address is neither
//! settled nor counted.
//!
//! A joining worker **depends** on the starts behind its addresses that are
//! not settled, and any one admission releases it. It tells whoever asks it
//! what it depends on, in a [`Report`], and passes on the reports of the
//! starts it depends on, followed all the way through. Its set is
//! **closed** when every start in it has a report, and every report names
//! only joining starts: then no admission can reach any of them, and none
//! will. What the worker then does is its [`Founding`]. If a member of a
//! group can still admit any worker of the set, some report in it names no
//! starts, and nobody founds. Of the workers set to found whose sets meet,
//! all but one give way, for good, and one whose founding waits says on
//! what, so that the program may force it ([`Input::Force`]).
//!
//! A start that holds stored membership of its group ([`Config::stored`])
//! **resumes** that group instead, whatever its founding, once its set is
//! closed and a start of its set depends on it: the group goes on through
//! a start that was in it, so resuming founds nothing (protocol.md,
//! section 2.5). Its report says that it resumes, so that the starts that
//! depend on it wait for it rather than fail; it ranks before every start
//! set to found, and of two that hold stored membership and reach each
//! other the one of the smaller start resumes, the other gives way to it.
//! It never fails by a closed set: it waits until it resumes or is
//! admitted.
//!
//! A member that knows a later start of the worker refuses it
//! (protocol.md, section 2.5). The worker then goes on as a start after
//! that one, which it is from that step on: it asks that member again at
//! once, the others once they have answered the start before, and tells
//! those that asked it its reports anew, so that none of them goes by the
//! start it was. Another member may know a still later start: until every
//! request made before the raise has been answered, or its link closed,
//! an admission waits, and a refusal among those answers raises the start
//! again. Meanwhile the worker depends on someone that can admit it: it
//! neither fails nor founds with an admission in hand, or a request made
//! before the raise open.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use noxerve_machine::Machine;

use crate::wire::{Report, Start};
use crate::worker::Founding;

/// The attempts at one address without an answer that settle it.
pub(crate) const ATTEMPTS: u32 = 3;

/// The most addresses asked at once that have not answered yet, so that
/// silent ones cost their attempts side by side.
pub(crate) const ASKS: usize = 8;

/// The ticks of the pacer an attempt waits for its first answer, the dial
/// included.
pub(crate) const ASK_TICKS: u64 = 500;

/// The ticks of the pacer before an address that did not admit the worker
/// is asked again.
pub(crate) const PAUSE_TICKS: u64 = 50;

/// The reports one link carried, by start.
type Reports = BTreeMap<Start, Report>;

/// One input to the `join` state machine. An address is named by its place
/// in the caller's list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Input {
    /// The join starts.
    Start,
    /// The pause asked for is over.
    Paused(usize),
    /// The worker at this address admitted this one.
    Admitted(usize),
    /// The worker at this address refused; `denied` if every member of its
    /// group would.
    Refused {
        /// The address.
        at: usize,
        /// Whether the reason is `denied`.
        denied: bool,
    },
    /// The worker at this address knows a later start of this worker, or,
    /// with no address, a worker that watches an earlier start of this
    /// worker named one this start does not pass: this worker goes on as a
    /// start after that.
    Raised {
        /// The address, if one refused.
        at: Option<usize>,
        /// The incarnation of the new start.
        incarnation: u64,
    },
    /// The worker at this address is joining itself.
    Joining {
        /// The address.
        at: usize,
        /// The start that answered, as its link proved and its hello said.
        from: Start,
        /// The reports that are new on this link.
        reports: Vec<Report>,
    },
    /// The address gave no answer, or its link closed before one: why.
    Unanswered(usize, String),
    /// The address has not answered within [`ASK_TICKS`]; it may still.
    Late(usize),
    /// A worker asks this one to admit it, on this link; if it holds
    /// stored membership of the group, which worker it is.
    Asked(u64, Option<Holder>),
    /// The link of a worker that asked closed.
    Gone(u64),
    /// The worker cannot go on with its start.
    Stopped,
    /// The program has this worker, set to found, start a group whatever
    /// its founding waits on. If that start founded a group that this
    /// worker cannot reach, this is a second group, on purpose.
    Force,
    /// The start that admitted this worker is gone, and this worker is not
    /// in the group yet: nobody gives it the group's list. It joins again,
    /// as the same start, through the same addresses, and goes on telling
    /// those that asked what it depends on. With the place of that start's
    /// address if a member said that start is gone, and no later start of
    /// it is known: no silence there settles it.
    Again(Option<usize>),
}

/// A worker that asks to be admitted, and holds stored membership of the
/// group (protocol.md, section 2.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Holder {
    /// Its worker id.
    pub(crate) worker: u64,
    /// The place of its address among the addresses, if this start's record
    /// does not hold it: one past the last if the address is new to it.
    /// The census then counts it as a member of the record.
    pub(crate) at: Option<usize>,
}

/// One output of the `join` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// Ask the worker at this address, on a new link.
    Ask(usize),
    /// Close the link to this address: what it sent breaks the protocol, or
    /// it was asked by the start this worker no longer is.
    Drop(usize),
    /// Wait [`PAUSE_TICKS`], then give [`Input::Paused`].
    Pause(usize),
    /// Tell the worker that asked on this link that this one is joining,
    /// with the reports that changed: all, and the start they are of, after
    /// [`Input::Raised`].
    Answer(u64, Vec<Report>),
    /// The join is over: the worker at this address admitted this one.
    Joined(usize),
    /// The join is over: this worker starts a group.
    Found,
    /// The join is over: this worker resumes the group that its data
    /// directory holds membership of, with the starts that depend on it
    /// (protocol.md, section 2.5).
    Resumed,
    /// The join is over: the worker at this address refused, and no other
    /// admits.
    Refused(usize),
    /// The join is over: nobody can admit this worker. Why, for each
    /// address.
    Unreachable(Vec<(usize, String)>),
    /// The founding of this worker waits on this start, or on none any
    /// more: until that start answers again, or the program forces it
    /// ([`Input::Force`]), which forms a second group if that start founded
    /// one this worker cannot reach.
    Waits(Option<Start>),
}

/// Where the join stands with one address.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum At {
    /// To be asked, once fewer than [`ASKS`] others are.
    Ready,
    /// Asked, without an answer yet.
    Asked,
    /// Its worker is joining itself: the start that answered, and the
    /// reports its link carried.
    Waiting(Start, Reports),
    /// Asked again after a pause.
    Pausing,
    /// An address of the record answered that its start joins itself, and
    /// its link was dropped: what it said of itself is kept
    /// ([`Address::noted`]).
    Noted,
    /// Its worker admitted this start, while a request made before a raise
    /// still waits for its answer.
    Held,
}

/// One address.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Address {
    at: At,
    /// The attempts in a row that got no answer, up to the number that
    /// settles it.
    failed: u32,
    /// Whether its worker refused, and has not answered otherwise since.
    refused: bool,
    /// It was asked by a start before this one, and has not answered yet.
    earlier: bool,
    /// It is kept: only an answer settles it, never silence.
    kept: bool,
    /// It is an address of the record of the group that the program did not
    /// give: asked by the census alone, and its reports are not in the set
    /// ([`Join::census`]).
    census: bool,
    /// What its start last said of itself, once its link was dropped.
    noted: Option<Report>,
    /// Why the last attempt got no answer.
    why: String,
}

/// How this worker joins.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Config {
    /// This start.
    pub(crate) me: Start,
    /// What it does once its set is closed.
    pub(crate) founding: Founding,
    /// Whether it holds stored membership of its group: it resumes that
    /// group rather than fail or found, and never fails by a closed set.
    pub(crate) stored: bool,
    /// The members its record of the group holds: the place of each one's
    /// address among the addresses, and its worker id. Those that are not
    /// among the addresses the program gave are asked by the census alone.
    pub(crate) record: Vec<(usize, u64)>,
    /// The places of the addresses that the program gave.
    pub(crate) given: usize,
    /// The group's placement seed: the ranks of starts that resume are
    /// drawn from it ([`resume_rank`]).
    pub(crate) seed: Vec<u8>,
    /// The most reports a set holds: [`crate::wire::MAX_REPORTS`].
    pub(crate) bound: usize,
    /// The attempts that settle an address: [`ATTEMPTS`].
    pub(crate) attempts: u32,
    /// The rule the machine founds by, to plant a wrong one.
    #[cfg(test)]
    pub(crate) rule: model::Rule,
}

/// The `join` state machine. See the module documentation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Join {
    config: Config,
    addresses: Vec<Address>,
    /// The addresses to ask, in order.
    queue: VecDeque<usize>,
    /// That order, to join again by.
    order: Vec<usize>,
    /// This worker's own report.
    report: Report,
    /// The workers that asked, by link: the reports each has.
    askers: BTreeMap<u64, Reports>,
    /// The address that refused last.
    refused: Option<usize>,
    started: bool,
    end: Option<End>,
    /// The start of a smaller rank, set to found or holding stored
    /// membership, that this one gives way to, with that rank: it neither
    /// founds nor resumes while that start may.
    yields: Option<(Rank, Start)>,
    /// What this worker told the program its founding waits on.
    waits: Option<Start>,
    /// The members of the record and this start, by rank: each one's rank,
    /// worker id and address, none for this start's own. The parent of the
    /// one at place `p > 0` is at `(p - 1) / 2`.
    heap: Vec<(u64, u64, Option<usize>)>,
    /// The links of the workers that asked and hold stored membership of
    /// the group.
    holders: BTreeSet<u64>,
}

impl Address {
    /// An address not asked yet.
    fn new() -> Self {
        Address {
            at: At::Ready,
            failed: 0,
            refused: false,
            earlier: false,
            kept: false,
            census: false,
            noted: None,
            why: String::new(),
        }
    }
}

/// Where the census of the record stands (protocol.md, section 2.5).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Census {
    /// This start holds no stored membership: it takes none.
    Off,
    /// It follows the start at this address, a member of the record that
    /// holds the group's state: it waits for it, and never resumes.
    Follows(usize),
    /// It asks these addresses of the record before it knows; `true` once
    /// it is the first of its record that holds the group's state, and asks
    /// the rest.
    Asks(Vec<usize>, bool),
    /// It is the first of its record, and every other address of the
    /// record is settled or answered: it may resume.
    Done,
}

/// What an address of the record said.
enum Seen {
    /// Nothing yet.
    Unknown,
    /// Nothing, after every attempt, or a refusal.
    Silent,
    /// Its start holds the group's state.
    Holder,
    /// Its start holds no state, or its worker admitted this one.
    Other,
}

/// The rank of `worker` among starts that resume, in the group whose
/// placement seed is `seed`: the draw `resume-rank` at the worker id as
/// eight bytes, big-endian, counter 0 (protocol.md, sections 2.5 and 6.10).
pub(crate) fn resume_rank(seed: &[u8], worker: u64) -> u64 {
    use noxerve_placement::draw::{DrawKey, Purpose, draw};
    draw(
        &DrawKey::derive(seed),
        &worker.to_be_bytes(),
        Purpose::ResumeRank,
        0,
    )
}

/// How a join ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum End {
    /// Admitted or founded: this worker will admit those that asked.
    InGroup,
    /// Refused or given up.
    Failed,
}

/// Takes `reports` into `known`, keeping the newest of each start.
fn merge<'a>(known: &mut Reports, reports: impl IntoIterator<Item = &'a Report>) {
    for r in reports {
        match known.get(&r.of) {
            Some(old) if old.number >= r.number => {}
            _ => {
                known.insert(r.of, r.clone());
            }
        }
    }
}

/// The starts `root` depends on, itself included, followed through the
/// reports of `known`; and whether the set is closed: every start in it has
/// a report that names the starts it depends on.
fn closure(root: Start, known: &Reports) -> (BTreeSet<Start>, bool) {
    let (mut seen, mut todo, mut closed) = (BTreeSet::from([root]), vec![root], true);
    while let Some(start) = todo.pop() {
        match known.get(&start).and_then(|r| r.on.as_ref()) {
            Some(on) => todo.extend(on.iter().copied().filter(|&s| seen.insert(s))),
            None => closed = false,
        }
    }
    (seen, closed)
}

/// Forgets the reports of `known` that `root` does not depend on. Both ends
/// of a link do so after each frame on it, so that they keep the same.
fn forget(root: Start, known: &mut Reports) {
    let (set, _) = closure(root, known);
    known.retain(|start, _| set.contains(start));
}

/// The rank of a claim: of two, the smaller goes first. A start that
/// resumes ranks before one that founds; of two that resume, the one of the
/// smaller [`resume_rank`] goes first (protocol.md, section 2.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Rank(u8, u64);

impl Rank {
    /// Below every claim.
    const MAX: Rank = Rank(u8::MAX, 0);
}

impl Join {
    /// A join through `addresses` addresses, asked in `order`.
    pub(crate) fn new(config: Config, order: Vec<usize>) -> Self {
        // Planted: a start that holds stored membership of its group does
        // as its founding says, as one without.
        #[cfg(test)]
        let config = Config {
            stored: config.stored && config.rule != model::Rule::Unresumed,
            ..config
        };
        let report = Report {
            of: config.me,
            number: 1,
            founds: config.founding == Founding::Found,
            resumes: config.stored,
            holds: config.stored,
            on: None,
        };
        let mut join = Self {
            config,
            addresses: vec![Address::new(); order.len()],
            queue: order.clone().into(),
            order,
            report,
            askers: BTreeMap::new(),
            refused: None,
            started: false,
            end: None,
            yields: None,
            waits: None,
            heap: Vec::new(),
            holders: BTreeSet::new(),
        };
        if join.config.stored {
            let seed = &join.config.seed;
            let me = join.config.me.worker;
            let mut heap = vec![(resume_rank(seed, me), me, None)];
            for &(at, worker) in &join.config.record {
                if worker != me && at < join.addresses.len() {
                    heap.push((resume_rank(seed, worker), worker, Some(at)));
                }
            }
            heap.sort_unstable();
            heap.dedup_by_key(|e| e.1);
            join.heap = heap;
        }
        let given = join.config.given;
        for (i, a) in join.addresses.iter_mut().enumerate().skip(given) {
            a.census = true;
            // Planted: the addresses of the record are left out, as
            // settled without an answer.
            #[cfg(test)]
            if join.config.rule == model::Rule::Unremembered {
                a.failed = join.config.attempts;
                a.why = "left out".into();
                join.queue.retain(|&q| q != i);
            }
            #[cfg(not(test))]
            let _ = (i, a);
        }
        // It claims from the first only if it is the first of its record
        // that holds the group's state.
        let first = matches!(join.census(), Census::Done | Census::Asks(_, true));
        join.report.resumes = first;
        join.report.founds &= first || !join.config.stored;
        join
    }

    /// What the record's address `i` said ([`Seen`]).
    fn seen(&self, i: usize) -> Seen {
        let a = &self.addresses[i];
        let own = match &a.at {
            At::Waiting(start, reports) => reports.get(start),
            At::Noted => a.noted.as_ref(),
            At::Held => return Seen::Other,
            _ if self.is_settled(i) => return Seen::Silent,
            _ => return Seen::Unknown,
        };
        match own {
            Some(r) if r.holds => Seen::Holder,
            _ => Seen::Other,
        }
    }

    /// Where the census of the record stands (protocol.md, section 2.5). A
    /// start that holds stored membership follows its nearest ancestor in
    /// the heap that holds it too; else, asking the record by rank, the
    /// first of a smaller rank that does. With none, it is the first of its
    /// record that holds the group's state: it asks every address of the
    /// record, and may resume once each is settled or answered.
    fn census(&self) -> Census {
        if !self.config.stored || self.heap.is_empty() {
            return Census::Off;
        }
        // Planted: no census, or one that follows nobody.
        #[cfg(test)]
        let (uncounted, following) = (
            self.config.rule == model::Rule::Uncounted,
            self.config.rule == model::Rule::Following,
        );
        #[cfg(not(test))]
        let (uncounted, following) = (false, false);
        if uncounted {
            return Census::Done;
        }
        let at = |p: usize| self.heap[p].2.expect("a member of the record");
        let pos = self
            .heap
            .iter()
            .position(|e| e.2.is_none())
            .expect("this start");
        let holds = |p: usize| !following && matches!(self.seen(at(p)), Seen::Holder);
        let mut p = pos;
        while p > 0 {
            p = (p - 1) / 2;
            match self.seen(at(p)) {
                Seen::Unknown => return Census::Asks(vec![at(p)], false),
                Seen::Holder if !following => return Census::Follows(at(p)),
                Seen::Holder | Seen::Silent | Seen::Other => {}
            }
        }
        if let Some(p) = (0..pos).find(|&p| holds(p)) {
            return Census::Follows(at(p));
        }
        // At most a few of the record at once, more in a large record.
        let width = ASKS.max(self.heap.len().next_power_of_two().trailing_zeros() as usize);
        let unknown = |range: std::ops::Range<usize>| -> Vec<usize> {
            range
                .filter(|&p| matches!(self.seen(at(p)), Seen::Unknown))
                .map(at)
                .take(width)
                .collect()
        };
        let lower = unknown(0..pos);
        if !lower.is_empty() {
            return Census::Asks(lower, false);
        }
        let higher = unknown(pos + 1..self.heap.len());
        match higher.is_empty() {
            true => Census::Done,
            false => Census::Asks(higher, true),
        }
    }

    /// This machine, for the mesh to go on with once the door that ran it
    /// closes: those that asked the door ask the mesh again.
    pub(crate) fn handed(mut self) -> Self {
        self.askers.clear();
        self.holders.clear();
        self
    }

    fn is_settled(&self, i: usize) -> bool {
        let a = &self.addresses[i];
        self.is_quiet(i) && (a.refused || !a.kept)
    }

    /// Whether the address refused, or its attempts got no answer: asking
    /// it again changes nothing until it answers.
    fn is_quiet(&self, i: usize) -> bool {
        let a = &self.addresses[i];
        !matches!(a.at, At::Waiting(..)) && (a.refused || a.failed >= self.config.attempts)
    }

    /// A worker that holds the group's state asked: if this start's record
    /// does not hold it, the census counts it as a member of the record
    /// from now on, at the place of its address, so that a start of a
    /// smaller rank is never resumed past (protocol.md, section 2.5).
    fn meet(&mut self, holder: Holder) {
        let Some(at) = holder.at.filter(|_| self.config.stored) else {
            return;
        };
        // It runs: what its address said before, while it was down, no
        // longer settles it.
        if let Some(a) = self.addresses.get_mut(at)
            && !matches!(a.at, At::Waiting(..) | At::Held | At::Noted)
        {
            (a.failed, a.refused) = (0, false);
        }
        if at == self.addresses.len() {
            self.addresses.push(Address {
                census: true,
                ..Address::new()
            });
            self.order.push(at);
            self.queue.push_back(at);
        }
        if at < self.addresses.len() && !self.heap.iter().any(|e| e.1 == holder.worker) {
            let entry = (
                resume_rank(&self.config.seed, holder.worker),
                holder.worker,
                Some(at),
            );
            let place = self.heap.partition_point(|e| *e < entry);
            self.heap.insert(place, entry);
        }
    }

    /// Whether the census alone asks address `i`: one of the record's that
    /// it was not given, while it holds stored membership. One that lost
    /// it asks them as the others.
    fn counts(&self, i: usize) -> bool {
        self.config.stored && self.addresses[i].census
    }

    /// Whether it follows a start of its record ([`Census::Follows`]).
    #[cfg(test)]
    pub(super) fn follows(&self) -> bool {
        matches!(self.census(), Census::Follows(_))
    }

    /// Whether an address that only an answer settles is not settled.
    #[cfg(test)]
    fn keeps(&self) -> bool {
        (0..self.addresses.len()).any(|i| self.addresses[i].kept && !self.is_settled(i))
    }

    /// Whether the join is over: admitted, founded or failed.
    pub(crate) fn has_ended(&self) -> bool {
        self.end.is_some()
    }

    /// Whether the address gives an answer this worker waits for.
    fn awaits(&self, i: usize) -> bool {
        matches!(
            self.addresses.get(i).map(|a| &a.at),
            Some(At::Asked | At::Waiting(..))
        )
    }

    /// The starts that can still admit this worker, if all of them are
    /// joining themselves; `None` while anyone else can.
    fn on(&self) -> Option<Vec<Start>> {
        // A request made before a raise, whose answer it waits for to take
        // one, can still admit it, however settled its address was. So
        // can an admission in hand, which waits only for such a request:
        // it is taken the moment none is open.
        #[cfg(test)]
        assert!(
            self.end.is_some()
                || self.earlier()
                || self.config.rule == model::Rule::Unwaited
                || self.addresses.iter().all(|a| a.at != At::Held),
            "an admission waits in hand with no earlier request open"
        );
        let pending = |a: &Address| a.earlier;
        #[cfg(test)]
        let pending = |a: &Address| self.config.rule != model::Rule::Unawaited && pending(a);
        if self.end.is_some() || self.addresses.iter().any(pending) {
            return None;
        }
        let mut on = BTreeSet::new();
        for (i, a) in self.addresses.iter().enumerate() {
            match &a.at {
                _ if self.counts(i) => {}
                At::Waiting(start, _) => {
                    on.insert(*start);
                }
                _ if self.is_settled(i) => {}
                _ => return None,
            }
        }
        // The start it follows can still admit it; while the census asks,
        // anyone may.
        match self.census() {
            Census::Off | Census::Done => {}
            Census::Asks(..) => return None,
            Census::Follows(i) => match &self.addresses[i].at {
                At::Waiting(start, _) => {
                    on.insert(*start);
                }
                _ => return None,
            },
        }
        Some(on.into_iter().collect())
    }

    /// The newest reports of the starts this worker depends on, and its
    /// own, with `on` in it. A start that holds stored membership keeps
    /// only the own reports of the starts it asked: it decides by them and
    /// by its census, so that its set stays as small as its addresses in a
    /// group of any size.
    fn known(&self, on: Option<Vec<Start>>) -> Reports {
        self.known_by(on, self.config.stored)
    }

    /// The newest reports of the starts this worker depends on, and its
    /// own: of the starts it asked, only their own if `own`; else all they
    /// sent.
    fn known_by(&self, on: Option<Vec<Start>>, own: bool) -> Reports {
        let mut known = Reports::new();
        // Of the addresses the census alone asks, only the start it follows
        // counts: the others say only whether they hold the group's state.
        let follows = match self.census() {
            Census::Follows(i) => Some(i),
            _ => None,
        };
        for (i, a) in self.addresses.iter().enumerate() {
            if let At::Waiting(start, reports) = &a.at
                && (!self.counts(i) || follows == Some(i))
            {
                match own {
                    true => merge(&mut known, reports.get(start)),
                    false => merge(&mut known, reports.values()),
                }
            }
        }
        known.insert(
            self.config.me,
            Report {
                on,
                ..self.report.clone()
            },
        );
        forget(self.config.me, &mut known);
        known
    }

    /// The address gave no admission this time: it is asked again later.
    fn pause(&mut self, i: usize, out: &mut Vec<Output>) {
        self.addresses[i].at = At::Pausing;
        out.push(Output::Pause(i));
    }

    /// Goes on as the start `incarnation`, which the worker at this address,
    /// if any, admits. Nothing said to the start before counts for this one,
    /// and as
    /// it depends on no start yet, neither end of a link keeps a report of
    /// the one before.
    fn raise(&mut self, at: Option<usize>, incarnation: u64, out: &mut Vec<Output>) {
        let me = Start {
            incarnation,
            ..self.config.me
        };
        self.config.me = me;
        // The state of the line of starts it was is set aside: it holds no
        // stored membership any more.
        self.config.stored = false;
        self.report = Report {
            of: me,
            number: 1,
            founds: self.report.founds,
            resumes: false,
            holds: false,
            on: None,
        };
        let asked = true;
        #[cfg(test)]
        let asked = asked && self.config.rule != model::Rule::Unasked;
        // That one asked to be asked again, and is a member.
        if let Some(at) = at {
            let a = &mut self.addresses[at];
            (a.at, a.failed, a.refused, a.earlier) = (At::Ready, 0, false, false);
            self.queue.push_front(at);
        }
        for i in 0..self.addresses.len() {
            match self.addresses[i].at {
                // Its answer may name a still later start: it is waited for.
                At::Asked if asked => self.addresses[i].earlier = true,
                // It admitted a start that this one passes, or answered
                // that it is joining to that start.
                At::Held | At::Waiting(..) if asked => {
                    if self.addresses[i].at != At::Held {
                        out.push(Output::Drop(i));
                    }
                    self.addresses[i].at = At::Ready;
                    self.queue.push_back(i);
                }
                // What the census noted counts no more: it is asked again.
                At::Noted => {
                    (self.addresses[i].at, self.addresses[i].noted) = (At::Ready, None);
                    self.queue.push_back(i);
                }
                _ => {}
            }
        }
        self.heap.clear();
    }

    /// Whether a request made before a raise still waits for its answer.
    fn earlier(&self) -> bool {
        self.addresses.iter().any(|a| a.earlier)
    }

    /// An answer to the start before this one: it counts only as a
    /// refusal, a raise or a closed link. Whether it was one.
    fn answered_earlier(&mut self, input: &Input, out: &mut Vec<Output>) -> bool {
        let i = match input {
            Input::Admitted(i) | Input::Unanswered(i, _) | Input::Late(i) => *i,
            Input::Refused { at, .. }
            | Input::Raised { at: Some(at), .. }
            | Input::Joining { at, .. } => *at,
            _ => return false,
        };
        if !self
            .addresses
            .get(i)
            .is_some_and(|a| a.earlier && a.at == At::Asked)
        {
            return false;
        }
        match input {
            // It may still answer.
            Input::Late(_) => {}
            // What it said to the start before counts for nothing: it is
            // asked again. A refusal that does not deny the worker is of
            // that start too: the start after it may pass what it knows.
            Input::Admitted(_) | Input::Joining { .. } | Input::Refused { denied: false, .. } => {
                self.addresses[i].earlier = false;
                self.addresses[i].at = At::Ready;
                self.queue.push_back(i);
                out.push(Output::Drop(i));
            }
            _ => {
                self.addresses[i].earlier = false;
                return false;
            }
        }
        true
    }

    /// Asks the addresses that are next, those that are not settled first.
    fn ask(&mut self, out: &mut Vec<Output>) {
        // The census asks the addresses of the record it stands on, and the
        // start it follows again if its link was dropped.
        let wanted = match self.census() {
            Census::Asks(asks, _) => asks,
            Census::Follows(i) if self.addresses[i].at == At::Noted => {
                self.addresses[i].at = At::Ready;
                self.queue.push_back(i);
                vec![i]
            }
            _ => Vec::new(),
        };
        for i in wanted {
            if let Some(next) = self.queue.iter().position(|&q| q == i) {
                self.queue.remove(next);
                self.addresses[i].at = At::Asked;
                out.push(Output::Ask(i));
            }
        }
        let mut asked = (0..self.addresses.len())
            .filter(|&i| self.addresses[i].at == At::Asked && !self.counts(i))
            .count();
        let askable = |j: &Self, i: usize| !j.counts(i);
        while asked < ASKS {
            let candidates = || {
                self.queue
                    .iter()
                    .enumerate()
                    .filter(|&(_, &i)| askable(self, i))
            };
            let Some(next) = (candidates().find(|&(_, &i)| !self.is_settled(i)))
                .or_else(|| candidates().next())
                .map(|(at, _)| at)
            else {
                break;
            };
            let i = self.queue.remove(next).expect("an address");
            self.addresses[i].at = At::Asked;
            out.push(Output::Ask(i));
            asked += 1;
        }
    }

    /// Ends the join if nobody can admit this worker any more: it resumes
    /// its group, founds one, fails or waits.
    fn decide(&mut self, known: &Reports, out: &mut Vec<Output>) {
        let me = self.config.me;
        let (set, closed) = closure(me, known);
        // One that holds stored membership keeps only the own reports of
        // the starts it asked: its set is closed once each of them, and
        // itself, names the starts that can still admit it.
        let closed = match self.config.stored {
            true => known.values().all(|r| r.on.is_some()),
            false => closed,
        };
        #[cfg(test)]
        let closed = self.config.rule.closed(closed, me, known);
        if self.config.stored || self.config.founding == Founding::Found {
            return self.claim(&set, closed, known, out);
        }
        if !closed || self.config.founding != Founding::Fail {
            return;
        }
        // It waits while a start it depends on may still found or resume.
        let claims = |r: &Report| r.founds || r.resumes;
        let mut claimants = set
            .iter()
            .filter(|&&s| s != me && known.get(&s).is_some_and(claims));
        if claimants.next().is_none() {
            self.end = Some(End::Failed);
            out.push(match self.refused {
                Some(i) => Output::Refused(i),
                None => Output::Unreachable(self.why()),
            });
        }
    }

    /// A start that holds stored membership of its group resumes it, and
    /// one set to found founds a group (protocol.md, sections 2.5 and
    /// 9.7). Each claims so in its report, and gives way to the first start
    /// of its set that claims it too, if that start ranks before its own:
    /// a start that resumes before one that founds, of two that resume the
    /// one whose stored membership is the more recent, then in the order
    /// of worker id and incarnation ([`rank`]). From then on it claims
    /// nothing: others may have gone by that word. A give-way to a founder
    /// holds for good; one to a resumer lapses once that start is passed,
    /// or is no longer in the set, as when its address is settled. A start
    /// no later start of its worker passes, as far as this worker knows, is
    /// counted; its own earlier ones are not. As ranks only go down, no
    /// start gives way to itself through others, and the first of a set
    /// gives way to none.
    ///
    /// Once its set is closed, it gave way to nobody and no other start of
    /// its set claims any more, a start that holds stored membership
    /// resumes if a start of its set depends on it, directly or through
    /// others: as that start is in its set, the dependence is mutual. It
    /// continues its group with them. Else, set to found, it founds;
    /// otherwise it waits, and never fails, as its group lives on in it,
    /// and tells the program on what. A start that claims by an earlier
    /// report than another's so waits until every other claimant of its
    /// set gave way, and until no start of its set names a start that is
    /// passed: a give-way to that start may lapse.
    fn claim(
        &mut self,
        set: &BTreeSet<Start>,
        closed: bool,
        known: &Reports,
        out: &mut Vec<Output>,
    ) {
        let me = self.config.me;
        let founder = self.config.founding == Founding::Found;
        let passed = |y: &Start| {
            known.keys().any(|s| {
                s.worker == y.worker
                    && noxerve_replication::starts_after(s.incarnation, y.incarnation)
            })
        };
        // The claimants of its set, and those among the addresses the census
        // alone asks that still claim.
        let contacts: BTreeMap<Start, Report> = (0..self.addresses.len())
            .filter(|&i| self.counts(i))
            .filter_map(|i| match &self.addresses[i].at {
                At::Waiting(start, reports) => Some((*start, reports.get(start)?.clone())),
                _ => None,
            })
            .collect();
        let report_of = |s: &Start| known.get(s).or_else(|| contacts.get(s));
        let others: BTreeSet<(Rank, Start)> = (set.iter().chain(contacts.keys()))
            .filter(|&s| s.worker != me.worker && !passed(s))
            .filter_map(|s| Some((self.rank(report_of(s)?)?, *s)))
            .collect();
        let census = self.census();
        let mine = (self.rank(&self.claimed()).unwrap_or(Rank::MAX), me);
        #[cfg(test)]
        let rule = self.config.rule;
        #[cfg(test)]
        if rule == model::Rule::Eager && !self.config.stored {
            // Planted: the rule before, by which of two founders that
            // depend on each other the smaller founds, and one that
            // depends on another in one direction alone waits for it.
            if closed
                && others
                    .iter()
                    .all(|&(_, f)| me < f && closure(f, known).0.contains(&me))
            {
                self.end = Some(End::InGroup);
                out.push(Output::Found);
            }
            return;
        }
        // A give-way to a resumer that can no longer resume lapses.
        let gone = |y: &Start| !set.contains(y) && !contacts.contains_key(y);
        let lapses = |&(r, y): &(Rank, Start)| r.0 == 0 && (passed(&y) || gone(&y));
        #[cfg(test)]
        let lapses = |y: &(Rank, Start)| rule != model::Rule::Sticky && lapses(y);
        if self.yields.as_ref().is_some_and(lapses) {
            self.yields = None;
        }
        if self.yields.is_none() {
            let to = others.first().copied().filter(|&o| o < mine);
            #[cfg(test)]
            let to = match rule {
                model::Rule::Either => others.first().copied(),
                _ => to,
            };
            self.yields = to;
        }
        let free = self.yields.is_none();
        // A start of the set that names a passed start, or an earlier one
        // of this worker, may have given way to it, and that give-way may
        // lapse: nobody starts a group by its word until it names the
        // start that passed it.
        let gone = |y: &Start| (y.worker == me.worker && *y != me) || passed(y);
        let lapsing = set.iter().any(|s| {
            *s != me
                && (known.get(s).and_then(|r| r.on.as_ref())).is_some_and(|on| on.iter().any(gone))
        });
        let alone = others.is_empty() && !lapsing;
        #[cfg(test)]
        let alone = alone || (rule == model::Rule::Twice && self.config.stored);
        // A start depends on it: one of its set whose report leads to it,
        // one that holds the group's state and asked it, or one of its
        // record that holds the group's state, which follows it.
        let depended = || {
            set.iter()
                .any(|s| s.worker != me.worker && !passed(s) && closure(*s, known).0.contains(&me))
                || !self.holders.is_empty()
                || (0..self.addresses.len())
                    .any(|i| self.counts(i) && matches!(self.seen(i), Seen::Holder))
        };
        let first = matches!(census, Census::Done | Census::Asks(_, true));
        if self.config.stored && closed && free && alone && census == Census::Done && depended() {
            self.end = Some(End::InGroup);
            out.push(Output::Resumed);
            return;
        }
        // One that holds stored membership founds only once its census is
        // done: never while it follows another; and, as a start that holds
        // none, by every report its addresses sent.
        let counted = matches!(census, Census::Off | Census::Done);
        if founder
            && closed
            && free
            && others.is_empty()
            && !lapsing
            && counted
            && (!self.config.stored || self.unclaimed(known))
        {
            self.end = Some(End::InGroup);
            out.push(Output::Found);
            return;
        }
        let founds = founder && free && (first || !self.config.stored);
        #[cfg(test)]
        let founds = founds || (founder && rule == model::Rule::Loud);
        // It claims once it is the first of its record that holds the
        // group's state.
        let resumes = self.config.stored && free && first;
        if (founds, resumes) != (self.report.founds, self.report.resumes) {
            self.report.founds = founds;
            self.report.resumes = resumes;
            self.report.number += 1;
        }
        let open = || {
            set.iter()
                .copied()
                .find(|s| known.get(s).is_none_or(|r| r.on.is_none()) && *s != me)
        };
        let followed = match census {
            Census::Follows(i) => match &self.addresses[i].at {
                At::Waiting(start, _) => Some(*start),
                _ => None,
            },
            _ => None,
        };
        let waits = (self.yields.map(|(_, s)| s))
            .or(followed)
            .or_else(|| others.first().map(|&(_, s)| s))
            .or_else(open);
        #[cfg(test)]
        let waits = waits.filter(|_| rule != model::Rule::Untold);
        if waits != self.waits {
            self.waits = waits;
            out.push(Output::Waits(waits));
        }
    }

    /// Whether, by every report its addresses sent, and not their own
    /// alone, its set is closed and no other start of it claims or names a
    /// passed start: a start that holds no stored membership founds only
    /// so, and one that holds it founds so too.
    fn unclaimed(&self, known: &Reports) -> bool {
        let me = self.config.me;
        let on = known.get(&me).and_then(|r| r.on.clone());
        let full = self.known_by(on, false);
        let (set, closed) = closure(me, &full);
        let passed = |y: &Start| {
            full.keys().any(|s| {
                s.worker == y.worker
                    && noxerve_replication::starts_after(s.incarnation, y.incarnation)
            })
        };
        let quiet = |s: &Start| {
            full.get(s).is_some_and(|r| {
                !r.founds
                    && !r.resumes
                    && (r.on.iter().flatten())
                        .all(|y| !((y.worker == me.worker && *y != me) || passed(y)))
            })
        };
        closed && set.iter().all(|s| *s == me || passed(s) || quiet(s))
    }

    /// The rank of what `report` claims, if it claims anything.
    fn rank(&self, report: &Report) -> Option<Rank> {
        match (report.resumes, report.founds) {
            (true, _) => Some(Rank(0, resume_rank(&self.config.seed, report.of.worker))),
            (false, true) => Some(Rank(1, 0)),
            (false, false) => None,
        }
    }

    /// Drops the links of the addresses the census alone asks whose start
    /// neither claims nor is followed: what it said is kept.
    fn note(&mut self, out: &mut Vec<Output>) {
        let follows = match self.census() {
            Census::Follows(i) => Some(i),
            _ => None,
        };
        for i in 0..self.addresses.len() {
            let a = &self.addresses[i];
            let At::Waiting(start, reports) = &a.at else {
                continue;
            };
            let own = reports.get(start).cloned();
            let claims = own.as_ref().is_some_and(|r| r.resumes || r.founds);
            if self.counts(i) && follows != Some(i) && !claims {
                let a = &mut self.addresses[i];
                (a.at, a.noted) = (At::Noted, own);
                out.push(Output::Drop(i));
            }
        }
    }

    /// This start's own report as it would claim: that it resumes if it
    /// holds stored membership, and founds if it is set to.
    fn claimed(&self) -> Report {
        Report {
            founds: self.config.founding == Founding::Found,
            resumes: self.config.stored,
            ..self.report.clone()
        }
    }

    fn why(&self) -> Vec<(usize, String)> {
        self.addresses
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let why = match &a.at {
                    At::Waiting(start, _) => format!(
                        "worker {} is joining itself, and nobody it waits for starts a group",
                        start.worker
                    ),
                    _ => a.why.clone(),
                };
                (i, why)
            })
            .collect()
    }

    /// Sends each worker that asked the reports that changed for it.
    fn answer(&mut self, out: &mut Vec<Output>) {
        let on = self.on();
        let mut known = self.known(on.clone());
        // More than a frame carries: this worker says that anyone may
        // still admit it, so that nobody founds by what it cannot say.
        let on = on.filter(|_| known.len() <= self.config.bound);
        if on != self.report.on {
            self.report.on = on;
            self.report.number += 1;
        }
        known = self.known(self.report.on.clone());
        for (&link, has) in &mut self.askers {
            let news: Vec<Report> = known
                .values()
                .filter(|r| has.get(&r.of).is_none_or(|h| h.number < r.number))
                .cloned()
                .collect();
            if !news.is_empty() {
                merge(has, &news);
                forget(self.config.me, has);
                out.push(Output::Answer(link, news));
            }
        }
    }
}

impl Machine for Join {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        if self.end == Some(End::Failed) {
            return;
        }
        match input {
            Input::Asked(link, holder) => {
                self.askers.insert(link, Reports::new());
                if let Some(holder) = holder {
                    self.holders.insert(link);
                    self.meet(holder);
                }
            }
            Input::Gone(link) => {
                self.askers.remove(&link);
                self.holders.remove(&link);
            }
            // Its report goes on past what it said before.
            Input::Again(kept) if self.end == Some(End::InGroup) => {
                let again = Self::new(self.config.clone(), self.order.clone());
                let report = Report {
                    number: self.report.number,
                    ..again.report
                };
                let askers = std::mem::take(&mut self.askers);
                *self = Self {
                    report,
                    askers,
                    started: true,
                    ..again
                };
                if let Some(a) = kept.and_then(|i| self.addresses.get_mut(i)) {
                    a.kept = true;
                }
            }
            // Once the join is over, only those that ask matter.
            _ if self.end.is_some() => return,
            ref input if self.answered_earlier(input, out) => {}
            Input::Start => self.started = true,
            Input::Paused(i) => {
                if self.addresses.get(i).is_some_and(|a| a.at == At::Pausing) {
                    self.addresses[i].at = At::Ready;
                    self.queue.push_back(i);
                }
            }
            Input::Admitted(i) if self.awaits(i) => {
                self.addresses[i].at = At::Held;
            }
            Input::Refused { at, denied } if self.awaits(at) => {
                self.refused = Some(at);
                if denied {
                    self.end = Some(End::Failed);
                    out.push(Output::Refused(at));
                    return;
                }
                self.addresses[at].refused = true;
                self.addresses[at].why = "refused".into();
                self.pause(at, out);
            }
            Input::Raised { at, incarnation } if at.is_none_or(|at| self.awaits(at)) => {
                self.raise(at, incarnation, out);
            }
            Input::Stopped => self.end = Some(End::Failed),
            // Forced, a start that holds stored membership resumes its
            // group, and one set to found founds one.
            Input::Force if self.config.stored => {
                self.end = Some(End::InGroup);
                out.push(Output::Resumed);
            }
            Input::Force if self.config.founding == Founding::Found => {
                self.end = Some(End::InGroup);
                out.push(Output::Found);
            }
            Input::Joining { at, from, reports } if self.awaits(at) => {
                let bound = self.config.bound;
                let a = &mut self.addresses[at];
                let mut known = match std::mem::replace(&mut a.at, At::Asked) {
                    At::Waiting(start, known) if start == from => known,
                    _ => Reports::new(),
                };
                merge(&mut known, &reports);
                forget(from, &mut known);
                // It answered: whatever it lacked before, it is there.
                a.failed = 0;
                a.refused = false;
                if known.contains_key(&from) && known.len() <= bound {
                    a.at = At::Waiting(from, known);
                } else {
                    a.failed = 1;
                    a.why = "its reports break the protocol".into();
                    out.push(Output::Drop(at));
                    self.pause(at, out);
                }
            }
            Input::Late(i) if self.awaits(i) => {
                let most = self.config.attempts;
                let a = &mut self.addresses[i];
                a.failed = (a.failed + 1).min(most);
                a.why = "no answer".into();
                out.push(Output::Drop(i));
                self.pause(i, out);
            }
            Input::Unanswered(i, why) if self.awaits(i) => {
                let most = self.config.attempts;
                let a = &mut self.addresses[i];
                a.failed = (a.failed + 1).min(most);
                a.why = why;
                self.pause(i, out);
            }
            Input::Admitted(_)
            | Input::Refused { .. }
            | Input::Raised { .. }
            | Input::Joining { .. }
            | Input::Unanswered(..)
            | Input::Late(_)
            | Input::Force
            | Input::Again(_) => {}
        }
        // An admission counts once no request made before a raise waits.
        let held = self.addresses.iter().position(|a| a.at == At::Held);
        let waits = self.earlier();
        #[cfg(test)]
        let waits = waits && self.config.rule != model::Rule::Unwaited;
        if let Some(i) = held
            && self.end.is_none()
            && !waits
        {
            self.end = Some(End::InGroup);
            out.push(Output::Joined(i));
        }
        if self.started && self.end.is_none() {
            self.ask(out);
            let known = self.known(self.on());
            self.decide(&known, out);
            if self.end.is_none() {
                self.note(out);
            }
        }
        if self.end != Some(End::Failed) {
            self.answer(out);
        }
    }
}

#[cfg(test)]
pub(crate) mod model;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod vectors;
