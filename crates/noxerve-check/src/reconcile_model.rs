//! A Stateright model of reconciliation over the real [`Reconciler`].
//!
//! # What is modelled
//!
//! - **Workers.** Some start whole, each with items of its own choice; some
//!   join, and take the content from the members listed for them. Those
//!   that join may hold items from deltas before they cover anything. There
//!   are three names, and a fourth that only deltas bring.
//! - **Network.** A link delivers in order, and which link delivers next is
//!   free, so every interleaving is explored. A link can close: what was
//!   on it is lost, and each side hears of it at some later step. A worker
//!   can crash, which every other one hears at some later step. In some
//!   runs it was cut off instead, and returns with its copy.
//! - **The program** of a joining worker may write a name. It waits until
//!   the name is covered, then writes a version above the one it finds.
//! - **Comparisons.** Once a worker has nothing under way, it compares with
//!   another, until each pair did since either last changed, or their link
//!   closed.
//! - **Bound.** Closed links and crashes count against one budget, writes
//!   against another. Limits are so small that three items need cuts.
//!
//! # Properties
//!
//! - always: a worker that covers a name holds what the group held there as
//!   it joined, unless it said that it may lack it;
//! - always: it says so only once all its listed members are gone;
//! - always: what its program writes is newer than what the group held;
//! - in every state where nothing more can happen: every joining worker is
//!   whole, no program waits, all copies hold the same, with nothing dead
//!   alive again, and none is in doubt of a name that another one is sure
//!   of;
//! - sometimes: a source keeps a question for later, a copy says that it
//!   may lack items and that it lacks nothing any more, and a program
//!   writes (the model is not vacuous).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;
use noxerve_replication::reconcile::{
    Body, Cause, Claim, Cover, Digest, Input, Item, Limits, Message, Output, Range, Reconciler,
    Reply,
};
use stateright::{Model, Property};

/// A bug planted in the model's adapters, to show that the model finds it.
/// The protocol's code is never changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReconcileMutant {
    /// No planted bug.
    #[default]
    None,
    /// An answer leaves out the item of the name its range starts at.
    BoundaryLeftOut,
    /// A source that does not cover a range answers as if it did.
    FalseCover,
    /// A copy that may lack items does not tell those that take them from it.
    DoubtUnsaid,
    /// A comparison names the first range in doubt alone, every time.
    FirstDoubtOnly,
    /// A member that returned says that it may lack items too.
    ReturnDoubted,
    /// A worker takes what it asked of a source as covered when that source
    /// is gone.
    CoverOfTheGone,
    /// A joining worker waits for members that were not listed for it.
    WaitForAny,
    /// The program writes before the name is covered.
    WriteFirst,
    /// Digests leave the version out.
    BlindDigest,
    /// Messages leave dead items out.
    DeadLeftOut,
    /// A question that follows an answer by rank names none of the names
    /// under which the asker holds less: the answer covers the range all
    /// the same. Not a bug any more: the answer's check differs from what
    /// the asker holds of the names it meant, and it asks again.
    NamesLeftOut,
    /// An answer by rank leaves out an item that the asker lacks, and its
    /// check leaves the item out as well, so that the check can't see it.
    LacksUnchecked,
}

/// What a name holds: the larger version wins, and of one version the dead
/// one. Digests leave dead items out, as each copy forgets them by itself.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Record {
    /// A counter, or an incarnation.
    pub version: u64,
    /// Removed for good.
    pub dead: bool,
    /// Planted: see [`ReconcileMutant::BlindDigest`].
    blind: bool,
}

/// What a record weighs. One fits the model's limits for items sent
/// outright, and three do not fit one message.
const WEIGHT: u64 = 60;

impl Item<u64> for Record {
    fn join(&mut self, other: &Self) -> bool {
        let newer = other > self;
        if newer {
            *self = other.clone();
        }
        newer
    }

    fn hash128(&self, name: &u64) -> u128 {
        let version = if self.blind { 0 } else { self.version };
        let h = blake3::hash(format!("{name} {version}").as_bytes());
        u128::from_be_bytes(h.as_bytes()[..16].try_into().expect("16 bytes"))
    }

    fn weight(&self, _: &u64) -> u64 {
        WEIGHT
    }

    fn counts(&self) -> bool {
        !self.dead
    }

    const RANKED: bool = true;

    fn rank(&self) -> Option<u128> {
        let tail = u128::from(self.dead) << 1 | u128::from(self.blind);
        Some(u128::from(self.version) << 64 | tail)
    }
}

/// A live record.
pub fn alive(version: u64) -> Record {
    Record {
        version,
        dead: false,
        blind: false,
    }
}

/// A dead record.
pub fn dead(version: u64) -> Record {
    Record {
        dead: true,
        ..alive(version)
    }
}

type Copy = Reconciler<u64, Record>;

/// What waits on a link.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Frame {
    Message(Message<u64, Record>),
    /// The link closed here; what follows came on the next one.
    Closed,
    /// The sender crashed.
    Left,
}

/// A worker of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Node {
    copy: Copy,
    /// It joined, and did not start whole.
    joined: bool,
    /// It said that it may lack something, and not yet that it does not.
    may_lack: bool,
    /// The workers to which a link closed, and has not opened again.
    closed: BTreeSet<WorkerId>,
    /// The name its program waits to write.
    writes: Option<u64>,
    /// It was cut off, and returned.
    returned: bool,
}

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    nodes: BTreeMap<WorkerId, Node>,
    links: BTreeMap<(WorkerId, WorkerId), VecDeque<Frame>>,
    /// Workers that are cut off, and will return.
    away: BTreeMap<WorkerId, Node>,
    /// Pairs that compared since either last changed, or their link closed.
    compared: Vec<(WorkerId, WorkerId)>,
    faults: u8,
    writes: u8,
    /// What happened so far.
    kept_for_later: bool,
    doubt_ended: bool,
    said_too_early: bool,
    wrote: bool,
    wrote_below: bool,
}

/// An action of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// The first frame of the link from one worker to another arrives.
    Deliver(WorkerId, WorkerId),
    /// The link between two workers closes.
    Close(WorkerId, WorkerId),
    /// A worker crashes.
    Crash(WorkerId),
    /// A worker that was cut off returns with its copy.
    Return(WorkerId),
    /// A link that closed opens again: to the second worker, at the first.
    Open(WorkerId, WorkerId),
    /// The program of a joining worker is to write a name.
    Write(WorkerId, u64),
    /// A worker compares its copy with another's.
    Compare(WorkerId, WorkerId),
}

/// A worker that is sure of a part of the names alone.
#[derive(Clone, Debug)]
pub struct Partly {
    /// The worker.
    pub id: WorkerId,
    /// The ranges it is sure of. It may lack items of all others.
    pub sure: Vec<Range<u64>>,
    /// What it holds.
    pub items: Vec<(u64, Record)>,
}

/// The model's bounds.
#[derive(Clone, Debug)]
pub struct ReconcileModel {
    /// The workers that start whole, with what they hold.
    pub whole: Vec<(WorkerId, Vec<(u64, Record)>)>,
    /// The workers that join, with the members listed for each, best first.
    pub joining: Vec<(WorkerId, Vec<WorkerId>)>,
    /// What each worker that joins holds from deltas before it covers
    /// anything.
    pub early: Vec<(u64, Record)>,
    /// Workers that joined before, and whose sources were gone by then.
    pub partly: Vec<Partly>,
    /// Links that close, and whole workers that crash.
    pub faults: u8,
    /// A whole worker does not crash, but is cut off and returns.
    pub returns: bool,
    /// Names that programs of joining workers write.
    pub writes: u8,
    /// Whether the copies compare, and whether they know that they differ.
    pub compare: Option<bool>,
    /// The planted bug.
    pub mutant: ReconcileMutant,
}

fn limits() -> Limits {
    Limits {
        parts: 2,
        eager: WEIGHT,
        piece: 170,
        sources: 2,
        kept: 2,
    }
}

impl ReconcileModel {
    /// The least that every copy that started whole holds of a name.
    fn old(&self, name: u64) -> Option<&Record> {
        let mut least = None;
        for (_, items) in &self.whole {
            let (_, held) = items.iter().find(|(n, _)| *n == name)?;
            least = Some(least.map_or(held, |l: &Record| l.min(held)));
        }
        least
    }

    fn record(&self, r: &Record) -> Record {
        Record {
            blind: self.mutant == ReconcileMutant::BlindDigest,
            ..r.clone()
        }
    }

    /// What the planted bug makes of a message of `node`.
    fn mutate(&self, node: &Node, message: Message<u64, Record>) -> Message<u64, Record> {
        let doubted = self.mutant == ReconcileMutant::ReturnDoubted && node.returned;
        let keep = |items: &mut Vec<(u64, Record)>| {
            if self.mutant == ReconcileMutant::DeadLeftOut {
                items.retain(|(_, r)| !r.dead);
            }
        };
        match message {
            Message::Question(mut asks) => {
                for a in &mut asks {
                    if let Claim::Items(items) = &mut a.claim {
                        keep(items);
                    }
                    if let Claim::Named(names) = &mut a.claim
                        && self.mutant == ReconcileMutant::NamesLeftOut
                    {
                        names.clear();
                    }
                }
                Message::Question(asks)
            }
            Message::Give(mut items, rest, checks) => {
                keep(&mut items);
                Message::Give(items, rest, checks)
            }
            Message::Answer(mut replies) => {
                for r in &mut replies {
                    if self.mutant == ReconcileMutant::FalseCover && r.body == Body::Later {
                        let held = node.copy.content().iter(&r.range);
                        r.body = Body::Lacks(held.map(|(n, i)| (*n, i.clone())).collect());
                        r.covers = Cover::Yes;
                    }
                    if self.mutant == ReconcileMutant::DoubtUnsaid && r.covers == Cover::MayLack {
                        r.covers = Cover::Yes;
                    }
                    if doubted && r.covers == Cover::Yes {
                        r.covers = Cover::MayLack;
                    }
                    if let Body::Ranks(ranks) = &mut r.body {
                        // The rank of a dead record has bit 1 set.
                        if self.mutant == ReconcileMutant::DeadLeftOut {
                            ranks.retain(|(_, rank)| rank & 2 == 0);
                        }
                        if self.mutant == ReconcileMutant::BoundaryLeftOut {
                            ranks.retain(|(n, _)| Some(*n) != r.range.from);
                        }
                    }
                    if self.mutant == ReconcileMutant::LacksUnchecked
                        && let Body::Ranked(lacks, _, check) = &mut r.body
                        && let Some((name, item)) = lacks.pop()
                    {
                        *check = check.minus(Digest::of(&name, &item));
                    }
                    if let Body::Items(items) | Body::Lacks(items) | Body::Ranked(items, ..) =
                        &mut r.body
                    {
                        keep(items);
                        if self.mutant == ReconcileMutant::BoundaryLeftOut {
                            items.retain(|(n, _)| Some(*n) != r.range.from);
                        }
                    }
                }
                Message::Answer(replies)
            }
            Message::Compare(range, digest, _) if doubted => {
                Message::Compare(range, digest, vec![Range::all()])
            }
            Message::Compare(range, digest, mut unsure)
                if self.mutant == ReconcileMutant::FirstDoubtOnly =>
            {
                unsure.truncate(1);
                Message::Compare(range, digest, unsure)
            }
            m => m,
        }
    }

    fn step(&self, w: &mut World, id: WorkerId, input: Input<u64, Record>) {
        let mut out = Vec::new();
        let Some(node) = w.nodes.get_mut(&id) else {
            return;
        };
        let doubtful = node.copy.doubtful().clone();
        node.copy.step(input, &mut out);
        if doubtful != *node.copy.doubtful() {
            w.compared.retain(|(a, b)| *a != id && *b != id);
        }
        for o in out {
            match o {
                Output::Send(to, message) => {
                    let message = self.mutate(&w.nodes[&id], message);
                    if let Message::Answer(replies) = &message {
                        w.kept_for_later |= replies.iter().any(|r| r.body == Body::Later);
                    }
                    // What is sent before the sender hears that the link
                    // closed, or that the receiver crashed, is lost.
                    let back = w.links.get(&(to, id));
                    let closed = back.is_some_and(|q| q.contains(&Frame::Closed));
                    if w.nodes.contains_key(&to) && !closed {
                        let link = w.links.entry((id, to)).or_default();
                        link.push_back(Frame::Message(message));
                    }
                }
                Output::Changed(_) => w.compared.retain(|(a, b)| *a != id && *b != id),
                Output::MayLack(cause) => {
                    w.nodes.get_mut(&id).expect("it stepped").may_lack = true;
                    if let Cause::Gone(_) = cause {
                        let listed = self.joining.iter().find(|(j, _)| *j == id);
                        let (_, listed) = listed.expect("only a joining worker says so");
                        // One that returned was gone for a while.
                        let left = |l| w.nodes.get(l).is_some_and(|n| !n.returned);
                        w.said_too_early |= listed.iter().any(left);
                    }
                }
                Output::LacksNothing => {
                    w.nodes.get_mut(&id).expect("it stepped").may_lack = false;
                    w.doubt_ended = true;
                }
                Output::Covered(name) => self.write(w, id, name),
                // Every copy here follows the protocol.
                Output::Broken(from) => panic!("{id} takes an answer of {from} for a bad one"),
                Output::Unavailable(_) | Output::Whole | Output::Compared { .. } => {}
            }
        }
    }

    /// The program of `id` writes `name`, over what it finds.
    fn write(&self, w: &mut World, id: WorkerId, name: u64) {
        let node = w.nodes.get_mut(&id).expect("a program of a worker");
        node.writes = None;
        let found = node.copy.content().get(&name).map_or(0, |r| r.version);
        let version = found + 1;
        w.wrote = true;
        let old = self.old(name).map_or(0, |r| r.version);
        w.wrote_below |= !node.may_lack && version <= old;
        let record = self.record(&alive(version));
        self.step(w, id, Input::Join(name, record));
    }

    fn deliver(&self, w: &mut World, from: WorkerId, to: WorkerId) {
        let link = w.links.get_mut(&(from, to)).expect("a link with a frame");
        let frame = link.pop_front().expect("a frame");
        if link.is_empty() {
            w.links.remove(&(from, to));
        }
        if self.mutant == ReconcileMutant::CoverOfTheGone
            && !matches!(frame, Frame::Message(_))
            && w.nodes[&to].joined
        {
            let all = Reply {
                range: Range::all(),
                body: Body::Equal,
                covers: Cover::Yes,
            };
            let answer = Message::Answer(vec![all]);
            self.step(w, to, Input::Received(from, answer));
        }
        match frame {
            Frame::Message(m) => self.step(w, to, Input::Received(from, m)),
            Frame::Closed => {
                w.nodes
                    .get_mut(&to)
                    .expect("the receiver")
                    .closed
                    .insert(from);
                // It may have cut off a comparison of the two.
                let both = [(from, to), (to, from)];
                w.compared.retain(|pair| !both.contains(pair));
                self.step(w, to, Input::Closed(from));
            }
            Frame::Left => self.step(w, to, Input::Left(from)),
        }
    }

    fn pairs(w: &World) -> Vec<(WorkerId, WorkerId)> {
        let ids: Vec<WorkerId> = w.nodes.keys().copied().collect();
        ids.iter()
            .flat_map(|&a| ids.iter().map(move |&b| (a, b)))
            .filter(|(a, b)| a != b)
            .collect()
    }

    /// Whether nothing more can happen but faults and writes.
    fn is_over(&self, w: &World) -> bool {
        let mut actions = Vec::new();
        self.actions(w, &mut actions);
        actions
            .iter()
            .all(|a| matches!(a, Action::Close(..) | Action::Crash(_) | Action::Write(..)))
    }
}

impl Model for ReconcileModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let mut w = World {
            nodes: BTreeMap::new(),
            links: BTreeMap::new(),
            away: BTreeMap::new(),
            compared: Vec::new(),
            faults: self.faults,
            writes: self.writes,
            kept_for_later: false,
            doubt_ended: false,
            said_too_early: false,
            wrote: false,
            wrote_below: false,
        };
        let node = |copy, joined| Node {
            copy,
            joined,
            may_lack: false,
            closed: BTreeSet::new(),
            writes: None,
            returned: false,
        };
        for (id, items) in &self.whole {
            w.nodes.insert(*id, node(Copy::founded(limits()), false));
            for (name, r) in items {
                let record = self.record(r);
                self.step(&mut w, *id, Input::Join(*name, record));
            }
        }
        for Partly { id, sure, items } in &self.partly {
            let mut copy = Copy::joining(limits());
            let replies = sure.iter().map(|range| Reply {
                range: range.clone(),
                body: Body::Equal,
                covers: Cover::Yes,
            });
            let mut before = vec![Input::CatchUp(vec![0])];
            before.push(Input::Received(0, Message::Answer(replies.collect())));
            before.extend(items.iter().map(|(n, r)| Input::Join(*n, self.record(r))));
            before.push(Input::Left(0));
            for input in before {
                copy.step(input, &mut Vec::new());
            }
            let may_lack = !copy.doubtful().is_empty();
            let node = Node {
                may_lack,
                ..node(copy, false)
            };
            w.nodes.insert(*id, node);
        }
        for (id, _) in &self.joining {
            let mut copy = Copy::joining(limits());
            for (n, r) in &self.early {
                copy.step(Input::Join(*n, self.record(r)), &mut Vec::new());
            }
            w.nodes.insert(*id, node(copy, true));
        }
        for (a, b) in Self::pairs(&w) {
            self.step(&mut w, a, Input::Entered(b));
        }
        for (id, listed) in &self.joining {
            let mut listed = listed.clone();
            if self.mutant == ReconcileMutant::WaitForAny {
                for (other, _) in &self.joining {
                    if other != id && !listed.contains(other) {
                        listed.push(*other);
                    }
                }
            }
            self.step(&mut w, *id, Input::CatchUp(listed));
        }
        vec![w]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        actions.extend(w.links.keys().map(|&(a, b)| Action::Deliver(a, b)));
        for (&id, n) in &w.nodes {
            actions.extend(n.closed.iter().map(|&other| Action::Open(id, other)));
            if n.joined && w.writes > 0 && n.writes.is_none() {
                actions.extend([1, 2, 3].map(|name| Action::Write(id, name)));
            }
        }
        for &id in w.away.keys() {
            // Once all heard that it was gone.
            if !w.links.keys().any(|(from, _)| *from == id) {
                actions.push(Action::Return(id));
            }
        }
        if w.faults > 0 {
            for (a, b) in Self::pairs(w).into_iter().filter(|(a, b)| a < b) {
                // Two whole copies that never compare have no link to lose.
                if self.compare.is_some() || w.nodes[&a].joined || w.nodes[&b].joined {
                    actions.push(Action::Close(a, b));
                }
            }
            if !self.joining.is_empty() {
                let whole = w.nodes.iter().filter(|(_, n)| !n.joined);
                actions.extend(whole.map(|(id, _)| Action::Crash(*id)));
            }
        }
        if self.compare.is_some() {
            for (a, b) in Self::pairs(w) {
                let free = w.nodes[&a].copy.is_idle() && w.nodes[&a].closed.is_empty();
                let quiet = !w.links.contains_key(&(a, b)) && !w.links.contains_key(&(b, a));
                if free && quiet && !w.compared.contains(&(a, b)) {
                    actions.push(Action::Compare(a, b));
                }
            }
        }
    }

    fn next_state(&self, last: &World, action: Action) -> Option<World> {
        let mut w = last.clone();
        match action {
            Action::Deliver(from, to) => self.deliver(&mut w, from, to),
            Action::Close(a, b) => {
                w.faults -= 1;
                w.links.insert((a, b), VecDeque::from([Frame::Closed]));
                w.links.insert((b, a), VecDeque::from([Frame::Closed]));
            }
            Action::Crash(id) => {
                w.faults -= 1;
                let lost = w.nodes.remove(&id)?;
                w.compared.retain(|(a, b)| *a != id && *b != id);
                w.links.retain(|(a, b), _| *a != id && *b != id);
                // No link to it opens again; its return is a new one.
                for node in w.nodes.values_mut() {
                    node.closed.remove(&id);
                }
                for other in w.nodes.keys() {
                    w.links.insert((id, *other), VecDeque::from([Frame::Left]));
                }
                if self.returns {
                    w.away.insert(id, lost);
                }
            }
            Action::Return(id) => {
                let mut node = w.away.remove(&id)?;
                node.returned = true;
                let others: Vec<WorkerId> = w.nodes.keys().copied().collect();
                w.nodes.insert(id, node);
                for other in others {
                    self.step(&mut w, id, Input::Left(other));
                    self.step(&mut w, id, Input::Entered(other));
                    self.step(&mut w, other, Input::Entered(id));
                }
            }
            Action::Open(id, other) => {
                w.nodes.get_mut(&id)?.closed.remove(&other);
                self.step(&mut w, id, Input::Opened(other));
            }
            Action::Write(id, name) => {
                w.writes -= 1;
                if self.mutant == ReconcileMutant::WriteFirst {
                    self.write(&mut w, id, name);
                } else {
                    w.nodes.get_mut(&id)?.writes = Some(name);
                    self.step(&mut w, id, Input::Need(name, Range::one(name)));
                }
            }
            Action::Compare(a, b) => {
                w.compared.push((a, b));
                w.compared.sort_unstable();
                let compare = Input::Compare {
                    with: b,
                    range: Range::all(),
                    differs: self.compare == Some(true),
                };
                self.step(&mut w, a, compare);
            }
        }
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always("a covered name lacks nothing old", |m, w: &World| {
                let holds_old = |n: &Node, name: u64| {
                    let covers = n.copy.covered().covers(&Range::one(name));
                    let held = n.copy.content().get(&name);
                    !covers
                        || m.old(name).is_none_or(|old| {
                            held.is_some_and(|h| (h.version, h.dead) >= (old.version, old.dead))
                        })
                };
                let sure = w.nodes.values().filter(|n| !n.may_lack);
                sure.into_iter()
                    .all(|n| [1, 2, 3].into_iter().all(|name| holds_old(n, name)))
            }),
            Property::always("nobody says too early what it may lack", |_, w: &World| {
                !w.said_too_early
            }),
            Property::always(
                "a write is newer than what the group held",
                |_, w: &World| !w.wrote_below,
            ),
            Property::always("every joining worker ends whole", |m, w: &World| {
                w.nodes.values().all(|n| n.copy.is_whole()) || !m.is_over(w)
            }),
            Property::always("no program waits for ever", |m, w: &World| {
                w.nodes.values().all(|n| n.writes.is_none()) || !m.is_over(w)
            }),
            Property::always("all copies end with the same", |m, w: &World| {
                m.compare.is_none() || w.agrees() || !m.is_over(w)
            }),
            Property::always("no doubt outlasts a copy without it", |m, w: &World| {
                let mut nodes = w.nodes.values();
                let Some(first) = nodes.next().filter(|_| m.compare.is_some()) else {
                    return true;
                };
                let told = |n: &Node| n.may_lack != n.copy.doubtful().is_empty();
                let same = |n: &Node| n.copy.doubtful() == first.copy.doubtful() && told(n);
                (told(first) && nodes.all(same)) || !m.is_over(w)
            }),
            Property::sometimes("a doubt ends", |_, w: &World| w.doubt_ended),
            Property::sometimes("a source keeps a question", |_, w: &World| w.kept_for_later),
            Property::sometimes("a copy says what it may lack", |_, w: &World| {
                w.nodes.values().any(|n| n.may_lack)
            }),
            Property::sometimes("a program writes", |_, w: &World| w.wrote),
        ]
    }
}

impl World {
    /// Whether all copies hold the same, but for dead items that some may
    /// have forgotten.
    fn agrees(&self) -> bool {
        let copies: Vec<_> = self.nodes.values().map(|n| n.copy.content()).collect();
        let mut all: BTreeMap<u64, &Record> = BTreeMap::new();
        for (name, r) in copies.iter().flat_map(|c| c.iter(&Range::all())) {
            let most = all.entry(*name).or_insert(r);
            *most = r.max(*most);
        }
        copies.iter().all(|c| {
            all.iter().all(|(name, most)| match c.get(name) {
                Some(r) => r == *most,
                None => most.dead,
            })
        })
    }

    /// The state in a few lines, for a counterexample.
    pub fn describe(&self) -> String {
        let nodes = self.nodes.iter().map(|(id, n)| {
            let items: Vec<String> = n
                .copy
                .content()
                .iter(&Range::all())
                .map(|(name, r)| format!("{name}:{}{}", r.version, if r.dead { "x" } else { "" }))
                .collect();
            let covered = if n.copy.is_whole() {
                format!("whole, in doubt of {:?}", n.copy.doubtful())
            } else {
                format!("{:?}", n.copy.covered())
            };
            format!("  {id} holds {items:?}, {covered}\n")
        });
        let links = self.links.iter().map(|(l, q)| format!("  {l:?} {q:?}\n"));
        nodes.chain(links).collect()
    }
}
