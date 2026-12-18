//! The caller's side: root calls, their attempts, and the answers that end
//! them.

use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;
use noxerve_replication::effect::Root;

use super::{ATTEMPTS, Answer, Body, Bus, Envelope, Event, Function, Pending, UNCERTAIN, describe};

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
            self.report.roots += 1;
            let c = self.caller(id).expect("caller");
            c.open.insert(
                call,
                Pending {
                    root,
                    order,
                    amount,
                    attempt: 0,
                    to: 0,
                },
            );
            self.log(format!(
                "{id} root {} buys {order} for {amount}",
                root.number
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
        let (root, order, amount, attempt) = (p.root, p.order, p.amount, p.attempt);
        let request = root.request();
        let to = self.choose(None, &loads, &request, attempt, u64::from(attempt));
        let c = self.caller(id).expect("caller");
        c.open.get_mut(&call).expect("pending").to = to;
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
                    function: Function::Buy,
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
        let Some(c) = self.caller(id) else { return };
        let Some(p) = c.open.get(&call) else { return };
        let to = p.to;
        if let Some(l) = c.loads.get_mut(&to) {
            *l = l.saturating_sub(1);
        }
        if answer == Answer::Unavailable && p.attempt + 1 < ATTEMPTS {
            c.open.get_mut(&call).expect("pending").attempt += 1;
            self.report.retries += 1;
            self.attempt_root(id, call);
            return;
        }
        let p = c.open.remove(&call).expect("pending");
        c.done += 1;
        let inc = c.inc;
        if let Answer::Done(o) = &answer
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
