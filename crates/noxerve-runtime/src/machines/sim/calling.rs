//! Calls on the bus: a worker's calls with effect keys, the attempts that
//! its `calls` machine makes, and what each callee's `effects` machine
//! does with them, through to the answer.

use super::*;

impl Bus {
    /// Worker `id` begins a call with effect key `key`, to the members of
    /// its view in an order of the key's.
    pub(super) fn call(&mut self, id: WorkerId, key: u8) {
        let w = &self.workers[&id];
        let mut ranked: Vec<WorkerId> = w
            .core
            .machine
            .view
            .as_ref()
            .expect("a view")
            .membership()
            .view()
            .members()
            .to_vec();
        ranked.sort_by_key(|&m| ((m * 7 + u64::from(key) * 13) % 11, m));
        let repeat = self.rng.chance(500);
        let now = w.ticks;
        let input = calls::Input::Route {
            how: How {
                order: Some(ranked),
                here: false,
                request: [key; 16],
                first: 0,
            },
            own: Self::own(id),
            repeat,
            deadline: now + CALL_TICKS,
            now,
        };
        // The call's number comes with its first output.
        self.routing = Some(Calling {
            key,
            began: self.now,
            deadline: now + CALL_TICKS,
            attempts: Vec::new(),
            last: None,
        });
        self.input(id, Input::Calls(input));
        self.routing = None;
    }

    /// Worker `id`, which serves as usual.
    pub(super) fn own(id: WorkerId) -> calls::Own {
        calls::Own {
            me: (id, Health::Serving),
            clock: std::time::Duration::ZERO,
        }
    }

    pub(super) fn calls_output(&mut self, id: WorkerId, o: calls::Output) {
        let at = self.start(id);
        let calling = |bus: &mut Self, call| {
            let w = bus.workers.get_mut(&id).expect("a worker");
            if let Some(c) = bus.routing.take() {
                w.calls.insert(call, c);
            }
            w.calls.remove(&call)
        };
        match o {
            calls::Output::Send {
                id: call, target, ..
            } => {
                let Some(mut c) = calling(self, call) else {
                    return;
                };
                c.attempts.push((target, true));
                let w = &self.workers[&id];
                let left = c.deadline.saturating_sub(w.ticks);
                let pace = w.pace;
                let (key, attempt) = (c.key, c.attempts.len());
                self.workers
                    .get_mut(&id)
                    .expect("a worker")
                    .calls
                    .insert(call, c);
                for _ in 0..self.copies() {
                    let delay = 1 + self.rng.below(30);
                    let request = Event::Request {
                        from: at,
                        call,
                        attempt,
                        to: target,
                        key,
                        left,
                        life: self.life(id, target),
                    };
                    self.post(id, target, delay, request);
                }
                self.at(left * pace + 1, Event::Deadline { at, call, attempt });
            }
            calls::Output::Return(call) => {
                if let Some(c) = calling(self, call) {
                    let answer = c
                        .last
                        .unwrap_or_else(|| Err(Failure::new(FailureKind::Timeout, "no answer")));
                    self.answers
                        .entry(c.key)
                        .or_default()
                        .push((c.began, answer));
                }
            }
            calls::Output::Fail(call, f) => {
                if let Some(c) = calling(self, call) {
                    self.answers
                        .entry(c.key)
                        .or_default()
                        .push((c.began, Err(f)));
                }
            }
            // This bus has no membership messages: suspicions come from it.
            calls::Output::CheckOn(_) | calls::Output::Order(_) => {}
        }
    }

    /// An attempt of a call reaches worker `to`, over the link of life
    /// `life`, and it begins an effect attempt, under a new claim.
    pub(super) fn request(
        &mut self,
        from: (WorkerId, u64),
        (call, try_no): (u64, usize),
        (to, life): (WorkerId, u64),
        key: u8,
        left: u64,
    ) {
        let w = self.workers.get_mut(&to).expect("a worker");
        let claim = Claim {
            worker: to,
            incarnation: w.incarnation,
            run: w.runs,
        };
        w.runs += 1;
        w.running.insert(claim.run);
        let root = Root {
            worker: from.0,
            incarnation: from.1,
            number: call,
        };
        let attempt = Attempt::new(
            effect::key_hash("f", &[key]),
            effect::args_hash(&[]),
            root,
            claim,
            w.ticks + left,
        );
        let now = w.ticks;
        self.beginning = Some(Running {
            key,
            claim,
            caller: from,
            call,
            try_no,
            deadline: now + left,
            asked: 0,
            outcome: None,
            life,
        });
        self.input(to, Input::Effects(EffectsInput::Begin(attempt, now)));
        self.beginning = None;
    }

    /// Carries out what attempt `attempt` of worker `id` asked for.
    pub(super) fn effects_output(&mut self, id: WorkerId, attempt: u64, o: effects::Output) {
        let at = self.start(id);
        let pace = self.workers[&id].pace;
        {
            let w = self.workers.get_mut(&id).expect("a worker");
            if let Some(r) = self.beginning.take() {
                w.attempts.insert(attempt, r);
            }
        }
        let Some(r) = self.workers[&id].attempts.get(&attempt) else {
            return;
        };
        let (key, claim, caller, call, try_no) = (r.key, r.claim, r.caller, r.call, r.try_no);
        let life = r.life;
        let left = r.deadline.saturating_sub(self.workers[&id].ticks);
        let act = |bus: &mut Self| {
            let r = bus
                .workers
                .get_mut(&id)
                .expect("a worker")
                .attempts
                .get_mut(&attempt)
                .expect("an attempt");
            r.asked += 1;
            r.asked
        };
        match o {
            effects::Output::Read => {
                let asked = act(self);
                let result = if self.register_fails() {
                    Err(Failure::new(FailureKind::Unavailable, "no quorum"))
                } else {
                    let stored = self.register.get(&key).cloned();
                    crate::effects::slot_in(&stored).map(|slot| (stored, slot))
                };
                let known = self.known(id);
                let delay = 1 + self.rng.below(20);
                self.at(
                    delay,
                    Event::Effect {
                        at,
                        attempt,
                        asked,
                        event: effects::Event::Read(result, known),
                    },
                );
            }
            effects::Output::Write { found, next } => {
                let asked = act(self);
                let result = if self.register_fails() {
                    Err(Failure::new(FailureKind::Unavailable, "no quorum"))
                } else if self.register.get(&key) == found.as_ref() {
                    self.wrote(key, &found, &next);
                    match crate::effects::stored_of(&next) {
                        Some(stored) => self.register.insert(key, stored),
                        None => self.register.remove(&key),
                    };
                    Ok(true)
                } else {
                    Ok(false)
                };
                let delay = 1 + self.rng.below(20);
                self.at(
                    delay,
                    Event::Effect {
                        at,
                        attempt,
                        asked,
                        event: effects::Event::Wrote(result),
                    },
                );
            }
            effects::Output::Run => {
                let asked = act(self);
                let root = Root {
                    worker: caller.0,
                    incarnation: caller.1,
                    number: call,
                };
                self.ran.entry(key).or_default().push((claim, root));
                let outcome = format!("{}/{}/{}", claim.worker, claim.incarnation, claim.run);
                self.workers
                    .get_mut(&id)
                    .expect("a worker")
                    .attempts
                    .get_mut(&attempt)
                    .expect("an attempt")
                    .outcome = Some(outcome.clone().into_bytes());
                let delay = 1 + self.rng.below(40);
                self.at(
                    delay,
                    Event::Effect {
                        at,
                        attempt,
                        asked,
                        event: effects::Event::Ran(outcome.into_bytes()),
                    },
                );
            }
            effects::Output::Wait(other) => {
                let asked = act(self);
                // Woken when the run ends, or at the deadline; at once if
                // it ended already.
                let after = if self.known(id).stopped(other) {
                    1
                } else {
                    self.waiting
                        .entry(other)
                        .or_default()
                        .push((at, attempt, asked));
                    left * pace + 1
                };
                self.at(
                    after,
                    Event::Effect {
                        at,
                        attempt,
                        asked,
                        event: effects::Event::Woken,
                    },
                );
            }
            effects::Output::Pause(ticks) => {
                let asked = act(self);
                self.at(
                    ticks * pace,
                    Event::Effect {
                        at,
                        attempt,
                        asked,
                        event: effects::Event::Woken,
                    },
                );
            }
            effects::Output::Answer(answer) => {
                let outcome = self.workers[&id].attempts[&attempt].outcome.clone();
                let answer = match answer {
                    effects::Answer::Replay(o) if o == crate::effects::uncertain_outcome() => {
                        Err(Failure::new(FailureKind::Failed, "uncertain"))
                    }
                    effects::Answer::Replay(o) => Ok(o),
                    effects::Answer::Ran => Ok(outcome.expect("an outcome")),
                    effects::Answer::Failed(f) => Err(f),
                };
                // The reply goes back over the link the request came by.
                for _ in 0..self.copies() {
                    let delay = 1 + self.rng.below(30);
                    let reply = Event::Reply {
                        from: id,
                        to: caller,
                        call,
                        attempt: try_no,
                        answer: answer.clone(),
                        life,
                    };
                    self.post(id, caller.0, delay, reply);
                }
            }
            effects::Output::Over { .. } => {
                let w = self.workers.get_mut(&id).expect("a worker");
                w.attempts.remove(&attempt);
                w.running.remove(&claim.run);
                self.wake(claim);
            }
        }
    }

    /// Checks a write of key `key`'s slot from `found` to `next`: a record
    /// taken anew may replace one only once every root that used it is
    /// closed by the floors written with it.
    pub(super) fn wrote(&mut self, key: u8, found: &Option<Stored>, next: &effect::Slot) {
        let hash = effect::key_hash("f", &[key]);
        let before = crate::effects::slot_in(found).expect("a slot");
        let Some(record) = next.records.get(&hash) else {
            return;
        };
        if !before.records.contains_key(&hash)
            && let Some(last) = self.records.get(&key)
        {
            for root in &last.users {
                if !next
                    .floors
                    .get(&root.worker)
                    .is_some_and(|f| f.closes(root))
                {
                    self.broken.push(format!(
                        "key {key}: taken again at {} while root {root:?} is open",
                        self.now
                    ));
                }
            }
        }
        self.records.insert(key, record.clone());
    }

    /// Wakes the attempts that wait for the run under `claim`.
    pub(super) fn wake(&mut self, claim: Claim) {
        for (at, attempt, asked) in self.waiting.remove(&claim).unwrap_or_default() {
            self.at(
                1,
                Event::Effect {
                    at,
                    attempt,
                    asked,
                    event: effects::Event::Woken,
                },
            );
        }
    }
}
