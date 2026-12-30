//! The caller's side: root calls, their attempts, and the answers that end
//! them.

use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;
use noxerve_replication::effect::Root;

use super::{Answer, Body, Bus, Envelope, Event, Function, Pending, Tries, UNCERTAIN, describe};

impl Bus {
    // ---- Callers ----

    pub(super) fn start_roots(&mut self, id: WorkerId, inc: Incarnation) {
        let p = self.p;
        loop {
            let Some(c) = self.caller(id) else { return };
            if !c.up
                || c.inc != inc
                || c.open.len() >= p.parallel
                || c.done + c.open.len() >= p.calls
            {
                return;
            }
            let c = self.caller(id).expect("caller");
            let root = Root {
                worker: id,
                incarnation: inc,
                number: c.next_root,
            };
            c.next_root += 1;
            let call = c.next_call;
            c.next_call += 1;
            let k = (c.done + c.open.len()) as u64;
            // Orders are shared; now and then one comes with other
            // arguments, which its record refuses.
            let order = (id * 7 + k * 5) % p.orders;
            let mut amount = 10 * (order + 1);
            if self.rng.chance(80) {
                amount += 1;
            }
            // Every fourth root sends a note, a `once` function with no key.
            let function = if k % 4 == 3 {
                Function::Note
            } else {
                Function::Buy
            };
            self.report.roots += 1;
            let c = self.caller(id).expect("caller");
            c.open.insert(
                call,
                Pending {
                    function,
                    root,
                    order,
                    amount,
                    tries: Tries::default(),
                    to: 0,
                },
            );
            self.log(format!(
                "{id} root {} calls {} on {order} for {amount}",
                root.number,
                function.name()
            ));
            self.attempt_root(id, call);
        }
    }

    fn attempt_root(&mut self, id: WorkerId, call: u64) {
        let Some(c) = self.caller(id) else { return };
        let inc = c.inc;
        let loads = c.loads.clone();
        let mark = c
            .open
            .values()
            .map(|p| p.root.number)
            .min()
            .unwrap_or(c.next_root);
        let Some(p) = c.open.get(&call) else { return };
        let (function, root, order, amount) = (p.function, p.root, p.order, p.amount);
        let (pick, tried) = (p.tries.pick(), p.tries.attempts.tried().to_vec());
        let request = root.request();
        let to = self.choose(None, &loads, &request, (pick, u64::from(pick)), &tried);
        let c = self.caller(id).expect("caller");
        let p = c.open.get_mut(&call).expect("pending");
        p.to = to;
        p.tries.send(to);
        *c.loads.entry(to).or_default() += 1;
        let to_inc = self.inc_of(to).map_or(0, |(i, _)| i);
        self.send_call(
            Envelope {
                orphan: false,
                from: id,
                from_inc: inc,
                to,
                to_inc,
                body: Body::Call {
                    call,
                    function,
                    order,
                    amount,
                    request,
                    root,
                    mark,
                },
            },
            Some((id, call)),
        );
    }

    pub(super) fn caller_answer(&mut self, id: WorkerId, call: u64, answer: Answer) {
        let (servers, mutant) = (self.p.servers, self.p.mutant);
        let Some(c) = self.caller(id) else { return };
        let Some(p) = c.open.get_mut(&call) else {
            return;
        };
        let to = p.to;
        if (p.tries).goes_on(to, &answer, servers, p.function.may_repeat()) {
            if let Some(l) = c.loads.get_mut(&to) {
                *l = l.saturating_sub(1);
            }
            self.report.retries += 1;
            self.attempt_root(id, call);
            return;
        }
        let answer = p.tries.answer(answer, mutant);
        if let Some(l) = c.loads.get_mut(&to) {
            *l = l.saturating_sub(1);
        }
        let p = c.open.remove(&call).expect("pending");
        c.done += 1;
        let inc = c.inc;
        self.ends(p.root.request(), (id, inc), &answer, true);
        if let Answer::Done(o) = &answer
            && p.function == Function::Buy
            && o.as_slice() != UNCERTAIN
        {
            self.report.charged += 1;
        }
        self.log(format!(
            "{id} root {} ends: {}",
            p.root.number,
            describe(&answer)
        ));
        self.at(0, Event::Start(id, inc));
    }
}
