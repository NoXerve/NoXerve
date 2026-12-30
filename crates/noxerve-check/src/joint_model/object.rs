//! The joint actions of one keyed object's holder (docs/as-of.md, section
//! 6): legs judged in lulls, one pledge at a time, refusals by rank, answers
//! saved before they leave, outcomes computed from every answer, retries
//! once every pledge that refused an attempt ended, room by age for
//! answers and refusals for room, the outbox, and what a successor loads
//! after a handover.
//! The model of [`super`] drives it and holds no decision of its own.

use std::collections::BTreeMap;

use super::frames::{Act, Answer, Envelope, Id, Leg, Msg, Obj, Why, bit};
use super::plan::Plan;

/// What the holder is doing between lulls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Busy {
    /// Nothing: a lull.
    #[default]
    No,
    /// An ordinary call's intake applies, and its revision is saved.
    Call,
    /// An apply that waits for its joint action's outcome. Only a planted
    /// bug makes one.
    Joint,
}

/// What a participant saved of one attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Record {
    /// The attempt's ticket.
    pub ticket: u8,
    /// The participant's own answer.
    pub answer: Answer,
    /// The outcome, once computed: commit or abort.
    pub outcome: Option<bool>,
}

/// Where an action stands at its origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    /// The attempt's own leg waits in the origin's room.
    Waiting,
    /// The origin pledged its own leg and sent the others.
    Open,
    /// The attempt was refused by rank or for room, and the action waits
    /// for a notice that what refused it ended or that room freed.
    Refused,
    /// The action committed.
    Committed,
    /// A leg's own method refused it, and the action ended so.
    Failed,
    /// The call's deadline passed with the attempt refused by rank.
    Deadline,
}

/// The origin's saved attempt of one action.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Attempt {
    /// The ticket, taken when the action began, the same for every attempt.
    pub ticket: u8,
    /// The current attempt.
    pub attempt: u8,
    /// Where it stands.
    pub stage: Stage,
    /// The participants whose notice came that what refused the current
    /// attempt there ended, as a mask. Not saved: a new holder of either
    /// end sends it again from the saved refusal.
    pub noticed: u8,
}

/// The answers a participant holds for one attempt.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Held {
    /// The participants that pledged, as a mask.
    pub pledged: u8,
    /// The participants that refused, and why.
    pub refused: Vec<(Obj, Why)>,
}

impl Held {
    fn mask(&self) -> u8 {
        self.refused
            .iter()
            .fold(self.pledged, |m, &(o, _)| m | bit(o))
    }
}

/// What one step of an object sends, and what it tells the checks.
#[derive(Debug, Default)]
pub struct Out {
    /// Frames sent.
    pub sent: Vec<Envelope>,
    /// Actions begun: the action, its ticket, and the highest ticket its
    /// worker had heard of before.
    pub began: Vec<(Act, u8, u8)>,
    /// Retries begun, each by the attempt that was refused.
    pub retried: Vec<Id>,
    /// A lull served a leg other than the oldest waiting.
    pub unserved: bool,
}

/// One keyed object and its holder.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Object {
    /// The hold's epoch: how many handovers the object has had.
    pub epoch: u8,
    /// The balance, saved.
    pub balance: i8,
    /// What ordinary calls withdrew, saved.
    pub withdrawn: i8,
    /// The open pledge, saved.
    pub pledge: Option<Leg>,
    /// The saved answers and outcomes, by attempt.
    pub records: BTreeMap<Id, Record>,
    /// The saved attempts of the actions that began here.
    pub begun: BTreeMap<Act, Attempt>,
    /// The actions whose legs were applied here, in order.
    pub applied: Vec<Act>,
    /// The consequences not yet acknowledged, by index, saved.
    pub outbox: Vec<u8>,
    /// The consequences left so far, saved.
    pub sent: u8,
    /// The consequences taken here, by sender and index, saved.
    pub taken: Vec<(Obj, u8)>,
    /// Ordinary calls still to come.
    pub calls: u8,
    /// The holder's worker's ticket counter.
    pub counter: u8,
    /// The highest ticket the worker has heard of, for the checks.
    pub heard: u8,
    /// What the holder is doing.
    pub busy: Busy,
    /// Legs admitted and unstarted, waiting for a lull or an outcome, each
    /// with its answer's room reserved in its account.
    pub room: Vec<Leg>,
    /// Legs that wait for room in their account, which a younger action
    /// holds, charged to their link. Not saved.
    pub queue: Vec<Leg>,
    /// The refusals for room whose `joint-room` this holder sent, since it
    /// took the object or a link to their origin opened. Not saved.
    pub told: Vec<Id>,
    /// The answers held, by attempt. They are not saved.
    pub held: BTreeMap<Id, Held>,
    /// Records written behind the frames that carry them, and not yet
    /// saved: lost if the holder changes before its next step. Only a
    /// planted bug writes one.
    pub unsaved: Vec<Id>,
}

/// The order in which a holder serves and compares legs: by rank.
fn rank(leg: &Leg) -> (u8, u8, Id) {
    let lead = 0;
    (lead, leg.ticket, leg.id)
}

impl Object {
    /// Object `me` of `plan`, at its start.
    pub fn new(plan: &Plan, me: Obj) -> Self {
        let me = usize::from(me);
        Object {
            epoch: 0,
            balance: plan.balances[me],
            withdrawn: 0,
            pledge: None,
            records: BTreeMap::new(),
            begun: BTreeMap::new(),
            applied: Vec::new(),
            outbox: Vec::new(),
            sent: 0,
            taken: Vec::new(),
            calls: plan.calls[me],
            counter: plan.counters[me],
            heard: 0,
            busy: Busy::No,
            room: Vec::new(),
            queue: Vec::new(),
            told: Vec::new(),
            held: BTreeMap::new(),
            unsaved: Vec::new(),
        }
    }

    /// Whether the object is in a lull with no pledge open.
    pub fn free(&self) -> bool {
        self.busy == Busy::No && self.pledge.is_none()
    }

    /// Whether a joint call of action `a` may begin here now: once the
    /// object is free and has room for its answer in the action's account.
    /// Until then it waits as any call does, with no ticket.
    pub fn admits_joint(&self, plan: &Plan, a: Act) -> bool {
        let id = Id {
            action: a,
            attempt: 1,
        };
        self.free() && self.has_room_for(plan, a, (self.counter + 1, id))
    }

    /// The ranks of what holds the room of account `account` here: its
    /// legs admitted with their answers' room reserved, and its answers
    /// whose outcome this holder has not learned, but refusals for room,
    /// which their link carries. An answer's room frees at its outcome,
    /// but the origin's pledge of its current attempt keeps its room until
    /// the origin holds every participant's answer.
    pub fn holders(&self, plan: &Plan, account: u8) -> Vec<(u8, Id)> {
        let of = |a: Act| plan.account(a) == account;
        let reserved = (self.room.iter())
            .filter(|l| of(l.id.action))
            .map(Leg::rank);
        let answers = (self.records.iter())
            .filter(|(id, r)| of(id.action) && (r.outcome.is_none() || self.lacks(plan, **id, r)))
            .filter(|(_, r)| r.answer != Answer::Refused(Why::Room))
            .map(|(&id, r)| (r.ticket, id));
        reserved.chain(answers).collect()
    }

    /// Whether `r` is the origin's pledge of its current attempt `id`, and
    /// the origin lacks some participant's answer to it.
    fn lacks(&self, plan: &Plan, id: Id, r: &Record) -> bool {
        let current = (self.begun.get(&id.action)).is_some_and(|a| a.attempt == id.attempt);
        current && r.answer == Answer::Pledged && self.holds(id) != plan.mask(id.action)
    }

    /// Whether a leg or a call of rank `rank` of action `a` may take room
    /// here: there is room, and no older leg of the account waits for it.
    fn has_room_for(&self, plan: &Plan, a: Act, rank: (u8, Id)) -> bool {
        let account = plan.account(a);
        let older =
            (self.queue.iter()).any(|l| plan.account(l.id.action) == account && l.rank() < rank);
        self.has_room(plan, a) && !older
    }

    /// Whether a leg of action `a` may be admitted here, its answer's room
    /// reserved in the action's account.
    pub fn has_room(&self, plan: &Plan, a: Act) -> bool {
        let account = plan.account(a);
        if plan.room == 0 || account == 0 {
            return true;
        }
        let of = |a: Act| plan.account(a) == account;
        let legs = self.room.iter().filter(|l| of(l.id.action)).count();
        let answers = self.holders(plan, account).len() - legs;
        legs + answers < usize::from(plan.room)
    }

    /// Whether an ordinary call may begin its intake here now.
    pub fn admits_call(&self) -> bool {
        let pledged = self.pledge.is_some();
        self.busy == Busy::No && self.calls > 0 && !pledged
    }

    /// Whether the holder takes `e` now. A consequence is a change, which
    /// waits for a lull with no pledge open.
    pub fn takes(&self, e: &Envelope) -> bool {
        !matches!(e.msg, Msg::Effect(_)) || self.free()
    }

    /// Whether `e` is an answer that came before this participant saved its
    /// own, which it keeps only within its room, and may drop.
    pub fn may_drop(&self, e: &Envelope) -> bool {
        matches!(e.msg, Msg::Answer { id, .. } if !self.records.contains_key(&id))
    }

    /// Whether what `why` names is still under way here.
    pub fn is_open(&self, why: Why) -> bool {
        match why {
            Why::Rank(b) => self.pledge.is_some_and(|l| l.id == b),
            Why::Busy => self.busy != Busy::No,
            Why::Method | Why::Room => false,
        }
    }

    fn frame(&self, me: Obj, to: Obj, msg: Msg) -> Envelope {
        let joint = msg.is_joint();
        Envelope {
            from: me,
            to,
            counter: if joint { self.counter } else { 0 },
            heard: if joint { self.heard } else { 0 },
            msg,
        }
    }

    fn holds(&self, id: Id) -> u8 {
        self.held.get(&id).map_or(0, Held::mask)
    }

    fn hold(&mut self, id: Id, of: Obj, answer: Answer) {
        let held = self.held.entry(id).or_default();
        match answer {
            Answer::Pledged => held.pledged |= bit(of),
            Answer::Refused(why) => {
                if !held.refused.iter().any(|&(o, _)| o == of) {
                    held.refused.push((of, why));
                }
            }
        }
    }

    /// The call of action `a` begins here, at its origin: it takes a ticket
    /// and its own leg is judged.
    pub fn start(&mut self, plan: &Plan, me: Obj, a: Act, out: &mut Out) {
        self.unsaved.clear();
        let ticket = self.counter + 1;
        self.counter = self.counter.max(ticket);
        out.began.push((a, ticket, self.heard));
        self.heard = self.heard.max(ticket);
        let attempt = Attempt {
            ticket,
            attempt: 1,
            stage: Stage::Waiting,
            noticed: 0,
        };
        self.begun.insert(a, attempt);
        let id = Id {
            action: a,
            attempt: 1,
        };
        self.room.push(Leg { id, ticket });
        self.settle(plan, me, out);
    }

    /// An ordinary call begins its intake.
    pub fn call(&mut self) {
        self.unsaved.clear();
        self.busy = Busy::Call;
        self.calls -= 1;
    }

    /// The ordinary call's revision is saved: it withdrew what it could and
    /// left its consequence, which leaves now that its revision is saved.
    pub fn save_call(&mut self, plan: &Plan, me: Obj, out: &mut Out) {
        self.unsaved.clear();
        self.busy = Busy::No;
        if self.balance >= 1 {
            self.balance -= 1;
            self.withdrawn += 1;
        }
        if let Some(to) = plan.effects[usize::from(me)] {
            let seq = self.sent;
            self.sent += 1;
            self.outbox.push(seq);
            out.sent.push(self.frame(me, to, Msg::Effect(seq)));
        }
        self.settle(plan, me, out);
    }

    /// Frame `e` arrives.
    pub fn receive(&mut self, plan: &Plan, me: Obj, e: &Envelope, out: &mut Out) {
        self.unsaved.clear();
        if e.msg.is_joint() {
            self.counter = self.counter.max(e.counter);
            self.heard = self.heard.max(e.heard);
        }
        match e.msg {
            Msg::Leg(leg) => self.on_leg(plan, me, e.from, leg, out),
            Msg::Answer {
                id,
                of,
                answer,
                holds,
            } => self.on_answer(plan, me, e.from, id, of, answer, holds, out),
            Msg::Ended(id) | Msg::Room(id) => self.ended(e.from, id),
            Msg::Effect(seq) => {
                if !self.taken.contains(&(e.from, seq)) {
                    self.taken.push((e.from, seq));
                }
                out.sent.push(self.frame(me, e.from, Msg::Ack(seq)));
            }
            Msg::Ack(seq) => self.outbox.retain(|&s| s != seq),
        }
        self.settle(plan, me, out);
    }

    fn on_leg(&mut self, plan: &Plan, me: Obj, from: Obj, leg: Leg, out: &mut Out) {
        self.hold(leg.id, plan.origin(leg.id.action), Answer::Pledged);
        self.abort_earlier(plan, me, leg.id, out);
        if let Some(r) = self.records.get(&leg.id) {
            let holds = self.holds(leg.id);
            let (id, answer) = (leg.id, r.answer);
            let msg = Msg::Answer {
                id,
                of: me,
                answer,
                holds,
            };
            out.sent.push(self.frame(me, from, msg));
            return;
        }
        if (self.room.iter().chain(&self.queue)).any(|l| l.id == leg.id) {
            return;
        }
        self.place(plan, me, leg, out);
    }

    /// A leg that has no answer yet is admitted if its account has room
    /// here and no older leg waits for it. Otherwise it is refused by rank
    /// if it meets an older pledge, waits for room if a younger action
    /// holds some or an older leg waits for it, and is refused for room if
    /// only older ones hold it: room never reorders actions. Whether it
    /// left the queue of legs that wait for room.
    fn place(&mut self, plan: &Plan, me: Obj, leg: Leg, out: &mut Out) -> bool {
        let older = self.busy == Busy::No && self.pledge.is_some_and(|p| rank(&p) < rank(&leg));
        if older || self.has_room_for(plan, leg.id.action, leg.rank()) {
            self.admit(plan, me, leg, out);
            return true;
        }
        // Room that an older leg waits for goes to it first, in this step.
        let behind = self.has_room(plan, leg.id.action);
        let holders = self.holders(plan, plan.account(leg.id.action));
        let younger = holders.iter().any(|&h| h > leg.rank());
        if behind || younger {
            self.queue.push(leg);
            return false;
        }
        self.refuse_for_room(plan, me, leg, out);
        true
    }

    /// `no-room`: the holder saves the refusal for room, charged to the
    /// leg's link and naming its account, and sends it as any answer.
    fn refuse_for_room(&mut self, plan: &Plan, me: Obj, leg: Leg, out: &mut Out) {
        self.answer(plan, me, leg, Answer::Refused(Why::Room), out);
    }

    /// Sends `joint-room` for each refusal for room saved here whose
    /// account has room again, once since the holder took the object or a
    /// link to the refused action's object opened.
    fn tell_room(&mut self, plan: &Plan, me: Obj, out: &mut Out) {
        let owed: Vec<Id> = (self.records.iter())
            .filter(|(_, r)| r.answer == Answer::Refused(Why::Room))
            .map(|(&id, _)| id)
            .filter(|id| !self.told.contains(id) && self.has_room(plan, id.action))
            .collect();
        for id in owed {
            self.told.push(id);
            let origin = plan.origin(id.action);
            out.sent.push(self.frame(me, origin, Msg::Room(id)));
        }
    }

    /// A leg of attempt `id` tells this holder that the action's earlier
    /// attempts aborted, since the origin sends it only after their
    /// outcome: their legs leave the room, and a pledge of one is released.
    fn abort_earlier(&mut self, plan: &Plan, me: Obj, id: Id, out: &mut Out) {
        let earlier = |k: &Id| k.action == id.action && k.attempt < id.attempt;
        self.room.retain(|l| !earlier(&l.id));
        self.queue.retain(|l| !earlier(&l.id));
        let open: Vec<Id> = (self.records.iter())
            .filter(|(k, r)| earlier(k) && r.outcome.is_none())
            .map(|(&k, _)| k)
            .collect();
        for k in open {
            if let Some(r) = self.records.get_mut(&k) {
                r.outcome = Some(false);
            }
            let held = self.held.get(&k).cloned().unwrap_or_default();
            self.finish(plan, me, k, false, &held, out);
        }
    }

    /// A leg that has no answer yet meets the object: it waits for a lull,
    /// waits for a younger action's pledge, or is refused at once by an
    /// older one's.
    fn admit(&mut self, plan: &Plan, me: Obj, leg: Leg, out: &mut Out) {
        if self.busy != Busy::No {
            self.room.push(leg);
            return;
        }
        if let Some(p) = self.pledge {
            let older = rank(&p) < rank(&leg);
            if older {
                self.answer(plan, me, leg, Answer::Refused(Why::Rank(p.id)), out);
                return;
            }
        }
        self.room.push(leg);
    }

    /// The holder saves its answer for `leg`, then sends it to every other
    /// participant: the origin sends its legs, which carry its pledge.
    fn answer(&mut self, plan: &Plan, me: Obj, leg: Leg, answer: Answer, out: &mut Out) {
        self.save(leg, answer);
        self.hold(leg.id, me, answer);
        self.send_answer(plan, me, leg, answer, out);
        let origin = plan.origin(leg.id.action);
        if me == origin
            && answer == Answer::Pledged
            && let Some(a) = self.begun.get_mut(&leg.id.action)
        {
            a.stage = Stage::Open;
        }
    }

    /// Saves the answer for `leg`, and a pledge as the object's pledge.
    fn save(&mut self, leg: Leg, answer: Answer) {
        let record = Record {
            ticket: leg.ticket,
            answer,
            outcome: None,
        };
        self.records.insert(leg.id, record);
        if answer == Answer::Pledged {
            self.pledge = Some(leg);
        }
    }

    /// Sends the answer for `leg` to every other participant.
    fn send_answer(&self, plan: &Plan, me: Obj, leg: Leg, answer: Answer, out: &mut Out) {
        let origin = plan.origin(leg.id.action);
        let holds = self.holds(leg.id);
        let others: Vec<Obj> = plan.parts(leg.id.action).filter(|&p| p != me).collect();
        for to in others {
            let msg = if me != origin {
                Msg::Answer {
                    id: leg.id,
                    of: me,
                    answer,
                    holds,
                }
            } else if answer == Answer::Pledged {
                Msg::Leg(leg)
            } else {
                continue;
            };
            out.sent.push(self.frame(me, to, msg));
        }
    }

    fn judge(&mut self, plan: &Plan, me: Obj, leg: Leg, out: &mut Out) {
        let enough = self.balance + plan.delta(leg.id.action, me) >= 0;
        let answer = if enough {
            Answer::Pledged
        } else {
            Answer::Refused(Why::Method)
        };
        self.answer(plan, me, leg, answer, out);
    }

    #[expect(clippy::too_many_arguments, reason = "one answer frame's fields")]
    fn on_answer(
        &mut self,
        plan: &Plan,
        me: Obj,
        from: Obj,
        id: Id,
        of: Obj,
        answer: Answer,
        holds: u8,
        out: &mut Out,
    ) {
        self.hold(id, of, answer);
        let lacks = self.holds(id) & !holds;
        if lacks != 0 {
            self.send_answers(plan, me, from, id, lacks, out);
        }
    }

    /// Sends `to` the answers it lacks that this holder holds.
    fn send_answers(&self, plan: &Plan, me: Obj, to: Obj, id: Id, lacks: u8, out: &mut Out) {
        let Some(held) = self.held.get(&id) else {
            return;
        };
        let holds = held.mask();
        for of in plan.parts(id.action).filter(|&o| lacks & bit(o) != 0) {
            let answer = match held.refused.iter().find(|&&(o, _)| o == of) {
                Some(&(_, why)) => Answer::Refused(why),
                None => Answer::Pledged,
            };
            let msg = Msg::Answer {
                id,
                of,
                answer,
                holds,
            };
            out.sent.push(self.frame(me, to, msg));
        }
    }

    /// Computes the outcome of attempt `id` once its answers allow, and
    /// acts on it. Whether it did.
    fn conclude(&mut self, plan: &Plan, me: Obj, id: Id, out: &mut Out) -> bool {
        let Some(record) = self.records.get(&id) else {
            return false;
        };
        if record.outcome.is_some() {
            return false;
        }
        let held = self.held.get(&id).cloned().unwrap_or_default();
        let all = plan.mask(id.action);
        let commit = held.pledged == all;
        let abort = !held.refused.is_empty();
        if !commit && !abort {
            return false;
        }
        if let Some(r) = self.records.get_mut(&id) {
            r.outcome = Some(commit);
        }
        self.finish(plan, me, id, commit, &held, out);
        true
    }

    fn finish(&mut self, plan: &Plan, me: Obj, id: Id, commit: bool, held: &Held, out: &mut Out) {
        if self.pledge.is_some_and(|l| l.id == id) {
            self.pledge = None;
            if commit {
                self.balance += plan.delta(id.action, me);
                self.applied.push(id.action);
            }
            let refused: Vec<Id> = (self.records.iter())
                .filter(|(_, r)| r.answer == Answer::Refused(Why::Rank(id)))
                .map(|(&k, _)| k)
                .collect();
            for k in refused {
                self.tell_ended(plan, me, k, out);
            }
        }
        if plan.origin(id.action) == me {
            self.decide(id, commit, held);
        }
    }

    /// At the origin: the action committed, failed, or waits to go again.
    fn decide(&mut self, id: Id, commit: bool, held: &Held) {
        let Some(a) = self.begun.get_mut(&id.action) else {
            return;
        };
        if a.attempt != id.attempt {
            return;
        }
        if commit {
            a.stage = Stage::Committed;
            return;
        }
        if held.refused.iter().any(|&(_, why)| why == Why::Method) {
            a.stage = Stage::Failed;
            return;
        }
        a.stage = Stage::Refused;
    }

    /// Whether the refused attempt of `action` may go again: every
    /// participant answered it, or the origin refused its own leg and sent
    /// none, the notice came that every pledge that refused it ended and
    /// that room freed wherever it was refused for room, and the origin has
    /// room for its own answer.
    fn ready(&self, plan: &Plan, me: Obj, action: Act) -> bool {
        let Some(a) = self.begun.get(&action) else {
            return false;
        };
        if a.stage != Stage::Refused {
            return false;
        }
        let id = Id {
            action,
            attempt: a.attempt,
        };
        let held = self.held.get(&id).cloned().unwrap_or_default();
        let own = held.refused.iter().any(|&(o, _)| o == me);
        let all = own || held.mask() == plan.mask(action);
        let refused: Vec<Obj> = (held.refused.iter())
            .filter(|&&(_, why)| !matches!(why, Why::Method | Why::Room))
            .map(|&(o, _)| o)
            .collect();
        let noticed = refused.iter().filter(|&&o| a.noticed & bit(o) != 0).count();
        let every = noticed == refused.len();
        let roomed = (held.refused.iter())
            .filter(|&&(_, why)| why == Why::Room)
            .all(|&(o, _)| a.noticed & bit(o) != 0);
        let next = Id {
            action,
            attempt: a.attempt + 1,
        };
        all && every && roomed && self.has_room_for(plan, action, (a.ticket, next))
    }

    /// Tells the origin of attempt `refused` that what refused it here ended.
    fn tell_ended(&mut self, plan: &Plan, me: Obj, refused: Id, out: &mut Out) {
        let origin = plan.origin(refused.action);
        if origin == me {
            self.ended(me, refused);
        } else {
            out.sent.push(self.frame(me, origin, Msg::Ended(refused)));
        }
    }

    /// The notice came from participant `from` that what refused attempt
    /// `id` there ended.
    fn ended(&mut self, from: Obj, id: Id) {
        let Some(a) = self.begun.get_mut(&id.action) else {
            return;
        };
        if a.attempt == id.attempt {
            a.noticed |= bit(from);
        }
    }

    /// The action goes again, as its next attempt with the same ticket, or
    /// ends at its call's deadline.
    fn retry(&mut self, plan: &Plan, me: Obj, action: Act, out: &mut Out) {
        let Some(a) = self.begun.get_mut(&action) else {
            return;
        };
        if a.attempt >= plan.attempts {
            a.stage = Stage::Deadline;
            return;
        }
        let refused = Id {
            action,
            attempt: a.attempt,
        };
        out.retried.push(refused);
        a.attempt += 1;
        a.stage = Stage::Waiting;
        a.noticed = 0;
        let id = Id {
            action,
            attempt: a.attempt,
        };
        let leg = Leg {
            id,
            ticket: a.ticket,
        };
        self.admit(plan, me, leg, out);
    }

    /// Serves the room in a lull with no pledge, the oldest leg first,
    /// computes every outcome the answers held allow, and starts every
    /// retry that may go, until nothing moves.
    fn settle(&mut self, plan: &Plan, me: Obj, out: &mut Out) {
        loop {
            let mut moved = false;
            if self.free() && !self.room.is_empty() {
                let mut room = std::mem::take(&mut self.room);
                let oldest = room.iter().map(Leg::rank).min();
                room.sort_by_key(rank);
                let first = room.remove(0);
                out.unserved |= Some(first.rank()) != oldest;
                self.judge(plan, me, first, out);
                for leg in room {
                    self.admit(plan, me, leg, out);
                }
                moved = true;
            }
            // Room that freed goes to the legs that wait for it, oldest
            // first, in this step.
            let mut queue = std::mem::take(&mut self.queue);
            queue.sort_by_key(rank);
            for leg in queue {
                moved |= self.place(plan, me, leg, out);
            }
            let open: Vec<Id> = (self.records.iter())
                .filter(|(_, r)| r.outcome.is_none())
                .map(|(&id, _)| id)
                .collect();
            for id in open {
                moved |= self.conclude(plan, me, id, out);
            }
            let ready: Vec<Act> = (self.begun.keys().copied())
                .filter(|&a| self.ready(plan, me, a))
                .collect();
            for a in ready {
                self.retry(plan, me, a, out);
                moved = true;
            }
            if !moved {
                break;
            }
        }
        self.tell_room(plan, me, out);
    }

    /// A new holder takes the object over: it loads what was saved, and
    /// what the former holder kept in memory is gone. Its worker's counter
    /// starts at the highest ticket saved with the object.
    pub fn hand_over(&mut self, plan: &Plan, me: Obj, out: &mut Out) {
        self.epoch += 1;
        self.busy = Busy::No;
        self.room.clear();
        self.queue.clear();
        self.told.clear();
        self.held.clear();
        for id in std::mem::take(&mut self.unsaved) {
            self.records.remove(&id);
            if self.pledge.is_some_and(|l| l.id == id) {
                self.pledge = None;
            }
        }
        for a in self.begun.values_mut() {
            a.noticed = 0;
        }
        let tickets = self.records.values().map(|r| r.ticket);
        let saved = tickets.chain(self.begun.values().map(|a| a.ticket)).max();
        let saved = saved.unwrap_or(0);
        self.counter = saved;
        // What the new worker has heard of, for the checks, is what it
        // loads, whatever its counter.
        self.heard = saved;
        let own: Vec<(Id, Answer)> = self.records.iter().map(|(&id, r)| (id, r.answer)).collect();
        for (id, answer) in own {
            self.hold(id, me, answer);
        }
        let waiting: Vec<Leg> = (self.begun.iter())
            .filter(|(_, a)| a.stage == Stage::Waiting)
            .map(|(&action, a)| Leg {
                id: Id {
                    action,
                    attempt: a.attempt,
                },
                ticket: a.ticket,
            })
            .collect();
        self.room.extend(waiting);
        self.settle(plan, me, out);
    }

    /// Sends `to` again what it may lack, on a new holder at either end or
    /// a link that opens again: the saved answers of the actions it shares,
    /// the legs of the attempts it pledged and that `to` has not answered,
    /// whatever their stage, the notices of what ended here, the
    /// `joint-room` of each of its refusals for room whose account has room,
    /// and the consequences it has not acknowledged. To itself, the notices
    /// alone.
    pub fn resend(&mut self, plan: &Plan, me: Obj, to: Obj, out: &mut Out) {
        self.unsaved.clear();
        let mut ended = Vec::new();
        for (&id, r) in &self.records {
            if to != me && plan.mask(id.action) & bit(to) != 0 {
                let msg = Msg::Answer {
                    id,
                    of: me,
                    answer: r.answer,
                    holds: self.holds(id),
                };
                out.sent.push(self.frame(me, to, msg));
            }
            if let Answer::Refused(why) = r.answer
                && plan.origin(id.action) == to
                && matches!(why, Why::Rank(_) | Why::Busy)
                && !self.is_open(why)
            {
                ended.push(id);
            }
        }
        for (&action, a) in &self.begun {
            let id = Id {
                action,
                attempt: a.attempt,
            };
            let lacks = self.holds(id) & bit(to) == 0;
            let pledged = (self.records.get(&id)).is_some_and(|r| r.answer == Answer::Pledged);
            if pledged && to != me && plan.mask(action) & bit(to) != 0 && lacks {
                let leg = Leg {
                    id,
                    ticket: a.ticket,
                };
                out.sent.push(self.frame(me, to, Msg::Leg(leg)));
            }
        }
        if plan.effects[usize::from(me)] == Some(to) {
            for &seq in &self.outbox {
                out.sent.push(self.frame(me, to, Msg::Effect(seq)));
            }
        }
        for id in ended {
            self.tell_ended(plan, me, id, out);
        }
        self.told.retain(|id| plan.origin(id.action) != to);
        self.settle(plan, me, out);
    }
}
