//! The exchange: the state machine of one worker's copy of a content.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use super::message::{Body, Claim, Cover, ENTRY, Message, Reply};
use super::{Content, Digest, Item, Limits, Name, Range, Ranges};

mod answer;
mod ask;

/// One input of a [`Reconciler`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Input<N, I> {
    /// Joins an item that came otherwise: the program's write, or a delta
    /// that another worker sent of itself. A write of the program waits
    /// first until its name is covered ([`Input::Need`]).
    Join(N, I),
    /// Forgets the item under a name, if digests leave it out
    /// ([`Item::counts`]).
    Forget(N),
    /// Takes the content from the members that were listed as this worker
    /// was admitted, in the order in which it ranks them: those whose copy
    /// is whole first, each part in a drawn order. Given once, to a copy that
    /// does not start whole.
    CatchUp(Vec<WorkerId>),
    /// A worker entered the view, or entered it again.
    Entered(WorkerId),
    /// A worker left the view, was declared dead, or was passed by a later
    /// start of the same worker. It is no source any more.
    Left(WorkerId),
    /// The link to a worker closed, with what was under way on it. What is
    /// asked of that worker, and a comparison with it, wait until a link to
    /// it opens again ([`Input::Opened`]), a message comes from it, or it
    /// enters the view again: events, never a time. A comparison with a
    /// worker outside the view ends then, unfinished.
    Closed(WorkerId),
    /// A link to this worker opened.
    Opened(WorkerId),
    /// Compares a range with another worker's copy. It waits while an
    /// exchange that this copy asks in is under way with any, as two at once
    /// could bring the same item twice, or while the link to that worker
    /// rests ([`Input::Closed`]); answering others doesn't count. Waiting
    /// comparisons start one at a time, in the order they were asked for, at
    /// the step that ends the exchange before. Comparisons with one worker
    /// that wait become one, of their ranges, joined only where they touch,
    /// except when a gift brings checks beyond what was lent, which knows
    /// that the copies differ if any of them did, and keeps the place of the
    /// first. Started knowing that the copies differ, it asks
    /// about each of its ranges, never about the names between them, which
    /// this copy may be asked about meanwhile; else it compares their span.
    /// [`Output::Compared`] says when they ended. A comparison with a worker
    /// outside the view ([`Input::Entered`]) ends at once, unfinished.
    Compare {
        /// The other worker.
        with: WorkerId,
        /// The range. The same for every comparison with this worker, or a
        /// doubt that has more ranges than one message names may stay.
        range: Range<N>,
        /// The two copies are known to differ there, so it asks at once.
        differs: bool,
    },
    /// A message from another worker.
    Received(WorkerId, Message<N, I>),
    /// The program reads, writes or lists names of this range, and waits
    /// until the copy covers it. The number names the wait.
    Need(u64, Range<N>),
    /// Whether the worker is degraded: cut off from all others. Waits fail
    /// then.
    Degraded(bool),
    /// The worker stops.
    Stop,
}

/// One output of a [`Reconciler`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Output<N, I> {
    /// Sends a message to a worker.
    Send(WorkerId, Message<N, I>),
    /// These items are what the copy holds now under their names, and did
    /// not before.
    Changed(Vec<(N, I)>),
    /// The copy covers what this wait needed.
    Covered(u64),
    /// This wait fails: the worker is degraded or stops.
    Unavailable(u64),
    /// The copy covers names of which it may lack items that the group held.
    /// The program must hear of it. Not given for what nobody knows of: a
    /// write that only members held that are gone, when a member listed for
    /// this copy never had it. Given once, at the first of them, and
    /// before any wait for them ends. Reads go on as usual: the program
    /// waits for the members that are gone to return, until
    /// [`Output::LacksNothing`], or goes on and accepts that entries may be
    /// missing.
    MayLack(Cause),
    /// After [`Output::MayLack`]: the copy now holds all that a copy holds
    /// which is not in doubt, such as that of a member that returned. Given
    /// once. A write may still be missing that this other copy never had:
    /// one made while the member was away, and held only by members that
    /// are gone now. No copy that is left knows of such a write.
    LacksNothing,
    /// This worker's answer makes no sense, so the link to it must be closed.
    /// What was asked of it stays asked until [`Input::Closed`] says so.
    Broken(WorkerId),
    /// The copy is whole. Given once, to a copy that did not start so.
    Whole,
    /// Every comparison with this worker that was asked for
    /// ([`Input::Compare`]) has ended, and none waits. If `completed`, the
    /// copy holds what that worker held, then, in each range compared. If
    /// not, the worker left the view first, or was not in it. A link that
    /// closes ends no comparison with a worker in the view: it is asked
    /// again once the link may work again ([`Input::Closed`]).
    Compared {
        /// The other worker.
        with: WorkerId,
        /// Whether the comparisons ran to their end.
        completed: bool,
    },
}

/// Why a copy may lack items of names it covers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Cause {
    /// These members, all that were listed for it, are gone. It took what
    /// every member of the view held.
    Gone(Vec<WorkerId>),
    /// This source said so of its own copy.
    Source(WorkerId),
}

/// A range to ask about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Task<N> {
    range: Range<N>,
    /// What the other copy said it holds there.
    theirs: Option<Digest>,
    /// The sources that keep this question.
    kept_by: BTreeSet<WorkerId>,
    /// The question that follows an answer by rank, if it is one.
    follows: Option<Follow<N>>,
}

/// A question that follows an answer by rank. It is asked only of the copy
/// that gave that answer: what it claims says nothing of the names which
/// that copy did not name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Follow<N> {
    /// The names that the other copy named, and of which this one claims
    /// the ranks of what it holds; or none, if every rank was equal to one
    /// it holds, though the copies differ: then it claims its items.
    names: Option<Vec<N>>,
    /// What the answer by rank covered: the next answer covers no more,
    /// since what this copy takes is what that copy held then.
    covers: Cover,
    /// Whether the range is to be covered by it, as by a source.
    cover: bool,
}

impl<N> Task<N> {
    fn new(range: Range<N>, theirs: Option<Digest>) -> Self {
        Self {
            range,
            theirs,
            kept_by: BTreeSet::new(),
            follows: None,
        }
    }
}

/// What a question knew of its answer.
#[derive(Clone, Debug)]
struct Known<N> {
    /// The most that the answer may cover.
    most: Option<Cover>,
    /// The names it claimed the ranks of, if it followed an answer by rank:
    /// its answer speaks of them alone.
    named: Option<Vec<N>>,
}

impl<N> Default for Known<N> {
    fn default() -> Self {
        Self {
            most: None,
            named: None,
        }
    }
}

/// What is under way with one other copy, as its asker.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Peer<N> {
    /// Ranges to ask this copy about.
    tasks: VecDeque<Task<N>>,
    /// The question it has not answered yet: its ranges, and whether each
    /// is a task for any source.
    open: Vec<(Task<N>, bool)>,
    /// Its link closed, and since then no link to it opened, no message came
    /// from it, and it did not enter the view again.
    resting: bool,
    /// The ranges of the comparison that this exchange runs, if it runs
    /// one, and whether the copies were known to differ there.
    comparing: Option<(Ranges<N>, bool)>,
}

impl<N> Default for Peer<N> {
    fn default() -> Self {
        Self {
            tasks: VecDeque::new(),
            open: Vec::new(),
            resting: false,
            comparing: None,
        }
    }
}

impl<N> Peer<N> {
    /// Whether nothing is asked of it, or to be asked.
    fn is_idle(&self) -> bool {
        self.open.is_empty() && self.tasks.is_empty()
    }
}

/// How far a copy that did not start whole has come.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Phase {
    /// It has not been told whom to ask.
    Waiting,
    /// It takes the content from the listed members.
    Listed,
    /// None of them is left: it takes what these members of the view hold.
    Remaining(BTreeSet<WorkerId>),
    Whole,
}

/// The state machine of one worker's copy of a content: it asks, answers,
/// and knows what its copy covers. See the [module](super) documentation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Reconciler<N, I>
where
    N: Name,
    I: Item<N>,
{
    content: Content<N, I>,
    limits: Limits,
    covered: Ranges<N>,
    /// The covered names of which it may lack items.
    doubtful: Ranges<N>,
    /// Per other copy, where the last range starts that a comparison with it
    /// named of those this copy is not sure of, while one can't name all.
    named: BTreeMap<WorkerId, Option<N>>,
    /// Its program heard of them, and not yet that they are none.
    told: bool,
    phase: Phase,
    view: BTreeSet<WorkerId>,
    /// The listed members that are left, best first.
    sources: Vec<WorkerId>,
    gone: Vec<WorkerId>,
    /// Ranges to ask any source about.
    shared: VecDeque<Task<N>>,
    peers: BTreeMap<WorkerId, Peer<N>>,
    /// Comparisons that wait, in the order they were asked for: the other
    /// copy, the ranges, and whether the copies are known to differ there.
    /// One for each other copy at most, with the ranges it was asked for.
    /// What gifts add to them is bounded by `kept` for each other copy, in
    /// any order of the gifts, as `lent` says.
    later: VecDeque<(WorkerId, Ranges<N>, bool)>,
    /// Per asker, how many ranges its next gift with checks may ask this
    /// copy to compare apart, one for each answer by rank in the last
    /// answer to it, as only those bring checks. An answer lends no more
    /// than `kept`, less the ranges that wait or are compared with that
    /// copy. Checks that a gift brings beyond what was lent, such as those
    /// of a gift that a second link to that copy brought late, or one sent
    /// before that copy left the view and came back, are not read, so they
    /// cost no more than what was lent, and one range that covers them
    /// waits, not known to differ. All that waits for that copy becomes one
    /// range if it and what is compared with it would be more than `kept`.
    /// So the ranges that wait or are compared with one copy are at most
    /// `kept` beyond what the program asks to compare, in any order, or one
    /// covering range more while `kept` of them are compared, and those
    /// lent stay apart until such checks come. Once they are that many,
    /// this copy answers that copy with items, which bring no check, until
    /// a comparison with it ends. A gift that comes while its giver is
    /// outside the view is dropped, as nothing is compared with it.
    lent: BTreeMap<WorkerId, usize>,
    /// Per asker, ranges to answer once this copy covers them.
    kept: BTreeMap<WorkerId, Ranges<N>>,
    waits: BTreeMap<u64, Range<N>>,
    degraded: bool,
    stopped: bool,
}

impl<N: Name, I: Item<N>> Reconciler<N, I> {
    /// The copy of the worker that founds the group: whole from the start.
    pub fn founded(limits: Limits) -> Self {
        Self {
            covered: Ranges::all(),
            phase: Phase::Whole,
            ..Self::joining(limits)
        }
    }

    /// The copy of a worker that joins, or lost its state: it covers
    /// nothing until [`Input::CatchUp`] says whom to ask.
    pub fn joining(limits: Limits) -> Self {
        Self {
            content: Content::new(),
            limits: limits.bounded(),
            covered: Ranges::none(),
            doubtful: Ranges::none(),
            named: BTreeMap::new(),
            told: false,
            phase: Phase::Waiting,
            view: BTreeSet::new(),
            sources: Vec::new(),
            gone: Vec::new(),
            shared: VecDeque::new(),
            peers: BTreeMap::new(),
            later: VecDeque::new(),
            lent: BTreeMap::new(),
            kept: BTreeMap::new(),
            waits: BTreeMap::new(),
            degraded: false,
            stopped: false,
        }
    }

    /// What the copy holds.
    pub fn content(&self) -> &Content<N, I> {
        &self.content
    }

    /// What it covers.
    pub fn covered(&self) -> &Ranges<N> {
        &self.covered
    }

    /// The covered names of which it may lack items.
    pub fn doubtful(&self) -> &Ranges<N> {
        &self.doubtful
    }

    /// Whether it is whole.
    pub fn is_whole(&self) -> bool {
        self.phase == Phase::Whole
    }

    /// How many ranges it keeps to answer later, for all askers.
    pub fn kept(&self) -> usize {
        self.kept.values().map(Ranges::len).sum()
    }

    /// How it covers `range`.
    pub fn covers(&self, range: &Range<N>) -> Cover {
        if !self.covered.covers(range) {
            Cover::No
        } else if self.doubtful.within(range).is_empty() {
            Cover::Yes
        } else {
            Cover::MayLack
        }
    }

    /// The names of `range` that it covers without a doubt.
    fn sure(&self, range: &Range<N>) -> Ranges<N> {
        let mut sure = Ranges::none();
        for r in self.covered.within(range) {
            sure.insert(r);
        }
        for r in self.doubtful.within(range) {
            sure.remove(&r);
        }
        sure
    }

    /// Names of `range` that it is not sure of, for a comparison with `with`:
    /// as many ranges as one message names. The next comparison with the same
    /// copy goes on after the last of them, so that it hears of each in turn,
    /// whatever others are compared with in between.
    fn unsure(&mut self, with: WorkerId, range: &Range<N>) -> Vec<Range<N>> {
        let mut unsure = self.sure(range).missing(range);
        let last = self.named.remove(&with);
        let mut room = self.limits.piece;
        room = room.saturating_sub(ENTRY + range.weight() + Digest::WEIGHT);
        let all: u64 = unsure.iter().map(Range::weight).sum();
        if unsure.len() > self.limits.parts || all > room {
            if let Some(last) = last {
                let next = unsure.partition_point(|r| r.from <= last) % unsure.len();
                unsure.rotate_left(next);
            }
            let fits = unsure.iter().take(self.limits.parts).take_while(|r| {
                let fits = r.weight() <= room;
                room = room.saturating_sub(r.weight());
                fits
            });
            // One goes even if it fills more than a piece by itself.
            let fit = fits.count().max(1);
            unsure.truncate(fit);
            let last = unsure.last().and_then(|r| r.from.clone());
            self.named.insert(with, last);
            // In the message, in order.
            unsure.sort_by(|a, b| a.from.cmp(&b.from));
        }
        unsure
    }

    /// Covers `range`, as a copy covered it that this one took it from. What
    /// this one covered without a doubt stays so.
    fn cover(
        &mut self,
        range: Range<N>,
        how: Cover,
        cause: impl FnOnce() -> Cause,
        out: &mut Vec<Output<N, I>>,
    ) {
        match how {
            Cover::No => return,
            Cover::Yes => self.doubtful.remove(&range),
            Cover::MayLack => {
                let new = self.covered.missing(&range);
                if !new.is_empty() && !self.told {
                    self.told = true;
                    out.push(Output::MayLack(cause()));
                }
                for r in new {
                    self.doubtful.insert(r);
                }
            }
        }
        self.covered.insert(range);
    }

    /// Whether nothing is under way that it asked.
    pub fn is_idle(&self) -> bool {
        self.peers.values().all(Peer::is_idle)
    }

    /// Joins items, and adds to `changed` those that changed the copy.
    fn take(&mut self, items: Vec<(N, I)>, changed: &mut Vec<(N, I)>) {
        for (name, item) in items {
            if self.content.join(&name, &item)
                && let Some(now) = self.content.get(&name)
            {
                changed.push((name, now.clone()));
            }
        }
    }

    // ----- what follows from a step ----------------------------------------

    /// Moves on to the next phase if this one is over.
    fn advance(&mut self, out: &mut Vec<Output<N, I>>) {
        if self.phase == Phase::Listed && self.sources.is_empty() && !self.covered.is_all() {
            self.shared.clear();
            for w in self.view.clone() {
                self.ask_remaining(w);
            }
            self.phase = Phase::Remaining(self.view.clone());
        }
        if let Phase::Remaining(left) = &mut self.phase {
            left.retain(|w| self.peers.get(w).is_some_and(|p| !p.is_idle()));
            if left.is_empty() && !self.covered.is_all() {
                let gone = std::mem::take(&mut self.gone);
                let cause = || Cause::Gone(gone);
                self.cover(Range::all(), Cover::MayLack, cause, out);
            }
        }
        if self.phase != Phase::Whole && self.covered.is_all() {
            self.phase = Phase::Whole;
            self.shared.clear();
            self.sources.clear();
            self.gone.clear();
            out.push(Output::Whole);
        }
        // A whole copy covers no more names, so no doubt comes again.
        if self.phase == Phase::Whole && self.told && self.doubtful.is_empty() {
            self.told = false;
            out.push(Output::LacksNothing);
        }
    }

    /// Lets a comparison with `with` wait, or joins its ranges to those of
    /// the one that waits for that copy, where they touch and nowhere else.
    fn wait(&mut self, with: WorkerId, ranges: Ranges<N>, differs: bool) {
        if let Some((_, waits, known)) = self.later.iter_mut().find(|(w, ..)| *w == with) {
            for range in ranges.iter() {
                waits.insert(range.clone());
            }
            *known |= differs;
        } else {
            self.later.push_back((with, ranges, differs));
        }
    }

    /// Lets `span`, which covers checks beyond what was lent to `with`,
    /// wait to be compared with it, not known to differ, and joins all that
    /// waits for that copy into one range if it and what is compared with
    /// that copy would be more than `kept`.
    fn fold(&mut self, with: WorkerId, span: Range<N>) {
        self.wait(with, Ranges::of(span), false);
        let compared = self.peers.get(&with).and_then(|p| p.comparing.as_ref());
        let compared = compared.map_or(0, |(ranges, _)| ranges.len());
        let kept = self.limits.kept;
        if let Some((_, waits, _)) = self.later.iter_mut().find(|(w, ..)| *w == with)
            && waits.len() + compared > kept
            && let Some(all) = waits.span()
        {
            *waits = Ranges::of(all);
        }
    }

    /// The link to `w` may work again: what waits for it may start.
    fn wake(&mut self, w: WorkerId) {
        if let Some(peer) = self.peers.get_mut(&w) {
            peer.resting = false;
        }
    }

    /// Whether a comparison with `with` waits.
    fn waits_for(&self, with: WorkerId) -> bool {
        self.later.iter().any(|(w, ..)| *w == with)
    }

    /// How many more ranges a gift from `with` may ask this copy to
    /// compare, which is `kept` less those that wait or are compared with
    /// it.
    fn credit(&self, with: WorkerId) -> usize {
        let waiting = self.later.iter().find(|(w, ..)| *w == with);
        let waiting = waiting.map_or(0, |(_, ranges, _)| ranges.len());
        let compared = self.peers.get(&with).and_then(|p| p.comparing.as_ref());
        let compared = compared.map_or(0, |(ranges, _)| ranges.len());
        self.limits.kept.saturating_sub(waiting + compared)
    }

    /// Starts the first comparison that waits, while this copy asks
    /// nothing: one at a time.
    fn start_later(&mut self, out: &mut Vec<Output<N, I>>) {
        if !self.is_idle() {
            return;
        }
        let free = |(w, ..): &(WorkerId, Ranges<N>, bool)| !self.peers.contains_key(w);
        let Some(at) = self.later.iter().position(free) else {
            return;
        };
        let Some((with, ranges, differs)) = self.later.remove(at) else {
            return;
        };
        let peer = self.peers.entry(with).or_default();
        let span = ranges.span().filter(|_| !differs);
        peer.comparing = Some((ranges.clone(), differs));
        if let Some(range) = span {
            // The other copy always answers: until then, this one asks.
            peer.open = vec![(Task::new(range.clone(), None), false)];
            let digest = self.content.digest(&range);
            let unsure = self.unsure(with, &range);
            out.push(Output::Send(with, Message::Compare(range, digest, unsure)));
        } else {
            let tasks = ranges.iter().map(|r| Task::new(r.clone(), None));
            peer.tasks.extend(tasks);
            self.ask_all(out);
        }
    }

    /// The digest of the items it holds under `names`, those that digests
    /// leave out included: what a comparison by rank checks.
    fn check<'a>(&self, names: impl IntoIterator<Item = &'a N>) -> Digest
    where
        N: 'a,
    {
        let held = names
            .into_iter()
            .filter_map(|n| Some(Digest::of(n, self.content.get(n)?)));
        held.fold(Digest::default(), Digest::plus)
    }

    /// The same of what it holds in `range`, but under `except`.
    fn check_range(&self, range: &Range<N>, except: &BTreeSet<&N>) -> Digest {
        let held = self
            .content
            .iter(range)
            .filter(|(n, _)| !except.contains(n));
        held.fold(Digest::default(), |d, (n, i)| d.plus(Digest::of(n, i)))
    }

    fn fail_waits(&mut self, out: &mut Vec<Output<N, I>>) {
        let waits = std::mem::take(&mut self.waits);
        out.extend(waits.into_keys().map(Output::Unavailable));
    }

    fn receive(
        &mut self,
        from: WorkerId,
        message: Message<N, I>,
        changed: &mut Vec<(N, I)>,
        out: &mut Vec<Output<N, I>>,
    ) {
        match message {
            Message::Compare(range, digest, unsure) => {
                if self.content.digest(&range) == digest {
                    // It always answers, so that the other copy knows when
                    // the comparison ended. It answers nothing by rank, so
                    // it lends nothing.
                    self.lent.remove(&from);
                    let covers = self.covers(&range);
                    let mut replies = vec![Reply {
                        range: range.clone(),
                        body: Body::Equal,
                        covers,
                    }];
                    if unsure.is_empty() {
                        self.cover(range, Cover::Yes, || Cause::Source(from), out);
                        out.push(Output::Send(from, Message::Answer(replies)));
                        return;
                    }
                    // Each of them is news to the sender, so what does not
                    // fit one message comes after a later comparison.
                    let mut room = self.limits.piece.saturating_sub(ENTRY + range.weight());
                    let unsure = if covers == Cover::Yes {
                        Vec::new()
                    } else {
                        unsure
                    };
                    for u in &unsure {
                        for r in self.sure(&u.meet(&range)).iter() {
                            let weight = ENTRY + r.weight();
                            if weight > room {
                                break;
                            }
                            room = room.saturating_sub(weight);
                            replies.push(Reply {
                                range: r.clone(),
                                body: Body::Equal,
                                covers: Cover::Yes,
                            });
                        }
                    }
                    out.push(Output::Send(from, Message::Answer(replies)));
                } else {
                    let claim = Claim::Digest(digest);
                    let replies = self.answer_to(from, vec![(range, Some(&claim))], Vec::new());
                    out.push(Output::Send(from, Message::Answer(replies)));
                }
            }
            Message::Question(asks) => {
                for a in &asks {
                    if let Claim::Items(items) = &a.claim {
                        self.take(items.clone(), changed);
                    }
                }
                let replies = self.answer(from, &asks);
                if !replies.is_empty() {
                    out.push(Output::Send(from, Message::Answer(replies)));
                }
            }
            Message::Answer(replies) => self.take_answer(from, replies, changed, out),
            Message::Give(items, checks) => {
                self.take(items, changed);
                // A range whose items are not what the sender holds, now
                // that this copy took them, holds items of equal rank that
                // differ, and is compared in a comparison that waits, as
                // others do. Not with a worker outside the view, which
                // can't be compared with. Those it lent wait apart. The rest
                // it does not read, so a copy that sends more only slows
                // itself, and one range that covers them waits. A gift
                // without checks, such as one for an answer it kept, takes
                // nothing that was lent.
                let lent = if checks.is_empty() {
                    0
                } else {
                    self.lent.remove(&from).unwrap_or(0)
                };
                if !self.view.contains(&from) {
                    return;
                }
                let mut checks = checks.into_iter();
                for (range, theirs) in checks.by_ref().take(lent) {
                    if self.check_range(&range, &BTreeSet::new()) != theirs {
                        self.wait(from, Ranges::of(range), true);
                    }
                }
                let mut beyond = Ranges::none();
                for (range, _) in checks {
                    beyond.insert(range);
                }
                if let Some(span) = beyond.span() {
                    self.fold(from, span);
                }
            }
        }
    }
}

impl<N: Name, I: Item<N>> Machine for Reconciler<N, I> {
    type Input = Input<N, I>;
    type Output = Output<N, I>;

    fn step(&mut self, input: Input<N, I>, out: &mut Vec<Output<N, I>>) {
        let mut changed = Vec::new();
        match input {
            Input::Need(id, range) if self.stopped || self.degraded => {
                // Cut off from all others, it still has what it covers.
                let covered = !self.stopped && self.covered.covers(&range);
                out.push(if covered {
                    Output::Covered(id)
                } else {
                    Output::Unavailable(id)
                });
            }
            _ if self.stopped => return,
            Input::Join(name, item) => self.take(vec![(name, item)], &mut changed),
            Input::Forget(name) => {
                if self.content.get(&name).is_some_and(|i| !i.counts()) {
                    self.content.forget(&name);
                }
            }
            Input::CatchUp(listed) => {
                if self.phase == Phase::Waiting {
                    self.phase = Phase::Listed;
                    self.sources = listed;
                    let missing = self.covered.missing(&Range::all());
                    let tasks = missing.into_iter().map(|r| Task::new(r, None));
                    self.shared.extend(tasks);
                }
            }
            Input::Entered(w) => {
                self.view.insert(w);
                self.wake(w);
            }
            Input::Left(w) => {
                self.view.remove(&w);
                self.named.remove(&w);
                let comparing = self.peers.get(&w).is_some_and(|p| p.comparing.is_some());
                let ended = comparing || self.waits_for(w);
                self.close(w);
                self.later.retain(|(x, ..)| *x != w);
                if ended {
                    out.push(Output::Compared {
                        with: w,
                        completed: false,
                    });
                }
                if let Some(at) = self.sources.iter().position(|s| *s == w) {
                    self.gone.push(self.sources.remove(at));
                }
            }
            Input::Closed(w) => {
                // A worker outside the view can't be compared with: what was
                // to be compared with it ends here.
                let outside = !self.view.contains(&w);
                let comparing = self.peers.get(&w).is_some_and(|p| p.comparing.is_some());
                let ended = outside && (comparing || self.waits_for(w));
                self.close(w);
                if outside {
                    self.later.retain(|(x, ..)| *x != w);
                }
                if ended {
                    out.push(Output::Compared {
                        with: w,
                        completed: false,
                    });
                }
                self.peers.entry(w).or_default().resting = true;
                if matches!(&self.phase, Phase::Remaining(left) if left.contains(&w)) {
                    self.ask_remaining(w);
                }
            }
            Input::Opened(w) => self.wake(w),
            Input::Compare {
                with,
                range,
                differs,
            } => {
                if self.view.contains(&with) {
                    self.wait(with, Ranges::of(range), differs);
                } else {
                    out.push(Output::Compared {
                        with,
                        completed: false,
                    });
                }
            }
            Input::Received(from, message) => {
                self.wake(from);
                self.receive(from, message, &mut changed, out);
            }
            Input::Need(id, range) => {
                if !self.covered.covers(&range) {
                    self.shared.push_front(Task::new(range.clone(), None));
                }
                self.waits.insert(id, range);
            }
            Input::Degraded(degraded) => {
                self.degraded = degraded;
                if degraded {
                    self.fail_waits(out);
                }
            }
            Input::Stop => {
                self.fail_waits(out);
                *self = Self {
                    content: std::mem::take(&mut self.content),
                    stopped: true,
                    ..Self::joining(self.limits)
                };
                return;
            }
        }
        if !changed.is_empty() {
            out.push(Output::Changed(changed));
        }
        self.advance(out);
        self.ask_all(out);
        // A range that needs no question any more may have been the last.
        self.advance(out);
        self.answer_kept(out);
        for (id, range) in std::mem::take(&mut self.waits) {
            if self.covered.covers(&range) {
                out.push(Output::Covered(id));
            } else {
                self.waits.insert(id, range);
            }
        }
        self.start_later(out);
    }
}
