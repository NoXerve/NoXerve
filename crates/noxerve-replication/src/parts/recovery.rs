//! What a worker reads of the other deciders before it decides again: after
//! it lost its state, or after it missed an install.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use super::{Answer, Ask, Deciders, Durable, Held, Outgoing, Place, Reply, Request, Seal};
use crate::Incarnation;
use crate::register::RequestId;

/// The reading of one worker.
///
/// A worker that **lost its state** may have voted, promised or sealed
/// before. It asks so many of the other deciders that every majority holds
/// one of them; each records the recovery, and so makes void what the
/// worker answered before. It takes their votes, promises and seals, and
/// never counts itself. If one of them sealed a move to deciders that the
/// worker is one of, it may also have been installed there and have voted:
/// then it asks those deciders too, before it goes back to the old ones.
/// If it was to be the only one there, it goes back once enough of the old
/// ones say that they did not hand the part over.
///
/// One that the part moved away from takes that for true only when a majority
/// of the deciders is installed, as any other: before, the move may depend on
/// what it holds.
///
/// A worker that **missed an install** never voted among the new deciders,
/// so it may start from what any one of them holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Recovery {
    me: WorkerId,
    lost: bool,
    id: RequestId,
    deciders: Deciders,
    answered: BTreeMap<WorkerId, Place>,
    /// The deciders of a seal that name the worker, and who of them
    /// answered that it was not installed there.
    next: Option<(Deciders, BTreeMap<WorkerId, Place>)>,
    recovered: BTreeMap<WorkerId, Incarnation>,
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
            answered: BTreeMap::new(),
            next: None,
            recovered: BTreeMap::new(),
            found: None,
        };
        let out = this.resend();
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

    /// The requests for those that have not answered, and for those that
    /// were not installed when they did: they may be by now.
    pub fn resend(&self) -> Outgoing {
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
            let place = answered.get(w).and_then(Place::deciders);
            place.is_some_and(|d| d.number >= deciders.number)
        };
        (deciders.members.iter())
            .filter(|&w| *w != self.me && !told(w))
            .map(|&w| (w, request.clone()))
            .collect()
    }

    /// Reads `deciders` instead, if they came after those it reads.
    pub fn retarget(&mut self, deciders: &Deciders) -> Outgoing {
        if self.found.is_some() || deciders.number <= self.deciders.number {
            return Vec::new();
        }
        self.deciders = deciders.clone();
        self.answered.clear();
        self.next = None;
        self.id.attempt += 1;
        self.resend()
    }

    /// Takes a reply from worker `from`. Returns the requests to send next.
    /// Those that are recovering too do not count.
    pub fn handle(&mut self, from: WorkerId, reply: Reply) -> Outgoing {
        let Answer::State(place) = reply.answer else {
            return Vec::new();
        };
        if reply.id != self.id || from == self.me || self.found.is_some() {
            return Vec::new();
        }
        for (w, incarnation) in reply.recovered {
            let known = self.recovered.entry(w).or_default();
            *known = (*known).max(incarnation);
        }
        if let Some(d) = place.deciders()
            && d.number > self.deciders.number
        {
            let d = d.clone();
            return self.retarget(&d);
        }
        if let Some((to, answered)) = &mut self.next {
            if to.holds(from) {
                answered.insert(from, place);
            }
            return self.settle();
        }
        if !self.deciders.holds(from) {
            return Vec::new();
        }
        self.answered.insert(from, place);
        self.settle()
    }

    /// Ends the reading if enough answered.
    fn settle(&mut self) -> Outgoing {
        let number = self.deciders.number;
        let held = |p: &Place| match p {
            Place::Held(h) if h.deciders.number == number => Some(h.clone()),
            _ => None,
        };
        let all: Vec<Held> = self.answered.values().filter_map(held).collect();
        if all.is_empty() {
            return Vec::new();
        }
        if !self.lost {
            return self.finish(&all);
        }
        if self.answered.len() < self.deciders.others_to_read() {
            return Vec::new();
        }
        if let Some((to, answered)) = &self.next {
            if answered.len() < to.others_to_read() {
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
                self.next = Some((to, BTreeMap::new()));
                self.id.attempt += 1;
                self.resend()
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
        self.answered.len() >= heard && unaware >= self.deciders.others_to_read()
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
            recovered: self.recovered.iter().map(|(&w, &i)| (w, i)).collect(),
        });
        Vec::new()
    }
}

/// The seal with the largest ballot.
fn last_seal(all: &[Held]) -> Option<Seal> {
    let seals = all.iter().filter_map(|h| h.sealed.as_ref());
    seals.max_by_key(|s| s.ballot).cloned()
}
