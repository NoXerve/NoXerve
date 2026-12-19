//! What a worker reads of the other deciders before it decides again: after
//! it lost its state, or after it missed an install.

use noxerve_placement::WorkerId;

use super::heard::Heard;
use super::{Answer, Ask, Deciders, Durable, Held, Outgoing, Place, Reply, Request, Seal};
use crate::Incarnation;
use crate::register::RequestId;

/// The reading of one worker.
///
/// A worker that **lost its state** may have voted, promised or sealed
/// before. It asks so many of the other deciders that every majority holds
/// one of them; each records the recovery, and so makes void what the
/// worker answered before. It takes their votes, promises and seals, and
/// never counts itself. One of them may lose its state too before the reading
/// ends, and the record with it: its answer is then void, and it is asked
/// again. If one of them sealed a move to deciders that the
/// worker is one of, it may also have been installed there and have voted:
/// then it asks those deciders too, before it goes back to the old ones.
/// If it was to be the only one there, it goes back once enough of the old
/// ones say that they did not hand the part over.
///
/// One that the part moved away from takes that for true only when a majority
/// of the deciders is installed, as any other: before, the move may depend on
/// what it holds.
///
/// It may have heard of deciders of whom it was the only one installed: from
/// itself, before. When enough of them answer that they are not, it reads
/// those before them.
///
/// A worker that **missed an install** never voted among the new deciders,
/// so it may start from what any one of them holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Recovery {
    me: WorkerId,
    lost: bool,
    id: RequestId,
    deciders: Deciders,
    answered: Heard<Place>,
    /// The deciders of a seal that name the worker, and who of them
    /// answered that it was not installed there.
    next: Option<(Deciders, Heard<Place>)>,
    /// The number of deciders of whom enough others were not installed.
    nobody: Option<u64>,
    /// It went back from those since the last round of the caller's loop,
    /// and does not go to them again before the next.
    turned: bool,
    found: Option<Durable>,
}

impl Recovery {
    /// Starts the recovery of worker `me`, which lost its state, at its new
    /// incarnation. `deciders` are those of the part that it knows of.
    pub fn lost(me: (WorkerId, Incarnation), op: u64, deciders: Deciders) -> (Self, Outgoing) {
        Self::start(me, op, deciders, true)
    }

    /// Starts the catch-up of worker `me`, one of `deciders`, whose install
    /// it missed.
    pub fn behind(me: (WorkerId, Incarnation), op: u64, deciders: Deciders) -> (Self, Outgoing) {
        Self::start(me, op, deciders, false)
    }

    fn start(
        (me, incarnation): (WorkerId, Incarnation),
        op: u64,
        deciders: Deciders,
        lost: bool,
    ) -> (Self, Outgoing) {
        let this = Self {
            me,
            lost,
            id: RequestId {
                incarnation,
                op,
                attempt: 0,
            },
            deciders,
            answered: Heard::default(),
            next: None,
            nobody: None,
            turned: false,
            found: None,
        };
        let out = this.ask(false);
        (this, out)
    }

    /// What it found, for [`Decider::recover`](super::Decider::recover).
    pub fn done(&self) -> Option<&Durable> {
        self.found.as_ref()
    }

    /// The deciders it reads.
    pub fn deciders(&self) -> &Deciders {
        &self.deciders
    }

    /// A round of the caller's loop has passed: the requests to send again, to all:
    /// a message may be lost, and one that answered may be installed
    /// elsewhere by now.
    pub fn resend(&mut self) -> Outgoing {
        self.turned = false;
        self.ask(true)
    }

    /// The requests for those that have not answered, or were not installed
    /// when they did; or for `all`.
    fn ask(&self, all: bool) -> Outgoing {
        if self.found.is_some() {
            return Vec::new();
        }
        let (deciders, answered) = match &self.next {
            Some((to, answered)) => (to, answered),
            None => (&self.deciders, &self.answered),
        };
        let request = Request {
            id: self.id,
            deciders: deciders.clone(),
            ask: match self.lost {
                true => Ask::Recover,
                false => Ask::Pull,
            },
        };
        let told = |w: &WorkerId| {
            let place = answered.get(*w).and_then(Place::deciders);
            place.is_some_and(|d| d.number >= deciders.number)
        };
        (deciders.members.iter())
            .filter(|&w| *w != self.me && (all || !told(w)))
            .map(|&w| (w, request.clone()))
            .collect()
    }

    /// Whether enough of the deciders answered that they are not installed.
    /// A worker that lost its state then needs the deciders before them
    /// ([`retarget`](Self::retarget)), unless one of these named them. One
    /// that missed an install may stop: it is asked again if the move to
    /// them is completed.
    pub fn finds_nobody(&self) -> bool {
        self.found.is_none() && self.nobody == Some(self.deciders.number)
    }

    /// Whether [`retarget`](Self::retarget) to `deciders` does anything.
    pub fn takes(&self, deciders: &Deciders) -> bool {
        let later = deciders.number > self.deciders.number;
        let earlier = deciders.number < self.deciders.number;
        self.found.is_none()
            && (later && !(self.turned && self.nobody == Some(deciders.number))
                || earlier && self.lost && self.finds_nobody())
    }

    /// Reads `deciders` instead, if they came after those it reads; or
    /// before them, if it [finds nobody](Self::finds_nobody) there.
    pub fn retarget(&mut self, deciders: &Deciders) -> Outgoing {
        match self.takes(deciders) {
            true => self.read(deciders),
            false => Vec::new(),
        }
    }

    fn read(&mut self, deciders: &Deciders) -> Outgoing {
        if self.nobody == Some(deciders.number) {
            self.nobody = None;
        }
        self.deciders = deciders.clone();
        self.answered.clear();
        self.next = None;
        self.id.attempt += 1;
        self.ask(false)
    }

    /// Takes a reply from worker `from`. Returns the requests to send next.
    /// Those that are recovering too do not count.
    pub fn handle(&mut self, from: WorkerId, reply: Reply) -> Outgoing {
        if reply.id != self.id || from == self.me || self.found.is_some() {
            return Vec::new();
        }
        let count = |r: &Self| (r.answered.count(), r.next.as_ref().map(|n| n.1.count()));
        let before = count(self);
        let mut stands = true;
        let next = self.next.as_mut().map(|n| &mut n.1);
        for heard in [Some(&mut self.answered), next].into_iter().flatten() {
            stands = heard.learn(from, &reply);
            if reply.answer == Answer::Recovering {
                heard.lost(from, reply.incarnation);
            }
        }
        let after = count(self);
        if after.0 < before.0 && self.next.is_some() {
            // What it read first is void: it starts from there again.
            self.next = None;
            self.id.attempt += 1;
            return self.ask(false);
        }
        let out = match reply.answer {
            Answer::State(place) if stands => self.take(from, reply.incarnation, place),
            _ => Vec::new(),
        };
        match out.is_empty() && after != before {
            true => self.ask(false),
            false => out,
        }
    }

    /// Takes what worker `from` holds.
    fn take(&mut self, from: WorkerId, incarnation: Incarnation, place: Place) -> Outgoing {
        if let Some(d) = place.deciders()
            && d.number > self.deciders.number
        {
            let d = d.clone();
            self.read(&d);
            // What it answered is its state under that number too.
            let out = self.take(from, incarnation, place);
            return match out.is_empty() {
                true => self.ask(false),
                false => out,
            };
        }
        if let Some((to, answered)) = &mut self.next {
            if to.holds(from) {
                answered.keep(from, incarnation, place);
            }
            return self.settle();
        }
        if !self.deciders.holds(from) {
            return Vec::new();
        }
        self.answered.keep(from, incarnation, place);
        self.settle()
    }

    /// What those hold that answered and are installed.
    fn installed(&self) -> Vec<Held> {
        let held = |p: &Place| match p {
            Place::Held(h) if h.deciders.number == self.deciders.number => Some(h.clone()),
            _ => None,
        };
        self.answered.answers().filter_map(held).collect()
    }

    /// Whether the part is unavailable: the worker lost its state as the
    /// only decider, or as the only next one after a majority of the
    /// deciders stored that it has the part. It may have decided names, and
    /// nobody else could know. No message ends this reading: the worker
    /// returns with the state it had, or an operator forces the part open.
    pub fn is_unavailable(&self) -> bool {
        if !self.lost || self.found.is_some() {
            return false;
        }
        if self.deciders.members == [self.me] {
            return true;
        }
        let all = self.installed();
        let others = self.deciders.members.iter().filter(|&&w| w != self.me);
        let aware = all.iter().filter(|h| h.handed_over.is_some()).count();
        last_seal(&all).is_some_and(|s| s.to == [self.me])
            && others.count() < aware + self.deciders.others_to_read()
    }

    /// Ends the reading if enough answered.
    fn settle(&mut self) -> Outgoing {
        let number = self.deciders.number;
        let all = self.installed();
        if all.is_empty() {
            if self.answered.count() < self.deciders.others_to_read() {
                return Vec::new();
            }
            self.nobody = Some(number);
            self.turned = self.lost;
            let before = self.answered.answers().filter_map(Place::deciders);
            let before = before.max_by_key(|d| d.number).cloned();
            return match before.filter(|_| self.lost) {
                Some(d) => self.read(&d),
                None => Vec::new(),
            };
        }
        if !self.lost {
            return self.finish(&all);
        }
        if self.answered.count() < self.deciders.others_to_read() {
            return Vec::new();
        }
        if let Some((to, answered)) = &self.next {
            if answered.count() < to.others_to_read() {
                return Vec::new();
            }
            return self.finish(&all);
        }
        // One that is none of these may have to complete the move to them:
        // it forgets the part only once enough of them have it.
        if !self.deciders.holds(self.me) && all.len() < self.deciders.majority() {
            return Vec::new();
        }
        // If a move was decided, one of those read sealed it, and no seal
        // has a larger ballot and other deciders.
        match last_seal(&all) {
            Some(seal) if seal.to == [self.me] && !self.was_never_open(&all) => Vec::new(),
            Some(seal) if seal.to == [self.me] => self.finish(&all),
            Some(seal) if seal.to.contains(&self.me) => {
                let to = Deciders::new(number + 1, seal.to);
                let mut answered = self.answered.clone();
                answered.clear();
                self.next = Some((to, answered));
                self.id.attempt += 1;
                self.ask(false)
            }
            _ => self.finish(&all),
        }
    }

    /// Whether the worker, as the only next decider, can't have been open:
    /// then a majority of the deciders had stored that it has the part. It
    /// hears a majority, or all others if it is one of two; so many of them
    /// know nothing of it that the rest are no majority, also with itself.
    fn was_never_open(&self, all: &[Held]) -> bool {
        let others = (self.deciders.members.iter()).filter(|&&w| w != self.me);
        let heard = self.deciders.majority().min(others.count());
        let unaware = all.iter().filter(|h| h.handed_over.is_none()).count();
        self.answered.count() >= heard && unaware >= self.deciders.others_to_read()
    }

    fn finish(&mut self, all: &[Held]) -> Outgoing {
        let mut found = Held {
            deciders: self.deciders.clone(),
            ..Held::default()
        };
        for held in all {
            found.table.join(&held.table);
        }
        if self.lost {
            found.promised = all.iter().map(|h| h.promised).max().unwrap_or_default();
            found.sealed = last_seal(all);
            found.handed_over = all.iter().filter_map(|h| h.handed_over).max();
        }
        let place = match self.deciders.holds(self.me) {
            true => Place::Held(found),
            false => Place::Moved(self.deciders.clone()),
        };
        self.found = Some(Durable {
            place,
            recovered: self.answered.recovered(),
        });
        Vec::new()
    }
}

/// The seal with the largest ballot.
fn last_seal(all: &[Held]) -> Option<Seal> {
    let seals = all.iter().filter_map(|h| h.sealed.as_ref());
    seals.max_by_key(|s| s.ballot).cloned()
}
