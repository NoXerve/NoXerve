//! A replica that sealed a growth still belongs to the old set; only an
//! install moves it. Each test here is a sequence in which a replica that
//! confuses the two loses a completed write or stops a key for good.

use super::*;

pub(super) type Set = [WorkerId];
pub(super) type Reach<'a> = &'a dyn Fn(WorkerId, &Request<u32>) -> bool;

pub(super) const S: [WorkerId; 3] = [1, 2, 3];
pub(super) const T: [WorkerId; 5] = [1, 2, 3, 4, 5];

pub(super) fn majority(set: &Set) -> Config {
    Config::majority(set.iter().copied()).unwrap()
}

pub(super) fn written(o: Option<Outcome<u32>>) -> bool {
    matches!(o, Some(Outcome::Written { .. }))
}

/// The value a read returned; `None` if it did not end.
pub(super) fn read(o: Option<Outcome<u32>>) -> Option<Option<u32>> {
    match o {
        Some(Outcome::Read { value, .. }) => Some(value),
        _ => None,
    }
}

/// Workers with one replica each, and a runtime's part: an operation grows
/// a set that is too small and follows the key, and a replica that lost
/// its state recovers on the set a request names.
pub(super) struct Group {
    pub(super) ws: Workers,
    ops: u64,
}

impl Group {
    /// The old set, each pinned to it, and the joiners `new`, which learned
    /// it as they caught up.
    pub(super) fn new(old: &Set, new: &Set) -> Self {
        let all = old.iter().chain(new);
        Self {
            ws: all.map(|&w| (w, pinned(old))).collect(),
            ops: 0,
        }
    }

    pub(super) fn op(&mut self) -> u64 {
        self.ops += 1;
        self.ops
    }

    fn answer(
        &mut self,
        client: WorkerId,
        set: &Set,
        to: WorkerId,
        r: Request<u32>,
    ) -> Option<Reply<u32>> {
        let reply = self.ws.get_mut(&to).unwrap().handle(client, set, r);
        self.recover(to, &|_, _| true);
        reply
    }

    /// Recovers the replica of `me` as far as it gets while it reaches
    /// those `reach` holds.
    pub(super) fn recover(&mut self, me: WorkerId, reach: Reach) {
        if !self.ws[&me].is_recovering() || self.ws[&me].set().is_empty() {
            return;
        }
        let first = self.ws[&me].set().to_vec();
        let (mut r, mut out) = Recovery::start(me, &self.ws[&me], &first, 1);
        while !out.is_empty() {
            let mut next = Vec::new();
            for (to, q) in out {
                if reach(to, &q) && r.done().is_none() {
                    let set = r.set().to_vec();
                    let reply = self.ws.get_mut(&to).unwrap().handle(me, &set, q);
                    let reply = reply.expect("a recovery is answered");
                    next.extend(r.handle(to, reply));
                }
            }
            out = next;
        }
        if let Some(found) = r.done() {
            self.ws.get_mut(&me).unwrap().recover(&found);
        }
    }

    /// Delivers `out` once to the workers it reaches, those of `order`
    /// first, and returns what the operation sends next.
    fn once(
        &mut self,
        op: &mut Operation<u32>,
        mut out: Outgoing<u32>,
        reach: Reach,
        order: &Set,
    ) -> Outgoing<u32> {
        out.sort_by_key(|(to, _)| order.iter().position(|o| o == to).unwrap_or(order.len()));
        let mut next = Vec::new();
        for (to, request) in out {
            if reach(to, &request) || asks_a_joiner(op, to, &request) {
                let set = op.config().replicas().to_vec();
                if let Some(reply) = self.answer(op.client, &set, to, request) {
                    next.extend(op.handle(to, reply));
                }
            }
        }
        next
    }

    /// Runs `op` until it ends, or 60 rounds have passed.
    fn run(
        &mut self,
        op: &mut Operation<u32>,
        mut out: Outgoing<u32>,
        reach: Reach,
        order: &Set,
    ) -> Option<Outcome<u32>> {
        for _ in 0..60 {
            while !out.is_empty() {
                out = self.once(op, out, reach, order);
            }
            if let Some(outcome) = op.outcome() {
                return Some(outcome.clone());
            }
            out = op.tick();
        }
        None
    }

    /// Runs `op` until what it sends next is `what`, and returns that.
    pub(super) fn until(
        &mut self,
        op: &mut Operation<u32>,
        mut out: Outgoing<u32>,
        reach: Reach,
        what: impl Fn(&Request<u32>) -> bool,
    ) -> Outgoing<u32> {
        for _ in 0..60 {
            if out.iter().any(|(_, r)| what(r)) {
                return out;
            }
            out = self.once(op, out, reach, &[]);
            if out.is_empty() {
                out = op.tick();
            }
        }
        panic!("it never sends that");
    }

    /// An operation of `client`, which uses `set` for the key: it writes
    /// `value`, or reads. A set smaller than `goal` grows to it first.
    fn go(
        &mut self,
        client: WorkerId,
        (set, goal): (&Set, &Set),
        value: Option<u32>,
        reach: Reach,
        order: &Set,
    ) -> Option<Outcome<u32>> {
        let mut set = set.to_vec();
        let mut running: Option<Operation<u32>> = None;
        let mut moving = None;
        for _ in 0..9 {
            let to = (set.len() < goal.len()).then(|| goal.to_vec());
            let no = self.op();
            if let Some(to) = to.or(moving.take()) {
                let (mut g, out) = Operation::grow((client, 1), majority(&set), 1, no, to);
                match self.run(&mut g, out, reach, order)? {
                    Outcome::Grown { set: next } | Outcome::Pinned { set: next } => set = next,
                    _ => {}
                }
                continue;
            }
            let config = majority(&set);
            let (mut op, out) = match (running.take(), value) {
                (Some(mut op), _) => {
                    let out = op.retarget(config, 1);
                    (op, out)
                }
                (None, Some(v)) => Operation::write((client, 1), config, 1, no, v),
                (None, None) => Operation::read((client, 1), config, 1, no),
            };
            match self.run(&mut op, out, reach, order)? {
                Outcome::Moving { to } => moving = Some(to),
                Outcome::Pinned { set: next } => set = next,
                done => return Some(done),
            }
            running = Some(op);
        }
        None
    }

    /// A growth of `set` to `to` by `client` that freezes `frozen`, then
    /// seals `sealed` alone and dies. Returns it, with its other seals.
    fn half_grown(
        &mut self,
        client: WorkerId,
        (set, to): (&Set, &Set),
        frozen: &Set,
        sealed: &Set,
    ) -> (Operation<u32>, Outgoing<u32>) {
        let no = self.op();
        let (mut g, out) = Operation::grow((client, 1), majority(set), 1, no, to.to_vec());
        let reach = |w: WorkerId, _: &Request<u32>| frozen.contains(&w);
        let seals = self.until(&mut g, out, &reach, |r| matches!(r, Request::Seal { .. }));
        let (now, later): (Outgoing<u32>, _) =
            seals.into_iter().partition(|(w, _)| sealed.contains(w));
        let next = self.once(&mut g, now, &|_, _| true, &[]);
        assert!(next.is_empty(), "decided already");
        (g, later)
    }

    /// Worker `me` starts without state and learns the key's set from what
    /// `named` answer: the widest a growth reached, else the first.
    fn rejoin(&mut self, me: WorkerId, named: &Set, lost: bool) {
        let pins = named.iter().map(|w| self.ws[w].durable());
        let best = pins.max_by_key(|d| (!d.from.is_empty(), d.set.len()));
        let best = best.unwrap();
        let replica = RegisterReplica::learned(me, &best.set, &best.from, lost, 2);
        self.ws.insert(me, replica);
        self.recover(me, &|_, _| true);
    }
}

pub(super) const ALL: Reach = &|_, _| true;

/// The key holds 7; a write of 8 reached worker 3 alone.
fn half_written() -> Group {
    let mut g = Group::new(&S, &[4, 5]);
    assert!(written(g.go(50, (&S, &S), Some(7), ALL, &[])));
    let no = g.op();
    let (mut half, out) = Operation::write((51, 1), majority(&S), 1, no, 8);
    let query = |w: WorkerId, _: &Request<u32>| w != 3;
    let stores = g.until(&mut half, out, &query, |r| {
        matches!(r, Request::Store { .. })
    });
    g.once(&mut half, stores, &|w, _| w == 3, &[]);
    assert_eq!(g.ws[&3].value(), Some(&8));
    g
}

/// After [`half_written`], growth 10 sealed worker 1 with 7 and died; growth 11, which did not hear worker 1,
/// decided on 2 and 3 with 8, and installed on S. Returns the group and
/// growth 11's seal for worker 1, still on its way.
fn decided_without_one() -> (Group, Outgoing<u32>) {
    let mut g = half_written();
    g.half_grown(10, (&S, &T), &[1, 2], &[1]);
    let no = g.op();
    let (mut other, out) = Operation::grow((11, 1), majority(&S), 1, no, T.to_vec());
    let reach = |w: WorkerId, _: &Request<u32>| w == 2 || w == 3;
    let seals = g.until(&mut other, out, &reach, |r| {
        matches!(r, Request::Seal { .. })
    });
    let (late, now): (Outgoing<u32>, _) = seals.into_iter().partition(|(w, _)| *w == 1);
    assert_eq!(late.len(), 1);
    let install = g.once(&mut other, now, ALL, &[]);
    assert!(matches!(install[0].1, Request::Install { .. }));
    let end = g.run(&mut other, install, &|w, _| w <= 3, &[]);
    assert!(matches!(end, Some(Outcome::Grown { set }) if set == T));
    (g, late)
}

/// A seal of the old set that arrives after the install changes nothing:
/// the replica holds newer writes of the new set.
#[test]
fn a_late_seal_leaves_an_installed_replica_alone() {
    let (mut g, late) = decided_without_one();
    assert_eq!(read(g.go(12, (&T, &T), None, ALL, &[4, 5])), Some(Some(8)));
    let reach = |w: WorkerId, _: &Request<u32>| [1, 2, 4].contains(&w);
    assert!(written(g.go(12, (&T, &T), Some(9), &reach, &[])));
    for (to, seal) in late {
        g.ws.get_mut(&to).unwrap().handle(11, &S, seal);
    }
    let reach = |w: WorkerId, _: &Request<u32>| [1, 3, 5].contains(&w);
    assert_eq!(read(g.go(13, (&T, &T), None, &reach, &[])), Some(Some(9)));
}

/// A growth by a worker that missed the install finds the move done, and
/// puts no replica back to what was sealed.
#[test]
fn a_growth_that_missed_the_install_rolls_nothing_back() {
    let (mut g, _) = decided_without_one();
    // The write's store to 2 is lost, and 5 hears nothing.
    let reach = |w: WorkerId, r: &Request<u32>| {
        w != 5 && !(w == 2 && matches!(r, Request::Store { .. } | Request::Prepare { .. }))
    };
    assert!(written(g.go(12, (&T, &T), Some(9), &reach, &[4])));
    assert_eq!(g.ws[&5].set(), S);
    let order = [1, 2, 5, 4];
    let end = g.go(5, (&S, &T), None, &|w, _| w != 3, &order);
    assert_eq!(read(end), Some(Some(9)));
}

/// One seal decides nothing, so no worker learns the new set from it: when
/// the worker that sealed is gone for good, the key grows to another set.
#[test]
fn a_set_one_replica_sealed_is_named_to_nobody() {
    let other = [1, 2, 3, 6, 7];
    let mut g = Group::new(&S, &[4, 5]);
    assert!(written(g.go(50, (&S, &S), Some(7), ALL, &[])));
    g.half_grown(10, (&S, &T), &[1, 2], &[1]);
    for w in [6, 7] {
        g.rejoin(w, &[1, 2, 3], false);
    }
    let end = g.go(2, (&S, &other), None, &|w, _| w != 1, &[]);
    assert_eq!(read(end), Some(Some(7)));
}

/// As before, and 4 and 5 lost their state and learned the key's set from
/// the replica that sealed: they form no quorum of a set that no growth
/// decided, next to the quorum of the set that one did.
#[test]
fn a_set_one_replica_sealed_completes_no_write() {
    let other = [1, 2, 3, 6, 7];
    let mut g = Group::new(&S, &[4, 5, 6, 7]);
    assert!(written(g.go(50, (&S, &S), Some(7), ALL, &[])));
    g.half_grown(10, (&S, &T), &[1, 2], &[1]);
    for w in [4, 5] {
        g.rejoin(w, &[1, 2, 3], true);
    }
    let set = g.ws[&4].set().to_vec();
    let left = g.go(
        4,
        (&set, &set),
        Some(8),
        &|w, _| [1, 4, 5].contains(&w),
        &[],
    );
    let right = g.go(
        3,
        (&S, &other),
        Some(9),
        &|w, _| [2, 3, 6, 7].contains(&w),
        &[],
    );
    assert!(written(right));
    assert!(!written(left), "two sets completed writes");
    let set = g.ws[&4].set().to_vec();
    assert_eq!(
        read(g.go(4, (&set, &set), None, ALL, &[4, 5, 1])),
        Some(Some(9))
    );
}

/// Worker 3 lost its state. It recovers while a growth froze the old set
/// and sealed half of it, and takes over no freeze: that belongs to the
/// old set. The new set answers with 3 in its quorum.
#[test]
fn a_recovery_takes_no_freeze_of_another_set() {
    let (two, three) = ([1, 2], [1, 2, 3]);
    let mut g = Group::new(&two, &[3]);
    assert!(written(g.go(50, (&two, &two), Some(7), ALL, &[])));
    let (mut grow, _) = g.half_grown(10, (&two, &three), &two, &[2]);
    g.rejoin(3, &two, true);
    let out = grow.resend();
    let end = g.run(&mut grow, out, ALL, &[]);
    assert!(matches!(end, Some(Outcome::Grown { set }) if set == three));
    let reach = |w: WorkerId, _: &Request<u32>| w != 2;
    assert!(written(g.go(11, (&three, &three), Some(8), &reach, &[])));
    let reach = |w: WorkerId, _: &Request<u32>| w != 1;
    let end = g.go(12, (&three, &three), None, &reach, &[]);
    assert_eq!(read(end), Some(Some(8)));
}

/// Worker 3 was the first that the install reached. It promised a
/// compare-and-set its ballot on the new set, and lost its state. The
/// workers it asks know the old set alone, which does not hold it. The
/// install that comes later must not make it a fresh member, since its
/// promise still counts: it recovers on the new set first, and those it
/// reads name the recovery, which drops the promise.
#[test]
fn an_install_after_a_loss_starts_a_recovery() {
    let (one, three) = ([1], [1, 2, 3]);
    let mut g = Group::new(&one, &[2, 3]);
    assert!(written(g.go(50, (&one, &one), Some(7), ALL, &[])));
    let no = g.op();
    let (mut grow, out) = Operation::grow((10, 1), majority(&one), 1, no, three.to_vec());
    let install = |r: &Request<u32>| matches!(r, Request::Install { .. });
    let installs = g.until(&mut grow, out, ALL, install);
    g.once(&mut grow, installs.clone(), &|w, _| w == 3, &[]);
    let no = g.op();
    let (mut cas, out) = Operation::compare_and_set((11, 1), majority(&three), 1, no, Some(7), 8);
    // Its first ballot is below the tag that 3 holds.
    let out = g.once(&mut cas, out, &|w, _| w == 3, &[]);
    g.once(&mut cas, out, &|w, _| w == 3, &[]);
    assert!(g.ws[&3].promised() > Tag::default());

    g.rejoin(3, &[1, 2], true);
    for _ in 0..2 {
        g.once(&mut grow, installs.clone(), ALL, &[]);
    }
    assert_eq!(g.ws[&3].set(), three);
    // A write of another client, below the ballot promised.
    let (mut w, out) = Operation::write((5, 1), majority(&three), 1, 1, 9);
    let end = g.run(&mut w, out, &|w, _| w != 1, &[]);
    assert!(written(end));
    let out = cas.resend();
    let end = g.run(&mut cas, out, ALL, &[1, 2, 3]);
    assert!(
        matches!(end, Some(Outcome::Mismatch { value: Some(9), .. })),
        "the write of 9 is lost: {end:?}"
    );
}

/// A growth sealed 1 and 2, which decides it, and died. Worker 2 loses its
/// state and takes a copy of the seal from 1, then 1 goes down. The next
/// growth, which wants another set and hears 3 hold a newer value that no
/// quorum stored, still finds the move and its value through the copy.
#[test]
fn a_decided_move_is_found_through_a_copy() {
    let other = [1, 2, 3, 6, 7];
    let mut g = half_written();
    for w in [6, 7] {
        g.ws.insert(w, pinned(&S));
    }
    let (mut dead, late) = g.half_grown(10, (&S, &T), &[1, 2], &[1]);
    let installs = g.once(&mut dead, late, &|w, _| w == 2, &[]);
    assert!(matches!(installs[0].1, Request::Install { .. }));
    g.rejoin(2, &[1, 3, 4, 5], true);
    let copy = g.ws[&2].durable().sealed.as_ref().expect("a copy");
    assert!(copy.adopted);
    let end = g.go(3, (&S, &other), None, &|w, _| w != 1, &[]);
    assert_eq!(read(end), Some(Some(7)));
    assert_eq!(g.ws[&3].set(), T);
}

/// As before, but the growth sealed 1 alone, which decides nothing. The
/// copy on 2 is all that is left of it once 1 is down for good. It holds up
/// no growth: the next one completes the move it names.
#[test]
fn a_seal_that_survives_as_a_copy_blocks_no_growth() {
    let other = [1, 2, 3, 6, 7];
    let mut g = half_written();
    for w in [6, 7] {
        g.ws.insert(w, pinned(&S));
    }
    g.half_grown(10, (&S, &T), &[1, 2], &[1]);
    g.rejoin(2, &[1, 3, 4, 5], true);
    assert!(g.ws[&2].durable().sealed.is_some());
    let reach = |w: WorkerId, _: &Request<u32>| w != 1;
    assert!(written(g.go(3, (&S, &other), Some(9), &reach, &[])));
    assert_eq!(read(g.go(4, (&S, &T), None, &reach, &[])), Some(Some(9)));
    assert_eq!(g.ws[&3].set(), T);
}

/// A copy is no vote. A growth that reads the seal of 1 and its copy on 2
/// has not heard of a decision: it seals the record on a quorum itself
/// before it installs.
#[test]
fn a_copied_seal_decides_nothing() {
    let mut g = half_written();
    g.half_grown(10, (&S, &T), &[1, 2], &[1]);
    g.rejoin(2, &[1, 3, 4, 5], true);
    let no = g.op();
    let (mut next, out) = Operation::grow((11, 1), majority(&S), 1, no, T.to_vec());
    let out = g.until(&mut next, out, &|w, _| w != 3, |r| {
        !matches!(r, Request::Freeze { .. })
    });
    assert!(matches!(out[0].1, Request::Seal { .. }), "{out:?}");
    let end = g.run(&mut next, out, &|w, _| w != 3, &[]);
    assert!(matches!(end, Some(Outcome::Grown { set }) if set == T));
}

/// A ballot names one value. An operation sent from the old set to the new
/// one bids above every ballot it used: on the new set it may find another
/// value to store than the one it stored on the old set.
#[test]
fn an_operation_sent_to_the_new_set_takes_a_new_ballot() {
    let mut g = Group::new(&S, &[4, 5]);
    let no = g.op();
    let (mut cas, out) = Operation::compare_and_set((50, 1), majority(&S), 1, no, None, 7);
    let stores = g.once(&mut cas, out, ALL, &[]);
    let used = stores.iter().find_map(|(_, r)| match r {
        Request::Store { tag, .. } => Some(*tag),
        _ => None,
    });
    let Request::Store { id, .. } = &stores[0].1 else {
        panic!("{stores:?}");
    };
    let reply = Reply {
        id: *id,
        incarnation: 1,
        recovered: Vec::new(),
        from: S.to_vec(),
        answer: Answer::Pinned { set: T.to_vec() },
    };
    assert!(cas.handle(1, reply).is_empty());
    for (_, request) in cas.retarget(majority(&T), 1) {
        match request {
            Request::Prepare { ballot, .. } => assert!(Some(ballot) > used, "{ballot:?}"),
            other => panic!("{other:?}"),
        }
    }
}

/// Replica 3 sealed a growth that stopped, and answers the freeze of the
/// next one once 1 and 2 have promised and that one seals. Its answer is a
/// promise of the same ballot, not another round's: the growth goes on.
#[test]
fn a_late_answer_to_the_freeze_stops_no_seal() {
    let mut g = Group::new(&S, &[4, 5]);
    let no = g.op();
    let (mut first, out) = Operation::grow((50, 1), majority(&S), 1, no, T.to_vec());
    let seals = g.until(&mut first, out, ALL, |r| matches!(r, Request::Seal { .. }));
    g.once(&mut first, seals, &|w, _| w == 3, &[]);

    let no = g.op();
    let (mut next, out) = Operation::grow((51, 1), majority(&S), 1, no, T.to_vec());
    let seals = g.until(&mut next, out, &|w, _| w != 3, |r| {
        matches!(r, Request::Seal { .. })
    });
    let Request::Seal {
        id, epoch, ballot, ..
    } = seals[0].1
    else {
        panic!("{seals:?}");
    };
    let late = Request::Freeze {
        id,
        epoch,
        ballot,
        to: T.to_vec(),
    };
    let reply = g.answer(51, &S, 3, late).expect("an answer");
    assert!(matches!(reply.answer, Answer::Sealed { .. }), "{reply:?}");
    assert_eq!(next.handle(3, reply), []);
    assert!(!next.is_waiting());
    let end = g.run(&mut next, seals, ALL, &[]);
    assert_eq!(end, Some(Outcome::Grown { set: T.to_vec() }));
}

/// Three growths looked at a set that was not sealed yet. The first decides
/// and dies; the second freezes the set above the third. A sealed replica
/// shows its record to a ballot that is too low and to a look, so the third
/// carries the decided growth out. Were the record hidden from those, it
/// would bid again, and growths could outbid each other without end.
#[test]
fn a_growth_that_was_outbid_is_shown_the_decided_one() {
    // A freeze without a ballot is a look.
    let freezes = |r: &Request<u32>| match r {
        Request::Freeze { ballot, .. } => *ballot > Tag::default(),
        _ => false,
    };
    let installs = |r: &Request<u32>| matches!(r, Request::Install { .. });
    for hidden in [false, true] {
        let mut g = Group::new(&S, &[4, 5]);
        let [mut first, mut third, mut second] = [4, 5, 6].map(|client| {
            let no = g.op();
            let (mut op, out) = Operation::grow((client, 1), majority(&S), 1, no, T.to_vec());
            let out = g.until(&mut op, out, ALL, freezes);
            (op, out)
        });
        let seals = g.until(&mut first.0, first.1, ALL, |r| {
            matches!(r, Request::Seal { .. })
        });
        g.once(&mut first.0, seals, ALL, &[]);
        g.once(&mut second.0, second.1, ALL, &[]);
        let (third, mut out) = (&mut third.0, third.1);
        let mut bids = 0;
        while !out.iter().any(|(_, r)| installs(r)) && bids < 2 {
            bids += u32::from(out.iter().any(|(_, r)| freezes(r)));
            let mut next = Vec::new();
            for (to, request) in out {
                let low = match &request {
                    Request::Freeze { ballot, .. } => *ballot < g.ws[&to].durable().promised,
                    _ => false,
                };
                let Some(mut reply) = g.answer(5, &S, to, request) else {
                    continue;
                };
                if let (true, Answer::Sealed { promised, .. }) = (hidden && low, &reply.answer) {
                    reply.answer = Answer::Query {
                        tag: Tag::default(),
                        value: None,
                        lineage: Vec::new(),
                        adopted: false,
                        promised: *promised,
                        finished: Tag::default(),
                    };
                }
                next.extend(third.handle(to, reply));
            }
            out = if next.is_empty() { third.tick() } else { next };
        }
        assert_eq!(bids, 1 + u32::from(hidden));
    }
}

/// Too few replicas took `S`: worker 1 did, worker 2 cannot tell, and the
/// key is on another set, as worker 3 says. An operation of worker 1 goes
/// there after a round, and not at once, as worker 2 may answer yet. Sent
/// back, it waits on `S`.
#[test]
fn an_operation_leaves_a_set_that_one_replica_took() {
    let other = [3, 4, 5];
    let (mut op, out) = Operation::<u32>::read((1, 1), majority(&S), 0, 1);
    let mut ws: Workers = BTreeMap::from([(1, pinned(&S)), (3, pinned(&other))]);
    let mut serve = |op: &mut Operation<u32>, out: Outgoing<u32>| {
        for (to, request) in out {
            let set = op.config().replicas().to_vec();
            if let Some(w) = ws.get_mut(&to)
                && let Some(reply) = w.handle(1, &set, request)
            {
                op.handle(to, reply);
            }
        }
    };
    serve(&mut op, out);
    assert_eq!(op.outcome(), None);
    op.tick();
    let there = Outcome::Pinned { set: other.into() };
    assert_eq!(op.outcome(), Some(&there));
    let out = op.retarget(majority(&other), 0);
    serve(&mut op, out);
    op.refuse(4, Refusal::Pinned(S.into()), false);
    op.refuse(5, Refusal::Pinned(S.into()), false);
    assert_eq!(op.outcome(), Some(&Outcome::Pinned { set: S.into() }));
    let out = op.retarget(majority(&S), 0);
    serve(&mut op, out);
    op.tick();
    assert_eq!(op.outcome(), None);
}
