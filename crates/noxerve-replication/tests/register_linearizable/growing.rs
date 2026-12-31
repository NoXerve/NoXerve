//! A group whose register sets grow, with the steps of every party in any
//! order, and replicas that lose their state.

use super::*;

/// What a growing group's members exchange.
#[derive(Clone)]
pub(super) enum GrowEvent {
    /// A register request, for the set `set`.
    ToServer {
        to: u64,
        from: u64,
        set: Vec<u64>,
        request: Request<u64>,
    },
    ToClient {
        to: usize,
        from: u64,
        reply: Reply<u64>,
    },
    /// The answer to a server whose replica recovers.
    ToRecovery {
        to: u64,
        from: u64,
        reply: Reply<u64>,
    },
    /// A server's recovery asks again those that have not answered.
    RecoverTimer(u64),
    /// A server may lose its state now.
    Lose,
    /// A joiner asks a member for the sets its keys are pinned to.
    Keys {
        to: u64,
        from: u64,
    },
    /// The member's answer: its key's pin, if any.
    KeysAnswer {
        to: u64,
        from: u64,
        pin: Listed,
    },
    /// Server `id` joins the group.
    Join(u64),
    /// A client learns that a server joined.
    Learn {
        client: usize,
        server: u64,
    },
    /// A joiner that has not caught up asks again.
    CatchUpTimer(u64),
    ClientTimer {
        client: usize,
        run: u64,
    },
    Start(usize),
    Crash(u64),
    /// A client that runs a growth is gone for good.
    Kill(usize),
}

/// A pinned set, and the set it grew from.
pub(super) type Pin = (Vec<u64>, Vec<u64>);

/// What the workers answered to a listing.
pub(super) type Named = Vec<(u64, Listed)>;

/// What a worker answers to a listing.
#[derive(Clone, Debug)]
pub(super) struct Listed {
    /// The key's set it knows.
    pub(super) pin: Pin,
    /// It lost its state and has not found out what it held.
    pub(super) lost: bool,
}

/// The set that worker `me` takes for the key's, of those named as it
/// caught up, and the other first sets named: the rule of the runtime
/// library. `lost` says that it lost its state.
pub(super) fn known_set(me: u64, lost: bool, named: &[(u64, Listed)]) -> (Pin, Vec<Vec<u64>>) {
    let pins = || (named.iter()).filter(|(_, l)| !l.pin.0.is_empty());
    let grown = pins().filter(|(_, l)| !l.pin.1.is_empty());
    if let Some((_, l)) = grown.max_by_key(|(_, l)| l.pin.0.len()) {
        return (l.pin.clone(), Vec::new());
    }
    let first: BTreeSet<Vec<u64>> = pins().map(|(_, l)| l.pin.0.clone()).collect();
    let votes = |set: &Vec<u64>| {
        let on = |(w, l): &&(u64, Listed)| set.contains(w) && !l.lost && l.pin.0 == *set;
        named.iter().filter(on).count()
    };
    let open = |set: &Vec<u64>| {
        let gone = named.iter().filter(|(w, l)| set.contains(w) && l.lost);
        gone.count() + usize::from(lost && set.contains(&me))
    };
    let widest = |keep: &dyn Fn(&Vec<u64>) -> bool| {
        let sets = first.iter().filter(|set| keep(set));
        sets.max_by_key(|set| set.len()).cloned()
    };
    let possible = |set: &Vec<u64>| votes(set) + open(set) > set.len() / 2;
    let set = widest(&|set| votes(set) > set.len() / 2)
        .or_else(|| widest(&|set| possible(set) && !set.contains(&me)))
        .or_else(|| widest(&possible))
        .unwrap_or_default();
    let rivals = first.into_iter().filter(|other| *other != set).collect();
    ((set, Vec::new()), rivals)
}

pub(super) struct Server {
    pub(super) up: bool,
    pub(super) incarnation: u64,
    pub(super) replica: RegisterReplica<u64>,
    /// It lost its state, and has not learned the key's set again.
    pub(super) lost: bool,
    pub(super) recovery: Option<Recovery<u64>>,
    /// The workers it knows: register sets are placed among them.
    pub(super) universe: BTreeSet<u64>,
    /// While catching up: the members still to answer, and what the others
    /// answered.
    pub(super) catching_up: Option<(BTreeSet<u64>, Named)>,
    /// When the store it is busy with ends: it decides one request at a
    /// time, and answers once the change is stored.
    pub(super) busy: u64,
}

/// An operation of the history, before it starts.
#[derive(Clone, Copy)]
pub(super) enum Plan {
    Read,
    Write(u64),
    Cas(Option<u64>, u64),
}

/// What a client runs: an operation of the history, which starts once the
/// key's set settled, and a growth it runs first if the key's set is
/// smaller than its universe allows.
pub(super) struct Driver {
    pub(super) plan: Plan,
    pub(super) op: Option<Operation<u64>>,
    pub(super) idx: usize,
    pub(super) grow: Option<Operation<u64>>,
    /// The set that growth moves to.
    pub(super) to: Vec<u64>,
    /// Counts the runs, so a timer of an earlier one is ignored.
    pub(super) run: u64,
    /// Moves between sets so far.
    pub(super) hops: usize,
    /// When the growth began, the largest ballot it froze with, and how
    /// many ballots it took.
    pub(super) growing: (u64, Option<Tag>, usize),
}

pub(super) struct GrowClient {
    pub(super) id: u64,
    pub(super) universe: BTreeSet<u64>,
    /// The set a replica last named for the key, or a growth ended with.
    pub(super) pin: Option<Vec<u64>>,
    pub(super) next_op: u64,
    pub(super) running: Option<Driver>,
    pub(super) left: usize,
    pub(super) last: Option<u64>,
}

pub(super) struct GrowSim {
    pub(super) rng: Rng,
    pub(super) replicas: usize,
    pub(super) now: u64,
    pub(super) seq: u64,
    pub(super) queue: BTreeMap<(u64, u64), GrowEvent>,
    /// Server `id` at index `id - 1`.
    pub(super) servers: Vec<Server>,
    /// Placement: servers in rank order for the key.
    pub(super) rank: Vec<u64>,
    pub(super) joined: Vec<u64>,
    pub(super) clients: Vec<GrowClient>,
    pub(super) history: Vec<HistOp>,
    pub(super) order: u64,
    pub(super) next_value: u64,
    pub(super) ended: usize,
    pub(super) grown: usize,
    pub(super) loss: u64,
    pub(super) max_delay: u64,
    pub(super) resend_after: u64,
    /// The largest set any replica was pinned to.
    pub(super) widest: usize,
    /// The bug this guards against: a joiner answers at once, without
    /// learning the key's pin first.
    pub(super) skip_catch_up: bool,
    /// Joiners that a growth added before they caught up.
    pub(super) awaited: usize,
    /// How long a replica takes to store a change: from, and how much more
    /// at most.
    pub(super) store: (u64, u64),
    /// One client is killed at some step of a growth it runs; the client,
    /// once it was.
    pub(super) kill: bool,
    pub(super) killed: Option<usize>,
    /// How many more times a server loses its state, and how many did.
    pub(super) losses: usize,
    pub(super) lost: usize,
    /// Growths given up because too few workers of the new set were ready.
    pub(super) given_up: usize,
    /// The longest growth, and the most ballots one took.
    pub(super) longest: u64,
    pub(super) ballots: usize,
}

/// A request, shown short in a log.
pub(super) fn short(text: &str) -> String {
    text.split(" {").next().unwrap_or(text).to_string()
}

/// The first `k` workers of `rank` among `members`, sorted.
pub(super) fn placed(rank: &[u64], members: &BTreeSet<u64>, k: usize) -> Vec<u64> {
    let mut set: Vec<u64> = rank
        .iter()
        .copied()
        .filter(|w| members.contains(w))
        .take(k)
        .collect();
    set.sort_unstable();
    set
}

impl GrowSim {
    /// `first` servers start together; `total − first` join later, one
    /// after another, once the first operation completed. Clients learn of
    /// each join after their own delay.
    pub(super) fn new(
        seed: u64,
        first: usize,
        total: usize,
        replicas: usize,
        clients: usize,
    ) -> Self {
        let mut rng = Rng(seed);
        let mut rank: Vec<u64> = (1..=total as u64).collect();
        for i in (1..rank.len()).rev() {
            let j = rng.below(i as u64 + 1) as usize;
            rank.swap(i, j);
        }
        let initial: BTreeSet<u64> = (1..=first as u64).collect();
        let mut sim = Self {
            rng,
            replicas,
            now: 0,
            seq: 0,
            queue: BTreeMap::new(),
            servers: (1..=total as u64)
                .map(|id| Server {
                    up: id <= first as u64,
                    incarnation: 1,
                    lost: false,
                    recovery: None,
                    replica: RegisterReplica::new(1),
                    universe: if id <= first as u64 {
                        initial.clone()
                    } else {
                        BTreeSet::new()
                    },
                    catching_up: None,
                    busy: 0,
                })
                .collect(),
            rank,
            joined: (1..=first as u64).collect(),
            clients: (0..clients)
                .map(|i| GrowClient {
                    id: CLIENT_BASE + i as u64,
                    universe: initial.clone(),
                    pin: None,
                    next_op: 0,
                    running: None,
                    left: 8,
                    last: None,
                })
                .collect(),
            history: Vec::new(),
            order: 0,
            next_value: 1,
            ended: 0,
            grown: 0,
            loss: 10,
            max_delay: 40,
            resend_after: 80,
            widest: 0,
            skip_catch_up: false,
            awaited: 0,
            store: (0, 0),
            kill: false,
            killed: None,
            losses: 0,
            lost: 0,
            given_up: 0,
            longest: 0,
            ballots: 0,
        };
        // One client uses the key first, alone; the others start after it.
        sim.at(0, GrowEvent::Start(0));
        sim
    }

    pub(super) fn at(&mut self, delay: u64, event: GrowEvent) {
        self.seq += 1;
        self.queue.insert((self.now + delay, self.seq), event);
    }

    pub(super) fn send(&mut self, event: GrowEvent) {
        if self.rng.percent(self.loss) {
            return;
        }
        let copies = if self.rng.percent(5) { 2 } else { 1 };
        for _ in 0..copies {
            let delay = 1 + self.rng.below(self.max_delay);
            self.at(delay, event.clone());
        }
    }

    pub(super) fn tick(&mut self) -> u64 {
        self.order += 1;
        self.order
    }

    /// The set client `c` runs on: its pin, or placement over its universe.
    pub(super) fn set_of(&self, c: usize) -> Vec<u64> {
        let client = &self.clients[c];
        client.pin.clone().unwrap_or_else(|| {
            placed(
                &self.rank,
                &client.universe,
                self.replicas.min(client.universe.len()),
            )
        })
    }

    /// The set a growth of `set` moves to: `set`, filled up to the replica
    /// count with the workers of the client's universe that rank first.
    pub(super) fn grown(&self, c: usize, set: &[u64]) -> Option<Vec<u64>> {
        let universe = &self.clients[c].universe;
        let k = self.replicas.min(universe.len());
        if set.len() >= k {
            return None;
        }
        let mut to: Vec<u64> = set.to_vec();
        to.extend(
            self.rank
                .iter()
                .copied()
                .filter(|w| universe.contains(w) && !set.contains(w))
                .take(k - set.len()),
        );
        to.sort_unstable();
        Some(to)
    }

    pub(super) fn config(set: &[u64]) -> Config {
        Config::majority(set.iter().copied()).expect("a set")
    }

    pub(super) fn send_out(&mut self, c: usize, set: &[u64], out: Vec<(u64, Request<u64>)>) {
        let from = self.clients[c].id;
        for (to, request) in out {
            if let Request::Freeze { ballot, .. } = &request
                && *ballot > Tag::default()
                && let Some(d) = &mut self.clients[c].running
                && Some(*ballot) > d.growing.1
            {
                d.growing.1 = Some(*ballot);
                d.growing.2 += 1;
                self.ballots = self.ballots.max(d.growing.2);
            }
            self.send(GrowEvent::ToServer {
                to,
                from,
                set: set.to_vec(),
                request,
            });
        }
    }

    pub(super) fn arm(&mut self, c: usize) {
        if let Some(d) = &mut self.clients[c].running {
            d.run += 1;
            let run = d.run;
            self.at(self.resend_after, GrowEvent::ClientTimer { client: c, run });
        }
    }

    pub(super) fn start(&mut self, c: usize) {
        let invoke = self.tick();
        let pick = self.rng.below(100);
        let (plan, action) = if pick < 30 {
            let v = self.next_value;
            self.next_value += 1;
            (Plan::Write(v), Action::Write(v))
        } else if pick < 65 {
            let v = self.next_value;
            self.next_value += 1;
            let expected = self.clients[c].last;
            (
                Plan::Cas(expected, v),
                Action::Cas {
                    expected,
                    new: v,
                    found: None,
                },
            )
        } else {
            (Plan::Read, Action::Read(None))
        };
        let client = &mut self.clients[c];
        client.left -= 1;
        client.running = Some(Driver {
            plan,
            op: None,
            idx: self.history.len(),
            grow: None,
            to: Vec::new(),
            run: 0,
            hops: 0,
            growing: (0, None, 0),
        });
        self.history.push(HistOp {
            invoke,
            response: None,
            action,
        });
        let set = self.set_of(c);
        self.proceed(c, set);
        self.arm(c);
    }

    /// The sets in use: those that a replica belongs to, awaits or sealed,
    /// and those that a client runs on or grows to.
    pub(super) fn in_use(&self) -> BTreeSet<Vec<u64>> {
        let mut sets = BTreeSet::new();
        for s in &self.servers {
            let d = s.replica.durable();
            sets.insert(d.set.clone());
            sets.extend(d.sealed.iter().map(|s| s.to.clone()));
        }
        for c in 0..self.clients.len() {
            let set = self.set_of(c);
            sets.extend(self.grown(c, &set));
            sets.insert(set);
            let running = self.clients[c].running.as_ref();
            sets.extend(running.filter(|d| d.grow.is_some()).map(|d| d.to.clone()));
        }
        sets
    }

    /// A server loses its state, if every set in use keeps as many that
    /// know theirs as a recovery reads, and starts again.
    pub(super) fn lose(&mut self) {
        let sets = self.in_use();
        let ready = |s: &Server| s.up && s.catching_up.is_none() && !s.replica.is_recovering();
        let spared = |id: u64| {
            sets.iter().filter(|set| set.contains(&id)).all(|set| {
                let others = set.iter().filter(|&&w| w != id);
                let know = others.filter(|&&w| ready(&self.servers[w as usize - 1]));
                know.count() > (set.len() - 1) / 2
            })
        };
        let able: Vec<u64> = (1..=self.servers.len() as u64)
            .filter(|&id| ready(&self.servers[id as usize - 1]) && spared(id))
            .collect();
        if !able.is_empty() {
            let id = able[self.rng.below(able.len() as u64) as usize];
            let others = self.joined.iter().copied().filter(|&w| w != id).collect();
            let s = &mut self.servers[id as usize - 1];
            s.incarnation += 1;
            s.lost = true;
            s.replica = RegisterReplica::recovering(s.incarnation);
            s.catching_up = Some((others, Default::default()));
            self.losses -= 1;
            self.lost += 1;
            let after = self.rng.below(400);
            self.at(after, GrowEvent::CatchUpTimer(id));
        }
        if self.losses > 0 {
            let next = 50 + self.rng.below(600);
            self.at(next, GrowEvent::Lose);
        }
    }

    /// Server `id` starts the recovery of its replica, again if it had one.
    fn start_recovery(&mut self, id: u64) {
        let s = &mut self.servers[id as usize - 1];
        let mut members = s.universe.clone();
        members.extend(s.replica.set());
        members.extend(s.replica.rivals().iter().flatten());
        let first = placed(&self.rank, &members, self.replicas.min(members.len()));
        let (r, out) = Recovery::start(id, &s.replica, &first, self.now);
        let set = r.set().to_vec();
        s.recovery = Some(r);
        self.recover(id, set, out);
    }

    /// Server `id` goes on with the recovery of its replica.
    pub(super) fn recover(&mut self, id: u64, set: Vec<u64>, out: Outgoing<u64>) {
        for (to, request) in out {
            self.send(GrowEvent::ToServer {
                to,
                from: id,
                set: set.clone(),
                request,
            });
        }
        let s = &mut self.servers[id as usize - 1];
        if let Some(found) = s.recovery.as_ref().and_then(Recovery::done) {
            s.replica.recover(&found);
            s.recovery = None;
        }
    }

    /// Goes on on `set`: grows it if it is smaller than the client's
    /// universe allows, else runs the operation there, again if it ended in
    /// a move.
    pub(super) fn proceed(&mut self, c: usize, set: Vec<u64>) {
        let to = self.grown(c, &set);
        let config = Self::config(&set);
        self.run_on(c, set, config, to);
    }

    /// Runs the growth of `set` to `to`, or the operation on `set`.
    pub(super) fn run_on(&mut self, c: usize, set: Vec<u64>, config: Config, to: Option<Vec<u64>>) {
        let client = &mut self.clients[c];
        client.next_op += 1;
        let me = (client.id, 1);
        let n = client.next_op;
        let d = client.running.as_mut().expect("running");
        d.hops += 1;
        if std::env::var("NOXERVE_SIM_LOG").is_ok() {
            eprintln!(
                "{} client {} hop {} on {set:?}, grow to {to:?}, op {:?}",
                self.now,
                client.id,
                d.hops,
                d.op.as_ref().and_then(|o| o.outcome().cloned())
            );
        }
        if d.hops > 40 {
            // Gives up: the operation stays open, and the run fails its
            // completion check.
            client.running = None;
            return;
        }
        let out = if let Some(to) = to {
            let (g, out) = Operation::grow(me, config, 0, n, to.clone());
            d.to = to;
            d.grow = Some(g);
            d.growing = (self.now, None, 0);
            if self.kill && self.killed.is_none() {
                let at = self.now + self.rng.below(1_500);
                self.seq += 1;
                self.queue.insert((at, self.seq), GrowEvent::Kill(c));
            }
            out
        } else if let Some(op) = &mut d.op {
            op.retarget(config, 0)
        } else {
            let (op, out) = match d.plan {
                Plan::Read => Operation::read(me, config, 0, n),
                Plan::Write(v) => Operation::write(me, config, 0, n, v),
                Plan::Cas(expected, v) => Operation::compare_and_set(me, config, 0, n, expected, v),
            };
            d.op = Some(op);
            out
        };
        self.send_out(c, &set, out);
    }

    /// The growth or operation of client `c` ended in a move.
    pub(super) fn moved(&mut self, c: usize, outcome: Outcome<u64>, current: Vec<u64>) {
        let client = &mut self.clients[c];
        let set = match outcome {
            Outcome::Pinned { set } => {
                client.universe.extend(set.iter().copied());
                set
            }
            Outcome::Moving { to } => {
                client.universe.extend(to.iter().copied());
                current
            }
            Outcome::Grown { set } => {
                self.grown += 1;
                set
            }
            o => panic!("not a move: {o:?}"),
        };
        let client = &mut self.clients[c];
        client.pin = Some(set.clone());
        self.proceed(c, set);
    }

    pub(super) fn client_reply(&mut self, c: usize, from: u64, reply: Reply<u64>) {
        self.advance(c, |op| op.handle(from, reply));
    }

    /// Runs `step` on what client `c` waits for, and goes on if that ended
    /// it.
    pub(super) fn advance(
        &mut self,
        c: usize,
        step: impl FnOnce(&mut Operation<u64>) -> Outgoing<u64>,
    ) {
        let Some(d) = &mut self.clients[c].running else {
            return;
        };
        let running = match &mut d.grow {
            Some(g) => g,
            None => match &mut d.op {
                Some(op) => op,
                None => return,
            },
        };
        let set = running.config().replicas().to_vec();
        let out = step(running);
        let outcome = running.outcome().cloned();
        // A growth that installs does so on the set it grew to.
        let now = running.config().replicas().to_vec();
        self.send_out(c, &now, out);
        match outcome {
            None => {}
            Some(o @ (Outcome::Pinned { .. } | Outcome::Moving { .. } | Outcome::Grown { .. })) => {
                let d = self.clients[c].running.as_mut().expect("running");
                if d.grow.take().is_some() {
                    self.longest = self.longest.max(self.now - d.growing.0);
                }
                self.moved(c, o, set);
            }
            Some(outcome) => self.ended(c, outcome),
        }
    }

    /// Drops a growth that waits for the workers of the new set, unless a
    /// replica sent the operation to it: the operation runs on the set as it
    /// is, and the next one grows it.
    pub(super) fn give_up(&mut self, c: usize) {
        let Some(d) = &mut self.clients[c].running else {
            return;
        };
        let sent = d.op.as_ref().and_then(Operation::outcome);
        let moving = matches!(sent, Some(Outcome::Moving { .. }));
        if moving || !d.grow.as_ref().is_some_and(Operation::is_held_up) {
            return;
        }
        let config = d.grow.take().expect("a growth").config().clone();
        self.given_up += 1;
        self.run_on(c, config.replicas().to_vec(), config, None);
    }

    pub(super) fn ended(&mut self, c: usize, outcome: Outcome<u64>) {
        let response = self.tick();
        if std::env::var("NOXERVE_SIM_LOG").is_ok() {
            let d = self.clients[c].running.as_ref().expect("running");
            eprintln!(
                "{} client {} op #{} [{}..{response}] ends {outcome:?}",
                self.now, self.clients[c].id, d.idx, self.history[d.idx].invoke
            );
        }
        self.ended += 1;
        let d = self.clients[c].running.take().expect("running");
        let h = &mut self.history[d.idx];
        if outcome != Outcome::Conflict {
            h.response = Some(response);
        }
        let last = &mut self.clients[c].last;
        match (outcome, &mut h.action) {
            (Outcome::Read { value, .. }, a) => {
                *a = Action::Read(value);
                *last = value;
            }
            (Outcome::Mismatch { value, .. }, Action::Cas { found, .. }) => {
                *found = Some(value);
                *last = value;
            }
            (Outcome::Swapped { .. }, Action::Cas { new, .. }) => *last = Some(*new),
            (Outcome::Written { .. }, Action::Write(v)) => *last = Some(*v),
            (Outcome::Conflict, _) => {}
            (o, a) => panic!("{o:?} ends {a:?}"),
        }
        if c == 0 && self.ended == 1 {
            // The key exists: the group grows, and the other clients start.
            let mut t = 50;
            for id in self.joined.len() as u64 + 1..=self.servers.len() as u64 {
                self.at(t, GrowEvent::Join(id));
                t += 100 + self.rng.below(400);
            }
            for other in 1..self.clients.len() {
                let at = self.rng.below(200);
                self.at(at, GrowEvent::Start(other));
            }
        }
        if self.clients[c].left > 0 {
            let think = self.rng.below(60);
            self.at(think, GrowEvent::Start(c));
        }
    }

    pub(super) fn server_request(
        &mut self,
        to: u64,
        from: u64,
        set: Vec<u64>,
        request: Request<u64>,
    ) {
        let s = &mut self.servers[to as usize - 1];
        if !s.up {
            return;
        }
        if s.busy > self.now {
            let delay = s.busy - self.now;
            let again = GrowEvent::ToServer {
                to,
                from,
                set,
                request,
            };
            self.at(delay, again);
            return;
        }
        s.universe.extend(set.iter().copied());
        let reply = if s.catching_up.is_some() {
            // A notice gets no answer.
            let Some(reply) =
                RegisterReplica::<u64>::recovering(s.incarnation).handle(from, &set, request)
            else {
                return;
            };
            reply
        } else {
            // A replica not pinned yet accepts only the set placement gives
            // over its own universe; the runtime library checks this before
            // it hands the request over. Growth's requests are exempt.
            let genesis = matches!(
                request,
                Request::Query { .. } | Request::Prepare { .. } | Request::Store { .. }
            );
            if genesis && s.replica.set().is_empty() {
                let agreed = placed(&self.rank, &s.universe, self.replicas.min(s.universe.len()));
                if agreed != set {
                    let id = request.id();
                    let reply = Reply {
                        id,
                        incarnation: s.incarnation,
                        recovered: s.replica.durable().recovered.clone(),
                        from: Vec::new(),
                        answer: Answer::Pinned { set: agreed },
                    };
                    self.reply(to, from, reply);
                    return;
                }
            }
            let s = &mut self.servers[to as usize - 1];
            let before = s.replica.durable().clone();
            let shown = format!("{request:?}");
            let Some(reply) = s.replica.handle(from, &set, request) else {
                return;
            };
            if self.store.0 > 0 && s.replica.durable() != &before {
                s.busy = self.now + self.store.0 + self.rng.below(self.store.1 + 1);
            }
            if std::env::var("NOXERVE_SIM_LOG").is_ok() && s.replica.durable() != &before {
                let d = s.replica.durable();
                eprintln!(
                    "{} server {to} from {from} for {set:?}: {} -> {:?}; now set {:?} tag {:?} value {:?} moving {:?} sealed {:?}",
                    self.now,
                    short(&shown),
                    reply.answer,
                    d.set,
                    (d.tag.stamp.sequence, d.tag.writer, d.tag.op),
                    d.value,
                    d.moving,
                    d.sealed
                        .as_ref()
                        .map(|x| (x.to.clone(), x.value, x.adopted))
                );
            }
            self.widest = self.widest.max(s.replica.set().len());
            reply
        };
        self.reply(to, from, reply);
    }

    pub(super) fn reply(&mut self, from: u64, to: u64, reply: Reply<u64>) {
        let event = match to.checked_sub(CLIENT_BASE) {
            Some(c) => GrowEvent::ToClient {
                to: c as usize,
                from,
                reply,
            },
            None => GrowEvent::ToRecovery { to, from, reply },
        };
        let stored = self.servers[from as usize - 1].busy;
        if stored > self.now {
            // The answer leaves once the change is stored.
            let delay = stored - self.now + 1 + self.rng.below(self.max_delay);
            self.at(delay, event);
            return;
        }
        self.send(event);
    }

    pub(super) fn step(&mut self) -> bool {
        let Some(((time, _), event)) = self.queue.pop_first() else {
            return false;
        };
        self.now = time;
        match event {
            GrowEvent::Start(c) => self.start(c),
            GrowEvent::Crash(id) => self.servers[id as usize - 1].up = false,
            GrowEvent::Kill(c) => {
                let client = &mut self.clients[c];
                if self.killed.is_none()
                    && client.running.as_ref().is_some_and(|d| d.grow.is_some())
                {
                    client.running = None;
                    client.left = 0;
                    self.killed = Some(c);
                }
            }
            GrowEvent::ToServer {
                to,
                from,
                set,
                request,
            } => self.server_request(to, from, set, request),
            GrowEvent::ToClient { to, from, reply } => self.client_reply(to, from, reply),
            GrowEvent::Lose => self.lose(),
            GrowEvent::ToRecovery { to, from, reply } => {
                if let Some(r) = &mut self.servers[to as usize - 1].recovery {
                    let out = r.handle(from, reply);
                    let set = r.set().to_vec();
                    self.recover(to, set, out);
                }
            }
            GrowEvent::RecoverTimer(id) => {
                if let Some(r) = &self.servers[id as usize - 1].recovery {
                    if r.is_stuck() {
                        self.start_recovery(id);
                    } else {
                        let (set, out) = (r.set().to_vec(), r.resend());
                        self.recover(id, set, out);
                    }
                    self.at(self.resend_after, GrowEvent::RecoverTimer(id));
                }
            }
            GrowEvent::Join(id) => {
                let members: BTreeSet<u64> = self.joined.iter().copied().collect();
                self.joined.push(id);
                let s = &mut self.servers[id as usize - 1];
                s.up = true;
                s.universe = members.clone();
                s.universe.insert(id);
                if !self.skip_catch_up {
                    s.catching_up = Some((members, Default::default()));
                    // The listings may come late: clients may learn of the
                    // joiner first, and grow the key's set to it.
                    let after = self.rng.below(400);
                    self.at(after, GrowEvent::CatchUpTimer(id));
                }
                for c in 0..self.clients.len() {
                    let at = 1 + self.rng.below(300);
                    self.at(
                        at,
                        GrowEvent::Learn {
                            client: c,
                            server: id,
                        },
                    );
                }
            }
            GrowEvent::Learn { client, server } => {
                self.clients[client].universe.insert(server);
            }
            GrowEvent::CatchUpTimer(id) => {
                let s = &self.servers[id as usize - 1];
                if let Some((pending, _)) = &s.catching_up {
                    for &to in pending.clone().iter() {
                        self.send(GrowEvent::Keys { to, from: id });
                    }
                    self.at(self.resend_after, GrowEvent::CatchUpTimer(id));
                }
            }
            GrowEvent::Keys { to, from } => {
                let s = &mut self.servers[to as usize - 1];
                if s.up {
                    // Answering a joiner, the member learns it.
                    s.universe.insert(from);
                    let pin = (s.replica.set().to_vec(), s.replica.durable().from.clone());
                    let lost = s.lost || s.replica.is_recovering();
                    let pin = Listed { pin, lost };
                    // One that catches up holds no pin yet, and has answered
                    // nothing. One that lost its state names none either:
                    // two such do not wait for each other.
                    self.send(GrowEvent::KeysAnswer {
                        to: from,
                        from: to,
                        pin,
                    });
                }
            }
            GrowEvent::KeysAnswer { to, from, pin } => {
                let s = &mut self.servers[to as usize - 1];
                if let Some((pending, named)) = &mut s.catching_up
                    && pending.remove(&from)
                {
                    named.push((from, pin));
                    if pending.is_empty() {
                        let (_, named) = s.catching_up.take().expect("catching up");
                        let (pin, rivals) = known_set(to, s.lost, &named);
                        // The key's pin, learned before the joiner answers
                        // anything. A growth that added the joiner meanwhile
                        // owes it an install; another set it only names.
                        let (set, from) = pin;
                        // A key that nobody names was pinned nowhere: the
                        // replica starts empty.
                        let lost = std::mem::take(&mut s.lost) && !set.is_empty();
                        self.awaited += usize::from(set.contains(&to) && !lost);
                        s.replica = RegisterReplica::learned(to, &set, &from, lost, s.incarnation);
                        if lost {
                            for set in &rivals {
                                s.replica.name(set, &[]);
                            }
                            self.start_recovery(to);
                            self.at(self.resend_after, GrowEvent::RecoverTimer(to));
                        }
                    }
                }
            }
            GrowEvent::ClientTimer { client, run } => {
                let Some(d) = &self.clients[client].running else {
                    return true;
                };
                if d.run != run {
                    return true;
                }
                self.advance(client, Operation::tick);
                self.give_up(client);
                self.arm(client);
            }
        }
        true
    }

    pub(super) fn run(&mut self, until: u64) {
        while self.now < until && self.step() {}
    }

    pub(super) fn all_done(&self) -> bool {
        self.history.len() == self.clients.len() * 8 && self.ended == self.history.len()
    }

    /// Whether every client that was not killed completed all it had to run.
    pub(super) fn survivors_done(&self) -> bool {
        self.clients
            .iter()
            .all(|c| c.left == 0 && c.running.is_none())
            && self.ended + usize::from(self.killed.is_some()) == self.history.len()
    }

    /// Where every member stands, for a failure's message.
    pub(super) fn dump(&self) -> String {
        let mut text = format!("rank {:?}, joined {:?}\n", self.rank, self.joined);
        for (i, s) in self.servers.iter().enumerate() {
            text += &format!(
                "server {}: up {}, catching up {:?}, universe {:?}, {:?}\n",
                i + 1,
                s.up,
                s.catching_up,
                s.universe,
                s.replica.durable()
            );
        }
        for c in &self.clients {
            text += &format!(
                "client {}: left {}, universe {:?}, pin {:?}, ",
                c.id, c.left, c.universe, c.pin
            );
            match &c.running {
                None => text += "idle\n",
                Some(d) => {
                    text += &format!(
                        "hops {}, grow {:?}, op {:?}\n",
                        d.hops,
                        d.grow
                            .as_ref()
                            .map(|g| (g.config().replicas().to_vec(), g.outcome().cloned())),
                        d.op.as_ref()
                            .map(|o| (o.config().replicas().to_vec(), o.outcome().cloned()))
                    )
                }
            }
        }
        text
    }
}
