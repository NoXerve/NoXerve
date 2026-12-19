//! Tests of the deciders over scripted orders: the four orders in which a
//! first set that was only guessed came back, and the rules of the moves.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use super::seats::{Around, Plan, Seats, bound};
use super::*;

const ME: (WorkerId, Incarnation) = (90, 1);

/// Workers, each with what it knows of one part, and those that are cut off.
struct Net {
    deciders: BTreeMap<WorkerId, Decider>,
    cut: BTreeSet<WorkerId>,
    op: u64,
}

fn k() -> Name {
    b"k".to_vec()
}

impl Net {
    /// Workers 1 to `n`, of which `first` decide.
    fn new(n: u64, first: &[WorkerId]) -> Self {
        let deciders = Deciders::new(0, first.iter().copied());
        let of = |w: WorkerId| {
            let place = match deciders.holds(w) {
                true => Place::Held(Held {
                    deciders: deciders.clone(),
                    ..Held::default()
                }),
                false => Place::None,
            };
            let recovered = Vec::new();
            (w, Decider::from_durable(w, 1, Durable { place, recovered }))
        };
        Self {
            deciders: (1..=n).map(of).collect(),
            cut: BTreeSet::new(),
            op: 0,
        }
    }

    fn op(&mut self) -> u64 {
        self.op += 1;
        self.op
    }

    /// Delivers `out` and all that follows, until nothing is in flight.
    fn run(&mut self, mut out: Outgoing, mut take: impl FnMut(WorkerId, Reply) -> Outgoing) {
        while !out.is_empty() {
            let mut next = Vec::new();
            for (to, request) in out {
                if !self.cut.contains(&to) {
                    let decider = self.deciders.get_mut(&to).expect("a worker");
                    next.extend(take(to, decider.handle(ME.0, request)));
                }
            }
            out = next;
        }
    }

    fn propose(&mut self, from: &Deciders, set: &[WorkerId]) -> Decision {
        let op = self.op();
        let set = set.iter().copied();
        let (mut d, out) = Decision::propose(ME, op, from.clone(), k(), set);
        self.run(out, |w, reply| d.handle(w, reply));
        d
    }

    /// A proposer on worker `by` has every decider promise, and then only
    /// `voter` vote for `set`: it stops there.
    fn lone_vote(&mut self, by: WorkerId, from: &Deciders, voter: WorkerId, set: &[WorkerId]) {
        let op = self.op();
        let set = set.iter().copied();
        let (mut d, mut out) = Decision::propose((by, 1), op, from.clone(), k(), set);
        while !out.is_empty() {
            let mut next = Vec::new();
            for (to, request) in out {
                let accept = matches!(request.ask, Ask::Accept { .. });
                let decider = self.deciders.get_mut(&to).expect("a worker");
                if !accept {
                    next.extend(d.handle(to, decider.handle(by, request)));
                } else if to == voter {
                    assert_eq!(decider.handle(by, request).answer, Answer::Accepted);
                }
            }
            out = next;
        }
        assert_eq!(d.outcome(), None, "it was not decided");
    }

    /// As [`lone_vote`](Self::lone_vote), while `out` is cut off.
    fn vote_without(
        &mut self,
        by: WorkerId,
        from: &Deciders,
        out: WorkerId,
        voter: WorkerId,
        set: &[WorkerId],
    ) {
        let away = self.deciders.remove(&out).expect("a worker");
        let stand_in = Decider::recovering(out, away.incarnation());
        self.deciders.insert(out, stand_in);
        self.lone_vote(by, from, voter, set);
        self.deciders.insert(out, away);
    }

    /// Who voted for a set, and for which.
    fn votes(&self) -> Vec<(WorkerId, Vec<WorkerId>)> {
        let vote = |d: &Decider| d.held()?.table.0.get(&k())?.vote.clone();
        let all = self.deciders.iter();
        all.filter_map(|(&w, d)| Some((w, vote(d)?.set))).collect()
    }

    fn find(&mut self, from: &Deciders) -> Option<Outcome> {
        let op = self.op();
        let (mut d, out) = Decision::find(ME, op, from.clone(), k());
        self.run(out, |w, reply| d.handle(w, reply));
        d.outcome().cloned()
    }

    fn mover(&mut self, from: &Deciders, to: &[WorkerId]) -> Move {
        let op = self.op();
        let plan = Plan {
            to: to.to_vec(),
            must: true,
        };
        let (mut m, out) = Move::start(ME, op, from.clone(), plan);
        self.run(out, |w, reply| m.handle(w, reply));
        m
    }

    fn moves(&mut self, from: &Deciders, to: &[WorkerId]) -> Deciders {
        let m = self.mover(from, to);
        m.done().expect("the move completes").clone()
    }

    /// Worker `w` loses its state and reads the others, starting from
    /// `known`. Returns whether it recovered.
    fn lose(&mut self, w: WorkerId, known: &Deciders) -> bool {
        let incarnation = self.deciders[&w].incarnation() + 1;
        self.deciders.insert(w, Decider::recovering(w, incarnation));
        let op = self.op();
        let (mut r, mut out) = Recovery::lost((w, incarnation), op, known.clone());
        while !out.is_empty() {
            let mut next = Vec::new();
            for (to, request) in out {
                if !self.cut.contains(&to) {
                    let decider = self.deciders.get_mut(&to).expect("a worker");
                    next.extend(r.handle(to, decider.handle(w, request)));
                }
            }
            out = next;
        }
        let found = r.done().cloned();
        if let Some(found) = &found {
            let decider = self.deciders.get_mut(&w).expect("a worker");
            decider.recover(found.clone());
        }
        found.is_some()
    }
}

fn first(set: &[WorkerId]) -> Option<Outcome> {
    Some(Outcome::First {
        first: set.to_vec(),
        newest: None,
    })
}

fn at(number: u64, members: &[WorkerId]) -> Deciders {
    Deciders::new(number, members.iter().copied())
}

#[test]
fn a_name_has_one_first_set() {
    let mut net = Net::new(3, &[1, 2, 3]);
    let d = at(0, &[1, 2, 3]);
    assert_eq!(net.find(&d), Some(Outcome::Never));
    assert_eq!(
        net.propose(&d, &[7, 5, 5]).outcome().cloned(),
        first(&[5, 7])
    );
    assert_eq!(net.propose(&d, &[8]).outcome().cloned(), first(&[5, 7]));
    assert_eq!(net.find(&d), first(&[5, 7]));
}

#[test]
fn a_read_of_a_name_never_used_leaves_nothing() {
    let mut net = Net::new(1, &[1]);
    net.find(&at(0, &[1]));
    let held = net.deciders[&1].held().expect("it decides");
    assert!(held.table.0.is_empty());
}

/// The growth that revived a first set: worker 1 alone voted for it, and
/// the part then moved to deciders among which two know nothing of it.
#[test]
fn a_lone_vote_goes_with_the_part() {
    let mut net = Net::new(4, &[1, 2]);
    net.lone_vote(80, &at(0, &[1, 2]), 1, &[1, 2]);
    assert_eq!(net.votes(), [(1, vec![1, 2])]);
    let next = net.moves(&at(0, &[1, 2]), &[1, 3, 4]);
    assert_eq!(next, at(1, &[1, 3, 4]));
    net.cut.insert(1);
    let d = net.propose(&next, &[3, 4]);
    assert_eq!(d.outcome().cloned(), first(&[1, 2]), "the vote was carried");
}

/// The recovery that revived a first set: worker 1 alone voted for it, and
/// the others decided another while worker 1 was cut off.
#[test]
fn a_recovery_does_not_complete_a_lone_vote() {
    let mut net = Net::new(3, &[1, 2, 3]);
    let d = at(0, &[1, 2, 3]);
    net.lone_vote(80, &d, 1, &[1]);
    net.cut = [1].into();
    assert_eq!(net.propose(&d, &[2, 3]).outcome().cloned(), first(&[2, 3]));
    assert!(!net.lose(2, &d), "only worker 3 answers");
    net.cut.clear();
    assert!(net.lose(2, &d));
    net.cut.insert(3);
    assert_eq!(net.find(&d), first(&[2, 3]));
}

/// The stray pins that blocked a key for ever: each decider voted for
/// another set.
#[test]
fn three_lone_votes_block_nothing() {
    let mut net = Net::new(3, &[1, 2, 3]);
    let d = at(0, &[1, 2, 3]);
    // Each proposer hears of no vote before its own: the deciders that
    // voted are cut off from the next. So the second and third differ from
    // the first only where the prepare misses them.
    net.lone_vote(80, &d, 1, &[1]);
    net.vote_without(81, &d, 1, 2, &[2]);
    net.vote_without(82, &d, 2, 3, &[2]);
    assert_eq!(net.votes().len(), 3);
    let d = net.propose(&d, &[9]);
    assert!(matches!(d.outcome(), Some(Outcome::First { .. })));
}

#[test]
fn a_move_whose_mover_is_gone_is_completed_by_any_worker() {
    let mut net = Net::new(4, &[1, 2]);
    let d = at(0, &[1, 2]);
    net.propose(&d, &[2]);
    // It seals, and never installs.
    net.cut.insert(3);
    net.cut.insert(4);
    let op = net.op();
    let ballot = Ballot {
        round: 1,
        worker: 70,
        ..Ballot::default()
    };
    let table = net.deciders[&1].held().unwrap().table.clone();
    let seal = Seal {
        ballot,
        to: vec![3, 4],
        table,
    };
    for w in [1, 2] {
        let request = Request {
            id: RequestId {
                op,
                ..RequestId::default()
            },
            deciders: d.clone(),
            ask: Ask::Seal(seal.clone()),
        };
        let reply = net.deciders.get_mut(&w).unwrap().handle(70, request);
        assert_eq!(reply.answer, Answer::Sealed);
    }
    net.cut.clear();
    let other = b"other".to_vec();
    let op = net.op();
    let (mut p, out) = Decision::propose(ME, op, d.clone(), other, [1]);
    net.run(out, |w, reply| p.handle(w, reply));
    assert!(p.is_blocked(), "the part is moving");
    let op = net.op();
    let (mut m, out) = Move::complete(ME, op, d.clone());
    net.run(out, |w, reply| m.handle(w, reply));
    assert_eq!(m.done(), Some(&at(1, &[3, 4])));
    let out = p.retarget(&at(1, &[3, 4]));
    net.run(out, |w, reply| p.handle(w, reply));
    assert!(p.outcome().is_some());
    assert_eq!(net.deciders[&1].place(), &Place::Moved(at(1, &[3, 4])));
    assert_eq!(net.find(&d), first(&[2]), "the old deciders name the new");
}

/// The mover is gone after it installed one of the next deciders. Another
/// hears of that, and waits; then the one loses its state, and goes back.
#[test]
fn a_move_is_completed_again_if_the_one_installed_lost_its_state() {
    let mut net = Net::new(4, &[1, 2, 3]);
    let d = at(0, &[1, 2, 3]);
    let op = net.op();
    let plan = Plan {
        to: vec![1, 3, 4],
        must: true,
    };
    let (mut gone, mut out) = Move::start((70, 1), op, d.clone(), plan);
    net.cut.insert(1);
    while !matches!(out[0].1.ask, Ask::Install { .. }) {
        let mut next = Vec::new();
        for (to, request) in out.into_iter().filter(|(to, _)| *to != 1) {
            let reply = net.deciders.get_mut(&to).unwrap().handle(70, request);
            next.extend(gone.handle(to, reply));
        }
        out = next;
    }
    let (_, install) = out.into_iter().find(|(to, _)| *to == 3).unwrap();
    let reply = net.deciders.get_mut(&3).unwrap().handle(70, install);
    assert_eq!(reply.answer, Answer::Installed);

    let op = net.op();
    let (mut m, out) = Move::complete(ME, op, d.clone());
    net.cut.insert(2);
    net.run(out, |w, reply| m.handle(w, reply));
    assert_eq!(m.done(), None, "only 3 is installed");
    net.cut.clear();
    assert!(net.lose(3, &d));
    assert_eq!(net.deciders[&3].held().map(|h| &h.deciders), Some(&d));
    for _ in 0..3 {
        let out = m.tick();
        net.run(out, |w, reply| m.handle(w, reply));
    }
    assert_eq!(m.done(), Some(&at(1, &[1, 3, 4])));
}

/// One of two leaves in good order: the other decides alone. The last one
/// has nobody to hand the part to.
#[test]
fn a_leave_takes_the_seat_with_it() {
    let mut net = Net::new(2, &[1, 2]);
    let d = at(0, &[1, 2]);
    net.propose(&d, &[1, 2]);
    let next = net.moves(&d, &[1]);
    net.cut.insert(2);
    assert_eq!(net.find(&next), first(&[1, 2]));
    let fresh = Decision::propose(ME, 99, next.clone(), b"new".to_vec(), [1]);
    let (mut p, out) = fresh;
    net.run(out, |w, reply| p.handle(w, reply));
    assert!(p.outcome().is_some(), "the last one uses a new name");
}

#[test]
fn a_decider_that_was_installed_and_lost_its_state_does_not_go_back() {
    let mut net = Net::new(3, &[1, 2]);
    let d = at(0, &[1, 2]);
    // The install reaches 1 and 3, not 2.
    let m = net.mover(&d, &[1, 2, 3]);
    let next = m.done().unwrap().clone();
    let stale = Place::Held(Held {
        deciders: d.clone(),
        sealed: Some(Seal {
            ballot: Ballot {
                round: 1,
                ..Ballot::default()
            },
            to: next.members.clone(),
            table: Table::default(),
        }),
        ..Held::default()
    });
    let recovered = Vec::new();
    let place = stale;
    net.deciders
        .insert(2, Decider::from_durable(2, 1, Durable { place, recovered }));
    net.cut.insert(2);
    assert_eq!(net.propose(&next, &[3]).outcome().cloned(), first(&[3]));
    net.cut.clear();
    // It hears of the old deciders only, and finds the new ones by the seal.
    assert!(net.lose(1, &d));
    assert_eq!(net.deciders[&1].held().map(|h| &h.deciders), Some(&next));
    net.cut.insert(3);
    // 2 missed the install, and takes it from 1.
    let (mut r, out) = Recovery::behind((2, 1), 50, next.clone());
    net.run(out, |w, reply| r.handle(w, reply));
    let found = r.done().expect("one answer is enough").clone();
    net.deciders.get_mut(&2).unwrap().recover(found);
    assert_eq!(net.find(&next), first(&[3]));
}

/// Those it asked were not installed either, and are now, but one of them
/// is cut off.
#[test]
fn a_worker_that_is_behind_asks_again() {
    let mut net = Net::new(3, &[1, 2]);
    let (d, next) = (at(0, &[1, 2]), at(1, &[1, 2, 3]));
    let (mut r, out) = Recovery::behind((3, 1), 50, next.clone());
    net.run(out, |w, reply| r.handle(w, reply));
    assert_eq!(r.done(), None);
    net.moves(&d, &[1, 2, 3]);
    net.cut.insert(1);
    net.run(r.resend(), |w, reply| r.handle(w, reply));
    assert!(r.done().is_some());
}

#[test]
fn the_newest_report_wins() {
    let mut net = Net::new(4, &[1, 2, 3]);
    let d = at(0, &[1, 2, 3]);
    net.propose(&d, &[1]);
    for moves in [2, 1] {
        let newest = Newest {
            moves,
            set: vec![moves, 9],
        };
        let op = net.op();
        let (mut r, out) = Decision::report(ME, op, d.clone(), k(), [1], newest);
        net.run(out, |w, reply| r.handle(w, reply));
        assert_eq!(r.outcome(), Some(&Outcome::Reported));
    }
    let next = net.moves(&d, &[1, 2, 4]);
    let Some(Outcome::First { first, newest }) = net.find(&next) else {
        panic!("it is decided")
    };
    assert_eq!(first, [1]);
    assert_eq!(newest.map(|n| n.set), Some(vec![2, 9]));
}

#[test]
fn a_replayed_run_takes_the_same_steps() {
    let inputs = |w| {
        let d = at(0, &[1]);
        let (_, out) = Decision::propose((w, 1), 1, d, k(), [w]);
        let of = move |(_, request)| DeciderInput { from: w, request };
        out.into_iter().map(of)
    };
    let all: Vec<_> = inputs(5).chain(inputs(6)).collect();
    let run = |d: &mut Decider| noxerve_machine::run(d, all.clone());
    let (mut a, mut b) = (Decider::founding(1, 1), Decider::founding(1, 1));
    assert_eq!(run(&mut a), run(&mut b));
}

fn parts(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).unwrap()
}

#[test]
fn doubling_the_parts_splits_each_in_two() {
    for i in 0..500u32 {
        let name = i.to_be_bytes();
        let (one, two) = (part_of(&name, parts(64)), part_of(&name, parts(128)));
        assert!(two == one || two == one + 64);
    }
}

#[test]
fn the_bound_is_below_twice_the_mean() {
    for n in 3..6_000usize {
        let seats = 3 * 1024;
        assert!(bound(parts(1024), n) * n >= seats, "there is room for all");
        assert!(bound(parts(1024), n) * n < 2 * seats, "{n}");
    }
}

fn around<'a>(candidates: &'a [WorkerId], gone: &'a BTreeSet<WorkerId>) -> Around<'a> {
    static NONE: BTreeSet<WorkerId> = BTreeSet::new();
    Around {
        candidates,
        gone,
        refused: &NONE,
    }
}

/// Worker 1 in all of four parts, with 2 and 3.
fn in_all() -> Seats {
    let mut seats = Seats::new(1, parts(4));
    for p in 0..4 {
        seats.settled(p, &at(0, &[1, 2, 3]));
    }
    seats
}

#[test]
fn a_seat_is_planned_in_the_order_of_the_rules() {
    let none = BTreeSet::new();
    let gone = BTreeSet::from([3]);
    let mut seats = in_all();
    let plan = |s: &Seats, d: &Deciders, a, load: usize| {
        let plan = s.plan(0, d, a, |_| load);
        plan.map(|p| (p.to, p.must))
    };
    let three = at(0, &[1, 2, 3]);
    // Nothing to do; a decider gone without anyone to take its seat.
    assert_eq!(plan(&seats, &three, around(&[1, 2, 3], &none), 0), None);
    assert_eq!(plan(&seats, &three, around(&[1, 2], &gone), 0), None);
    // With one, also if it has no room.
    let four = [4, 1, 2];
    let to = Some((vec![1, 2, 4], false));
    assert_eq!(plan(&seats, &three, around(&four, &gone), 0), to);
    let to = Some((vec![1, 2, 4], true));
    assert_eq!(plan(&seats, &three, around(&four, &gone), 9), to);
    // Fewer than three, and a worker to add.
    let to = Some((vec![1, 2, 4], false));
    assert_eq!(plan(&seats, &at(0, &[1, 2]), around(&four, &none), 0), to);
    // It leaves: with someone to follow, and without.
    seats.leave();
    let to = Some((vec![2, 3], false));
    assert_eq!(plan(&seats, &three, around(&[2, 3], &none), 0), to);
    assert_eq!(plan(&seats, &at(0, &[1]), around(&[], &none), 0), None);
    let to = Some((vec![4], true));
    assert_eq!(plan(&seats, &at(0, &[1]), around(&[4], &none), 12), to);
}

#[test]
fn a_worker_gives_away_what_it_has_above_its_bound() {
    let none = BTreeSet::new();
    let seats = in_all();
    let three = at(0, &[1, 2, 3]);
    let with_four = at(0, &[1, 2, 4]);
    let gives = |candidates: &[WorkerId], load: usize| {
        let known = |p| match p {
            3 => (&with_four, around(candidates, &none)),
            _ => (&three, around(candidates, &none)),
        };
        let gives = seats.gives(known, |w| if w == 4 { load } else { 9 });
        (gives.into_iter())
            .map(|(p, plan)| (p, plan.to, plan.must))
            .collect::<Vec<_>>()
    };
    assert_eq!(gives(&[1, 2, 3], 0), []);
    // Four seats where three are enough. Worker 4 is in the last part
    // already, so the one before is given away.
    assert_eq!(gives(&[1, 2, 3, 4], 0), [(2, vec![2, 3, 4], false)]);
    assert_eq!(gives(&[1, 2, 3, 4], 3), []);
    // It is no candidate any more: it gives away all that anyone takes, and
    // no part gets fewer deciders.
    let to = || vec![2, 3, 4];
    let all = [(2, to(), false), (1, to(), false), (0, to(), false)];
    assert_eq!(gives(&[2, 4], 0), all);
    assert_eq!(gives(&[2, 3], 0), [(3, vec![2, 3, 4], true)]);
    assert_eq!(gives(&[], 0), []);
}

#[test]
fn a_worker_counts_the_seats_it_agreed_to() {
    let mut seats = Seats::new(1, parts(4));
    // Among twelve candidates each has one seat.
    let twelve: Vec<WorkerId> = (1..=12).collect();
    assert!(seats.takes(0, 5, false, &twelve));
    assert!(seats.takes(0, 5, false, &twelve), "asked again");
    assert!(!seats.takes(1, 0, false, &twelve));
    assert!(seats.takes(1, 0, true, &twelve), "nobody else has room");
    seats.settled(0, &at(6, &[2, 3, 4]));
    seats.settled(1, &at(1, &[2, 3, 4]));
    assert!(!seats.takes(2, 0, true, &twelve[1..]), "no candidate");
    assert!(seats.takes(2, 0, false, &twelve));
    seats.leave();
    assert!(!seats.takes(3, 0, true, &twelve));
}

/// A worker agreed to take a part alone and then leaves: the mover may seal
/// the part to it at any time, until the part has another number.
#[test]
fn a_worker_stays_until_no_mover_can_seat_it() {
    let mut net = Net::new(2, &[1]);
    let d = at(0, &[1]);
    let mut seats = Seats::new(2, parts(1));
    let op = net.op();
    let plan = Plan {
        to: vec![2],
        must: true,
    };
    let (mut slow, out) = Move::start((80, 1), op, d.clone(), plan);
    let (_, join) = out.into_iter().next().expect("it asks worker 2");
    assert!(seats.takes(0, d.number, true, &[1, 2]));
    seats.leave();
    assert!(!seats.is_vacated());
    assert_eq!(seats.agreed().collect::<Vec<_>>(), [0]);
    let op = net.op();
    let (mut close, out) = Move::complete((2, 1), op, d.clone());
    net.run(out, |w, reply| close.handle(w, reply));
    let closed = close.done().expect("the part moves on").clone();
    assert_eq!(closed, at(1, &[1]));
    seats.settled(0, &closed);
    assert!(seats.is_vacated());
    let reply = net.deciders.get_mut(&2).unwrap().handle(80, join);
    let out = slow.handle(2, reply);
    net.run(out, |w, reply| slow.handle(w, reply));
    assert_eq!(slow.done(), Some(&closed), "the slow mover seats nobody");
}

/// Runs `m` until it would send what `stop` picks; that stays unsent.
fn run_until(
    net: &mut Net,
    m: &mut Move,
    mut out: Outgoing,
    stop: impl Fn(&Ask) -> bool,
) -> Outgoing {
    while !out.is_empty() && !out.iter().any(|(_, r)| stop(&r.ask)) {
        let mut next = Vec::new();
        for (to, request) in out {
            let reply = net.deciders.get_mut(&to).unwrap().handle(70, request);
            next.extend(m.handle(to, reply));
        }
        out = next;
    }
    out
}

fn hands_to(net: &mut Net, from: &Deciders, to: WorkerId) -> (Move, Outgoing) {
    let plan = Plan {
        to: vec![to],
        must: true,
    };
    Move::start((70, 1), net.op(), from.clone(), plan)
}

fn opens(ask: &Ask) -> bool {
    matches!(ask, Ask::Open { .. })
}

/// The part that moved to one worker for good: the move was sealed, and
/// the worker lost its state. The one before it knows that it was not open.
#[test]
fn a_single_next_decider_that_lost_its_state_goes_back() {
    let froms = [vec![1], vec![1, 2], vec![1, 2, 3]];
    let cases = froms.iter().flat_map(|from| [(from, 1), (from, 4)]);
    for (from, to) in cases.filter(|(from, to)| **from != [*to]) {
        let mut net = Net::new(4, from);
        let d = at(0, from);
        let (mut gone, out) = hands_to(&mut net, &d, to);
        let hand = |a: &Ask| matches!(a, Ask::HandOver { .. });
        let out = run_until(&mut net, &mut gone, out, hand);
        assert!(!out.is_empty() && gone.done().is_none());
        assert!(net.deciders[&to].held().unwrap().closed.is_some());
        assert!(net.lose(to, &d), "{from:?} to {to}");
        // A late hand-over for the state that is gone is refused.
        for (w, request) in out {
            let reply = net.deciders.get_mut(&w).unwrap().handle(70, request);
            assert_eq!(reply.answer, Answer::Behind { from: None });
        }
        let op = net.op();
        let (mut m, out) = Move::complete(ME, op, d.clone());
        net.run(out, |w, reply| m.handle(w, reply));
        assert_eq!(m.done(), Some(&at(1, &[to])), "{from:?}");
    }
}

/// Once the deciders before it stored that it has the part, it may have
/// been open. It does not go back, also if it never was.
#[test]
fn a_single_decider_that_may_have_been_open_waits() {
    let mut net = Net::new(2, &[1, 2]);
    let d = at(0, &[1, 2]);
    let (mut gone, out) = hands_to(&mut net, &d, 1);
    run_until(&mut net, &mut gone, out, opens);
    assert!(!net.lose(1, &d));
}

/// The permission to open is void after the worker that stored the
/// hand-over lost it, and one for an earlier incarnation opens nothing.
#[test]
fn a_permission_that_came_late_opens_nothing() {
    let mut net = Net::new(2, &[1, 2]);
    let d = at(0, &[1, 2]);
    let (mut first, out) = hands_to(&mut net, &d, 1);
    let late = run_until(&mut net, &mut first, out, opens);
    let open = |net: &mut Net, (w, request): &(WorkerId, Request)| {
        let decider = net.deciders.get_mut(w).unwrap();
        decider.handle(70, request.clone()).answer
    };
    assert!(net.lose(2, &d));
    assert_eq!(open(&mut net, &late[0]), Answer::Closed { since: 1 });
    // Now worker 1 may go back as well, and it is installed again.
    assert!(net.lose(1, &d));
    let (mut second, out) = hands_to(&mut net, &d, 1);
    let out = run_until(&mut net, &mut second, out, opens);
    assert_eq!(open(&mut net, &late[0]), Answer::Closed { since: 2 });
    let (w, request) = &out[0];
    let reply = net.deciders.get_mut(w).unwrap().handle(70, request.clone());
    let out = second.handle(1, reply);
    net.run(out, |w, reply| second.handle(w, reply));
    assert_eq!(second.done(), Some(&at(1, &[1])));
    assert_eq!(net.deciders[&2].place(), &Place::Moved(at(1, &[1])));
}

/// The part moves from 1 and 2 to 2 and 3, and only 2 is installed. If 1
/// forgot the part on its word, nobody would know it once 2 lost its state.
#[test]
fn a_worker_forgets_the_part_only_once_a_majority_has_it() {
    let mut net = Net::new(3, &[1, 2]);
    let d = at(0, &[1, 2]);
    net.propose(&d, &[7]);
    let plan = Plan {
        to: vec![2, 3],
        must: true,
    };
    let (mut gone, out) = Move::start((70, 1), net.op(), d.clone(), plan);
    let installs = |a: &Ask| matches!(a, Ask::Install { .. });
    let out = run_until(&mut net, &mut gone, out, installs);
    let install = |net: &mut Net, w: WorkerId| {
        let (_, request) = out.iter().find(|(to, _)| *to == w).unwrap();
        let reply = net
            .deciders
            .get_mut(&w)
            .unwrap()
            .handle(70, request.clone());
        assert_eq!(reply.answer, Answer::Installed);
    };
    install(&mut net, 2);
    assert!(!net.lose(1, &d), "3 is not installed");
    install(&mut net, 3);
    assert!(net.lose(1, &d));
    assert_eq!(net.deciders[&1].place(), &Place::Moved(at(1, &[2, 3])));
}

/// The only next decider that was installed told a user, and is cut off.
/// The others are a majority of both, and one of them says from where the
/// part did not finish its move.
#[test]
fn a_user_learns_which_move_to_complete() {
    let mut net = Net::new(3, &[1, 2]);
    let (d, next) = (at(0, &[1, 2]), at(1, &[1, 2, 3]));
    let plan = Plan {
        to: next.members.clone(),
        must: true,
    };
    let (mut gone, out) = Move::start((70, 1), net.op(), d.clone(), plan);
    run_until(&mut net, &mut gone, out, |a| {
        matches!(a, Ask::Install { .. })
    });
    net.cut.insert(3);
    let mut p = net.propose(&next, &[5]);
    assert_eq!(p.unfinished(), None);
    net.run(p.tick(), |w, reply| p.handle(w, reply));
    assert_eq!(p.unfinished(), Some(&d));
    let op = net.op();
    let (mut m, out) = Move::complete(ME, op, d.clone());
    net.run(out, |w, reply| m.handle(w, reply));
    assert_eq!(m.done(), Some(&next));
    net.run(p.retarget(&next), |w, reply| p.handle(w, reply));
    assert_eq!(p.outcome().cloned(), first(&[5]));
}

/// Worker 1 recovers, and read worker 2 before that one lost its state, and
/// with it the record of the first recovery. Worker 3 tells it of the loss:
/// it does not count the old answer, and asks again.
#[test]
fn an_answer_from_before_a_later_loss_is_void() {
    let all = [1, 2, 3, 4, 5];
    let (mut net, d) = (Net::new(5, &all), at(0, &all));
    net.deciders.insert(1, Decider::recovering(1, 2));
    let (mut r, out) = Recovery::lost((1, 2), 50, d.clone());
    let ask = |net: &mut Net, r: &mut Recovery, w: WorkerId| {
        let (_, request) = out.iter().find(|(to, _)| *to == w).expect("asked");
        let reply = net.deciders.get_mut(&w).unwrap().handle(1, request.clone());
        r.handle(w, reply)
    };
    ask(&mut net, &mut r, 2);
    assert!(net.lose(2, &d), "the three others are a majority");
    let again = ask(&mut net, &mut r, 3);
    assert!(again.iter().any(|(to, _)| *to == 2), "{again:?}");
    ask(&mut net, &mut r, 4);
    assert_eq!(r.done(), None, "only 3 and 4 count");
    ask(&mut net, &mut r, 2);
    let found = r.done().expect("three answered");
    assert_eq!(found.recovered, [(1, 2), (2, 2)]);
    assert_eq!(net.deciders[&2].durable().recovered, [(1, 2), (2, 2)]);
}

/// A single decider that lost its state after the hand-over reports that the
/// part is unavailable. With its old state back, the move is completed.
#[test]
fn a_single_decider_that_gets_its_state_back_opens() {
    let mut net = Net::new(2, &[1, 2]);
    let d = at(0, &[1, 2]);
    net.propose(&d, &[7]);
    let (mut gone, out) = hands_to(&mut net, &d, 1);
    run_until(&mut net, &mut gone, out, opens);
    let kept = net.deciders[&1].durable().clone();
    let (mut r, out) = Recovery::lost((1, 2), 50, d.clone());
    net.deciders.insert(1, Decider::recovering(1, 2));
    assert!(!r.is_unavailable(), "nobody answered yet");
    for (w, request) in out {
        let reply = net.deciders.get_mut(&w).unwrap().handle(1, request);
        r.handle(w, reply);
    }
    assert!(r.is_unavailable() && r.done().is_none());
    net.deciders.insert(1, Decider::from_durable(1, 3, kept));
    let op = net.op();
    let (mut m, out) = Move::complete(ME, op, d);
    net.run(out, |w, reply| m.handle(w, reply));
    let next = at(1, &[1]);
    assert_eq!(m.done(), Some(&next));
    assert_eq!(net.find(&next), first(&[7]));
}

/// The only decider has nobody to ask.
#[test]
fn the_only_decider_without_its_state_is_unavailable() {
    let (r, out) = Recovery::lost((1, 2), 50, at(0, &[1]));
    assert!(out.is_empty() && r.is_unavailable());
}

/// A mover froze one of three deciders and is gone, and another is down. The
/// third still votes, but there is no majority of either kind until the move
/// is completed.
#[test]
fn one_frozen_and_one_down_block_until_the_move_is_completed() {
    let (mut net, d) = (Net::new(4, &[1, 2, 3]), at(0, &[1, 2, 3]));
    let plan = Plan {
        to: vec![1, 2, 4],
        must: true,
    };
    let (mut gone, out) = Move::start((70, 1), net.op(), d.clone(), plan);
    let out = run_until(&mut net, &mut gone, out, |a| {
        matches!(a, Ask::Freeze { .. })
    });
    let (_, freeze) = out.iter().find(|(w, _)| *w == 1).expect("asked");
    net.deciders.get_mut(&1).unwrap().handle(70, freeze.clone());
    net.cut.insert(3);
    let mut p = net.propose(&d, &[5]);
    assert!(!p.is_blocked(), "3 may still answer");
    net.run(p.tick(), |w, reply| p.handle(w, reply));
    assert!(p.is_blocked());
    let op = net.op();
    let (mut m, out) = Move::complete(ME, op, d);
    net.run(out, |w, reply| m.handle(w, reply));
    let next = m.done().expect("1 and 2 are a majority").clone();
    net.run(p.retarget(&next), |w, reply| p.handle(w, reply));
    assert_eq!(p.outcome().cloned(), first(&[5]));
}

/// The part moved from 1, 2, 3 to 1, 3, 5, and on to 3, 4, 5, where only 5 is
/// installed, and 5 is cut off. A user of the newest deciders completes the
/// move from the oldest that 3 still belongs to, and then the next one.
#[test]
fn a_user_completes_the_moves_one_after_another() {
    let mut net = Net::new(5, &[1, 2, 3]);
    let (d0, d1, d2) = (at(0, &[1, 2, 3]), at(1, &[1, 3, 5]), at(2, &[3, 4, 5]));
    net.cut.insert(3);
    assert_eq!(net.moves(&d0, &d1.members), d1);
    net.cut.clear();
    let plan = Plan {
        to: d2.members.clone(),
        must: true,
    };
    let (mut gone, out) = Move::start((70, 1), net.op(), d1.clone(), plan);
    let out = run_until(&mut net, &mut gone, out, |a| {
        matches!(a, Ask::Install { .. })
    });
    let (_, install) = out.iter().find(|(w, _)| *w == 5).expect("asked");
    net.deciders
        .get_mut(&5)
        .unwrap()
        .handle(70, install.clone());
    net.cut.insert(5);
    let mut p = net.propose(&d2, &[7]);
    let mut steps = 0;
    while p.outcome().is_none() {
        steps += 1;
        assert!(steps < 5, "{p:?}");
        net.run(p.tick(), |w, reply| p.handle(w, reply));
        let Some(from) = p.unfinished().cloned() else {
            continue;
        };
        let op = net.op();
        let (mut m, out) = Move::complete(ME, op, from);
        net.run(out, |w, reply| m.handle(w, reply));
        // 3 missed the install of 1, 3, 5 and catches up from 1.
        if m.done().is_none() {
            let (mut r, out) = Recovery::behind((3, 1), 50, d1.clone());
            net.run(out, |w, reply| r.handle(w, reply));
            let found = r.done().expect("1 is installed").clone();
            net.deciders.get_mut(&3).unwrap().recover(found);
            net.run(m.tick(), |w, reply| m.handle(w, reply));
        }
        let done = m.done().expect("a majority of each is up").clone();
        net.run(p.retarget(&done), |w, reply| p.handle(w, reply));
    }
    assert_eq!(p.outcome().cloned(), first(&[7]));
}

/// A mover from {1} hears from 3 that it holds a later set, {3, 4}. The
/// move it began was completed, but 1 may be in the set between and still
/// hold the only copy beside 3: nobody is told to forget the part.
#[test]
fn a_mover_that_hears_of_a_later_set_tells_nobody_to_forget() {
    let mut net = Net::new(4, &[1]);
    let plan = Plan {
        to: vec![1, 3],
        must: true,
    };
    let (mut m, out) = Move::start((70, 1), net.op(), at(0, &[1]), plan);
    let (to, request) = out.into_iter().next().unwrap();
    assert_eq!(to, 3);
    let reply = Reply {
        id: request.id,
        incarnation: 1,
        recovered: Vec::new(),
        answer: Answer::Moved(at(2, &[3, 4])),
    };
    assert_eq!(m.handle(3, reply), Vec::new());
    assert_eq!(m.done(), Some(&at(2, &[3, 4])));
}
