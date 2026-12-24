//! The server's side: calls that arrive, the functions that run them, and
//! the effect slots and registers they write.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;
use noxerve_replication::effect::{self, Claim, Known, RequestId, Root, Slot, Step};
use noxerve_replication::register::{Outcome, Outgoing, RegisterDurable, RegisterReplica, Reply};

use super::{
    ATTEMPTS, Answer, Body, Bus, CallsMutant, Envelope, Event, Function, PACE, Phase, Run, Task,
    Then, UNCERTAIN, decode, encode_args, server_id,
};

impl Bus {
    // ---- Frames ----

    pub(super) fn deliver(&mut self, e: Envelope) {
        let Some((inc, up)) = self.inc_of(e.to) else {
            return;
        };
        if !up || inc != e.to_inc {
            return;
        }
        if self.inc_of(e.from).is_some_and(|(i, _)| i != e.from_inc)
            && matches!(e.body, Body::Reply { .. })
        {
            // A reply from a start that is over: its link ended with it.
            return;
        }
        self.hear(e.to, e.from, e.from_inc);
        match e.body {
            Body::Call {
                call,
                function,
                order,
                amount,
                request,
                root,
                mark,
            } => {
                let Some(s) = self.server(e.to) else { return };
                let m = s.known.marks.entry(root.start()).or_insert(0);
                *m = (*m).max(mark);
                let from = (e.from, e.from_inc, e.orphan);
                self.task(e.to, from, call, function, order, amount, request, root);
            }
            Body::Reply { call, answer } => {
                if self.caller(e.to).is_some() {
                    self.caller_answer(e.to, call, answer);
                } else {
                    self.server_answer(e.to, call, answer);
                }
            }
            Body::Register {
                slot,
                task,
                request,
            } => {
                let set: Vec<WorkerId> = (0..self.p.servers).map(server_id).collect();
                let Some(s) = self.server(e.to) else { return };
                let inc = s.inc;
                let replica = s.replicas.entry(slot).or_insert_with(|| {
                    RegisterReplica::from_durable(
                        RegisterDurable {
                            set: set.clone(),
                            ..RegisterDurable::default()
                        },
                        inc,
                    )
                });
                // A notice is not answered.
                let Some(reply) = replica.handle(e.from, &set, request) else {
                    return;
                };
                let to_inc = e.from_inc;
                self.send_register(Envelope {
                    orphan: false,
                    from: e.to,
                    from_inc: inc,
                    to: e.from,
                    to_inc,
                    body: Body::Registered { task, reply },
                });
            }
            Body::Registered { task, reply } => self.registered(e.to, e.from, task, reply),
        }
    }

    pub(super) fn broken(&mut self, to: WorkerId, inc: Incarnation, call: u64) {
        if self.inc_of(to).is_none_or(|(i, up)| !up || i != inc) {
            return;
        }
        if self.caller(to).is_some() {
            self.caller_answer(to, call, Answer::Unavailable);
        } else {
            self.server_answer(to, call, Answer::Unavailable);
        }
    }

    fn reply(&mut self, server: WorkerId, task: u64, answer: Answer) {
        let Some(s) = self.server(server) else { return };
        let inc = s.inc;
        let Some(t) = s.tasks.remove(&task) else {
            return;
        };
        self.end_task(&t, &answer);
        if t.orphan {
            return;
        }
        if t.function == Function::Charge && t.from == server {
            // A local call: no frame.
            self.server_answer(server, t.call, answer);
            return;
        }
        self.send_call(
            Envelope {
                orphan: false,
                from: server,
                from_inc: inc,
                to: t.from,
                to_inc: t.from_inc,
                body: Body::Reply {
                    call: t.call,
                    answer,
                },
            },
            Some((t.from, t.call)),
        );
    }

    /// Checks what an ended task answers.
    fn end_task(&mut self, t: &Task, answer: &Answer) {
        if t.function == Function::Charge
            && let Answer::Done(o) = answer
        {
            let known = self.outcomes.get(&t.order).is_some_and(|os| os.contains(o));
            if o.as_slice() != UNCERTAIN && !known {
                self.fail(format!(
                    "order {} answered with {:?}, which no run gave",
                    t.order,
                    String::from_utf8_lossy(o)
                ));
            }
            if let Some(run) = self.runs.get_mut(&t.order)
                && run.outcome.as_ref() == Some(o)
            {
                run.users.insert(t.root);
            }
        }
    }

    // ---- Servers ----

    #[expect(clippy::too_many_arguments, reason = "one call's fields")]
    fn task(
        &mut self,
        server: WorkerId,
        (from, from_inc, orphan): (WorkerId, Incarnation, bool),
        call: u64,
        function: Function,
        order: u64,
        amount: u64,
        request: RequestId,
        root: Root,
    ) {
        let args = encode_args(order, amount);
        let key = effect::key_hash(Function::Charge.name(), &order.to_be_bytes());
        let Some(s) = self.server(server) else { return };
        let claim = Claim {
            worker: server,
            incarnation: s.inc,
            run: s.next_run,
        };
        s.next_run += 1;
        let id = s.next_task;
        s.next_task += 1;
        s.tasks.insert(
            id,
            Task {
                from,
                from_inc,
                call,
                function,
                order,
                amount,
                request,
                root,
                attempt: 0,
                child: None,
                key,
                args: effect::args_hash(&args),
                slot: effect::slot_of(&key) % 2,
                claim,
                phase: Phase::Waiting,
                phases: 0,
                orphan,
                outcome: Vec::new(),
            },
        );
        match function {
            Function::Buy => self.attempt_child(server, id),
            Function::Charge if self.p.mutant == CallsMutant::NoRecords => self.body(server, id),
            Function::Charge => self.read(server, id, Then::Step),
        }
    }

    fn attempt_child(&mut self, server: WorkerId, task: u64) {
        let Some(s) = self.server(server) else { return };
        let inc = s.inc;
        let loads = s.loads.clone();
        s.choices += 1;
        let count = s.choices;
        let Some(t) = s.tasks.get(&task) else { return };
        let (order, amount, root, attempt) = (t.order, t.amount, t.root, t.attempt);
        let request = effect::child_request(
            &t.request,
            Function::Charge.name(),
            &encode_args(order, amount),
        );
        let mark = s.known.marks.get(&root.start()).copied().unwrap_or(0);
        let to = self.choose(Some(server), &loads, &request, attempt, count);
        let s = self.server(server).expect("server");
        let call = s.next_call;
        s.next_call += 1;
        s.sent.insert(call, (task, to));
        *s.loads.entry(to).or_default() += 1;
        s.tasks.get_mut(&task).expect("task").child = Some(call);
        if to == server {
            self.task(
                server,
                (server, inc, false),
                call,
                Function::Charge,
                order,
                amount,
                request,
                root,
            );
            return;
        }
        let to_inc = self.inc_of(to).map_or(0, |(i, _)| i);
        self.send_call(
            Envelope {
                orphan: false,
                from: server,
                from_inc: inc,
                to,
                to_inc,
                body: Body::Call {
                    call,
                    function: Function::Charge,
                    order,
                    amount,
                    request,
                    root,
                    mark,
                },
            },
            Some((server, call)),
        );
    }

    /// The answer of a `pay.charge` that `server` called.
    fn server_answer(&mut self, server: WorkerId, call: u64, answer: Answer) {
        let Some(s) = self.server(server) else { return };
        let Some((task, to)) = s.sent.remove(&call) else {
            return;
        };
        if let Some(l) = s.loads.get_mut(&to) {
            *l = l.saturating_sub(1);
        }
        let Some(t) = s.tasks.get_mut(&task) else {
            return;
        };
        if t.child != Some(call) {
            return;
        }
        // `pay.charge` may repeat: its effect key makes every copy one.
        if answer == Answer::Unavailable && t.attempt + 1 < ATTEMPTS {
            t.attempt += 1;
            self.report.retries += 1;
            self.attempt_child(server, task);
            return;
        }
        self.reply(server, task, answer);
    }

    fn known(&mut self, server: WorkerId) -> Known {
        let s = self.server(server).expect("server");
        let mut known = s.known.clone();
        // Its own claims whose calls are gone can no longer finish.
        let live: BTreeSet<u64> = s.tasks.values().map(|t| t.claim.run).collect();
        for run in 0..s.next_run {
            if !live.contains(&run) {
                known.stopped.insert(Claim {
                    worker: server,
                    incarnation: s.inc,
                    run,
                });
            }
        }
        known
    }

    /// Moves `task` to `phase`, with a pace for it unless it runs.
    fn enter(&mut self, server: WorkerId, task: u64, phase: Phase) {
        let Some(s) = self.server(server) else { return };
        let inc = s.inc;
        let Some(t) = s.tasks.get_mut(&task) else {
            return;
        };
        let paced = !matches!(phase, Phase::Running);
        t.phase = phase;
        t.phases += 1;
        let phase = t.phases;
        if paced {
            self.at(
                PACE,
                Event::Pace {
                    server,
                    inc,
                    task,
                    phase,
                },
            );
        }
    }

    fn read(&mut self, server: WorkerId, task: u64, then: Then) {
        let Some(s) = self.server(server) else { return };
        let (op, out) = s.client.read();
        let Some(slot) = s.tasks.get(&task).map(|t| t.slot) else {
            return;
        };
        self.enter(
            server,
            task,
            Phase::Register {
                op: Box::new(op),
                then,
            },
        );
        self.send_ops(server, task, slot, out);
    }

    fn write(
        &mut self,
        server: WorkerId,
        task: u64,
        found: Option<Vec<u8>>,
        next: &Slot,
        then: Then,
    ) {
        let Some(s) = self.server(server) else { return };
        let (op, out) = s.client.compare_and_set(found, next.encode());
        let Some(slot) = s.tasks.get(&task).map(|t| t.slot) else {
            return;
        };
        self.enter(
            server,
            task,
            Phase::Register {
                op: Box::new(op),
                then,
            },
        );
        self.send_ops(server, task, slot, out);
    }

    fn send_ops(&mut self, server: WorkerId, task: u64, slot: u64, out: Outgoing<Vec<u8>>) {
        let inc = self.inc_of(server).map_or(0, |(i, _)| i);
        for (to, request) in out {
            let to_inc = self.inc_of(to).map_or(0, |(i, _)| i);
            let e = Envelope {
                orphan: false,
                from: server,
                from_inc: inc,
                to,
                to_inc,
                body: Body::Register {
                    slot,
                    task,
                    request,
                },
            };
            self.send_register(e);
        }
    }

    pub(super) fn pace(&mut self, server: WorkerId, inc: Incarnation, task: u64, phase: u64) {
        if self.inc_of(server).is_none_or(|(i, up)| !up || i != inc) {
            return;
        }
        let s = self.server(server).expect("server");
        let Some(t) = s.tasks.get_mut(&task) else {
            return;
        };
        if t.phases != phase {
            return;
        }
        match &mut t.phase {
            Phase::Register { op, .. } => {
                let out = op.tick();
                let slot = t.slot;
                self.send_ops(server, task, slot, out);
                self.at(
                    PACE,
                    Event::Pace {
                        server,
                        inc,
                        task,
                        phase,
                    },
                );
            }
            Phase::Waiting => self.read(server, task, Then::Step),
            Phase::Running => {}
        }
    }

    fn registered(&mut self, server: WorkerId, from: WorkerId, task: u64, reply: Reply<Vec<u8>>) {
        let Some(s) = self.server(server) else { return };
        let Some(t) = s.tasks.get_mut(&task) else {
            return;
        };
        let Phase::Register { op, .. } = &mut t.phase else {
            return;
        };
        let out = op.handle(from, reply);
        let slot = t.slot;
        let Some(outcome) = op.outcome().cloned() else {
            self.send_ops(server, task, slot, out);
            return;
        };
        let Phase::Register { then, .. } = std::mem::replace(&mut t.phase, Phase::Waiting) else {
            unreachable!("a register phase")
        };
        // A round that ends may still tell the replicas so.
        self.send_ops(server, task, slot, out);
        self.settled(server, task, then, outcome);
    }

    /// A task's register operation ended in `outcome`.
    fn settled(&mut self, server: WorkerId, task: u64, then: Then, outcome: Outcome<Vec<u8>>) {
        match (then, outcome) {
            (Then::Step, Outcome::Read { value, .. }) => self.step(server, task, value),
            (Then::Write { run: true }, Outcome::Swapped { .. }) => self.body(server, task),
            // Written, or taken by another, or not known: read again.
            (Then::Write { .. }, _) => self.read(server, task, Then::Step),
            (Then::Record, Outcome::Read { value, .. }) => {
                let known = self.known(server);
                let slot = decode(&value);
                let base = effect::collect(&slot, &known, self.p.retain);
                let t = &self.server(server).expect("server").tasks[&task];
                match effect::finish(&base, &t.key, t.claim, t.outcome.clone()) {
                    Some(next) => self.write(server, task, value, &next, Then::Recorded),
                    None => self.answer_outcome(server, task),
                }
            }
            (Then::Recorded, Outcome::Swapped { .. }) => self.answer_outcome(server, task),
            // A claim is recorded before its call answers.
            (Then::Recorded | Then::Record, _) => self.read(server, task, Then::Record),
            (Then::Step, _) => self.read(server, task, Then::Step),
        }
    }

    fn step(&mut self, server: WorkerId, task: u64, found: Option<Vec<u8>>) {
        let known = self.known(server);
        let slot = decode(&found);
        let base = effect::collect(&slot, &known, self.p.retain);
        let t = &self.server(server).expect("server").tasks[&task];
        let (key, args, root, claim) = (t.key, t.args, t.root, t.claim);
        match effect::step(&base, &key, &args, root, claim, &known) {
            Step::Closed | Step::Conflict => {
                self.report.refused += 1;
                self.reply(server, task, Answer::Refused);
            }
            Step::Replay(o) => {
                self.report.replays += 1;
                self.reply(server, task, Answer::Done(o));
            }
            Step::Mine => self.body(server, task),
            Step::Claim(next) => self.write(server, task, found, &next, Then::Write { run: true }),
            Step::Adopt(next) => self.write(server, task, found, &next, Then::Write { run: false }),
            Step::Uncertain(c) => {
                let next = effect::finish(&base, &key, c, UNCERTAIN.to_vec()).expect("the claim");
                self.report.uncertain += 1;
                self.write(server, task, found, &next, Then::Write { run: false });
            }
            Step::Wait(_) => self.enter(server, task, Phase::Waiting),
        }
    }

    /// Runs `pay.charge` for `task`.
    fn body(&mut self, server: WorkerId, task: u64) {
        let Some(s) = self.server(server) else { return };
        let inc = s.inc;
        let Some(t) = s.tasks.get_mut(&task) else {
            return;
        };
        let (order, root, claim, amount) = (t.order, t.root, t.claim, t.amount);
        t.outcome = format!(
            "charged {amount} for order {order} by {}@{} run {}",
            claim.worker, claim.incarnation, claim.run
        )
        .into_bytes();
        let outcome = t.outcome.clone();
        self.enter(server, task, Phase::Running);
        if let Some(run) = self.runs.get(&order)
            && let Some(kept) = run.users.iter().find(|r| !self.gone(r)).copied()
        {
            self.fail(format!(
                "order {order} ran again for root {root:?} while root {kept:?} of its last run was kept"
            ));
        }
        self.runs.insert(
            order,
            Run {
                users: BTreeSet::from([root]),
                outcome: Some(outcome.clone()),
            },
        );
        self.outcomes.entry(order).or_default().insert(outcome);
        self.report.runs += 1;
        self.log(format!(
            "{server}@{inc} runs pay.charge {order} for {root:?}"
        ));
        let d = self.rng.range(200, 5_000);
        self.at(d, Event::Ran { server, inc, task });
    }

    pub(super) fn ran(&mut self, server: WorkerId, inc: Incarnation, task: u64) {
        if self.inc_of(server).is_none_or(|(i, up)| !up || i != inc) {
            return;
        }
        if self.p.mutant == CallsMutant::NoRecords {
            self.answer_outcome(server, task);
        } else {
            self.read(server, task, Then::Record);
        }
    }

    fn answer_outcome(&mut self, server: WorkerId, task: u64) {
        let Some(s) = self.server(server) else { return };
        let Some(t) = s.tasks.get(&task) else { return };
        let o = t.outcome.clone();
        self.reply(server, task, Answer::Done(o));
    }
}
