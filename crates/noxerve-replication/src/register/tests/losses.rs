//! Workers that lose their state one after another, each up again in
//! between, around a growth. Each test here is an order in which a replica
//! that comes back loses a completed write, or stops the key for good.

use super::moves::{Group, Reach, S, Set, T, majority, read, written};
use super::*;

/// The group, whose replicas that lost their state recover whenever they
/// reach enough others.
struct Losses {
    g: Group,
}

impl Losses {
    fn new(old: &Set, new: &Set) -> Self {
        Self {
            g: Group::new(old, new),
        }
    }

    /// Delivers one request.
    fn serve(
        &mut self,
        from: WorkerId,
        set: &Set,
        to: WorkerId,
        r: Request<u32>,
    ) -> Option<Reply<u32>> {
        self.g.ws.get_mut(&to).unwrap().handle(from, set, r)
    }

    /// Lets worker `me` recover as far as it can while it reaches `up`.
    fn heal(&mut self, me: WorkerId, up: &Set) -> bool {
        self.g.recover(me, &|w, _| up.contains(&w));
        !self.g.ws[&me].is_recovering()
    }

    /// Worker `me` comes back without its state, and learns the key's set
    /// from what `named` answer.
    fn lose(&mut self, me: WorkerId, named: &Set) -> Vec<WorkerId> {
        let pins = named.iter().map(|w| self.g.ws[w].durable());
        let best = pins.max_by_key(|d| (!d.from.is_empty(), d.set.len()));
        let best = best.unwrap().clone();
        let replica = RegisterReplica::learned(me, &best.set, &best.from, true, 2);
        self.g.ws.insert(me, replica);
        best.set
    }

    /// [`lose`](Self::lose), and the recovery, while it reaches `up`.
    fn lose_and_heal(&mut self, me: WorkerId, named: &Set, up: &Set) -> bool {
        self.lose(me, named);
        self.heal(me, up)
    }

    /// An operation of `client` that reaches `up`, and follows the key from
    /// `set` to `goal`. Recoveries go on between its steps.
    fn go(
        &mut self,
        client: WorkerId,
        set: &Set,
        goal: &Set,
        value: Option<u32>,
        up: &Set,
    ) -> Option<Outcome<u32>> {
        let mut set = set.to_vec();
        for _ in 0..9 {
            let no = self.g.op();
            let config = majority(&set);
            let grows = set.len() < goal.len();
            let (mut op, mut out) = match (grows, value) {
                (true, _) => Operation::grow((client, 1), config, 1, no, goal.to_vec()),
                (false, Some(v)) => Operation::write((client, 1), config, 1, no, v),
                (false, None) => Operation::read((client, 1), config, 1, no),
            };
            for _ in 0..60 {
                while !out.is_empty() {
                    let mut next = Vec::new();
                    let now = op.config().replicas().to_vec();
                    for (to, q) in out {
                        if up.contains(&to)
                            && let Some(reply) = self.serve(client, &now, to, q)
                        {
                            next.extend(op.handle(to, reply));
                        }
                    }
                    out = next;
                }
                if op.outcome().is_some() {
                    break;
                }
                for &w in up {
                    self.heal(w, up);
                }
                out = op.tick();
                out.extend(op.resend());
            }
            match op.outcome()?.clone() {
                Outcome::Grown { set: next } | Outcome::Pinned { set: next } => set = next,
                Outcome::Moving { .. } => {}
                done => return Some(done),
            }
        }
        None
    }

    /// Growth of `S` to `T` that worker 4 runs: sealed by `sealed` alone,
    /// which decides it. Returns its installs, not delivered yet.
    fn decided(&mut self, sealed: &Set) -> (Operation<u32>, Outgoing<u32>) {
        let no = self.g.op();
        let (mut op, out) = Operation::grow((4, 1), majority(&S), 1, no, T.to_vec());
        let reach = |w: WorkerId, _: &Request<u32>| sealed.contains(&w);
        let reach: Reach = &reach;
        let installs = self.g.until(&mut op, out, reach, |r| {
            matches!(r, Request::Install { .. })
        });
        assert_eq!(installs.len(), 5);
        (op, installs)
    }

    /// Delivers the installs for `to`.
    fn install(&mut self, op: &mut Operation<u32>, installs: &Outgoing<u32>, to: &Set) {
        for (w, q) in installs.clone() {
            if to.contains(&w)
                && let Some(reply) = self.serve(op.client, &T, w, q)
            {
                op.handle(w, reply);
            }
        }
    }
}

/// F1. Workers 2 and 3 each lost their state once, long before the key
/// grew, and never held it. Worker 1 grows it to all three: both were
/// healed, so the key goes on.
#[test]
fn workers_that_never_held_the_key_come_back_before_it_grows() {
    for (old, new, all) in [
        (&S[..1], &[2, 3][..], &S[..]),
        (&S[..2], &[3, 4, 5][..], &T[..]),
    ] {
        let mut l = Losses::new(old, new);
        assert!(written(l.go(1, old, old, Some(7), all)));
        for &w in new {
            let others: Vec<_> = all.iter().copied().filter(|&o| o != w).collect();
            assert!(l.lose_and_heal(w, &others, &others));
        }
        assert!(written(l.go(1, old, all, Some(8), all)), "{old:?}");
        assert_eq!(read(l.go(1, all, all, None, all)), Some(Some(8)));
    }
}

/// F2a. Worker 1, the key's only replica before it grew to all three, loses
/// its state and learns the new set. A client that still knows the old one
/// asks it first.
#[test]
fn a_late_request_for_a_set_of_one_keeps_no_replica_from_recovering() {
    let (one, three) = (&S[..1], &S[..]);
    let mut l = Losses::new(one, &[2, 3, 4]);
    assert!(written(l.go(1, one, three, Some(7), three)));
    assert_eq!(l.lose(1, &[2, 3, 4]), three);
    let all = [1, 2, 3, 4];
    l.go(4, one, three, None, &all);
    assert!(l.heal(1, &[2, 3, 4]), "it never recovers");
}

/// F2b. As above, with a set of three that grew to five: the replica that
/// comes back must not go back to the old set.
#[test]
fn a_late_request_for_the_old_set_forgets_no_growth() {
    let mut l = Losses::new(&S, &[4, 5]);
    assert!(written(l.go(1, &S, &S, Some(7), &S)));
    let (mut op, installs) = l.decided(&[1, 2]);
    l.install(&mut op, &installs, &[4]);
    assert!(l.lose_and_heal(2, &[1, 3, 4, 5], &[1, 3, 5]));
    l.install(&mut op, &installs, &[5, 1]);
    assert!(written(l.go(4, &T, &T, Some(9), &[1, 4, 5])));
    assert_eq!(l.lose(1, &[2, 3, 4, 5]), T);
    // The late request, and what it makes worker 1 do.
    let id = RequestId {
        incarnation: 1,
        op: 999,
        attempt: 0,
    };
    let look = Request::Freeze {
        id,
        epoch: 1,
        ballot: Tag::default(),
        to: T.to_vec(),
    };
    l.serve(3, &S, 1, look);
    l.heal(1, &[2, 3, 4, 5]);
    let seen = read(l.go(3, &S, &T, None, &[1, 2, 3]));
    assert!(matches!(seen, None | Some(Some(9))), "read {seen:?}");
    assert_eq!(l.g.ws[&1].set(), T);
}

/// F3. A worker that lost its state and learned the old set alone, though
/// it answered on the new one, says nothing of the new one as if it never
/// had.
#[test]
fn a_replica_that_may_have_answered_on_a_set_counts_for_nothing_there() {
    let mut l = Losses::new(&S, &[4, 5]);
    assert!(written(l.go(1, &S, &S, Some(7), &S)));
    let (mut op, installs) = l.decided(&[1, 2]);
    l.install(&mut op, &installs, &[1, 4, 5]);
    assert!(written(l.go(4, &T, &T, Some(9), &[1, 4, 5])));
    l.lose_and_heal(4, &[2, 3], &[2, 3]);
    l.lose_and_heal(1, &[2, 3, 4, 5], &[2, 3, 4]);
    let seen = read(l.go(2, &T, &T, None, &[1, 2, 3, 4]));
    assert!(matches!(seen, None | Some(Some(9))), "read {seen:?}");
}

/// F4. The write of 7 is held by workers 2 and 3, sealed by both, and
/// installed on 3 alone or on nobody. Each loses its state, one after the
/// other. Where nobody of the new set was installed, the recovery takes what the old set
/// sealed: one that began there with nothing would lose the write.
#[test]
fn a_value_that_only_the_old_set_holds_outlives_two_losses() {
    for (reached, empty) in [(&[3][..], false), (&[], false), (&[], true)] {
        let mut l = Losses::new(&S, &[4, 5]);
        assert!(written(l.go(2, &S, &S, Some(7), &[2, 3])));
        let (mut op, installs) = l.decided(&[2, 3]);
        l.install(&mut op, &installs, reached);
        // Each first hears the three that are not the other, then all.
        for (w, other) in [(2, 3), (3, 2)] {
            let rest: Vec<_> = T.into_iter().filter(|o| *o != w).collect();
            let healed = l.lose_and_heal(w, &rest, &[1, 4, 5]) || l.heal(w, &rest);
            assert!(healed, "{w} never recovers, {other} up");
            let installed = |o: &WorkerId| l.g.ws[o].durable().set == T;
            if empty && !rest.iter().any(installed) {
                let nothing = RegisterReplica::learned(w, &T, &S, false, 2);
                let mut d = nothing.durable().clone();
                d.awaiting = false;
                l.g.ws.insert(w, RegisterReplica::from_durable(d, 2));
            }
        }
        let read = read(l.go(1, &S, &T, None, &T));
        assert_eq!(read, Some((!empty).then_some(7)));
    }
}

/// F5. A replica that awaits the new set says so to one that recovers on
/// the old one.
#[test]
fn a_replica_that_awaits_the_new_set_names_it_to_one_that_recovers() {
    let mut l = Losses::new(&S, &[4, 5]);
    assert!(written(l.go(1, &S, &S, Some(7), &[1, 2])));
    let (mut op, installs) = l.decided(&[1, 2]);
    l.install(&mut op, &installs, &[4]);
    l.lose_and_heal(2, &[1, 3, 4, 5], &[1, 3, 5]);
    l.lose_and_heal(1, &[3, 5], &[2, 3]);
    let seen = read(l.go(3, &S, &T, None, &[1, 2, 3, 5]));
    assert!(matches!(seen, None | Some(Some(7))), "read {seen:?}");
}

/// Workers 2 and 3, which never held the key, lose their state at the same
/// time, and worker 1 grows the key before either has come back to itself.
/// Neither was in the set when they lost it, so the key goes on.
#[test]
fn a_key_grows_to_workers_that_are_still_recovering() {
    let (one, three) = (&S[..1], &S[..]);
    let mut l = Losses::new(one, &[2, 3]);
    assert!(written(l.go(1, one, one, Some(7), one)));
    l.lose(2, one);
    l.lose(3, one);
    assert!(written(l.go(1, one, three, Some(8), three)));
    assert_eq!(read(l.go(1, three, three, None, three)), Some(Some(8)));
}

/// A growth that waits for the workers that join, which are down or have
/// not recovered, asks nothing of the old set that stops it: however long it
/// waits, reads and writes of the old set complete, in between and at once.
/// Given up there, it leaves nothing behind.
#[test]
fn a_set_goes_on_while_its_growth_waits_for_the_new_one() {
    for (old, new, all) in [
        (&S[..1], &[2, 3][..], &S[..]),
        (&S[..], &[4, 5, 6, 7][..], &[1, 2, 3, 4, 5, 6, 7][..]),
    ] {
        let mut l = Losses::new(old, new);
        assert!(written(l.go(1, old, old, Some(0), old)));
        for &w in new {
            l.lose(w, old);
        }
        // What the growth asks meets the replicas in the middle of every
        // operation, too.
        let no = l.g.op();
        let (mut grow, mut out) = Operation::grow((9, 1), majority(old), 1, no, all.to_vec());
        for value in 1..40 {
            for (to, q) in std::mem::take(&mut out) {
                if let Some(reply) = l.serve(9, old, to, q) {
                    assert_eq!(grow.handle(to, reply), []);
                }
            }
            assert_eq!(grow.outcome(), None);
            assert!(written(l.go(1, old, old, Some(value), old)), "{value}");
            assert_eq!(read(l.go(2, old, old, None, old)), Some(Some(value)));
            out = grow.tick();
            out.extend(grow.resend());
        }
        assert!(grow.is_held_up());
        for w in old {
            let d = l.g.ws[w].durable();
            assert!(d.moving.is_empty() && d.sealed.is_none() && d.set == *old);
        }
    }
}

/// Of five replicas two lose their state at once: a write that 1, 2 and 3
/// stored is on 3 alone then. The one that recovers must not count the other
/// among those it read: if 2 answers as one that knows its state, 1 begins
/// with nothing, and a read that 3 does not answer misses the write.
#[test]
fn a_recovery_counts_only_replicas_that_know_their_state() {
    for blind in [false, true] {
        let mut l = Losses::new(&T, &T);
        let done = l.go(9, &T, &T, Some(9), &[1, 2, 3]);
        assert!(matches!(done, Some(Outcome::Written { .. })), "{done:?}");
        l.lose(1, &[3, 4, 5]);
        l.lose(2, &[3, 4, 5]);
        if blind {
            let knows = RegisterReplica::learned(2, &T, &[], false, 2);
            l.g.ws.insert(2, knows);
        }
        assert_eq!(l.heal(1, &[1, 2, 4, 5]), blind);
        let without = l.go(8, &T, &T, None, &[1, 2, 4, 5]);
        let missed = matches!(without, Some(Outcome::Read { value: None, .. }));
        assert_eq!(missed, blind, "{without:?}");
        if !blind {
            assert!(l.heal(1, &T) && l.heal(2, &T));
            let read = l.go(8, &T, &T, None, &[1, 2, 4]);
            let found = matches!(read, Some(Outcome::Read { value: Some(9), .. }));
            assert!(found, "{read:?}");
        }
    }
}

/// A record that a recovery reads holds one value: a replica that sealed a
/// growth shows the sealed one, not what it held before. Worker 1 missed a
/// write and sealed it; worker 3 comes back from that record and 2's, and
/// the key keeps the write.
#[test]
fn a_record_holds_one_value() {
    let mut l = Losses::new(&S, &[4, 5]);
    assert!(written(l.go(2, &S, &S, Some(6), &S)));
    assert!(written(l.go(2, &S, &S, Some(7), &[2, 3])));
    l.decided(&[1, 2]);
    assert_eq!(l.g.ws[&1].value(), Some(&6));
    let id = RequestId {
        incarnation: 2,
        op: 1,
        attempt: 0,
    };
    let reply = l
        .serve(3, &S, 1, Request::Recover { id })
        .expect("an answer");
    let Answer::Record { state, .. } = reply.answer else {
        panic!("{reply:?}");
    };
    assert_eq!((state.tag, state.value), (Tag::default(), None));
    assert_eq!(state.sealed.unwrap().value, Some(7));
    assert!(l.lose_and_heal(3, &[1, 2], &T));
    assert_eq!(read(l.go(4, &S, &T, None, &[1, 3, 4, 5])), Some(Some(7)));
}
