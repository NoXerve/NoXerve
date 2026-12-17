//! A linearizability checker for register histories, after Wing and Gong
//! with Lowe's memoization (the algorithm Porcupine uses): it searches for
//! an order of the operations that respects real time and the register's
//! sequential behaviour, and never visits the same set of linearized
//! operations with the same register value twice. Its operations are reads,
//! writes and compare-and-sets.
//!
//! [`check_epochs`] checks epoch counter histories against the counter's
//! laws, pair by pair: its values are totally ordered, so no search is
//! needed.

use std::collections::HashSet;

use noxerve_placement::WorkerId;
use noxerve_replication::epoch::{Epoch, EpochOutcome};

/// What an operation did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RegisterOp {
    /// Wrote this value.
    Write(u64),
    /// Read this value; `None` if the register was never written.
    Read(Option<u64>),
    /// Compared the value with `expected` (`None`: never written) and, if
    /// equal, stored `new`.
    Cas {
        /// The value it expected.
        expected: Option<u64>,
        /// The value it stores if the register holds `expected`.
        new: u64,
        /// What it returned.
        result: CasResult,
    },
}

/// What a compare-and-set returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CasResult {
    /// It found the expected value and stored the new one.
    Swapped,
    /// It found this value, not the expected one, and changed nothing.
    Found(Option<u64>),
}

/// One operation of a history. Times are any totally ordered readings of
/// real time, unique per event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Op {
    /// What it did. What a read or a compare-and-set that never returned
    /// returned does not matter: it may or may not have taken effect, and a
    /// compare-and-set that took effect compared as the register's value
    /// then said.
    pub op: RegisterOp,
    /// When it was invoked.
    pub call: u64,
    /// When it returned; `None` if it never did (its client crashed, or the
    /// run ended): it may or may not have taken effect.
    pub ret: Option<u64>,
}

/// Whether `history` is linearizable for a register that starts unwritten.
pub fn check(history: &[Op]) -> bool {
    // Events in time order: (time, is return, op index). A call and a
    // return at the same time never happen: times are unique per event.
    let mut events: Vec<(u64, bool, usize)> = Vec::with_capacity(2 * history.len());
    for (i, op) in history.iter().enumerate() {
        events.push((op.call, false, i));
        events.push((op.ret.unwrap_or(u64::MAX), true, i));
    }
    events.sort_unstable();
    // A doubly linked list over the events, with a head at index 0.
    let n = events.len();
    let mut next: Vec<usize> = (1..=n + 1).collect();
    let mut prev: Vec<usize> = (0..=n).map(|i| i.saturating_sub(1)).collect();
    next[n] = usize::MAX;
    // Event k sits at list index k + 1; where each op's return sits.
    let mut ret_at = vec![0; history.len()];
    for (k, &(_, is_ret, i)) in events.iter().enumerate() {
        if is_ret {
            ret_at[i] = k + 1;
        }
    }
    let unlink = |next: &mut Vec<usize>, prev: &mut Vec<usize>, at: usize| {
        let (p, q) = (prev[at], next[at]);
        next[p] = q;
        if q != usize::MAX {
            prev[q] = p;
        }
    };
    let relink = |next: &mut Vec<usize>, prev: &mut Vec<usize>, at: usize| {
        let (p, q) = (prev[at], next[at]);
        next[p] = at;
        if q != usize::MAX {
            prev[q] = at;
        }
    };

    let words = history.len().div_ceil(64);
    let mut linearized = vec![0u64; words];
    let mut seen: HashSet<(Vec<u64>, Option<u64>)> = HashSet::new();
    let mut stack: Vec<(usize, Option<u64>)> = Vec::new();
    let mut value: Option<u64> = None;
    let mut at = next[0];
    while next[0] != usize::MAX {
        let (_, is_ret, i) = events[at - 1];
        if !is_ret {
            let op = history[i];
            let after = match op.op {
                RegisterOp::Write(v) => Some(Some(v)),
                RegisterOp::Read(_) if op.ret.is_none() => Some(value),
                RegisterOp::Read(r) => (r == value).then_some(value),
                RegisterOp::Cas { expected, new, .. } if op.ret.is_none() => {
                    Some(if value == expected { Some(new) } else { value })
                }
                RegisterOp::Cas {
                    expected,
                    new,
                    result: CasResult::Swapped,
                } => (value == expected).then_some(Some(new)),
                RegisterOp::Cas {
                    expected,
                    result: CasResult::Found(found),
                    ..
                } => (value == found && value != expected).then_some(value),
            };
            if let Some(after) = after {
                linearized[i / 64] |= 1 << (i % 64);
                if seen.insert((linearized.clone(), after)) {
                    stack.push((at, value));
                    value = after;
                    unlink(&mut next, &mut prev, at);
                    unlink(&mut next, &mut prev, ret_at[i]);
                    at = next[0];
                    continue;
                }
                linearized[i / 64] &= !(1 << (i % 64));
            }
            at = next[at];
        } else {
            // An operation returned before any order could take it.
            let Some((call_at, before)) = stack.pop() else {
                return false;
            };
            let i = events[call_at - 1].2;
            linearized[i / 64] &= !(1 << (i % 64));
            value = before;
            relink(&mut next, &mut prev, ret_at[i]);
            relink(&mut next, &mut prev, call_at);
            at = next[call_at];
        }
    }
    true
}

/// One operation of an epoch counter's history. Times as in [`Op`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EpochCall {
    /// The worker that ran it.
    pub maker: WorkerId,
    /// For a compare-and-set, the epoch it expected.
    pub expected: Option<Epoch>,
    /// When it was invoked.
    pub call: u64,
    /// When it returned, and how; `None` if it never did.
    pub ret: Option<(u64, EpochOutcome)>,
}

impl EpochCall {
    /// The epoch a completed increment or swap made.
    fn made(&self) -> Option<(u64, Epoch)> {
        match self.ret {
            Some((t, EpochOutcome::Incremented(e) | EpochOutcome::Swapped(e))) => Some((t, e)),
            _ => None,
        }
    }

    /// The epoch a completed read or mismatch found.
    fn found(&self) -> Option<(u64, Epoch)> {
        match self.ret {
            Some((t, EpochOutcome::Read(e) | EpochOutcome::Mismatch(e))) => Some((t, e)),
            _ => None,
        }
    }
}

/// Checks an epoch counter's history against the counter's laws: completed
/// increments and swaps make distinct epochs of their own maker, ordered in
/// real time; reads and mismatches see every epoch made before they
/// started and none made after they returned, and never go back; a swap
/// leaves nothing between the epoch it expected and the one it made, and a
/// mismatch never finds the epoch it expected. Returns the first broken
/// law.
pub fn check_epochs(history: &[EpochCall]) -> Result<(), String> {
    let mut made = std::collections::BTreeSet::new();
    for a in history {
        if let Some((_, e)) = a.made() {
            if !made.insert(e) {
                return Err(format!("{e:?} made twice"));
            }
            if e.maker != a.maker {
                return Err(format!("{e:?} returned to worker {}", a.maker));
            }
        }
        if let (Some((_, e)), Some(x)) = (a.found(), a.expected)
            && e == x
        {
            return Err(format!("a mismatch found the epoch it expected, {x:?}"));
        }
        if let (Some((_, e)), Some(x)) = (a.made(), a.expected)
            && e <= x
        {
            return Err(format!("a swap from {x:?} made {e:?}"));
        }
        for b in history {
            let Some((ta, ea)) = a.made().or(a.found()) else {
                continue;
            };
            if ta >= b.call {
                continue;
            }
            // `a` returned before `b` started.
            if let Some((_, eb)) = b.made()
                && (eb <= ea || (a.made().is_some() && eb.number <= ea.number))
            {
                return Err(format!("{eb:?} made after {ea:?} returned"));
            }
            if let Some((_, eb)) = b.found()
                && eb < ea
            {
                return Err(format!("{eb:?} found after {ea:?} returned"));
            }
        }
        if let (Some((_, es)), Some(x)) = (a.made(), a.expected) {
            for o in history {
                if let Some((_, eo)) = o.made().or(o.found())
                    && x < eo
                    && eo < es
                {
                    return Err(format!("{eo:?} inside a swap from {x:?} to {es:?}"));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stateright::semantics::register::{Register, RegisterOp as SOp, RegisterRet};
    use stateright::semantics::{ConsistencyTester, LinearizabilityTester};

    fn op(op: RegisterOp, call: u64, ret: Option<u64>) -> Op {
        Op { op, call, ret }
    }

    #[test]
    fn simple_histories() {
        use RegisterOp::*;
        assert!(check(&[]));
        assert!(check(&[op(Read(None), 1, Some(2))]));
        assert!(!check(&[op(Read(Some(1)), 1, Some(2))]));
        // A read after a completed write must see it.
        assert!(check(&[
            op(Write(1), 1, Some(2)),
            op(Read(Some(1)), 3, Some(4))
        ]));
        assert!(!check(&[
            op(Write(1), 1, Some(2)),
            op(Read(None), 3, Some(4))
        ]));
        // Concurrent with the write, either value.
        assert!(check(&[
            op(Write(1), 1, Some(4)),
            op(Read(None), 2, Some(3))
        ]));
        assert!(check(&[
            op(Write(1), 1, Some(4)),
            op(Read(Some(1)), 2, Some(3))
        ]));
        // Once a read saw the new value, a later read must too.
        assert!(!check(&[
            op(Write(1), 1, Some(10)),
            op(Read(Some(1)), 2, Some(3)),
            op(Read(None), 4, Some(5)),
        ]));
        // A write that never returned may or may not have happened.
        assert!(check(&[op(Write(1), 1, None), op(Read(None), 2, Some(3))]));
        assert!(check(&[
            op(Write(1), 1, None),
            op(Read(Some(1)), 2, Some(3))
        ]));
        assert!(!check(&[
            op(Write(1), 1, None),
            op(Read(Some(1)), 2, Some(3)),
            op(Read(None), 4, Some(5)),
        ]));
    }

    fn cas(expected: Option<u64>, new: u64, result: CasResult) -> RegisterOp {
        RegisterOp::Cas {
            expected,
            new,
            result,
        }
    }

    #[test]
    fn compare_and_set_histories() {
        use CasResult::*;
        use RegisterOp::*;
        // From the unwritten register, then from the value it stored.
        assert!(check(&[
            op(cas(None, 1, Swapped), 1, Some(2)),
            op(cas(Some(1), 2, Swapped), 3, Some(4)),
            op(Read(Some(2)), 5, Some(6)),
        ]));
        // Two compare-and-sets from the same value, at the same time: one
        // swaps, the other finds its value.
        assert!(check(&[
            op(Write(1), 1, Some(2)),
            op(cas(Some(1), 2, Swapped), 3, Some(6)),
            op(cas(Some(1), 3, Found(Some(2))), 4, Some(5)),
        ]));
        // Both cannot swap.
        assert!(!check(&[
            op(Write(1), 1, Some(2)),
            op(cas(Some(1), 2, Swapped), 3, Some(6)),
            op(cas(Some(1), 3, Swapped), 4, Some(5)),
        ]));
        // A mismatch never finds the value it expected, and changes
        // nothing.
        assert!(!check(&[
            op(Write(1), 1, Some(2)),
            op(cas(Some(1), 2, Found(Some(1))), 3, Some(4)),
        ]));
        assert!(!check(&[
            op(cas(Some(5), 2, Found(None)), 1, Some(2)),
            op(Read(Some(2)), 3, Some(4)),
        ]));
        // A swap after a completed write must find it.
        assert!(!check(&[
            op(Write(1), 1, Some(2)),
            op(cas(None, 2, Swapped), 3, Some(4)),
        ]));
        // A compare-and-set that never returned may or may not have taken
        // effect, but once seen, it stays.
        assert!(check(&[
            op(Write(1), 1, Some(2)),
            op(cas(Some(1), 2, Found(None)), 3, None),
            op(Read(Some(1)), 4, Some(5)),
            op(Read(Some(2)), 6, Some(7)),
        ]));
        assert!(!check(&[
            op(Write(1), 1, Some(2)),
            op(cas(Some(1), 2, Found(None)), 3, None),
            op(Read(Some(2)), 4, Some(5)),
            op(Read(Some(1)), 6, Some(7)),
        ]));
        // It compares: from another value, it stores nothing.
        assert!(!check(&[
            op(Write(1), 1, Some(2)),
            op(cas(Some(7), 2, Swapped), 3, None),
            op(Read(Some(2)), 4, Some(5)),
        ]));
    }

    /// SplitMix64.
    fn rand(s: &mut u64) -> u64 {
        *s = s.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = *s;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Agrees with Stateright's tester on small random histories: three
    /// clients, each with operations one after another, reads of random
    /// values, some never returning.
    #[test]
    fn agrees_with_stateright() {
        let (mut agree_yes, mut agree_no) = (0, 0);
        for seed in 0..3_000u64 {
            let mut s = seed;
            let mut time = 0;
            let mut ops = Vec::new();
            let mut tester = LinearizabilityTester::new(Register(None::<u64>));
            // Per client: its operation in flight and when it returns.
            let mut open: [Option<(usize, u64)>; 3] = [None; 3];
            let mut written = 0;
            for _ in 0..12 {
                time += 1;
                let c = (rand(&mut s) % 3) as usize;
                match open[c] {
                    Some((i, _)) if !rand(&mut s).is_multiple_of(3) => {
                        // Returns now.
                        open[c] = None;
                        let o: &mut Op = &mut ops[i];
                        o.ret = Some(time);
                        let ret = match o.op {
                            RegisterOp::Write(_) => RegisterRet::WriteOk,
                            RegisterOp::Read(v) => RegisterRet::ReadOk(v),
                            RegisterOp::Cas { .. } => unreachable!("no compare-and-sets here"),
                        };
                        tester.on_return(c, ret).unwrap();
                    }
                    Some(_) => {}
                    None => {
                        let o = if rand(&mut s).is_multiple_of(2) {
                            written += 1;
                            RegisterOp::Write(written)
                        } else {
                            let v = rand(&mut s) % (written + 2);
                            RegisterOp::Read((v > 0).then_some(v))
                        };
                        let sop = match o {
                            RegisterOp::Write(v) => SOp::Write(Some(v)),
                            RegisterOp::Read(_) => SOp::Read,
                            RegisterOp::Cas { .. } => unreachable!("no compare-and-sets here"),
                        };
                        tester.on_invoke(c, sop).unwrap();
                        open[c] = Some((ops.len(), time));
                        ops.push(op(o, time, None));
                    }
                }
            }
            let ours = check(&ops);
            assert_eq!(ours, tester.is_consistent(), "seed {seed}: {ops:?}");
            if ours {
                agree_yes += 1;
            } else {
                agree_no += 1;
            }
        }
        assert!(agree_yes > 100 && agree_no > 100, "{agree_yes} {agree_no}");
    }
}
