//! Effect records (runtime primitive R8): how the callee's runtime library
//! takes each effect key of a `once` function once, across its workers,
//! their crashes, and every retry and second copy of a call.
//!
//! A `once` function may name one of its parameters as its effect key. The
//! records live in one register of the service, keyed by **slot**: the
//! function and the key's hash, reduced to one of [`SLOTS`] slots per
//! function. A slot's value ([`Slot`]) holds one [`Record`] per key taken
//! and still kept, and the **floors** of the callers whose records it
//! dropped. Every change to a slot is one compare-and-set from the value
//! read, so the records are as linearizable as the register: rung 3 of the
//! ladder, a leaderless quorum, and no consensus.
//!
//! # Steps
//!
//! An attempt reads the slot and takes one [`Step`] ([`step`]):
//!
//! - its root is closed, by the slot's floor or by what the attempt's
//!   worker knows: **closed**, refused without running;
//! - nothing holds the key: **claim** it, by a compare-and-set from what
//!   was read, then run the function, then replace the claim with the
//!   outcome ([`finish`]);
//! - the record binds the key to other arguments: **conflict**;
//! - the record does not list the attempt's root among its users:
//!   **adopt**, a compare-and-set that adds it, then step again;
//! - the record holds an outcome: **replay** it;
//! - the record holds the attempt's own claim (a compare-and-set reported
//!   as failed took effect after all): **mine**, run the function;
//! - another attempt holds the claim and still runs: **wait**, and read
//!   again;
//! - the claim's attempt can no longer finish (its worker's start is over):
//!   **uncertain**. Its effect may have landed; the record is given an
//!   outcome that says so, and the function never runs again for the key.
//!
//! At most once rests on the claim alone: the claim is committed before the
//! function runs, so a crash leaves a claim without an effect, never an
//! effect without a claim, and a claim is never run twice.
//!
//! # Roots, marks and floors
//!
//! Every call carries its **root** ([`Root`]): the worker where the call
//! tree began, that worker's incarnation and the number of the root among
//! that start's roots. Each start keeps a **mark**: the number of its
//! oldest root still open, or of its next root when none is. A mark only
//! grows, and every root below it is closed: no copy of its calls will be
//! sent again. Calls carry their root's mark as the sender knows it.
//!
//! A record lists the roots that used it. [`collect`] drops the records
//! all of whose roots are closed, and raises the slot's **floor** for each
//! caller start that had one to the mark it knows: a late copy of a closed
//! root then finds its root below the floor and is refused, so dropping the
//! record never lets the function run again. A floor is one entry per
//! caller start that used the slot, and goes once that start is over and
//! no record of it is left. Collection is folded into every write of a
//! slot, and counts nothing but marks: no record expires with time.
//!
//! Nothing here reads a clock or sends a message.

use std::collections::{BTreeMap, BTreeSet};

use crate::Incarnation;
use noxerve_placement::WorkerId;

/// The slots of one function: each function's records spread over this
/// many register keys.
pub const SLOTS: u64 = 1024;

/// The format of [`Slot::encode`].
pub const FORMAT: u8 = 1;

/// The hash of an effect key's value.
pub type KeyHash = [u8; 32];

/// The hash of a call's arguments, bound to its effect key by the record.
pub type ArgsHash = [u8; 32];

/// The id of one call: the same for every attempt of it.
pub type RequestId = [u8; 16];

/// Where a call tree began: one root call of one start of a worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Root {
    /// The worker where the tree began.
    pub worker: WorkerId,
    /// That worker's incarnation.
    pub incarnation: Incarnation,
    /// The root's number among that start's roots, from 0.
    pub number: u64,
}

impl Root {
    /// The start the root belongs to.
    pub fn start(&self) -> (WorkerId, Incarnation) {
        (self.worker, self.incarnation)
    }

    /// The request id of the root call itself.
    pub fn request(&self) -> RequestId {
        let mut h = blake3::Hasher::new_derive_key("noxerve 2026 root request");
        h.update(&self.worker.to_be_bytes());
        h.update(&self.incarnation.to_be_bytes());
        h.update(&self.number.to_be_bytes());
        first_16(h.finalize().as_bytes())
    }
}

/// One attempt's hold on a key: the worker that runs it, that worker's
/// incarnation, and the run's number, unique within the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Claim {
    /// The worker that runs the attempt.
    pub worker: WorkerId,
    /// Its incarnation.
    pub incarnation: Incarnation,
    /// The run's number on that start.
    pub run: u64,
}

impl Claim {
    /// The start that runs the attempt.
    pub fn start(&self) -> (WorkerId, Incarnation) {
        (self.worker, self.incarnation)
    }
}

/// Whether a claim runs or ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// An attempt holds the key and runs the function, or did when it was
    /// last heard of.
    Running(Claim),
    /// The function ran: its outcome, encoded by the runtime library.
    Done(Vec<u8>),
}

/// What a callee keeps for one effect key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// The hash of the arguments of the call that claimed the key.
    pub args: ArgsHash,
    /// The roots that used the record. Never empty.
    pub users: BTreeSet<Root>,
    /// Running or done.
    pub state: State,
}

/// The value of one slot: the records kept, by key, and the floors.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Slot {
    /// The records, by the hash of their key.
    pub records: BTreeMap<KeyHash, Record>,
    /// For each caller start that used the slot: every root of it with a
    /// smaller number is closed.
    pub floors: BTreeMap<(WorkerId, Incarnation), u64>,
}

/// What an attempt does on reading a slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The root is closed: refuse the call.
    Closed,
    /// Nothing holds the key: write this slot, then run the function.
    Claim(Slot),
    /// The key is bound to other arguments: refuse the call.
    Conflict,
    /// Add the attempt's root to the record's users: write this slot, then
    /// step again.
    Adopt(Slot),
    /// The function ran: answer with its outcome.
    Replay(Vec<u8>),
    /// The record holds this attempt's own claim: run the function.
    Mine,
    /// Another attempt runs the function: read again later.
    Wait(Claim),
    /// The claim's attempt can no longer finish: give the record an outcome
    /// that says the effect may have landed.
    Uncertain(Claim),
}

/// What a worker knows of other starts, for [`step`] and [`collect`].
pub trait Knowledge {
    /// The mark of `start` as this worker knows it, if it knows one.
    fn mark(&self, start: (WorkerId, Incarnation)) -> Option<u64>;

    /// Whether `start` is over: a later start of its worker took its place.
    fn over(&self, start: (WorkerId, Incarnation)) -> bool;

    /// Whether claim `c` can no longer finish. By default, when its start
    /// is over; the claimant's own worker also knows which of its runs
    /// still go.
    fn stopped(&self, c: Claim) -> bool {
        self.over(c.start())
    }
}

impl Slot {
    /// Whether `root` is closed, by the slot's floors or by `known`.
    pub fn is_closed(&self, root: Root, known: &impl Knowledge) -> bool {
        let start = root.start();
        self.floors.get(&start).is_some_and(|&f| root.number < f)
            || known.mark(start).is_some_and(|m| root.number < m)
            || known.over(start)
    }
}

/// The step an attempt of the call rooted at `root` takes for key `key`
/// with arguments `args`, holding claim `me` if it claims, on reading
/// `slot`.
pub fn step(
    slot: &Slot,
    key: &KeyHash,
    args: &ArgsHash,
    root: Root,
    me: Claim,
    known: &impl Knowledge,
) -> Step {
    if slot.is_closed(root, known) {
        return Step::Closed;
    }
    let Some(record) = slot.records.get(key) else {
        let mut next = slot.clone();
        next.records.insert(
            *key,
            Record {
                args: *args,
                users: BTreeSet::from([root]),
                state: State::Running(me),
            },
        );
        return Step::Claim(next);
    };
    if record.args != *args {
        return Step::Conflict;
    }
    if !record.users.contains(&root) {
        let mut next = slot.clone();
        next.records
            .get_mut(key)
            .expect("the record")
            .users
            .insert(root);
        return Step::Adopt(next);
    }
    match &record.state {
        State::Done(outcome) => Step::Replay(outcome.clone()),
        State::Running(c) if *c == me => Step::Mine,
        State::Running(c) if known.stopped(*c) => Step::Uncertain(*c),
        State::Running(c) => Step::Wait(*c),
    }
}

/// The slot with `claim`'s record for `key` done with `outcome`, if the
/// record still holds that claim.
pub fn finish(slot: &Slot, key: &KeyHash, claim: Claim, outcome: Vec<u8>) -> Option<Slot> {
    let record = slot.records.get(key)?;
    if record.state != State::Running(claim) {
        return None;
    }
    let mut next = slot.clone();
    next.records.get_mut(key).expect("the record").state = State::Done(outcome);
    Some(next)
}

/// The slot after collection: the records all of whose roots are closed
/// dropped, the floor of each caller start that used the slot raised to
/// the mark known for it, and the floors of starts that are over and have
/// no record left removed. Every root closed before stays closed, except
/// those of starts that are over, which `known` closes.
pub fn collect(slot: &Slot, known: &impl Knowledge) -> Slot {
    let mut floors = slot.floors.clone();
    for record in slot.records.values() {
        for r in &record.users {
            floors.entry(r.start()).or_insert(0);
        }
    }
    for (start, floor) in &mut floors {
        if let Some(m) = known.mark(*start) {
            *floor = (*floor).max(m);
        }
    }
    let closed =
        |r: &Root| floors.get(&r.start()).is_some_and(|&f| r.number < f) || known.over(r.start());
    let records: BTreeMap<KeyHash, Record> = slot
        .records
        .iter()
        .filter(|(_, rec)| !rec.users.iter().all(closed))
        .map(|(k, rec)| (*k, rec.clone()))
        .collect();
    let used: BTreeSet<(WorkerId, Incarnation)> = records
        .values()
        .flat_map(|rec| rec.users.iter().map(Root::start))
        .collect();
    floors.retain(|start, floor| {
        // A floor of 0 closes nothing; a start that is over is closed
        // whole by what workers know.
        *floor > 0 && (used.contains(start) || !known.over(*start))
    });
    Slot { records, floors }
}

/// The hash of the effect key's value, `encoded` by the runtime library,
/// for `function`.
pub fn key_hash(function: &str, encoded: &[u8]) -> KeyHash {
    let mut h = blake3::Hasher::new_derive_key("noxerve 2026 effect key");
    h.update(&(function.len() as u64).to_be_bytes());
    h.update(function.as_bytes());
    h.update(encoded);
    *h.finalize().as_bytes()
}

/// The hash of a call's arguments, `encoded` by the runtime library.
pub fn args_hash(encoded: &[u8]) -> ArgsHash {
    *blake3::Hasher::new_derive_key("noxerve 2026 effect arguments")
        .update(encoded)
        .finalize()
        .as_bytes()
}

/// The slot that holds the record of `key` of `function`: its number, from
/// 0 to [`SLOTS`] − 1.
pub fn slot_of(key: &KeyHash) -> u64 {
    let x = u64::from_be_bytes(key[..8].try_into().expect("8 bytes"));
    ((u128::from(x) * u128::from(SLOTS)) >> 64) as u64
}

/// The register key of slot `slot` of `function`.
pub fn slot_key(function: &str, slot: u64) -> Vec<u8> {
    let mut k = Vec::with_capacity(function.len() + 16);
    k.extend_from_slice(&(function.len() as u64).to_be_bytes());
    k.extend_from_slice(function.as_bytes());
    k.extend_from_slice(&slot.to_be_bytes());
    k
}

/// The request id of a call that the call `parent` sends while it runs,
/// from the call's function and its arguments, `encoded`: the same for
/// every attempt of the parent that sends the same call, so a parent run
/// again on another worker sends copies of its first run's calls, and the
/// same for each retry of it.
pub fn child_request(parent: &RequestId, function: &str, encoded: &[u8]) -> RequestId {
    let mut h = blake3::Hasher::new_derive_key("noxerve 2026 child request");
    h.update(parent);
    h.update(&(function.len() as u64).to_be_bytes());
    h.update(function.as_bytes());
    h.update(encoded);
    first_16(h.finalize().as_bytes())
}

fn first_16(bytes: &[u8; 32]) -> RequestId {
    let mut id = [0u8; 16];
    id.copy_from_slice(&bytes[..16]);
    id
}

/// Why a slot's bytes did not decode.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("effect slot: {0}")]
pub struct DecodeError(&'static str);

impl Slot {
    /// The slot's bytes (protocol.md, section 9.10): the format, then the
    /// records in ascending key order, then the floors in ascending order
    /// of start. Equal slots have equal bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![FORMAT];
        out.extend_from_slice(&(self.records.len() as u32).to_be_bytes());
        for (key, r) in &self.records {
            out.extend_from_slice(key);
            out.extend_from_slice(&r.args);
            out.extend_from_slice(&(r.users.len() as u32).to_be_bytes());
            for u in &r.users {
                for n in [u.worker, u.incarnation, u.number] {
                    out.extend_from_slice(&n.to_be_bytes());
                }
            }
            match &r.state {
                State::Running(c) => {
                    out.push(0);
                    for n in [c.worker, c.incarnation, c.run] {
                        out.extend_from_slice(&n.to_be_bytes());
                    }
                }
                State::Done(outcome) => {
                    out.push(1);
                    out.extend_from_slice(&(outcome.len() as u32).to_be_bytes());
                    out.extend_from_slice(outcome);
                }
            }
        }
        out.extend_from_slice(&(self.floors.len() as u32).to_be_bytes());
        for ((worker, incarnation), floor) in &self.floors {
            for n in [*worker, *incarnation, *floor] {
                out.extend_from_slice(&n.to_be_bytes());
            }
        }
        out
    }

    /// Decodes [`Slot::encode`]'s bytes. Refuses another format, keys,
    /// users or floors out of order or repeated, a record without users,
    /// an unknown state and bytes left over, so that every slot has one
    /// encoding.
    pub fn decode(bytes: &[u8]) -> Result<Slot, DecodeError> {
        let mut r = Reader(bytes);
        if r.u8()? != FORMAT {
            return Err(DecodeError("unknown format"));
        }
        let mut slot = Slot::default();
        let mut last_key: Option<KeyHash> = None;
        for _ in 0..r.u32()? {
            let key: KeyHash = r.array()?;
            if last_key.is_some_and(|l| l >= key) {
                return Err(DecodeError("records out of order"));
            }
            last_key = Some(key);
            let args: ArgsHash = r.array()?;
            let mut users = BTreeSet::new();
            let mut last: Option<Root> = None;
            let n = r.u32()?;
            if n == 0 {
                return Err(DecodeError("a record without users"));
            }
            for _ in 0..n {
                let u = Root {
                    worker: r.u64()?,
                    incarnation: r.u64()?,
                    number: r.u64()?,
                };
                if last.is_some_and(|l| l >= u) {
                    return Err(DecodeError("users out of order"));
                }
                last = Some(u);
                users.insert(u);
            }
            let state = match r.u8()? {
                0 => State::Running(Claim {
                    worker: r.u64()?,
                    incarnation: r.u64()?,
                    run: r.u64()?,
                }),
                1 => {
                    let len = r.u32()? as usize;
                    State::Done(r.take(len)?.to_vec())
                }
                _ => return Err(DecodeError("unknown state")),
            };
            slot.records.insert(key, Record { args, users, state });
        }
        let mut last: Option<(WorkerId, Incarnation)> = None;
        for _ in 0..r.u32()? {
            let start = (r.u64()?, r.u64()?);
            if last.is_some_and(|l| l >= start) {
                return Err(DecodeError("floors out of order"));
            }
            last = Some(start);
            slot.floors.insert(start, r.u64()?);
        }
        if !r.0.is_empty() {
            return Err(DecodeError("bytes left over"));
        }
        Ok(slot)
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError("cut short"));
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        Ok(self.take(N)?.try_into().expect("N bytes"))
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_be_bytes(self.array()?))
    }
}

/// [`Knowledge`] as plain tables, for tests and simulations.
#[derive(Clone, Debug, Default)]
pub struct Known {
    /// Marks, by start.
    pub marks: BTreeMap<(WorkerId, Incarnation), u64>,
    /// Starts that are over.
    pub over: BTreeSet<(WorkerId, Incarnation)>,
    /// Claims known to have stopped although their start is not over.
    pub stopped: BTreeSet<Claim>,
}

impl Knowledge for Known {
    fn mark(&self, start: (WorkerId, Incarnation)) -> Option<u64> {
        self.marks.get(&start).copied()
    }

    fn over(&self, start: (WorkerId, Incarnation)) -> bool {
        self.over.contains(&start)
    }

    fn stopped(&self, c: Claim) -> bool {
        self.over(c.start()) || self.stopped.contains(&c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: KeyHash = [7; 32];
    const A: ArgsHash = [1; 32];

    fn root(worker: u64, number: u64) -> Root {
        Root {
            worker,
            incarnation: 1,
            number,
        }
    }

    fn claim(worker: u64, run: u64) -> Claim {
        Claim {
            worker,
            incarnation: 1,
            run,
        }
    }

    #[test]
    fn a_key_is_claimed_once_then_replayed() {
        let known = Known::default();
        let empty = Slot::default();
        let Step::Claim(claimed) = step(&empty, &K, &A, root(1, 0), claim(2, 0), &known) else {
            panic!("expected a claim");
        };
        // A copy on another worker waits; the claimant's own copy runs.
        assert_eq!(
            step(&claimed, &K, &A, root(1, 0), claim(3, 0), &known),
            Step::Wait(claim(2, 0))
        );
        assert_eq!(
            step(&claimed, &K, &A, root(1, 0), claim(2, 0), &known),
            Step::Mine
        );
        let done = finish(&claimed, &K, claim(2, 0), b"ok".to_vec()).unwrap();
        assert_eq!(finish(&done, &K, claim(2, 0), b"again".to_vec()), None);
        assert_eq!(
            step(&done, &K, &A, root(1, 0), claim(3, 0), &known),
            Step::Replay(b"ok".to_vec())
        );
        // Other arguments conflict; another root is adopted, then replays.
        assert_eq!(
            step(&done, &K, &[2; 32], root(1, 0), claim(3, 0), &known),
            Step::Conflict
        );
        let Step::Adopt(adopted) = step(&done, &K, &A, root(4, 0), claim(3, 0), &known) else {
            panic!("expected an adoption");
        };
        assert_eq!(
            step(&adopted, &K, &A, root(4, 0), claim(3, 0), &known),
            Step::Replay(b"ok".to_vec())
        );
    }

    #[test]
    fn a_claim_whose_start_is_over_is_uncertain() {
        let mut known = Known::default();
        let Step::Claim(claimed) = step(&Slot::default(), &K, &A, root(1, 0), claim(2, 0), &known)
        else {
            panic!("expected a claim");
        };
        known.over.insert((2, 1));
        assert_eq!(
            step(&claimed, &K, &A, root(1, 0), claim(3, 0), &known),
            Step::Uncertain(claim(2, 0))
        );
    }

    #[test]
    fn collection_drops_closed_records_and_keeps_their_floor() {
        let mut known = Known::default();
        let Step::Claim(s) = step(&Slot::default(), &K, &A, root(1, 5), claim(2, 0), &known) else {
            panic!("expected a claim");
        };
        let s = finish(&s, &K, claim(2, 0), vec![]).unwrap();
        // Root 5 of start (1, 1) still open: kept.
        known.marks.insert((1, 1), 5);
        assert_eq!(collect(&s, &known).records.len(), 1);
        // Closed: dropped, and a late copy is refused by the floor alone.
        known.marks.insert((1, 1), 6);
        let c = collect(&s, &known);
        assert!(c.records.is_empty());
        assert_eq!(c.floors, BTreeMap::from([((1, 1), 6)]));
        assert_eq!(
            step(&c, &K, &A, root(1, 5), claim(3, 0), &Known::default()),
            Step::Closed
        );
        // The start ends: its floor goes.
        known.over.insert((1, 1));
        assert_eq!(collect(&c, &known), Slot::default());
    }

    #[test]
    fn the_encoding_round_trips_and_refuses_disorder() {
        let mut s = Slot::default();
        s.records.insert(
            K,
            Record {
                args: A,
                users: BTreeSet::from([root(1, 2), root(3, 4)]),
                state: State::Done(b"x".to_vec()),
            },
        );
        s.records.insert(
            [9; 32],
            Record {
                args: A,
                users: BTreeSet::from([root(1, 3)]),
                state: State::Running(claim(5, 6)),
            },
        );
        s.floors.insert((1, 1), 2);
        let bytes = s.encode();
        assert_eq!(Slot::decode(&bytes), Ok(s));
        let mut extra = bytes.clone();
        extra.push(0);
        assert!(Slot::decode(&extra).is_err());
        assert!(Slot::decode(&bytes[..bytes.len() - 1]).is_err());
        assert!(Slot::decode(&[2, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
    }
}
