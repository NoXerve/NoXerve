//! The exchange: the state machine of one worker's copy of a content.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use super::message::{Ask, Body, Claim, Cover, ENTRY, Message, Reply, least, weight_of};
use super::{Content, Digest, Item, Limits, Name, Range, Ranges};

mod answer;

use answer::above;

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
    /// A worker entered the view.
    Entered(WorkerId),
    /// A worker left the view, was declared dead, or was passed by a later
    /// start of the same worker. It is no source any more.
    Left(WorkerId),
    /// The link to a worker closed, with what was under way on it. The next
    /// [`Input::Round`] may open another.
    Closed(WorkerId),
    /// A round of the worker's loop.
    Round,
    /// Compares a range with another worker's copy. Ignored while an
    /// exchange that this copy asks in is under way with any: two at once
    /// could bring the same item twice. Answering others doesn't count.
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
#[derive(Clone, Copy, Debug, Default)]
struct Known {
    /// The most that the answer may cover.
    most: Option<Cover>,
    /// What the other copy said it holds in the range.
    theirs: Option<Digest>,
}

/// What is under way with one other copy, as its asker.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Peer<N> {
    /// Ranges to ask this copy about.
    tasks: VecDeque<Task<N>>,
    /// The question it has not answered yet: its ranges, and whether each
    /// is a task for any source.
    open: Vec<(Task<N>, bool)>,
    /// Its link closed, and no round came since.
    resting: bool,
}

impl<N> Default for Peer<N> {
    fn default() -> Self {
        Self {
            tasks: VecDeque::new(),
            open: Vec::new(),
            resting: false,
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
            limits: Limits {
                parts: limits.parts.max(2),
                ..limits
            },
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

    // ----- asking ----------------------------------------------------------

    /// Takes `range` from the question that `from` has not answered yet. If
    /// it keeps it for later, other sources are asked meanwhile. Gives what
    /// the question knew of the answer: the most that it may cover, if the
    /// question followed an answer by rank, and the digest that the other
    /// copy said it holds in the range, if it said so.
    fn answered(&mut self, from: WorkerId, range: &Range<N>, later: bool) -> Known {
        let mut known = Known::default();
        let Some(peer) = self.peers.get_mut(&from) else {
            return known;
        };
        for (task, shared) in std::mem::take(&mut peer.open) {
            let met = task.range.meet(range);
            if met.is_empty() {
                peer.open.push((task, shared));
                continue;
            }
            if let Some(follow) = &task.follows {
                let most = known.most.map_or(follow.covers, |m| m.min(follow.covers));
                known.most = Some(most);
            }
            if task.range == *range {
                known.theirs = task.theirs;
            }
            let mut rest = Ranges::none();
            rest.insert(task.range.clone());
            rest.remove(range);
            for r in rest.iter() {
                let mut rest = task.clone();
                (rest.range, rest.theirs) = (r.clone(), None);
                peer.open.push((rest, shared));
            }
            if later && shared {
                let mut kept = task;
                kept.theirs = kept.theirs.filter(|_| met == kept.range);
                kept.range = met;
                kept.kept_by.insert(from);
                kept.follows = None;
                self.shared.push_back(kept);
            }
        }
        known
    }

    /// The parts of `range` that an answer named, if they are in order.
    fn parts_of(range: &Range<N>, parts: &[(Option<N>, Digest)]) -> Option<Vec<Task<N>>> {
        let mut tasks: Vec<Task<N>> = Vec::with_capacity(parts.len());
        for (at, (from, digest)) in parts.iter().enumerate() {
            let from = if at == 0 { &range.from } else { from }.clone();
            if let Some(last) = tasks.last_mut() {
                last.range.to = Some(from.clone()?);
            }
            let part = Range::new(from, range.to.clone());
            tasks.push(Task::new(part, Some(*digest)));
        }
        let placed = |t: &Task<N>| !t.range.is_empty() && range.covers(&t.range);
        (!tasks.is_empty() && tasks.iter().all(placed)).then_some(tasks)
    }

    fn take_answer(
        &mut self,
        from: WorkerId,
        replies: Vec<Reply<N, I>>,
        changed: &mut Vec<(N, I)>,
        out: &mut Vec<Output<N, I>>,
    ) {
        let cause = || Cause::Source(from);
        let mut give = Vec::new();
        let mut rest = Ranges::none();
        let mut room = self.limits.piece;
        for Reply {
            range,
            body,
            covers,
        } in replies
        {
            let parts = match &body {
                Body::Parts(parts) => {
                    let Some(parts) = Self::parts_of(&range, parts) else {
                        out.push(Output::Broken(from));
                        break;
                    };
                    parts
                }
                _ => Vec::new(),
            };
            let known = self.answered(from, &range, body == Body::Later);
            let covers = known.most.map_or(covers, |most| covers.min(most));
            match body {
                Body::Later => continue,
                Body::Equal => {}
                Body::Lacks(items) => self.take(items, changed),
                Body::Items(theirs) => {
                    self.take(theirs.clone(), changed);
                    let lacks = self.lacks(&range, &theirs, room);
                    Self::offer(lacks, &range, &mut give, &mut rest, &mut room);
                }
                Body::Ranked(lacks, wants) => {
                    // It held each rank this copy claimed, and no other:
                    // yet the digests differ. Equal ranks of items that
                    // differ: it asks with its items.
                    let tied = lacks.is_empty() && wants.is_empty();
                    if tied
                        && known
                            .theirs
                            .is_some_and(|d| d != self.content.digest(&range))
                    {
                        self.follow(from, range, None, covers);
                        continue;
                    }
                    self.take(lacks, changed);
                    let held = wants.iter().filter(|n| range.contains(n));
                    let items =
                        held.filter_map(|n| Some((n.clone(), self.content.get(n)?.clone())));
                    Self::offer(
                        (items.collect(), None),
                        &range,
                        &mut give,
                        &mut rest,
                        &mut room,
                    );
                }
                Body::Ranks(theirs) => {
                    let ranks: BTreeMap<&N, &u128> = theirs.iter().map(|(n, r)| (n, r)).collect();
                    let (lacks, left) =
                        self.newer(&range, room, |n, i| above(i, ranks.get(n).copied()));
                    let weight = weight_of(&lacks);
                    let none = lacks.is_empty();
                    let fits = weight <= room || give.is_empty();
                    if fits {
                        room = room.saturating_sub(weight);
                        give.extend(lacks);
                    }
                    let behind = theirs.iter().any(|(name, rank)| {
                        self.content
                            .get(name)
                            .is_none_or(|mine| mine.rank().is_none_or(|m| m < *rank))
                    });
                    // What it could not give is given once it asks again,
                    // and what the other copy holds more of, it asks for by
                    // the ranks it holds of those names. Each item crosses
                    // once: the other copy asks nothing of this range. If
                    // each rank is equal to one this copy holds, and it
                    // holds nothing more here, the copies still differ, or
                    // the other one would have said so: equal ranks of items
                    // that differ. Then it asks with its items.
                    let tied = none && left.is_none() && !behind;
                    if fits && left.is_none() && (behind || tied) {
                        let names = theirs.into_iter().map(|(n, _)| n).collect();
                        self.follow(from, range, (!tied).then_some(names), covers);
                        continue;
                    }
                    if !fits || left.is_some() {
                        let task = Task::new(range, None);
                        if self.covers_by(covers, &task.range) {
                            self.shared.push_front(task);
                        } else {
                            self.peers.entry(from).or_default().tasks.push_front(task);
                        }
                        continue;
                    }
                }
                Body::Parts(_) => {
                    // The first of them is asked first: what is left to ask
                    // stays small.
                    for part in parts.into_iter().rev() {
                        if part.theirs == Some(self.content.digest(&part.range)) {
                            self.cover(part.range, covers, cause, out);
                        } else if self.covers_by(covers, &part.range) {
                            self.shared.push_front(part);
                        } else {
                            self.peers.entry(from).or_default().tasks.push_front(part);
                        }
                    }
                    continue;
                }
            }
            self.cover(range, covers, cause, out);
        }
        let rest = rest.span();
        if !give.is_empty() || rest.is_some() {
            out.push(Output::Send(from, Message::Give(give, rest)));
        }
    }

    /// Whether a source that answered `covers` of `range` is to cover it.
    fn covers_by(&self, covers: Cover, range: &Range<N>) -> bool {
        covers != Cover::No && self.phase == Phase::Listed && !self.covered.covers(range)
    }

    /// Asks `from` again about `range`, which it answered by rank and
    /// covered so: by the names it named, or by its items if `names` is
    /// none. It alone is asked so.
    fn follow(&mut self, from: WorkerId, range: Range<N>, names: Option<Vec<N>>, covers: Cover) {
        let cover = self.covers_by(covers, &range);
        let mut task = Task::new(range, None);
        task.follows = Some(Follow {
            names,
            covers,
            cover,
        });
        self.peers.entry(from).or_default().tasks.push_front(task);
    }

    /// Adds `lacks`, what the other copy of `range` lacks, to what is given
    /// it, if it fits `room` or nothing is given yet; else the other copy is
    /// to ask for it.
    fn offer(
        (lacks, left): (Vec<(N, I)>, Option<N>),
        range: &Range<N>,
        give: &mut Vec<(N, I)>,
        rest: &mut Ranges<N>,
        room: &mut u64,
    ) {
        let weight = weight_of(&lacks);
        if weight > *room && !give.is_empty() {
            rest.insert(range.clone());
        } else {
            *room = room.saturating_sub(weight);
            give.extend(lacks);
            if let Some(left) = left {
                rest.insert(Range::new(Some(left), range.to.clone()));
            }
        }
    }

    /// The next range to ask `of` about, and whether any source could be
    /// asked instead.
    fn next_task(&mut self, of: WorkerId, source: bool) -> Option<(Task<N>, bool)> {
        if let Some(peer) = self.peers.get_mut(&of) {
            while let Some(task) = peer.tasks.pop_front() {
                if task.theirs != Some(self.content.digest(&task.range)) {
                    let cover = task.follows.as_ref().is_some_and(|f| f.cover);
                    return Some((task, cover));
                }
            }
        }
        if !source {
            return None;
        }
        loop {
            let at = self.shared.iter().position(|t| !t.kept_by.contains(&of))?;
            let task = self.shared.remove(at)?;
            let mut missing = self.covered.missing(&task.range);
            if missing.is_empty() {
                continue;
            }
            let next = missing.remove(0);
            let part = |range: Range<N>| Task {
                theirs: task.theirs.filter(|_| range == task.range),
                range,
                kept_by: task.kept_by.clone(),
                follows: None,
            };
            for r in missing.into_iter().rev() {
                self.shared.push_front(part(r));
            }
            return Some((part(next), true));
        }
    }

    /// Asks `of` as much as it can answer in one message.
    fn ask(&mut self, of: WorkerId, source: bool, out: &mut Vec<Output<N, I>>) {
        let (mut asks, mut open) = (Vec::new(), Vec::new());
        let (mut question, mut answer) = (0, 0);
        while asks.len() < self.limits.parts
            && let Some((task, cover)) = self.next_task(of, source)
        {
            let (_, weight) = self.content.size(&task.range);
            let follows = task.follows.as_ref().map(|f| f.names.as_ref());
            let claim = if let Some(Some(names)) = follows {
                let within = names.iter().filter(|n| task.range.contains(n));
                let rank = |n: &N| self.content.get(n).and_then(Item::rank);
                Claim::Named(within.map(|n| (n.clone(), rank(n))).collect())
            } else if let Some(None) = follows {
                let items = self.content.iter(&task.range);
                Claim::Items(items.map(|(n, i)| (n.clone(), i.clone())).collect())
            } else if weight <= self.limits.eager {
                match self.ranks(&task.range) {
                    Some(ranks) => Claim::Ranks(ranks),
                    None => {
                        let items = self.content.iter(&task.range);
                        Claim::Items(items.map(|(n, i)| (n.clone(), i.clone())).collect())
                    }
                }
            } else {
                Claim::Digest(self.content.digest(&task.range))
            };
            let piece = self.limits.piece;
            question += ENTRY + task.range.weight() + Self::claim_weight(&claim);
            // To a copy that holds nothing here comes all there is, and to
            // another one a few items, or the digests of the parts.
            let most = if weight == 0 {
                piece
            } else {
                let part = task.range.weight() + Digest::WEIGHT;
                self.limits.eager.max(self.limits.parts as u64 * part)
            };
            answer += least(&task.range) + task.theirs.map_or(most, |d| d.length.min(most));
            if !asks.is_empty() && (question > piece || answer > piece) {
                if cover && task.follows.is_none() {
                    self.shared.push_front(task);
                } else {
                    self.peers.entry(of).or_default().tasks.push_front(task);
                }
                break;
            }
            asks.push(Ask {
                range: task.range.clone(),
                claim,
                cover,
            });
            open.push((task, cover));
        }
        if !asks.is_empty() {
            self.peers.entry(of).or_default().open = open;
            out.push(Output::Send(of, Message::Question(asks)));
        }
    }

    /// Asks every copy that has no question under way and is to be asked.
    fn ask_all(&mut self, out: &mut Vec<Output<N, I>>) {
        let free = |p: &Peer<N>| !p.resting && p.open.is_empty();
        let mut sources = Vec::new();
        if self.phase == Phase::Listed {
            let up = |w: &WorkerId| self.peers.get(w).is_none_or(|p| !p.resting);
            sources.extend(self.sources.iter().copied().filter(up));
            sources.truncate(self.limits.sources);
        }
        let with_tasks = self.peers.iter().filter(|(_, p)| !p.tasks.is_empty());
        let mut all: Vec<WorkerId> = with_tasks.map(|(w, _)| *w).collect();
        all.extend(
            sources
                .iter()
                .filter(|w| !all.contains(w))
                .copied()
                .collect::<Vec<_>>(),
        );
        for w in all {
            if self.peers.get(&w).is_none_or(free) {
                self.ask(w, sources.contains(&w), out);
            }
        }
        self.peers.retain(|_, p| p.resting || !p.is_idle());
    }

    /// Asks `of` for whatever this copy does not cover, when nobody who
    /// must cover it is left.
    fn ask_remaining(&mut self, of: WorkerId) {
        let missing = self.covered.missing(&Range::all());
        let tasks = missing.into_iter().map(|r| Task::new(r, None));
        self.peers.entry(of).or_default().tasks.extend(tasks);
    }

    /// The link to `w` closed. What any source can answer goes to another.
    fn close(&mut self, w: WorkerId) {
        self.kept.remove(&w);
        if let Some(peer) = self.peers.remove(&w) {
            // A question by name is one for this copy alone: another source
            // is asked about the whole range.
            let waiting = peer.tasks.into_iter().filter_map(|t| {
                let cover = t.follows.as_ref().is_some_and(|f| f.cover);
                cover.then_some((t, true))
            });
            for (mut task, shared) in peer.open.into_iter().chain(waiting).rev() {
                if shared {
                    task.follows = None;
                    self.shared.push_front(task);
                }
            }
        }
        // It keeps no question any more, whoever was asked meanwhile.
        let open = self.peers.values_mut().flat_map(|p| &mut p.open);
        for t in self.shared.iter_mut().chain(open.map(|(t, _)| t)) {
            t.kept_by.remove(&w);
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
                    if unsure.is_empty() {
                        self.cover(range, Cover::Yes, || Cause::Source(from), out);
                        return;
                    }
                    // Each of them is news to the sender, so what does not
                    // fit one message comes after a later comparison.
                    let mut room = self.limits.piece;
                    let mut replies: Vec<Reply<N, I>> = Vec::new();
                    for u in &unsure {
                        for r in self.sure(&u.meet(&range)).iter() {
                            let weight = ENTRY + r.weight();
                            if weight > room && !replies.is_empty() {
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
                    if !replies.is_empty() {
                        out.push(Output::Send(from, Message::Answer(replies)));
                    }
                } else {
                    let claim = Claim::Digest(digest);
                    let replies = self.replies(vec![(range, Some(&claim))], Vec::new());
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
            Message::Give(items, rest) => {
                self.take(items, changed);
                if let Some(rest) = rest {
                    let peer = self.peers.entry(from).or_default();
                    peer.tasks.push_back(Task::new(rest, None));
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
            }
            Input::Left(w) => {
                self.view.remove(&w);
                self.named.remove(&w);
                self.close(w);
                if let Some(at) = self.sources.iter().position(|s| *s == w) {
                    self.gone.push(self.sources.remove(at));
                }
            }
            Input::Closed(w) => {
                self.close(w);
                self.peers.entry(w).or_default().resting = true;
                if matches!(&self.phase, Phase::Remaining(left) if left.contains(&w)) {
                    self.ask_remaining(w);
                }
            }
            Input::Round => {
                for p in self.peers.values_mut() {
                    p.resting = false;
                }
            }
            Input::Compare {
                with,
                range,
                differs,
            } => {
                if self.is_idle() && !self.peers.contains_key(&with) {
                    if differs {
                        let peer = self.peers.entry(with).or_default();
                        peer.tasks.push_back(Task::new(range, None));
                    } else {
                        let digest = self.content.digest(&range);
                        let unsure = self.unsure(with, &range);
                        let compare = Message::Compare(range, digest, unsure);
                        out.push(Output::Send(with, compare));
                    }
                }
            }
            Input::Received(from, message) => self.receive(from, message, &mut changed, out),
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
    }
}
