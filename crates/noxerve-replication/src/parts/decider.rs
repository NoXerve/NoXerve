//! One decider of a part: what it stores before it answers, and how it
//! answers.

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use super::{Answer, Ask, Ballot, Deciders, Name, Reply, Request, Table, Vote};
use crate::Incarnation;

/// What a part moves to, as a decider keeps it once it voted for the move.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Seal {
    /// The move's ballot.
    pub ballot: Ballot,
    /// The next deciders, sorted.
    pub to: Vec<WorkerId>,
    /// What they start with.
    pub table: Table,
}

/// The state of a worker that decides for a part.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Held {
    /// The deciders it is one of.
    pub deciders: Deciders,
    /// What it knows of the names.
    pub table: Table,
    /// The largest ballot of a move that it promised. Any but zero freezes
    /// it: it votes on no name any more.
    pub promised: Ballot,
    /// The move it voted for last.
    pub sealed: Option<Seal>,
    /// It is the only next decider of that move, installed in this
    /// incarnation, and not open yet: until it is, the part is with
    /// `deciders`, which it need not be one of.
    pub closed: Option<Incarnation>,
    /// The only next decider of that move was installed in this
    /// incarnation, and may be open.
    pub handed_over: Option<Incarnation>,
}

impl Held {
    /// Takes in a move that was decided: whoever moves the part later
    /// adopts it.
    fn keep(&mut self, seal: Seal) {
        self.promised = self.promised.max(seal.ballot);
        if self.sealed.as_ref().is_none_or(|s| s.ballot < seal.ballot) {
            self.sealed = Some(seal);
        }
    }
}

/// What a worker knows of a part.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Place {
    /// It never decided for the part.
    #[default]
    None,
    /// It decides for it.
    Held(Held),
    /// It did, and these deciders came after.
    Moved(Deciders),
}

impl Place {
    /// The newest deciders it knows.
    pub fn deciders(&self) -> Option<&Deciders> {
        match self {
            Place::None => None,
            Place::Held(h) => Some(&h.deciders),
            Place::Moved(to) => Some(to),
        }
    }
}

/// What a decider must keep on stable storage, and store before a reply
/// that follows from a change to it leaves.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Durable {
    /// What it knows of the part.
    pub place: Place,
    /// The recoveries recorded, sorted by worker: the latest incarnation
    /// each decider recovered in.
    pub recovered: Vec<(WorkerId, Incarnation)>,
}

impl Durable {
    /// Whether `worker` is known to have lost the state that it had in
    /// `incarnation`.
    fn lost_after(&self, worker: WorkerId, incarnation: Incarnation) -> bool {
        (self.recovered.iter()).any(|&(w, since)| w == worker && since > incarnation)
    }

    fn record(&mut self, worker: WorkerId, incarnation: Incarnation) {
        match self.recovered.binary_search_by_key(&worker, |&(w, _)| w) {
            Ok(i) => self.recovered[i].1 = self.recovered[i].1.max(incarnation),
            Err(i) => self.recovered.insert(i, (worker, incarnation)),
        }
    }
}

/// One worker's part in deciding for a part, whether it is one of the
/// deciders or not.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Decider {
    me: WorkerId,
    incarnation: Incarnation,
    durable: Durable,
    lost: bool,
    open: bool,
}

impl Decider {
    /// A worker that never decided for the part.
    pub fn new(me: WorkerId, incarnation: Incarnation) -> Self {
        Self::from_durable(me, incarnation, Durable::default())
    }

    /// The founder of the group, which decides alone for every part.
    pub fn founding(me: WorkerId, incarnation: Incarnation) -> Self {
        let place = Place::Held(Held {
            deciders: Deciders::founding(me),
            ..Held::default()
        });
        Self::from_durable(
            me,
            incarnation,
            Durable {
                place,
                recovered: Vec::new(),
            },
        )
    }

    /// A worker restarted at `incarnation`, with the state it stored.
    pub fn from_durable(me: WorkerId, incarnation: Incarnation, durable: Durable) -> Self {
        Self {
            me,
            incarnation,
            durable,
            lost: false,
            open: true,
        }
    }

    /// A worker that lost its state, restarted at `incarnation`: it answers
    /// [`Answer::Recovering`] until [`recover`](Self::recover).
    pub fn recovering(me: WorkerId, incarnation: Incarnation) -> Self {
        Self {
            lost: true,
            ..Self::new(me, incarnation)
        }
    }

    /// Sets whether it takes a seat in the part if asked
    /// ([`seats::Seats::takes`](super::seats::Seats::takes)).
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }

    /// The state to store.
    pub fn durable(&self) -> &Durable {
        &self.durable
    }

    /// What it knows of the part.
    pub fn place(&self) -> &Place {
        &self.durable.place
    }

    /// Its state as a decider, if it is one.
    pub fn held(&self) -> Option<&Held> {
        match &self.durable.place {
            Place::Held(h) => Some(h),
            _ => None,
        }
    }

    /// The worker.
    pub fn worker(&self) -> WorkerId {
        self.me
    }

    /// The worker's incarnation.
    pub fn incarnation(&self) -> Incarnation {
        self.incarnation
    }

    /// Whether it lost its state and has not recovered.
    pub fn is_recovering(&self) -> bool {
        self.lost
    }

    /// Ends a [`Recovery`](super::Recovery) with what it found: the state
    /// of a decider that lost its own, or of one that missed an install.
    /// Store the state before answering. A state no newer than the one it
    /// holds changes nothing, unless it lost that: then it also names its
    /// own loss from now on, to those that did not hear of it.
    pub fn recover(&mut self, found: Durable) {
        let number = |p: &Place| p.deciders().map(|d| d.number);
        if self.lost || number(&found.place) > number(&self.durable.place) {
            self.durable.place = found.place;
        }
        for (w, incarnation) in found.recovered {
            self.durable.record(w, incarnation);
        }
        if self.lost {
            self.durable.record(self.me, self.incarnation);
        }
        self.lost = false;
    }

    /// Handles a request from worker `from` and returns the reply. If
    /// [`durable`](Self::durable) changed, store it before sending the
    /// reply.
    pub fn handle(&mut self, from: WorkerId, request: Request) -> Reply {
        let id = request.id;
        if request.ask == Ask::Recover && !self.lost {
            self.durable.record(from, id.incarnation);
        }
        let answer = if self.lost {
            Answer::Recovering
        } else {
            self.answer(request)
        };
        Reply {
            id,
            incarnation: self.incarnation,
            recovered: self.durable.recovered.clone(),
            answer,
        }
    }

    fn answer(&mut self, request: Request) -> Answer {
        let number = request.deciders.number;
        match request.ask {
            Ask::Recover | Ask::Pull => Answer::State(self.durable.place.clone()),
            Ask::Join { .. } => Answer::Ready(self.open || self.held().is_some()),
            Ask::Install { to, table } => self.install(to, table),
            Ask::Close(seal) => self.close(request.deciders, seal),
            Ask::Open { since, by } => self.open_up(number, since, &by),
            Ask::HandOver { seal, since } => {
                // It lost that state since, and will be installed again.
                let gone = seal.to.iter().any(|&w| self.durable.lost_after(w, since));
                if gone {
                    return Answer::Behind { from: None };
                }
                self.moving(number, |h| {
                    h.keep(seal);
                    h.handed_over = h.handed_over.max(Some(since));
                    Answer::HandedOver
                })
            }
            Ask::Retire { to } => self.retire(to),
            Ask::Learn {
                name,
                first,
                newest,
            } => {
                let Place::Held(h) = &mut self.durable.place else {
                    return Answer::Noted;
                };
                let entry = h.table.0.entry(name).or_default();
                entry.decide(first);
                // Once frozen, the table may have been read: a report would
                // be lost with it, so it is not acknowledged.
                if newest.is_some() && h.promised != Ballot::default() {
                    return Answer::Moving;
                }
                if newest > entry.newest {
                    entry.newest = newest;
                }
                Answer::Noted
            }
            Ask::Lookup { name } => self.vote(number, &name, None),
            Ask::Prepare { name, ballot } => self.vote(number, &name, Some((ballot, None))),
            Ask::Accept { name, ballot, set } => {
                self.vote(number, &name, Some((ballot, Some(set))))
            }
            Ask::Peek => self.moving(number, |h| Answer::Peeked {
                promised: h.promised,
                sealed: h.sealed.as_ref().map(|s| s.ballot).unwrap_or_default(),
            }),
            Ask::Freeze { ballot } => self.moving(number, |h| {
                if ballot < h.promised {
                    return Answer::Rejected { above: h.promised };
                }
                h.promised = ballot;
                Answer::Frozen {
                    table: h.table.clone(),
                    sealed: h.sealed.clone(),
                }
            }),
            Ask::Seal(seal) => self.moving(number, |h| {
                if seal.ballot < h.promised {
                    return Answer::Rejected { above: h.promised };
                }
                h.promised = seal.ballot;
                h.sealed = Some(seal);
                Answer::Sealed
            }),
        }
    }

    /// Answers a request on a name for the deciders of `number`: a lookup;
    /// or, with a ballot, a prepare; or, with a set, an accept.
    fn vote(
        &mut self,
        number: u64,
        name: &Name,
        round: Option<(Ballot, Option<Vec<WorkerId>>)>,
    ) -> Answer {
        // A decision is one for good, whatever the part does since.
        if let Place::Held(h) = &self.durable.place
            && let Some(entry) = h.table.0.get(name)
            && let Some(first) = entry.first()
        {
            return Answer::First {
                first: first.to_vec(),
                newest: entry.newest.clone(),
            };
        }
        self.moving(number, |h| {
            if h.promised != Ballot::default() {
                return Answer::Moving;
            }
            let Some((ballot, set)) = round else {
                let entry = h.table.0.get(name).cloned().unwrap_or_default();
                return Answer::Open {
                    promised: entry.promised,
                    vote: entry.vote,
                };
            };
            let promised = h.table.0.get(name).map(|e| e.promised).unwrap_or_default();
            if ballot < promised {
                return Answer::Rejected { above: promised };
            }
            let entry = h.table.0.entry(name.clone()).or_default();
            entry.promised = ballot;
            match set {
                None => Answer::Promised(entry.vote.clone()),
                Some(set) => {
                    entry.vote = Some(Vote { ballot, set });
                    Answer::Accepted
                }
            }
        })
    }

    /// Answers with `on` if the worker decides under `number`, and
    /// otherwise says where the part is, as far as it knows.
    fn moving(&mut self, number: u64, on: impl FnOnce(&mut Held) -> Answer) -> Answer {
        match &mut self.durable.place {
            Place::Held(h) if h.deciders.number == number => on(h),
            Place::Held(Held { deciders: to, .. }) | Place::Moved(to) if to.number >= number => {
                Answer::Moved(to.clone())
            }
            Place::Held(h) => Answer::Behind {
                from: Some(h.deciders.clone()),
            },
            _ => Answer::Behind { from: None },
        }
    }

    fn install(&mut self, to: Deciders, table: Table) -> Answer {
        match self.durable.place.deciders() {
            Some(known) if known.number > to.number => Answer::Moved(known.clone()),
            // It may have decided names under that number since.
            Some(known) if known.number == to.number => match self.durable.place {
                Place::Held(_) => Answer::Installed,
                _ => Answer::Moved(to),
            },
            _ if !to.holds(self.me) => Answer::Behind { from: None },
            _ => {
                self.durable.place = Place::Held(Held {
                    deciders: to,
                    table: table.installed(),
                    ..Held::default()
                });
                Answer::Installed
            }
        }
    }

    /// Takes the part from the deciders `from` as the only next one, and
    /// decides nothing yet. One that is closed since an earlier incarnation
    /// is so since this one: the others may take the earlier one for lost, if
    /// it restarted without its state before it got that back.
    fn close(&mut self, from: Deciders, seal: Seal) -> Answer {
        let next = from.number + 1;
        let since = self.incarnation;
        match &mut self.durable.place {
            Place::Held(h) if h.deciders.number == next => Answer::Installed,
            Place::Held(Held { deciders: to, .. }) | Place::Moved(to) if to.number >= next => {
                Answer::Moved(to.clone())
            }
            _ if seal.to != [self.me] => Answer::Behind { from: None },
            Place::Held(h) if h.deciders == from => {
                h.keep(seal);
                h.closed = Some(since);
                Answer::Closed { since }
            }
            place => {
                *place = Place::Held(Held {
                    deciders: from,
                    promised: seal.ballot,
                    sealed: Some(seal),
                    closed: Some(since),
                    ..Held::default()
                });
                Answer::Closed { since }
            }
        }
    }

    /// Opens what it keeps closed since its incarnation `since`, if `by`
    /// still know that it was handed over.
    fn open_up(
        &mut self,
        number: u64,
        since: Incarnation,
        by: &[(WorkerId, Incarnation)],
    ) -> Answer {
        let void = by.iter().any(|&(w, i)| self.durable.lost_after(w, i));
        let Place::Held(h) = &mut self.durable.place else {
            return self.moving(number + 1, |_| Answer::Behind { from: None });
        };
        if h.deciders.number != number {
            return self.moving(number + 1, |_| Answer::Installed);
        }
        match (h.closed, &h.sealed) {
            (Some(closed), _) if closed != since || void => Answer::Closed { since: closed },
            (Some(_), Some(seal)) => {
                self.durable.place = Place::Held(Held {
                    deciders: Deciders::new(number + 1, seal.to.iter().copied()),
                    table: seal.table.clone().installed(),
                    ..Held::default()
                });
                Answer::Installed
            }
            _ => Answer::Behind { from: None },
        }
    }

    fn retire(&mut self, to: Deciders) -> Answer {
        let newer = (self.durable.place.deciders()).is_none_or(|d| d.number < to.number);
        if newer && to.holds(self.me) {
            return Answer::Behind { from: None };
        }
        if newer {
            self.durable.place = Place::Moved(to);
        }
        Answer::Noted
    }
}

/// A request to a decider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeciderInput {
    /// The sender, as its link proved.
    pub from: WorkerId,
    /// The request.
    pub request: Request,
}

/// A decider's reply, with the state to store before it leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeciderOutput {
    /// The worker to answer.
    pub to: WorkerId,
    /// The reply, to send once `store` is stored.
    pub reply: Reply,
    /// The new state, if the request changed it.
    pub store: Option<Durable>,
}

impl Machine for Decider {
    type Input = DeciderInput;
    type Output = DeciderOutput;

    fn step(&mut self, input: DeciderInput, out: &mut Vec<DeciderOutput>) {
        let before = self.durable.clone();
        let reply = self.handle(input.from, input.request);
        let store = (self.durable != before).then(|| self.durable.clone());
        out.push(DeciderOutput {
            to: input.from,
            reply,
            store,
        });
    }
}
