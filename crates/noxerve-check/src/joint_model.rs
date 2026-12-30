//! A Stateright model of joint actions across keyed objects
//! (docs/as-of.md, section 6), over the joint-action machine of each
//! object's holder ([`object`]).
//!
//! # What is modelled
//!
//! - **Objects and holders.** Each object has one holder at a time, under
//!   an epoch. A handover is one step: the new holder loads the saved
//!   balance, open pledge, answers, attempts and outbox together, and what
//!   the former holder kept in memory is gone, its room, the answers it
//!   held, a notice it had, an intake under way. Its worker is new, and its
//!   ticket counter starts at the highest ticket saved with the object.
//!   The hold itself is the hold model's: here a handover is serial by
//!   construction, and every other holder learns of it in the same step.
//! - **Frames.** Any frame in flight may arrive next, so every order is
//!   explored. A frame may arrive twice. A link may close, which loses every
//!   frame in flight on it, and both ends send again what the other may
//!   lack when it opens. A handover closes the former holder's links, since
//!   a holder takes joint frames only from an object's current holder. An
//!   answer that comes before its leg may be dropped, as room is short.
//! - **Tickets.** Each worker's counter is a number, and a frame of a joint
//!   action carries it. With a bounded number of actions the numbers stay
//!   small, so tickets enter the state by their values.
//! - **Calls.** The environment admits each joint call once its origin is
//!   free and has room for its answer, and an ordinary call, which
//!   withdraws what it can and may leave a consequence, once its object is
//!   free.
//! - **Room by age.** In some plans, limited accounts each have room
//!   for one answer at each object. Admitting a leg reserves its answer's
//!   room, which frees at the answer's outcome. A leg with no room waits,
//!   charged to its link, while a younger action holds some of that room,
//!   and is refused for room, a refusal saved as every answer is, once
//!   only older ones do.
//!
//! Every run is finite: the actions, their attempts up to the call's
//! deadline, the ordinary calls and the faults are bounded. So a state from
//! which nothing but a fault can happen is the end of a run in which links
//! stay up, and every such state must have every action ended.
//!
//! # Properties
//!
//! Those of docs/as-of.md, section 10, and the bound on retries that the
//! liveness argument of section 6 gives, checked as an invariant: no action
//! reaches its call's deadline.

pub mod frames;
pub mod object;
pub mod plan;

use std::collections::BTreeMap;

use stateright::{Fairness, Model, Property};

use crate::flight::Pool;
use frames::{Act, Answer, Envelope, Id, Msg, Obj, Why};
use object::{Busy, Object, Out, Stage};
use plan::Plan;

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    /// The objects, with their holders.
    pub objects: Vec<Object>,
    /// The frames in flight.
    pub net: Pool<Envelope>,
    /// Links that may still close.
    pub losses: u8,
    /// Frames that may still arrive twice.
    pub duplicates: u8,
    /// Handovers still to come.
    pub handovers: u8,
    /// Early answers that may still be dropped for room.
    pub drops: u8,
    /// The ticket each action took when it began, or 0 before.
    pub tickets: Vec<u8>,
    /// A retry began while everything that refused its attempt was still
    /// under way.
    pub early: bool,
    /// An action began with a ticket no higher than one its worker had
    /// heard of.
    pub overtook: bool,
    /// A saved answer, or a saved outcome, changed or went.
    pub changed: bool,
    /// A lull served a leg other than the oldest waiting.
    pub unserved: bool,
    /// A leg was refused for room while a younger action held some of it,
    /// from before the step to after it.
    pub young: bool,
    /// A step gave an account's room at an object to an action younger
    /// than a leg of that account still waiting there for room.
    pub ahead: bool,
    /// The first pledge a handover moved, and its object.
    pub carried: Option<(Obj, Id)>,
}

/// One step of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// The call of an action arrives at its origin, and begins.
    Start(Act),
    /// A frame arrives.
    Deliver(Envelope),
    /// A frame arrives, and stays in flight to arrive again.
    Duplicate(Envelope),
    /// The link of a frame closes, and opens again.
    Lose(Envelope),
    /// An object moves to a new holder.
    Handover(Obj),
    /// An answer that came before its leg is dropped, room being short.
    Drop(Envelope),
    /// An ordinary call begins its intake.
    Call(Obj),
    /// The ordinary call's revision is saved.
    Save(Obj),
}

/// The model of one plan.
#[derive(Clone, Debug)]
pub struct JointModel {
    /// The configuration.
    pub plan: Plan,
}

impl JointModel {
    /// The model of `plan`.
    pub fn new(plan: Plan) -> Self {
        JointModel { plan }
    }

    fn absorb(w: &mut World, out: Out) {
        for e in out.sent {
            w.net.insert(e);
        }
        w.unserved |= out.unserved;
        for (a, ticket, heard) in out.began {
            w.tickets[usize::from(a)] = ticket;
            w.overtook |= ticket <= heard;
        }
        for id in out.retried {
            // Whether anything that refused the attempt, wherever it was
            // refused, is still under way.
            w.early |= w.objects.iter().any(|o| {
                (o.records.get(&id)).is_some_and(|r| match r.answer {
                    Answer::Refused(Why::Method) | Answer::Pledged => false,
                    Answer::Refused(why) => o.is_open(why),
                })
            });
        }
    }

    /// Drops every frame in flight between `a` and `b`.
    fn close(w: &mut World, a: Obj, b: Obj) {
        let lost: Vec<Envelope> = (w.net.all())
            .filter(|e| (e.from, e.to) == (a, b) || (e.from, e.to) == (b, a))
            .copied()
            .collect();
        for e in &lost {
            w.net.remove(e);
        }
    }

    /// What a step did to the room of each limited account at each object,
    /// for the checks: whether a leg it refused for room met a younger
    /// action that held some of that room from before the step to after
    /// it, and whether it gave room to an action younger than a leg still
    /// waiting there for it.
    fn watch_room(&self, before: &World, w: &mut World) {
        let plan = &self.plan;
        for (b, a) in before.objects.iter().zip(&w.objects) {
            for (&id, r) in &a.records {
                if r.answer != Answer::Refused(Why::Room) || b.records.contains_key(&id) {
                    continue;
                }
                let account = plan.account(id.action);
                let after = room_of(self, a, account);
                let mut kept = room_of(self, b, account)
                    .into_iter()
                    .filter(|h| after.contains(h));
                let rank = (r.ticket, id);
                w.young |= kept.any(|h| h > rank || h.1.action == id.action);
            }
            let accounts = plan.accounts.iter().copied().filter(|&c| c != 0);
            for account in accounts {
                let earlier = room_of(self, b, account);
                let new: Vec<(u8, Id)> = (room_of(self, a, account).into_iter())
                    .filter(|h| !earlier.contains(h))
                    .collect();
                let oldest = (a.queue.iter())
                    .filter(|l| plan.account(l.id.action) == account)
                    .map(|l| l.rank())
                    .min();
                w.ahead |= oldest.is_some_and(|q| new.iter().any(|&h| h > q));
            }
        }
    }

    /// Whether every action ended, committed or refused by a leg's own
    /// method, every pledge and record is settled, every participant of a
    /// committed attempt saved its commit, and every consequence was taken
    /// and acknowledged.
    pub fn done(&self, w: &World) -> bool {
        let plan = &self.plan;
        let ended = (0..plan.actions.len()).all(|a| {
            let origin = &w.objects[usize::from(plan.origin(a as Act))];
            origin
                .begun
                .get(&(a as Act))
                .is_some_and(|t| matches!(t.stage, Stage::Committed | Stage::Failed))
        });
        let settled = w.objects.iter().all(|o| {
            o.pledge.is_none()
                && o.room.is_empty()
                && o.outbox.is_empty()
                && o.records.values().all(|r| r.outcome.is_some())
        });
        let taken = w.objects.iter().enumerate().all(|(i, o)| {
            let Some(to) = plan.effects[i] else {
                return true;
            };
            (0..o.sent).all(|seq| w.objects[usize::from(to)].taken.contains(&(i as Obj, seq)))
        });
        let everywhere = w.objects.iter().all(|o| {
            (o.records.iter()).all(|(&id, r)| {
                r.outcome != Some(true)
                    || plan.parts(id.action).all(|p| {
                        let records = &w.objects[usize::from(p)].records;
                        records.get(&id).is_some_and(|q| q.outcome == Some(true))
                    })
            })
        });
        ended && settled && taken && everywhere
    }

    /// Whether a step other than a fault can happen.
    fn moves(&self, w: &World) -> bool {
        let mut actions = Vec::new();
        self.actions(w, &mut actions);
        actions.iter().any(|a| {
            matches!(
                a,
                Action::Start(_) | Action::Deliver(_) | Action::Call(_) | Action::Save(_)
            )
        })
    }
}

impl Model for JointModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let plan = &self.plan;
        let objects = (0..plan.objects()).map(|o| Object::new(plan, o as Obj));
        vec![World {
            objects: objects.collect(),
            net: Pool::default(),
            losses: plan.losses,
            duplicates: plan.duplicates,
            handovers: plan.handovers,
            drops: plan.drops,
            tickets: vec![0; plan.actions.len()],
            early: false,
            overtook: false,
            changed: false,
            unserved: false,
            young: false,
            ahead: false,
            carried: None,
        }]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        let plan = &self.plan;
        for (a, t) in plan.actions.iter().enumerate() {
            let origin = &w.objects[usize::from(plan.origin(a as Act))];
            let after = t.after.is_none_or(|b| {
                let first = &w.objects[usize::from(plan.origin(b))];
                (first.begun.get(&b)).is_some_and(|x| {
                    matches!(x.stage, Stage::Committed | Stage::Failed | Stage::Deadline)
                })
            });
            if w.tickets[a] == 0 && after && origin.admits_joint(plan, a as Act) {
                actions.push(Action::Start(a as Act));
            }
        }
        for e in w.net.all() {
            if w.objects[usize::from(e.to)].takes(e) {
                actions.push(Action::Deliver(*e));
                if w.duplicates > 0 {
                    actions.push(Action::Duplicate(*e));
                }
            }
            if w.losses > 0 {
                actions.push(Action::Lose(*e));
            }
            if w.drops > 0 && w.objects[usize::from(e.to)].may_drop(e) {
                actions.push(Action::Drop(*e));
            }
        }
        for (o, object) in w.objects.iter().enumerate() {
            let o = o as Obj;
            if w.handovers > 0 {
                actions.push(Action::Handover(o));
            }
            if object.admits_call() {
                actions.push(Action::Call(o));
            }
            if object.busy == Busy::Call {
                actions.push(Action::Save(o));
            }
        }
    }

    fn next_state(&self, before: &World, action: Action) -> Option<World> {
        let plan = &self.plan;
        let mut w = before.clone();
        let mut out = Out::default();
        match action {
            Action::Start(a) => {
                let o = plan.origin(a);
                w.objects[usize::from(o)].start(plan, o, a, &mut out);
            }
            Action::Deliver(e) | Action::Duplicate(e) => {
                if matches!(action, Action::Deliver(_)) {
                    w.net.remove(&e);
                } else {
                    w.duplicates -= 1;
                }
                w.objects[usize::from(e.to)].receive(plan, e.to, &e, &mut out);
            }
            Action::Drop(e) => {
                w.drops -= 1;
                w.net.remove(&e);
            }
            Action::Lose(e) => {
                w.losses -= 1;
                Self::close(&mut w, e.from, e.to);
                w.objects[usize::from(e.from)].resend(plan, e.from, e.to, &mut out);
                w.objects[usize::from(e.to)].resend(plan, e.to, e.from, &mut out);
            }
            Action::Handover(o) => {
                w.handovers -= 1;
                if let (None, Some(l)) = (w.carried, w.objects[usize::from(o)].pledge) {
                    w.carried = Some((o, l.id));
                }
                for p in 0..plan.objects() as Obj {
                    Self::close(&mut w, o, p);
                }
                w.objects[usize::from(o)].hand_over(plan, o, &mut out);
                for p in 0..plan.objects() as Obj {
                    if p != o {
                        w.objects[usize::from(p)].resend(plan, p, o, &mut out);
                    }
                    w.objects[usize::from(o)].resend(plan, o, p, &mut out);
                }
            }
            Action::Call(o) => w.objects[usize::from(o)].call(),
            Action::Save(o) => w.objects[usize::from(o)].save_call(plan, o, &mut out),
        }
        Self::absorb(&mut w, out);
        w.changed |= changed(before, &w);
        self.watch_room(before, &mut w);
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        let mut properties = vec![
            Property::always("a_joint_action_commits_everywhere_or_nowhere", all_or_none),
            Property::always("a_committed_leg_is_applied", applied),
            Property::always("no_leg_takes_effect_twice", once),
            Property::always("joint_actions_take_one_order_at_every_object", one_order),
            Property::always("value_is_conserved_across_transfers", conserved),
            Property::always(
                "every_wait_points_to_a_younger_action_a_save_or_a_lull",
                waits,
            ),
            Property::always("only_an_older_action_refuses_a_leg", older_refuses),
            Property::always(
                "no_leg_is_refused_for_an_apply_or_a_save",
                |_, w: &World| {
                    (w.objects.iter()).all(|o| {
                        (o.records.values()).all(|r| r.answer != Answer::Refused(Why::Busy))
                    })
                },
            ),
            Property::always(
                "an_object_keeps_room_for_every_answer_it_admitted",
                room_kept,
            ),
            Property::always(
                "freed_room_goes_to_the_oldest_waiting_leg",
                |_, w: &World| !w.ahead,
            ),
            Property::always(
                "a_leg_waits_for_room_only_while_it_is_full",
                full_while_waiting,
            ),
            Property::always(
                "an_older_attempt_refuses_an_action_once_at_each_object",
                refused_once,
            ),
            Property::always("no_other_action_refuses_the_oldest", oldest),
            Property::always("the_oldest_waiting_leg_is_served_first", |_, w: &World| {
                !w.unserved
            }),
            Property::always("a_pledge_is_kept_until_its_outcome", pledges_kept),
            Property::always("a_saved_answer_never_changes", |_, w: &World| !w.changed),
            Property::always("a_retry_keeps_its_ticket", tickets_kept),
            Property::always(
                "a_retry_starts_only_after_every_pledge_that_refused_it_ended",
                |_, w: &World| !w.early,
            ),
            Property::always(
                "an_action_begun_after_hearing_of_another_is_younger",
                |_, w: &World| !w.overtook,
            ),
            Property::always("a_consequence_runs_once", consequences_once),
            Property::always("no_action_reaches_its_deadline", no_deadline),
            Property::always(
                "every_joint_action_ends_once_its_objects_have_holders",
                |m: &Self, w: &World| m.done(w) || m.moves(w),
            ),
            Property::sometimes("a_retry_commits", |_, w: &World| {
                w.objects.iter().any(|o| {
                    (o.begun.values()).any(|a| a.stage == Stage::Committed && a.attempt > 1)
                })
            }),
            Property::sometimes("a_leg_waits_for_a_younger_action", |_, w: &World| {
                w.objects
                    .iter()
                    .any(|o| o.pledge.is_some() && !o.room.is_empty())
            }),
            Property::sometimes("a_pledge_moved_by_a_handover_is_applied", |_, w: &World| {
                w.carried.is_some_and(|(o, id)| {
                    let object = &w.objects[usize::from(o)];
                    let commit = (object.records.get(&id)).is_some_and(|r| r.outcome == Some(true));
                    commit && object.applied.contains(&id.action)
                })
            }),
            Property::sometimes(
                "every_action_ends_after_a_link_closes",
                |m: &Self, w: &World| w.losses < m.plan.losses && m.done(w),
            ),
            Property::sometimes(
                "every_action_ends_after_a_frame_twice",
                |m: &Self, w: &World| w.duplicates < m.plan.duplicates && m.done(w),
            ),
            Property::sometimes(
                "every_action_ends_after_an_answer_is_dropped",
                |m: &Self, w: &World| w.drops < m.plan.drops && m.done(w),
            ),
            Property::sometimes("an_action_fails_by_its_methods_refusal", |_, w: &World| {
                (w.objects.iter()).any(|o| o.begun.values().any(|a| a.stage == Stage::Failed))
            }),
            Property::sometimes("a_leg_waits_for_a_save", |_, w: &World| {
                (w.objects.iter()).any(|o| o.busy == Busy::Call && !o.room.is_empty())
            }),
            Property::sometimes("a_consequence_is_taken_after_a_handover", |_, w: &World| {
                let moved = w.objects.iter().any(|o| o.epoch > 0);
                moved && w.objects.iter().any(|o| !o.taken.is_empty())
            }),
            Property::sometimes(
                "a_worker_takes_a_ticket_above_its_own_count",
                above_own_count,
            ),
            Property::sometimes(
                "a_retry_meets_a_pledge_of_its_earlier_attempt",
                |_, w: &World| {
                    w.net.all().any(|e| match e.msg {
                        Msg::Leg(l) => w.objects[usize::from(e.to)].pledge.is_some_and(|p| {
                            p.id.action == l.id.action && p.id.attempt < l.id.attempt
                        }),
                        _ => false,
                    })
                },
            ),
            Property::sometimes("two_legs_wait_behind_one_pledge", |_, w: &World| {
                (w.objects.iter()).any(|o| o.pledge.is_some() && o.room.len() >= 2)
            }),
            Property::sometimes("a_leg_is_refused_for_room", |_, w: &World| {
                (w.objects.iter())
                    .any(|o| (o.records.values()).any(|r| r.answer == Answer::Refused(Why::Room)))
            }),
            Property::sometimes("a_leg_waits_for_room", |_, w: &World| {
                w.objects.iter().any(|o| !o.queue.is_empty())
            }),
            Property::sometimes("every_action_commits", |m: &Self, w: &World| {
                (0..m.plan.actions.len()).all(|a| {
                    let origin = &w.objects[usize::from(m.plan.origin(a as Act))];
                    (origin.begun.get(&(a as Act))).is_some_and(|t| t.stage == Stage::Committed)
                })
            }),
        ];
        if self.plan.lasso {
            properties.push(Property::eventually(
                "every_run_ends_with_every_joint_action_ended",
                |m: &Self, w: &World| m.done(w),
            ));
        }
        properties
    }

    fn fairness(&self) -> Vec<Fairness<Self>> {
        vec![Fairness::weak(|_, a: &Action| {
            matches!(
                a,
                Action::Start(_) | Action::Deliver(_) | Action::Call(_) | Action::Save(_)
            )
        })]
    }
}

/// No attempt commits at one object and aborts at another.
fn all_or_none(_: &JointModel, w: &World) -> bool {
    let mut seen: BTreeMap<Id, bool> = BTreeMap::new();
    for o in &w.objects {
        for (&id, r) in &o.records {
            if let Some(commit) = r.outcome
                && *seen.entry(id).or_insert(commit) != commit
            {
                return false;
            }
        }
    }
    true
}

/// No object applies a leg of one action twice.
fn once(_: &JointModel, w: &World) -> bool {
    (w.objects.iter())
        .all(|o| (1..o.applied.len()).all(|i| !o.applied[..i].contains(&o.applied[i])))
}

/// The actions applied take one order at every object: the relation
/// "applied before, at some object" has no cycle, of any length.
fn one_order(_: &JointModel, w: &World) -> bool {
    let mut edges: Vec<(Act, Act)> = Vec::new();
    for o in &w.objects {
        for (i, &x) in o.applied.iter().enumerate() {
            edges.extend(o.applied[i + 1..].iter().map(|&y| (x, y)));
        }
    }
    // Every pair the relation leads from one to the other, through any
    // number of objects.
    let mut reach = edges.clone();
    loop {
        let mut more: Vec<(Act, Act)> = Vec::new();
        for &(a, b) in &reach {
            for &(c, d) in &edges {
                if b == c && !reach.contains(&(a, d)) && !more.contains(&(a, d)) {
                    more.push((a, d));
                }
            }
        }
        if more.is_empty() {
            break;
        }
        reach.extend(more);
    }
    reach.iter().all(|&(a, b)| a != b)
}

/// Every object that saved the commit of an attempt applied its leg.
fn applied(_: &JointModel, w: &World) -> bool {
    w.objects.iter().all(|o| {
        (o.records.iter()).all(|(id, r)| r.outcome != Some(true) || o.applied.contains(&id.action))
    })
}

/// Whether a saved answer or a saved outcome changed or went between two
/// states. An outcome may only be found.
fn changed(before: &World, after: &World) -> bool {
    (before.objects.iter().zip(&after.objects)).any(|(b, a)| {
        b.records.iter().any(|(id, r)| match a.records.get(id) {
            None => true,
            Some(s) => s.answer != r.answer || (r.outcome.is_some() && s.outcome != r.outcome),
        })
    })
}

/// Some action took a ticket above what its origin's worker counted of its
/// own: the worker raised its counter from a frame.
fn above_own_count(m: &JointModel, w: &World) -> bool {
    let plan = &m.plan;
    (0..plan.actions.len()).any(|a| {
        let origin = plan.origin(a as Act);
        let own = (0..plan.actions.len())
            .filter(|&b| plan.origin(b as Act) == origin && w.tickets[b] != 0)
            .count();
        let start = usize::from(plan.counters[usize::from(origin)]);
        usize::from(w.tickets[a]) > start + own
    })
}

/// No balance goes below 0, and the balances, what calls withdrew and the
/// legs still to apply of the actions that committed somewhere add up to
/// the balances at the start.
fn conserved(m: &JointModel, w: &World) -> bool {
    let plan = &m.plan;
    if w.objects.iter().any(|o| o.balance < 0) {
        return false;
    }
    let start: i32 = plan.balances.iter().map(|&b| i32::from(b)).sum();
    let mut total: i32 = (w.objects.iter())
        .map(|o| i32::from(o.balance) + i32::from(o.withdrawn))
        .sum();
    for (a, t) in plan.actions.iter().enumerate() {
        let a = a as Act;
        let committed = (w.objects.iter())
            .flat_map(|o| o.records.iter())
            .find(|(id, r)| id.action == a && r.outcome == Some(true))
            .map(|(&id, _)| id);
        let Some(id) = committed else {
            continue;
        };
        for &(o, delta) in &t.legs {
            let object = &w.objects[usize::from(o)];
            let aborted = object
                .records
                .get(&id)
                .is_some_and(|r| r.outcome == Some(false));
            if !object.applied.contains(&a) && !aborted {
                total += i32::from(delta);
            }
        }
    }
    total == start
}

/// A leg waits only for an ordinary call's apply and save to end, for the
/// outcome of a younger action's pledge, or, for room, for what a younger
/// action holds of it.
fn waits(m: &JointModel, w: &World) -> bool {
    w.objects.iter().all(|o| {
        let admitted = (o.room.iter())
            .all(|leg| o.busy == Busy::Call || o.pledge.is_some_and(|p| p.rank() > leg.rank()));
        let queued = o.queue.iter().all(|leg| {
            let holders = room_of(m, o, m.plan.account(leg.id.action));
            holders.iter().any(|&h| h > leg.rank())
        });
        admitted && queued
    })
}

/// The rank of attempt `id` by the ticket its action took when it began.
fn rank_of(w: &World, id: Id) -> (u8, Id) {
    (w.tickets[usize::from(id.action)], id)
}

/// Every refusal by rank names an older action's attempt, never one of
/// its own, and every refusal for room was made while only older actions
/// held that room.
fn older_refuses(_: &JointModel, w: &World) -> bool {
    !w.young
        && w.objects.iter().all(|o| {
            o.records.iter().all(|(&id, r)| match r.answer {
                Answer::Refused(Why::Rank(b)) => {
                    b.action != id.action && rank_of(w, b) < rank_of(w, id)
                }
                Answer::Refused(Why::Busy | Why::Room | Why::Method) | Answer::Pledged => true,
            })
        })
}

/// What holds the room of `account` at `o`, read from its legs and
/// records: the legs admitted with their answers' room reserved, and the
/// answers but refusals for room whose outcome is not known, or that are
/// the origin's pledge of its current attempt while it lacks an answer.
fn room_of(m: &JointModel, o: &Object, account: u8) -> Vec<(u8, Id)> {
    let plan = &m.plan;
    let of = |a: Act| plan.account(a) == account;
    let mut ranks: Vec<(u8, Id)> = (o.room.iter())
        .filter(|l| of(l.id.action))
        .map(|l| l.rank())
        .collect();
    for (&id, r) in &o.records {
        let current = (o.begun.get(&id.action)).is_some_and(|a| a.attempt == id.attempt);
        let held = o.held.get(&id).map_or(0, |h| {
            (h.refused.iter()).fold(h.pledged, |m, &(p, _)| m | frames::bit(p))
        });
        let lacking = current && r.answer == Answer::Pledged && held != plan.mask(id.action);
        let open = r.outcome.is_none() || lacking;
        if of(id.action) && open && r.answer != Answer::Refused(Why::Room) {
            ranks.push((r.ticket, id));
        }
    }
    ranks
}

/// A leg waits for room at an object only while its account's room there
/// is full.
fn full_while_waiting(m: &JointModel, w: &World) -> bool {
    let room = usize::from(m.plan.room);
    w.objects
        .iter()
        .all(|o| (o.queue.iter()).all(|l| room_of(m, o, m.plan.account(l.id.action)).len() >= room))
}

/// No object holds more of a limited account's room than the account has
/// there.
fn room_kept(m: &JointModel, w: &World) -> bool {
    let room = usize::from(m.plan.room);
    let mut accounts = m.plan.accounts.iter().copied().filter(|&a| a != 0);
    room == 0 || accounts.all(|a| w.objects.iter().all(|o| room_of(m, o, a).len() <= room))
}

/// An attempt of an older action refuses the attempts of another action
/// at most once at each object: a retry waits until every pledge that
/// refused it ended.
fn refused_once(_: &JointModel, w: &World) -> bool {
    w.objects.iter().all(|o| {
        let refusals: Vec<(Act, Id)> = (o.records.iter())
            .filter_map(|(id, r)| match r.answer {
                Answer::Refused(Why::Rank(b)) => Some((id.action, b)),
                _ => None,
            })
            .collect();
        (1..refusals.len()).all(|i| !refusals[..i].contains(&refusals[i]))
    })
}

/// The oldest action that has begun is refused by no other action, by
/// rank or for room.
fn oldest(_: &JointModel, w: &World) -> bool {
    let begun = (0..w.tickets.len()).filter(|&a| w.tickets[a] != 0);
    let Some(first) = begun.min_by_key(|&a| (w.tickets[a], a)) else {
        return true;
    };
    w.objects.iter().all(|o| {
        o.records.iter().all(|(&id, r)| {
            let by_another = r.answer == Answer::Refused(Why::Room)
                || matches!(r.answer, Answer::Refused(Why::Rank(b)) if usize::from(b.action) != first);
            usize::from(id.action) != first || !by_another
        })
    })
}

/// An object holds every leg it pledged and has no outcome for as its
/// pledge: no handover, release or other leg takes it away.
fn pledges_kept(_: &JointModel, w: &World) -> bool {
    w.objects.iter().all(|o| {
        o.records.iter().all(|(&id, r)| {
            r.answer != Answer::Pledged
                || r.outcome.is_some()
                || o.pledge.is_some_and(|l| l.id == id)
        })
    })
}

/// Every attempt of an action, wherever it is, carries the ticket the
/// action took when it began.
fn tickets_kept(_: &JointModel, w: &World) -> bool {
    let kept = |a: Act, ticket: u8| w.tickets[usize::from(a)] == ticket;
    let frames = w.net.all().all(|e| match e.msg {
        Msg::Leg(l) => kept(l.id.action, l.ticket),
        _ => true,
    });
    frames
        && w.objects.iter().all(|o| {
            o.room
                .iter()
                .chain(o.pledge.iter())
                .all(|l| kept(l.id.action, l.ticket))
                && o.records.iter().all(|(id, r)| kept(id.action, r.ticket))
                && o.begun.iter().all(|(&a, t)| kept(a, t.ticket))
        })
}

/// No consequence is taken twice.
fn consequences_once(_: &JointModel, w: &World) -> bool {
    (w.objects.iter()).all(|o| (1..o.taken.len()).all(|i| !o.taken[..i].contains(&o.taken[i])))
}

/// No action needs more attempts than the plan allows.
fn no_deadline(_: &JointModel, w: &World) -> bool {
    (w.objects.iter()).all(|o| o.begun.values().all(|a| a.stage != Stage::Deadline))
}
