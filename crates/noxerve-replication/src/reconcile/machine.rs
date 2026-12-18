//! The exchange: the state machine of one worker's copy of a content.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use super::{Content, Digest, Item, Limits, Name, Range, Ranges};

/// What an asker says it holds in a range.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Claim<N, I> {
    /// Items with this digest.
    Digest(Digest),
    /// Exactly these.
    Items(Vec<(N, I)>),
}

/// A question about one range.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ask<N, I> {
    /// The range.
    pub range: Range<N>,
    /// What the asker holds there.
    pub claim: Claim<N, I>,
    /// The asker wants to cover the range, so only a copy that covers it
    /// can answer.
    pub cover: bool,
}

/// What a copy says about a range.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Body<N, I> {
    /// It holds what the asker claimed.
    Equal,
    /// It holds exactly these items.
    Items(Vec<(N, I)>),
    /// These items are all that the asker's claim lacks.
    Lacks(Vec<(N, I)>),
    /// The digests of the parts of the range, in order. Each part starts at
    /// its name and ends at the next one's; the first starts where the
    /// range does, whatever its name.
    Parts(Vec<(Option<N>, Digest)>),
    /// It does not cover the range. It keeps the question, and answers once
    /// it does.
    Later,
}

/// Whether a copy covers a range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cover {
    /// It does not, or not all of it.
    No,
    /// It does, but every member it could have taken some of it from was
    /// gone, or said this itself: it may lack items that the group held.
    /// A copy that takes the range from it may lack them too.
    MayLack,
    /// It does.
    Yes,
}

/// An answer about one range: a fact about the copy that gives it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Reply<N, I> {
    /// The range, or a part of the one asked about.
    pub range: Range<N>,
    /// What the copy says about it.
    pub body: Body<N, I>,
    /// Whether the copy covers the range.
    pub covers: Cover,
}

/// A message between two copies of a content.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Message<N, I> {
    /// Asks whether the receiver holds in this range what has this digest.
    /// It says nothing if it does, so this is all that two equal copies
    /// send.
    Compare(Range<N>, Digest),
    /// Questions. An asker has one under way with each copy.
    Question(Vec<Ask<N, I>>),
    /// Answers.
    Answer(Vec<Reply<N, I>>),
    /// Items the receiver lacks, and a range in which the sender holds more
    /// of them than it sent: the receiver asks for those itself.
    Give(Vec<(N, I)>, Option<Range<N>>),
}

/// The weight of one range's frame within a message, beside its names.
const ENTRY: u64 = 4;

/// The least that an answer about `range` takes: its digest.
fn least<N: Name>(range: &Range<N>) -> u64 {
    2 * (ENTRY + range.weight()) + Digest::WEIGHT
}

fn weight_of<N: Name, I: Item<N>>(items: &[(N, I)]) -> u64 {
    items.iter().map(|(n, i)| i.weight(n)).sum()
}

impl<N: Name, I: Item<N>> Body<N, I> {
    fn weight(&self) -> u64 {
        match self {
            Body::Equal | Body::Later => 0,
            Body::Items(items) | Body::Lacks(items) => weight_of(items),
            Body::Parts(parts) => parts
                .iter()
                .map(|(from, _)| from.as_ref().map_or(1, Name::weight) + Digest::WEIGHT)
                .sum(),
        }
    }
}

impl<N: Name, I: Item<N>> Message<N, I> {
    /// About the bytes it takes in a frame.
    pub fn weight(&self) -> u64 {
        match self {
            Message::Compare(range, _) => ENTRY + range.weight() + Digest::WEIGHT,
            Message::Question(asks) => asks
                .iter()
                .map(|a| {
                    let claim = match &a.claim {
                        Claim::Digest(_) => Digest::WEIGHT,
                        Claim::Items(items) => weight_of(items),
                    };
                    ENTRY + a.range.weight() + claim
                })
                .sum(),
            Message::Answer(replies) => replies
                .iter()
                .map(|r| ENTRY + r.range.weight() + r.body.weight())
                .sum(),
            Message::Give(items, rest) => {
                ENTRY + weight_of(items) + rest.as_ref().map_or(1, Range::weight)
            }
        }
    }
}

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
    /// was admitted, in the order in which it ranks them. Given once, to a
    /// copy that does not start whole.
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
    /// exchange with it is under way.
    Compare {
        /// The other worker.
        with: WorkerId,
        /// The range.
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
    /// The program must hear of it. Given once, at the first of them, and
    /// before any wait for them ends.
    MayLack(Cause),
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
}

impl<N> Task<N> {
    fn new(range: Range<N>, theirs: Option<Digest>) -> Self {
        Self {
            range,
            theirs,
            kept_by: BTreeSet::new(),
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
    /// Its program heard of them.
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

/// A range to answer about, with the asker's claim if it is known.
type Asked<'a, N, I> = (Range<N>, Option<&'a Claim<N, I>>);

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

    // ----- answering -------------------------------------------------------

    /// What it holds in `range` that `theirs` lacks: all of it, or what
    /// fits in `room`, at least one item, and the first name left out.
    fn lacks(&self, range: &Range<N>, theirs: &[(N, I)], room: u64) -> (Vec<(N, I)>, Option<N>) {
        let theirs: BTreeMap<&N, &I> = theirs.iter().map(|(n, i)| (n, i)).collect();
        let mut lacks = Vec::new();
        let mut weight = 0;
        for (name, item) in self.content.iter(range) {
            if theirs.get(name).is_some_and(|t| !(*t).clone().join(item)) {
                continue;
            }
            weight += item.weight(name);
            if weight > room && !lacks.is_empty() {
                return (lacks, Some(name.clone()));
            }
            lacks.push((name.clone(), item.clone()));
        }
        (lacks, None)
    }

    /// The answer about `range` to an asker that claims `claim`, in `room`
    /// bytes. The first of an answer takes what it needs for one item, so
    /// that every question is answered in some part.
    fn body(
        &self,
        range: &Range<N>,
        claim: Option<&Claim<N, I>>,
        room: u64,
        first: bool,
    ) -> Body<N, I> {
        let digest = self.content.digest(range);
        let (held, weight) = self.content.size(range);
        match claim {
            Some(Claim::Digest(theirs)) if *theirs == digest => return Body::Equal,
            Some(Claim::Items(theirs)) => {
                let (lacks, left) = self.lacks(range, theirs, room);
                if left.is_none() && (first || weight_of(&lacks) <= room) {
                    return Body::Lacks(lacks);
                }
            }
            _ if (held <= 1 || weight <= self.limits.eager) && (first || weight <= room) => {
                let items = self.content.iter(range);
                return Body::Items(items.map(|(n, i)| (n.clone(), i.clone())).collect());
            }
            _ => {}
        }
        let mut parts = self.limits.parts;
        loop {
            let cut = self.content.cut(range, parts);
            let cut = Body::Parts(cut.into_iter().map(|(r, d)| (r.from, d)).collect());
            if cut.weight() <= room || (first && parts == 2) {
                return cut;
            }
            if parts == 2 {
                // Asked again, this range comes first.
                return Body::Parts(vec![(range.from.clone(), digest)]);
            }
            parts = (parts / 2).max(2);
        }
    }

    /// The answers about `asked`, which fit one message.
    fn replies(&self, asked: Vec<Asked<'_, N, I>>, later: Vec<Range<N>>) -> Vec<Reply<N, I>> {
        // Each answer has room for at least a digest.
        let frame = |r: &Range<N>| ENTRY + r.weight();
        let mut reserved: u64 =
            asked.iter().map(|(r, _)| least(r)).sum::<u64>() + later.iter().map(frame).sum::<u64>();
        let mut used = 0;
        let mut replies = Vec::with_capacity(asked.len() + later.len());
        for (range, claim) in asked {
            reserved -= least(&range);
            let taken = used + reserved + frame(&range);
            let room = self.limits.piece.saturating_sub(taken);
            let body = self.body(&range, claim, room, replies.is_empty());
            used += frame(&range) + body.weight();
            replies.push(Reply {
                covers: self.covers(&range),
                range,
                body,
            });
        }
        replies.extend(later.into_iter().map(|range| Reply {
            range,
            body: Body::Later,
            covers: Cover::No,
        }));
        replies
    }

    fn answer(&mut self, from: WorkerId, asks: &[Ask<N, I>]) -> Vec<Reply<N, I>> {
        let mut asked = Vec::new();
        let mut later = Vec::new();
        for a in asks.iter().filter(|a| !a.range.is_empty()) {
            if !a.cover || self.covered.covers(&a.range) {
                asked.push((a.range.clone(), Some(&a.claim)));
                continue;
            }
            // What the asker claimed of the whole range says nothing of a
            // part of it, unless it named its items.
            let claim = Some(&a.claim).filter(|c| matches!(c, Claim::Items(_)));
            let within = self.covered.within(&a.range);
            asked.extend(within.into_iter().map(|r| (r, claim)));
            later.extend(self.covered.missing(&a.range));
        }
        if !later.is_empty() {
            let kept = self.kept.entry(from).or_default();
            for r in &later {
                kept.insert(r.clone());
            }
            if kept.len() > self.limits.kept
                && let Some(span) = kept.span()
            {
                kept.insert(span);
            }
        }
        self.replies(asked, later)
    }

    /// Answers the questions it kept, as far as it covers them now.
    fn answer_kept(&mut self, out: &mut Vec<Output<N, I>>) {
        for (to, mut kept) in std::mem::take(&mut self.kept) {
            let ready: Vec<_> = kept.iter().flat_map(|r| self.covered.within(r)).collect();
            if !ready.is_empty() {
                for r in &ready {
                    kept.remove(r);
                }
                let asked = ready.into_iter().map(|r| (r, None)).collect();
                let replies = self.replies(asked, Vec::new());
                out.push(Output::Send(to, Message::Answer(replies)));
            }
            if !kept.is_empty() {
                self.kept.insert(to, kept);
            }
        }
    }

    // ----- asking ----------------------------------------------------------

    /// Takes `range` from the question that `from` has not answered yet. If
    /// it keeps it for later, other sources are asked meanwhile.
    fn answered(&mut self, from: WorkerId, range: &Range<N>, later: bool) {
        let Some(peer) = self.peers.get_mut(&from) else {
            return;
        };
        for (task, shared) in std::mem::take(&mut peer.open) {
            let met = task.range.meet(range);
            if met.is_empty() {
                peer.open.push((task, shared));
                continue;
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
                self.shared.push_back(kept);
            }
        }
    }

    /// The parts of `range` that an answer named, if they are in order.
    fn parts_of(range: &Range<N>, parts: Vec<(Option<N>, Digest)>) -> Option<Vec<Task<N>>> {
        let mut tasks: Vec<Task<N>> = Vec::with_capacity(parts.len());
        for (at, (from, digest)) in parts.into_iter().enumerate() {
            let from = if at == 0 { range.from.clone() } else { from };
            if let Some(last) = tasks.last_mut() {
                last.range.to = Some(from.clone()?);
            }
            let part = Range::new(from, range.to.clone());
            tasks.push(Task::new(part, Some(digest)));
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
            self.answered(from, &range, body == Body::Later);
            match body {
                Body::Later => continue,
                Body::Equal => {}
                Body::Lacks(items) => self.take(items, changed),
                Body::Items(theirs) => {
                    self.take(theirs.clone(), changed);
                    let (lacks, left) = self.lacks(&range, &theirs, room);
                    let weight = weight_of(&lacks);
                    if weight > room && !give.is_empty() {
                        rest.insert(range.clone());
                    } else {
                        room = room.saturating_sub(weight);
                        give.extend(lacks);
                        if let Some(left) = left {
                            rest.insert(Range::new(Some(left), range.to.clone()));
                        }
                    }
                }
                Body::Parts(parts) => {
                    let Some(parts) = Self::parts_of(&range, parts) else {
                        continue;
                    };
                    // The first of them is asked first: what is left to ask
                    // stays small.
                    for part in parts.into_iter().rev() {
                        if part.theirs == Some(self.content.digest(&part.range)) {
                            self.cover(part.range, covers, cause, out);
                        } else if covers != Cover::No
                            && self.phase == Phase::Listed
                            && !self.covered.covers(&part.range)
                        {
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

    /// The next range to ask `of` about, and whether any source could be
    /// asked instead.
    fn next_task(&mut self, of: WorkerId, source: bool) -> Option<(Task<N>, bool)> {
        if let Some(peer) = self.peers.get_mut(&of) {
            while let Some(task) = peer.tasks.pop_front() {
                if task.theirs != Some(self.content.digest(&task.range)) {
                    return Some((task, false));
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
            let claim = if weight <= self.limits.eager {
                let items = self.content.iter(&task.range);
                Claim::Items(items.map(|(n, i)| (n.clone(), i.clone())).collect())
            } else {
                Claim::Digest(self.content.digest(&task.range))
            };
            let piece = self.limits.piece;
            question +=
                ENTRY + task.range.weight() + weight.min(self.limits.eager).max(Digest::WEIGHT);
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
                if cover {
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
            for (task, shared) in peer.open.into_iter().rev() {
                if shared {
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
            Message::Compare(range, digest) => {
                if self.content.digest(&range) != digest {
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
            Input::Need(id, _) if self.stopped || self.degraded => {
                out.push(Output::Unavailable(id));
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
                if !self.peers.contains_key(&with) {
                    if differs {
                        let peer = self.peers.entry(with).or_default();
                        peer.tasks.push_back(Task::new(range, None));
                    } else {
                        let digest = self.content.digest(&range);
                        out.push(Output::Send(with, Message::Compare(range, digest)));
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
