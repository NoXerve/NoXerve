//! The exchange of a catch-up: the question of a worker that started
//! without state, about all its objects at once, and the answers
//! ([`crate::machines::pins`] says what they are for).
//!
//! An answer holds [`PART`] bytes of pins at most, about, so that a worker
//! with any number of keys can answer. A question names the objects by a
//! digest, and an answer the workers: the names themselves go out only when
//! they are asked for.
//!
//! Workers that run other versions of the package may declare other
//! objects. One that does asks for the names. One that does not declare an
//! object serves no request for it, and still answers for it, with the pins
//! that an earlier start, which declared the object, left in its data
//! directory. If it cannot read them, it answers that its answer is not
//! complete, naming nothing: an answer that leaves a pin out would be
//! wrong.

use std::ops::Bound;

use noxerve_replication::sets::digest_names;
use noxerve_replication::tree::{Part as TreePart, Prefix, Tree};

use super::*;
use crate::hold::desk::Stored;
use crate::machines::pins::{
    Asked, Digest, Digests, List, Loss, PinnedSet, Place, Ranges, leaves_out,
};
use crate::wire::{
    KeyPin, Knows, NodeWorkers, ObjectPins, PinPlace, RangePart, RangesAsked, RangesNamed,
    WorkersRange,
};

/// How many bytes of pins an answer holds, about: a quarter of what a frame
/// does.
const PART: usize = 256 * 1024;

/// A part of a list of pins.
#[derive(Debug, Default)]
struct Part {
    pins: Vec<ObjectPins>,
    /// About what they take in a frame.
    bytes: usize,
    /// There are more, which this part has no room for.
    more: bool,
    /// The worker that answers.
    me: WorkerId,
    /// The workers that name their pins to the asker as well; `None` if
    /// none is relied on.
    named_by: Option<Tree<WorkerId>>,
}

impl Part {
    /// Makes room for a pin of about `bytes`, or notes that there is one
    /// more. A pin that is larger than a part has a part of its own.
    fn takes(&mut self, bytes: usize) -> bool {
        self.more |= self.bytes > 0 && self.bytes + bytes > PART;
        if !self.more {
            self.bytes += bytes;
        }
        !self.more
    }

    /// Whether enough others name the pin to `set`, which seals `sealed`.
    fn leaves_out(&self, set: &[WorkerId], sealed: &[WorkerId]) -> bool {
        let named = |w: WorkerId| self.named_by.as_ref().is_some_and(|t| t.contains(&w));
        leaves_out(self.me, set, sealed, named)
    }

    /// Adds the pin of a key of the register `name`, unless others name it.
    /// Returns whether it had room.
    fn add_key(&mut self, name: &str, pin: KeyPin) -> bool {
        if pin.unsure.is_none() && self.leaves_out(&pin.set, &pin.sealed) {
            return true;
        }
        let rivals = pin.unsure.iter().flatten().map(Vec::len).sum::<usize>();
        let workers = pin.set.len() + pin.from.len() + pin.sealed.len() + rivals;
        if !self.takes(32 + pin.key.len() + 9 * workers) {
            return false;
        }
        match self.pins.last_mut() {
            Some(ObjectPins::Register { name: last, keys }) if last == name => keys.push(pin),
            _ => self.pins.push(ObjectPins::Register {
                name: name.to_string(),
                keys: vec![pin],
            }),
        }
        true
    }

    /// The answer with these pins, of a worker that `lost` its state or
    /// `waits` for a newcomer or its own first view, and has seen `nearby`
    /// on its node.
    fn answer(
        self,
        id: u64,
        after: Option<PinPlace>,
        knows: Digests,
        lost: bool,
        waits: bool,
        nearby: Option<NodeWorkers>,
    ) -> PinsMessage {
        PinsMessage::Answer {
            id,
            after,
            pins: self.pins,
            more: self.more,
            knows: Knows {
                universe: knows.universe.to_vec(),
                view: knows.view.to_vec(),
                losses: knows.losses.to_vec(),
            },
            complete: !self.more && !lost && !waits,
            lost,
            nearby,
        }
    }

    /// Adds the voter set of the hold `name`, unless others name it.
    /// Returns whether it had room.
    fn add_hold(&mut self, name: &str, set: PinnedSet) -> bool {
        let workers = set.set.len() + set.from.len() + set.rivals.concat().len();
        if set.set.is_empty() || (!set.unsure && self.leaves_out(&set.set, &[])) {
            return true;
        }
        if !self.takes(48 + name.len() + 9 * workers) {
            return false;
        }
        self.pins.push(ObjectPins::Hold {
            name: name.to_string(),
            voters: set.set,
            from: set.from,
            pinned: set.pinned,
            unsure: set.unsure.then_some(set.rivals),
        });
        true
    }
}

/// The objects of a worker that are pinned.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Objects {
    /// Register objects, sorted.
    registers: Vec<String>,
    /// Holds, sorted.
    holds: Vec<String>,
}

impl Objects {
    fn digest(&self) -> Digest {
        digest_names(&self.registers, &self.holds)
    }

    /// The question about them; `named` gives their names too.
    fn query(
        &self,
        id: u64,
        named: bool,
        after: Option<Place>,
        all: bool,
        lost: Option<Incarnation>,
    ) -> PinsMessage {
        let names = |of: &Vec<String>| if named { of.clone() } else { Vec::new() };
        PinsMessage::Query {
            id,
            objects: self.digest().to_vec(),
            registers: names(&self.registers),
            holds: names(&self.holds),
            after: after.map(pin_place),
            all,
            lost,
        }
    }
}

/// The question whom a worker knows, in ranges of its universe, its view
/// and its losses.
pub(super) fn workers_query(
    id: u64,
    universe: Option<Asked>,
    view: Option<Asked>,
    losses: Option<Asked>,
) -> PinsMessage {
    let asked = |a: Asked| RangesAsked {
        of: a.of.to_vec(),
        ranges: a.ranges.iter().map(range_wire).collect(),
    };
    PinsMessage::WorkersQuery {
        id,
        universe: universe.map(asked),
        view: view.map(asked),
        losses: losses.map(asked),
    }
}

fn range_wire(p: &Prefix) -> WorkersRange {
    WorkersRange {
        bits: p.bits(),
        path: p.bytes().to_vec(),
    }
}

fn range_of(w: WorkersRange) -> Option<Prefix> {
    Prefix::from_bytes(w.bits, &w.path)
}

/// The ranges asked about, if each is one.
fn asked_of(a: RangesAsked) -> Option<Asked> {
    Some(Asked {
        of: a.of.try_into().ok()?,
        ranges: a.ranges.into_iter().map(range_of).collect::<Option<_>>()?,
    })
}

/// What a list holds in ranges, for the wire, each entry made so by
/// `entry`.
fn named_wire<K, T>(r: Ranges<K>, entry: impl Fn(K) -> T) -> RangesNamed<T> {
    let part = |(range, part): (Prefix, TreePart<K>)| match part {
        TreePart::Keys(keys) => RangePart::Workers {
            range: range_wire(&range),
            workers: keys.into_iter().map(&entry).collect(),
        },
        TreePart::Split { common, halves } => RangePart::Split {
            range: range_wire(&range),
            common: range_wire(&common),
            low: halves[0].to_vec(),
            high: halves[1].to_vec(),
        },
    };
    RangesNamed {
        of: r.of.to_vec(),
        now: r.now.to_vec(),
        parts: r.parts.into_iter().map(part).collect(),
    }
}

/// The ranges named, if each is one, each entry made so by `entry`.
fn ranges_from_wire<T, K>(r: RangesNamed<T>, entry: impl Fn(T) -> K) -> Option<Ranges<K>> {
    let part = |p: RangePart<T>| match p {
        RangePart::Workers { range, workers } => Some((
            range_of(range)?,
            TreePart::Keys(workers.into_iter().map(&entry).collect()),
        )),
        RangePart::Split {
            range,
            common,
            low,
            high,
        } => Some((
            range_of(range)?,
            TreePart::Split {
                common: range_of(common)?,
                halves: [low.try_into().ok()?, high.try_into().ok()?],
            },
        )),
    };
    Some(Ranges {
        of: r.of.try_into().ok()?,
        now: r.now.try_into().ok()?,
        parts: r.parts.into_iter().map(part).collect::<Option<_>>()?,
    })
}

fn loss_wire((worker, incarnation): Loss) -> Recovered {
    Recovered {
        worker,
        incarnation,
    }
}

fn loss_of(r: Recovered) -> Loss {
    (r.worker, r.incarnation)
}

/// `x`, each part of it as `f` makes it, if each is one.
fn each<A, B>(x: Option<A>, f: impl FnOnce(A) -> Option<B>) -> Option<Option<B>> {
    match x {
        None => Some(None),
        Some(a) => f(a).map(Some),
    }
}

/// What a worker that catches up asks.
#[derive(Clone, Debug)]
pub(super) struct Question {
    id: u64,
    objects: Objects,
    after: Option<PinPlace>,
    all: bool,
    lost: Option<Incarnation>,
}

fn place(p: PinPlace) -> Place {
    match p {
        PinPlace::Register { name, key } => (Object::Register(name), key),
        PinPlace::Hold { name } => (Object::Hold(name), Vec::new()),
    }
}

fn pin_place((object, key): Place) -> PinPlace {
    match object {
        Object::Register(name) => PinPlace::Register { name, key },
        Object::Hold(name) => PinPlace::Hold { name },
    }
}

/// The place of the last pin of `pins`, if any.
fn last_place(pins: &[ObjectPins]) -> Option<PinPlace> {
    pins.iter().rev().find_map(|of| match of {
        ObjectPins::Register { name, keys } => keys.last().map(|p| PinPlace::Register {
            name: name.clone(),
            key: p.key.clone(),
        }),
        ObjectPins::Hold { name, .. } => Some(PinPlace::Hold { name: name.clone() }),
    })
}

/// The questions whose answers were not complete, by asker and by the
/// link each came by, the last of each link, after what the answer named.
/// Questions of one asker over two links may come in another order than
/// they went, so a question takes the place only of one that came over
/// its own link. Each is answered again once its answer can be complete
/// ([`pins::Output::Push`]), and forgotten as its link closes.
#[derive(Default)]
pub(crate) struct Kept(Mutex<BTreeMap<(WorkerId, u64), KeptQuestion>>);

/// A question kept, and the link it came by.
type KeptQuestion = (Arc<Link>, Question);

impl Kept {
    fn keep(&self, link: &Arc<Link>, question: Question) {
        let mut kept = self.0.lock().expect("kept lock");
        kept.insert((link.worker, link.id), (link.clone(), question));
    }

    fn forget(&self, link: &Link) {
        self.0
            .lock()
            .expect("kept lock")
            .remove(&(link.worker, link.id));
    }

    /// The questions of `asker` kept over links still open; none is kept
    /// any more.
    fn take(&self, asker: WorkerId) -> Vec<KeptQuestion> {
        let mut kept = self.0.lock().expect("kept lock");
        let of = |(worker, _): &(WorkerId, u64)| *worker == asker;
        let keys: Vec<(WorkerId, u64)> = kept.keys().copied().filter(of).collect();
        (keys.into_iter())
            .filter_map(|key| kept.remove(&key))
            .filter(|(link, _)| !link.is_closed())
            .collect()
    }

    /// Whether a question of `asker` is kept.
    fn keeps(&self, asker: WorkerId) -> bool {
        let kept = self.0.lock().expect("kept lock");
        kept.range((asker, 0)..=(asker, u64::MAX)).next().is_some()
    }

    /// The link with id `link` closed.
    pub(crate) fn closed(&self, link: u64) {
        let mut kept = self.0.lock().expect("kept lock");
        kept.retain(|_, (l, _)| l.id != link);
    }
}

/// The pins of an answer by place, if they are in order after `after`, and
/// each set is one.
fn pins_of(pins: Vec<ObjectPins>, after: Option<&Place>) -> Option<Vec<(Place, PinnedSet)>> {
    let mut all: Vec<(Place, PinnedSet)> = Vec::new();
    for of in pins {
        match of {
            ObjectPins::Register { name, keys } => all.extend(keys.into_iter().map(|p| {
                let set = PinnedSet {
                    from: p.from,
                    sealed: p.sealed,
                    ..PinnedSet::told(p.set, p.unsure)
                };
                ((Object::Register(name.clone()), p.key), set)
            })),
            ObjectPins::Hold {
                name,
                voters,
                from,
                pinned,
                unsure,
            } => {
                let set = PinnedSet {
                    from,
                    pinned: pinned && unsure.is_none(),
                    ..PinnedSet::told(voters, unsure)
                };
                all.push(((Object::Hold(name), Vec::new()), set));
            }
        }
    }
    let placed = |(_, p): &(Place, PinnedSet)| {
        !p.set.is_empty()
            && ascending(&p.set)
            && ascending(&p.sealed)
            && ascending(&p.from)
            && p.rivals.iter().all(|set| ascending(set))
            && (p.from.is_empty() || precedes(&p.from, &p.set))
    };
    let in_order =
        all.windows(2).all(|p| p[0].0 < p[1].0) && all.first().is_none_or(|(p, _)| Some(p) > after);
    (in_order && all.iter().all(placed)).then_some(all)
}

/// The digest of losses of state, sorted by worker.
fn digests(k: Knows) -> Option<Digests> {
    Some(Digests {
        universe: k.universe.try_into().ok()?,
        view: k.view.try_into().ok()?,
        losses: k.losses.try_into().ok()?,
    })
}

impl Replicas {
    /// The register objects and the holds this worker declares.
    fn pinned_objects(&self, mesh: &Mesh) -> Objects {
        let registers = self
            .kinds
            .iter()
            .filter(|(_, k)| **k == StateKind::Register);
        Objects {
            registers: registers.map(|(n, _)| n.clone()).collect(),
            holds: mesh.holds.keys().cloned().collect(),
        }
    }

    /// Whether this worker declares an object that is pinned.
    pub(crate) fn declares_pinned(&self, mesh: &Mesh) -> bool {
        let of = self.pinned_objects(mesh);
        !of.registers.is_empty() || !of.holds.is_empty()
    }

    /// The question of this worker's catch-up `id`.
    pub(super) fn pins_query(
        &self,
        mesh: &Mesh,
        id: u64,
        after: Option<Place>,
        all: bool,
    ) -> PinsMessage {
        let of = self.pinned_objects(mesh);
        of.query(id, false, after, all, self.lost_since())
    }

    /// Takes a message of a catch-up from `link`'s worker.
    pub(crate) fn receive_pins(mesh: &Arc<Mesh>, link: &Arc<Link>, message: PinsMessage) {
        let from = link.worker;
        match message {
            PinsMessage::Query {
                id,
                objects,
                registers,
                holds,
                after,
                all,
                lost,
            } => {
                let named = Objects { registers, holds };
                let mine = mesh.state.pinned_objects(mesh);
                let of = [mine, named].into_iter().find(|o| objects == o.digest());
                let Some(objects) = of else {
                    let _ = link.post(&Frame::Pins(PinsMessage::ObjectsQuery { id }));
                    return;
                };
                let question = Question {
                    id,
                    objects,
                    after,
                    all,
                    lost,
                };
                Self::answer_query(mesh, link, question, false);
            }
            PinsMessage::ObjectsQuery { id } => {
                let this = &mesh.state;
                if let Some((after, all)) = mesh.pins(|p| p.open_question(id, from)) {
                    let of = this.pinned_objects(mesh);
                    let names = of.query(id, true, after, all, this.lost_since());
                    let _ = link.post(&Frame::Pins(names));
                }
            }
            PinsMessage::Answer {
                id,
                after,
                pins,
                more,
                knows,
                complete,
                lost,
                nearby,
            } => {
                // The workers it names on this worker's node count before
                // its answer does.
                if nearby.is_some_and(|n| !mesh.state.take_nearby(mesh, &n)) {
                    return;
                }
                let after = after.map(place);
                if let Some(pins) = pins_of(pins, after.as_ref())
                    && let Some(knows) = digests(knows)
                {
                    mesh.step_pins(pins::Input::Listed {
                        id,
                        from,
                        start: link.incarnation().unwrap_or_default(),
                        after,
                        pins,
                        more,
                        knows,
                        complete,
                        lost,
                    });
                    // The catch-up may wait only for workers that cannot
                    // answer now, which a voter's kept requests hear.
                    for hold in mesh.holds.values() {
                        hold.refuse_kept_if_unable(mesh);
                    }
                }
            }
            PinsMessage::WorkersQuery {
                id,
                universe,
                view,
                losses,
            } => {
                let (Some(universe), Some(view), Some(losses)) = (
                    each(universe, asked_of),
                    each(view, asked_of),
                    each(losses, asked_of),
                ) else {
                    return;
                };
                let same = |w| w;
                let losses = losses.map(|a| named_wire(mesh.state.loss_ranges(&a), loss_wire));
                let seen = mesh.pins(|p| PinsMessage::Workers {
                    id,
                    universe: universe
                        .map(|a| named_wire(p.ranges(List::Universe, from, &a), same)),
                    view: view.map(|a| named_wire(p.ranges(List::View, from, &a), same)),
                    losses,
                });
                let _ = link.post(&Frame::Pins(seen));
            }
            PinsMessage::Workers {
                id,
                universe,
                view,
                losses,
            } => {
                let same = |w| w;
                let (Some(universe), Some(view), Some(losses)) = (
                    each(universe, |r| ranges_from_wire(r, same)),
                    each(view, |r| ranges_from_wire(r, same)),
                    each(losses, |r| ranges_from_wire(r, loss_of)),
                ) else {
                    return;
                };
                // The losses named are recorded before a pin of the answer
                // counts: a replica made from it names them.
                let named: Vec<Recovered> = (losses.iter())
                    .flat_map(|r| &r.parts)
                    .flat_map(|(_, part)| match part {
                        TreePart::Keys(keys) => keys.iter().copied().map(loss_wire).collect(),
                        TreePart::Split { .. } => Vec::new(),
                    })
                    .collect();
                let mesh = mesh.clone();
                mesh.driver.clone().spawn(async move {
                    if mesh.state.record_losses(&mesh, &named).await {
                        mesh.step_pins(pins::Input::Workers {
                            id,
                            from,
                            universe,
                            view,
                            losses,
                        });
                    }
                });
            }
        }
    }

    /// Answers `question`, or answers it again as a push (`pushed`).
    fn answer_query(mesh: &Arc<Mesh>, link: &Arc<Link>, question: Question, pushed: bool) {
        // From now on, the first set this worker accepts for an object is
        // placed with the asker in its universe: one first used later is
        // one the asker learns of as any other worker does.
        mesh.step_pins(pins::Input::Asked(link.worker));
        let (mesh, link) = (mesh.clone(), link.clone());
        mesh.driver.clone().spawn(async move {
            let this = &mesh.state;
            #[cfg(test)]
            let _ = this.slow_answers.subscribe().wait_for(|slow| !slow).await;
            // A replica made and a vote cast from now on know that the
            // asker lost its state; what was made before is listed.
            let of = question.lost.map(|incarnation| Recovered {
                worker: link.worker,
                incarnation,
            });
            if !this.record_losses(&mesh, of.as_slice()).await {
                return Self::cannot_answer(&mesh, &link, &question, pushed);
            }
            if !this.keeps_lists(&mesh) {
                // Answered again once the workers known are stored.
                Self::cannot_answer(&mesh, &link, &question, pushed);
                this.kept.keep(&link, question);
                let (weak, asker) = (Arc::downgrade(&mesh), link.worker);
                let push = Box::new(move || {
                    if let Some(mesh) = weak.upgrade() {
                        Self::push(&mesh, asker);
                    }
                });
                if let Some(push) = mesh.stores.hold_back(super::KNOWN, push) {
                    push();
                }
                return;
            }
            // A worker that lost its state may have held pins it cannot
            // list. One that joined without state held none.
            let lost = this.is_amnesic();
            let asker = link.worker;
            let mut picked = mesh.pins(|p| p.view_with(asker));
            let (part, knows, waits) = loop {
                let part = match lost {
                    true => Ok(Part::default()),
                    false => this.part(&mesh, &question, (asker, &picked)).await,
                };
                let part = match part {
                    Ok(part) => part,
                    Err(e) => {
                        mesh.fault(format!("cannot read the pins: {e}"));
                        return Self::cannot_answer(&mesh, &link, &question, pushed);
                    }
                };
                let losses = this.losses_digest();
                let (knows, waits, now) = mesh.pins(|p| {
                    let waits = !p.answers_in_full(asker);
                    (p.digests(asker, losses), waits, p.view_with(asker))
                });
                // A worker that entered the view meanwhile is told of, and
                // none that left it is relied on.
                if now.digest() == picked.digest() {
                    break (part, knows, waits);
                }
                picked = now;
            };
            let nearby = this.nearby_named(&mesh);
            // One not complete is completed by a push, after what it named;
            // one of a worker that lost its state names nothing that counts.
            let incomplete = !part.more && (lost || waits);
            let after = last_place(&part.pins).or(question.after.clone());
            let next = Question {
                after: after.filter(|_| !lost),
                ..question.clone()
            };
            match incomplete {
                true => this.kept.keep(&link, next),
                false => this.kept.forget(&link),
            }
            let (view, fresh) = (knows.view, !pushed && question.after.is_none());
            let whole = !part.more && !incomplete;
            let answer = part.answer(question.id, question.after, knows, lost, waits, nearby);
            let _ = link.post(&Frame::Pins(answer));
            // Its asker may fetch that view after this worker's changed.
            let answered = pins::Input::Answered {
                asker,
                view,
                fresh,
                whole,
            };
            mesh.step_pins(answered);
            // Its answer can be complete now, so are those of the asker's
            // questions kept over its other links.
            if whole && this.kept.keeps(asker) {
                Self::push(&mesh, asker);
            }
            if incomplete {
                // A question's id is the start of its asker.
                let start = question.id;
                mesh.step_pins(pins::Input::Incomplete { asker, start, lost });
                // It caught up meanwhile: its catch-up's end was before.
                if lost && !this.is_amnesic() {
                    let lost = false;
                    mesh.step_pins(pins::Input::Incomplete { asker, start, lost });
                }
            }
        });
    }

    /// Answers `question` that this worker cannot answer, as it cannot
    /// read or store what it answers with: the answer is not complete,
    /// names nothing, and no push follows unless the question is kept
    /// again, as for a store of the workers known that failed and is tried
    /// again. The asker asks again as a link opens or closes, as to this
    /// worker's next start. It is an answer, so it ends what this worker
    /// owes the asker.
    fn cannot_answer(mesh: &Arc<Mesh>, link: &Link, question: &Question, pushed: bool) {
        let asker = link.worker;
        mesh.state.kept.forget(link);
        let losses = mesh.state.losses_digest();
        let knows = mesh.pins(|p| p.digests(asker, losses));
        let lost = mesh.state.is_amnesic();
        let after = question.after.clone();
        let view = knows.view;
        let answer = Part::default().answer(question.id, after, knows, lost, true, None);
        let _ = link.post(&Frame::Pins(answer));
        let fresh = !pushed && question.after.is_none();
        let whole = true;
        mesh.step_pins(pins::Input::Answered {
            asker,
            view,
            fresh,
            whole,
        });
    }

    /// Says to `asker`, whose answer was not complete and waits, that this
    /// worker cannot answer, over the link its question came by: a worker
    /// that leaves does not wait for its first view or a newcomer.
    pub(crate) fn cannot_answer_kept(mesh: &Arc<Mesh>, asker: WorkerId) {
        for (link, question) in mesh.state.kept.take(asker) {
            Self::cannot_answer(mesh, &link, &question, true);
        }
    }

    /// Answers again the questions of `asker` whose answers were not
    /// complete, each over the link it came by, unless that closed: the
    /// asker asks again then.
    pub(crate) fn push(mesh: &Arc<Mesh>, asker: WorkerId) {
        for (link, question) in mesh.state.kept.take(asker) {
            Self::answer_query(mesh, &link, question, true);
        }
    }

    /// The pins that `question` asks for, as many as a part holds.
    async fn part(
        &self,
        mesh: &Mesh,
        question: &Question,
        (asker, view): (WorkerId, &Tree<WorkerId>),
    ) -> std::io::Result<Part> {
        let named_by = (!question.all).then(|| {
            let mut others = view.clone();
            others.remove(&asker);
            others
        });
        let mut part = Part {
            me: self.me,
            named_by,
            ..Part::default()
        };
        let after = question.after.clone().map(place);
        // The last key named of the object, if any; `None` if all of it is
        // named.
        let left = |of: Object| match &after {
            Some((last, key)) if *last == of => match of {
                Object::Register(_) => Some(Some(key.clone())),
                Object::Hold(_) => None,
            },
            Some((last, _)) if of < *last => None,
            _ => Some(None),
        };
        // A first set checked without the asker in the universe is listed:
        // its store ends before the pins are read.
        drop(self.firsts.write().await);
        for name in &question.objects.registers {
            let Some(key) = left(Object::Register(name.clone())) else {
                continue;
            };
            if self.kind(name) == Some(StateKind::Register) {
                self.held(name, key.as_deref(), &mut part);
            } else if let Some(dir) = self.dir.get().cloned() {
                let of = name.clone();
                let read = move || {
                    let mut part = part;
                    stored_register(&dir, &of, key.as_deref(), &mut part).map(|()| part)
                };
                part = mesh.driver.block(read).await.flatten()?;
            }
            if part.more {
                return Ok(part);
            }
        }
        for name in &question.objects.holds {
            if left(Object::Hold(name.clone())).is_none() {
                continue;
            }
            let set = if let Some(hold) = mesh.holds.get(name) {
                hold.named_set().await
            } else if let Some(dir) = self.dir.get().cloned() {
                let of = name.clone();
                let read = move || stored_hold(&dir, &of);
                mesh.driver.block(read).await.flatten()?
            } else {
                None
            };
            if set.is_some_and(|set| !part.add_hold(name, set)) {
                break;
            }
        }
        Ok(part)
    }

    /// Adds the pins of the register `name` that this worker's replicas
    /// hold, after the key `after`.
    fn held(&self, name: &str, after: Option<&[u8]>, part: &mut Part) {
        let first = match after {
            Some(key) => Bound::Excluded((name.to_string(), key.to_vec())),
            None => Bound::Included((name.to_string(), Vec::new())),
        };
        let registers = self.registers.lock().expect("registers lock");
        for ((_, key), r) in registers
            .range((first, Bound::Unbounded))
            .take_while(|((n, _), _)| n == name)
            .filter(|(_, r)| !r.register.set().is_empty())
        {
            let d = r.register.durable();
            let sealed = d.sealed.as_ref();
            let pin = KeyPin {
                key: key.clone(),
                set: r.register.set().to_vec(),
                from: d.from.clone(),
                sealed: sealed.map_or_else(Vec::new, |s| s.to.clone()),
                unsure: (r.register.is_recovering() && d.from.is_empty())
                    .then(|| r.register.rivals().to_vec()),
            };
            if !part.add_key(name, pin) {
                return;
            }
        }
    }
}

/// Adds the pins of the register `name` after the key `after` in `dir`, the
/// directory of the register replicas.
fn stored_register(
    dir: &StoragePath,
    name: &str,
    after: Option<&[u8]>,
    part: &mut Part,
) -> std::io::Result<()> {
    let dir = dir.join(hex(name.as_bytes()));
    // Nothing is written there: this start does not declare the object.
    let mut keys: Vec<Vec<u8>> = dir.open()?.iter().filter_map(|f| unhex(f)).collect();
    keys.retain(|k| Some(k.as_slice()) > after);
    keys.sort_unstable();
    for key in keys {
        let Some(bytes) = dir.join(hex(&key)).read()? else {
            continue;
        };
        let d: DurableRegister = stored(&bytes)?;
        let pin = KeyPin {
            key,
            set: d.set,
            unsure: (d.recovering && d.from.is_empty()).then_some(d.rivals),
            from: d.from,
            sealed: d.sealed.map_or_else(Vec::new, |s| s.to),
        };
        if !pin.set.is_empty() && !part.add_key(name, pin) {
            break;
        }
    }
    Ok(())
}

/// The voter set of the hold `name` that its voter was pinned to, beside
/// `dir`, the directory of the register replicas.
fn stored_hold(dir: &StoragePath, name: &str) -> std::io::Result<Option<PinnedSet>> {
    let Some(bytes) = crate::hold::voter_file(&dir.parent(), name)?.read()? else {
        return Ok(None);
    };
    let d: Stored = stored(&bytes)?;
    let moves = d.moving.map_or_else(Vec::new, |m| m.moves);
    let rivals = d.lost.then(|| crate::hold::first_sets(d.named));
    Ok(d.voters.map(|set| {
        let last = moves.into_iter().next_back().filter(|m| m.to == set);
        PinnedSet {
            from: last.map_or_else(Vec::new, |m| m.from),
            ..PinnedSet::told(set, rivals)
        }
    }))
}

fn stored<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> std::io::Result<T> {
    wire::from_cbor(bytes)
        .map_err(|f| std::io::Error::new(std::io::ErrorKind::InvalidData, f.message))
}

#[cfg(test)]
mod tests;
