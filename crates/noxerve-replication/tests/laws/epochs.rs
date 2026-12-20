//! R10 epoch counter: seeded runs of three replicas and three workers over
//! a network that loses, duplicates and reorders messages. One worker runs
//! two operations at once.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;
use noxerve_replication::epoch::{
    self, Claim, Epoch, EpochClient, EpochDurable, EpochOp, EpochOutcome, EpochReplica, EpochReply,
    EpochRequest, Recovery,
};
use noxerve_replication::register::{self, RequestId};
use proptest::prelude::*;

/// One step of an epoch counter run.
#[derive(Clone, Debug)]
enum EpochStep {
    /// Client `c` starts an operation, if it has none running: a read, an
    /// increment, a compare-and-set from the last epoch it saw, or a read
    /// with such a compare-and-set as soon as it returned.
    Start { c: usize, kind: u8 },
    /// Every client without an operation starts one: `c` a read with a
    /// compare-and-set after it, the others compare-and-sets.
    Race { c: usize },
    /// Delivers a message in flight, maybe keeping a copy.
    Deliver {
        pick: prop::sample::Index,
        keep: bool,
    },
    /// Loses a message in flight.
    Drop { pick: prop::sample::Index },
    /// Every running operation and recovery sends its current phase again.
    Resend,
    /// Replica `r` restarts with its stored state.
    Restart { r: usize },
    /// Replica `r` restarts without its state, and recovers.
    Lose { r: usize },
    /// Replicas in `side` (a bit set) can only reach each other and the
    /// clients in `side >> 3`; `0` heals.
    Partition { side: u8 },
}

fn epoch_steps() -> impl Strategy<Value = Vec<EpochStep>> {
    prop::collection::vec(
        prop_oneof![
            3 => (0usize..CLIENTS, prop::sample::select(vec![0u8, 1, 1, 1, 2, 3])).prop_map(|(c, kind)| EpochStep::Start { c, kind }),
            1 => (0usize..CLIENTS).prop_map(|c| EpochStep::Race { c }),
            12 => (any::<prop::sample::Index>(), prop::bool::weighted(0.1))
                .prop_map(|(pick, keep)| EpochStep::Deliver { pick, keep }),
            1 => any::<prop::sample::Index>().prop_map(|pick| EpochStep::Drop { pick }),
            2 => Just(EpochStep::Resend),
            1 => (0usize..3).prop_map(|r| EpochStep::Restart { r }),
            1 => (0usize..3).prop_map(|r| EpochStep::Lose { r }),
            1 => (0u8..64).prop_map(|side| EpochStep::Partition { side }),
        ],
        1..120,
    )
}

/// One operation of a run, as the client saw it.
#[derive(Clone, Debug)]
struct EpochCall {
    client: usize,
    kind: u8,
    expected: Epoch,
    call: usize,
    ret: Option<(usize, EpochOutcome)>,
}

/// Where a message goes: a replica, a client, or a recovering replica.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EpochTo {
    Replica(usize),
    Client(usize),
    Recovery(usize),
}

#[derive(Clone, Debug)]
enum EpochMsg {
    Request(WorkerId, EpochRequest),
    Reply(WorkerId, EpochReply),
}

struct EpochRun {
    replicas: Vec<EpochReplica>,
    incarnations: Vec<u64>,
    /// The recovery of each replica that lost its state, while it runs.
    recoveries: Vec<Option<Recovery>>,
    /// The largest epoch completed when each replica's last recovery
    /// started.
    floors: Vec<Epoch>,
    clients: Vec<EpochClient>,
    running: Vec<Option<(usize, EpochOp)>>,
    /// Whether a compare-and-set follows the client's read.
    swaps_next: Vec<bool>,
    seen: Vec<Epoch>,
    net: Vec<(EpochTo, EpochMsg)>,
    side: u8,
    calls: Vec<EpochCall>,
    /// Whether no replica's epoch ever went down, restarts included.
    monotone: bool,
    /// The epoch each ballot was accepted with, and whether any had two.
    accepted: BTreeMap<Epoch, Epoch>,
    split: bool,
    /// Whether a recovering replica ever answered anything but
    /// `Recovering`.
    answered_while_recovering: bool,
    /// Whether a replica ended recovery without every epoch that
    /// completed before its recovery started.
    recovered_short: bool,
}

/// The worker of each client: the first and the last are one worker, whose
/// operations run at once.
const CLIENT_IDS: [WorkerId; CLIENTS] = [10, 20, 30, 10];
const CLIENTS: usize = 4;

/// The number of client `c`'s first operation: those of one worker differ.
fn first_op(c: usize) -> u64 {
    1 + 1_000 * c as u64
}

fn replica_id(r: usize) -> WorkerId {
    r as WorkerId + 1
}

impl EpochRun {
    fn new() -> Self {
        let config = || register::Config::majority([1, 2, 3]).unwrap();
        Self {
            replicas: (0..3).map(|_| EpochReplica::new(1)).collect(),
            incarnations: vec![1; 3],
            recoveries: vec![None, None, None],
            floors: vec![Epoch::ZERO; 3],
            clients: CLIENT_IDS
                .iter()
                .enumerate()
                .map(|(c, &id)| EpochClient::new(id, 1, config()).numbered_from(first_op(c)))
                .collect(),
            running: vec![None; CLIENTS],
            swaps_next: vec![false; CLIENTS],
            seen: vec![Epoch::ZERO; CLIENTS],
            net: Vec::new(),
            side: 0,
            calls: Vec::new(),
            monotone: true,
            accepted: BTreeMap::new(),
            split: false,
            answered_while_recovering: false,
            recovered_short: false,
        }
    }

    /// Whether a message between replica `r` and an endpoint gets through
    /// the partition.
    fn reaches(&self, r: usize, other: EpochTo) -> bool {
        if self.side == 0 {
            return true;
        }
        let inside = |bit: usize| self.side & (1 << bit) != 0;
        match other {
            EpochTo::Replica(o) | EpochTo::Recovery(o) => inside(r) == inside(o),
            EpochTo::Client(c) => inside(r) == inside(3 + c % 3),
        }
    }

    fn send(&mut self, from: EpochTo, out: Vec<(WorkerId, EpochRequest)>) {
        let me = match from {
            EpochTo::Client(c) => CLIENT_IDS[c],
            EpochTo::Recovery(r) | EpochTo::Replica(r) => replica_id(r),
        };
        for (to, req) in out {
            let r = to as usize - 1;
            if let EpochRequest::Prepare {
                ballot,
                since,
                bids,
                ..
            } = req
            {
                let claim = Claim {
                    ballot,
                    since,
                    bids,
                };
                assert!(claim.is_possible(), "{claim:?}");
            }
            if self.reaches(r, from) {
                self.net
                    .push((EpochTo::Replica(r), EpochMsg::Request(me, req)));
            }
        }
    }

    /// The largest epoch of an increment or swap that completed by now.
    fn completed_max(&self) -> Epoch {
        self.calls
            .iter()
            .filter_map(|c| match c.ret {
                Some((_, EpochOutcome::Incremented(e) | EpochOutcome::Swapped(e))) => Some(e),
                _ => None,
            })
            .max()
            .unwrap_or(Epoch::ZERO)
    }

    fn step(&mut self, now: usize, step: &EpochStep) {
        match *step {
            EpochStep::Start { c, kind } if self.running[c].is_none() => {
                let expected = self.seen[c];
                self.swaps_next[c] = kind == 3;
                let (op, out) = match kind {
                    0 | 3 => self.clients[c].read(),
                    1 => self.clients[c].increment(),
                    _ => self.clients[c].advance_if(expected),
                };
                self.calls.push(EpochCall {
                    client: c,
                    kind,
                    expected,
                    call: now,
                    ret: None,
                });
                self.running[c] = Some((self.calls.len() - 1, op));
                self.send(EpochTo::Client(c), out);
            }
            EpochStep::Start { .. } => {}
            EpochStep::Race { c } => {
                for o in 0..CLIENTS {
                    let kind = if o == c { 3 } else { 2 };
                    self.step(now, &EpochStep::Start { c: o, kind });
                }
            }
            EpochStep::Deliver { pick, keep } if !self.net.is_empty() => {
                let i = pick.index(self.net.len());
                let (to, msg) = if keep {
                    self.net[i].clone()
                } else {
                    self.net.swap_remove(i)
                };
                self.deliver(now, to, msg);
            }
            EpochStep::Drop { pick } if !self.net.is_empty() => {
                let i = pick.index(self.net.len());
                self.net.swap_remove(i);
            }
            EpochStep::Deliver { .. } | EpochStep::Drop { .. } => {}
            EpochStep::Resend => {
                for c in 0..CLIENTS {
                    if let Some((_, op)) = &mut self.running[c] {
                        let out = op.tick();
                        self.send(EpochTo::Client(c), out);
                    }
                }
                for r in 0..3 {
                    if let Some(rec) = &self.recoveries[r] {
                        let out = rec.resend();
                        self.send(EpochTo::Recovery(r), out);
                    }
                }
            }
            EpochStep::Restart { r } => {
                // Recovery state is volatile: a replica that restarts while
                // recovering is still without its state.
                self.incarnations[r] += 1;
                let inc = self.incarnations[r];
                if self.replicas[r].is_recovering() {
                    self.lose(r);
                } else {
                    let before = self.replicas[r].accepted();
                    let durable: EpochDurable = self.replicas[r].durable().clone();
                    self.replicas[r] = EpochReplica::from_durable(durable, inc);
                    if self.replicas[r].accepted() < before {
                        self.monotone = false;
                    }
                }
            }
            EpochStep::Lose { r } => {
                self.incarnations[r] += 1;
                self.lose(r);
            }
            EpochStep::Partition { side } => self.side = side,
        }
    }

    fn lose(&mut self, r: usize) {
        let inc = self.incarnations[r];
        self.replicas[r] = EpochReplica::recovering(inc);
        let config = register::Config::majority([1, 2, 3]).unwrap();
        let (rec, out) = Recovery::start(replica_id(r), inc, config, 1);
        self.recoveries[r] = Some(rec);
        self.floors[r] = self.completed_max();
        self.send(EpochTo::Recovery(r), out);
    }

    fn deliver(&mut self, now: usize, to: EpochTo, msg: EpochMsg) {
        match (to, msg) {
            (EpochTo::Replica(r), EpochMsg::Request(from, req)) => {
                let before = self.replicas[r].accepted();
                let recovering = self.replicas[r].is_recovering();
                let reply = self.replicas[r].handle(from, req);
                if reply.answer == epoch::EpochAnswer::Stored {
                    let replica = &self.replicas[r];
                    let epoch = self.accepted.entry(replica.accepted());
                    self.split |= *epoch.or_insert(replica.epoch()) != replica.epoch();
                }
                if recovering && reply.answer != epoch::EpochAnswer::Recovering {
                    self.answered_while_recovering = true;
                }
                if self.replicas[r].accepted() < before {
                    self.monotone = false;
                }
                let back = if from >= 10 {
                    EpochTo::Client((reply.id.op / 1_000) as usize)
                } else {
                    EpochTo::Recovery(from as usize - 1)
                };
                if self.reaches(r, back) {
                    self.net.push((back, EpochMsg::Reply(replica_id(r), reply)));
                }
            }
            (EpochTo::Client(c), EpochMsg::Reply(from, reply)) => {
                let Some((call, op)) = &mut self.running[c] else {
                    return;
                };
                let call = *call;
                let out = op.handle(from, reply);
                let outcome = op.outcome();
                // An operation that is done may still send a store.
                self.send(EpochTo::Client(c), out);
                if let Some(outcome) = outcome {
                    self.calls[call].ret = Some((now, outcome));
                    match outcome {
                        EpochOutcome::Read(e)
                        | EpochOutcome::Incremented(e)
                        | EpochOutcome::Swapped(e)
                        | EpochOutcome::Mismatch(e) => self.seen[c] = self.seen[c].max(e),
                        EpochOutcome::Conflict => {}
                    }
                    self.running[c] = None;
                    if std::mem::take(&mut self.swaps_next[c]) {
                        self.step(now, &EpochStep::Start { c, kind: 2 });
                    }
                }
            }
            (EpochTo::Recovery(r), EpochMsg::Reply(from, reply)) => {
                let Some(rec) = &mut self.recoveries[r] else {
                    return;
                };
                rec.handle(from, reply);
                if let Some(found) = rec.done().cloned() {
                    if found.epoch < self.floors[r] {
                        self.recovered_short = true;
                    }
                    self.replicas[r].recover(&found);
                    self.recoveries[r] = None;
                }
            }
            _ => {}
        }
    }
}

fn run_epochs(steps: &[EpochStep]) -> EpochRun {
    let mut run = EpochRun::new();
    for (now, step) in steps.iter().enumerate() {
        run.step(now, step);
    }
    // Heal, and let operations finish, so that runs complete calls.
    run.side = 0;
    let mut now = steps.len();
    for _ in 0..16 {
        run.step(now, &EpochStep::Resend);
        drain(&mut run, &mut now);
    }
    assert!(!run.split, "a ballot was accepted with two epochs");
    run
}

/// Delivers the messages in flight, newest first, up to a budget.
fn drain(run: &mut EpochRun, now: &mut usize) {
    let budget = *now + 400;
    while let Some((to, msg)) = run.net.pop() {
        *now += 1;
        run.deliver(*now, to, msg);
        if *now > budget {
            break;
        }
    }
}

/// The epoch an increment or a swap made, for completed ones.
fn made(c: &EpochCall) -> Option<(usize, Epoch)> {
    match c.ret {
        Some((t, EpochOutcome::Incremented(e) | EpochOutcome::Swapped(e))) => Some((t, e)),
        _ => None,
    }
}

/// The epoch a read or a mismatch found, for completed ones.
fn found(c: &EpochCall) -> Option<(usize, Epoch)> {
    match c.ret {
        Some((t, EpochOutcome::Read(e) | EpochOutcome::Mismatch(e))) => Some((t, e)),
        _ => None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// R10 law 1: a replica's epoch never decreases, whatever requests it
    /// handles, and across restarts with its stored state.
    #[test]
    fn epoch_replicas_are_monotone(steps in epoch_steps()) {
        prop_assert!(run_epochs(&steps).monotone);
    }

    /// R10 law 2: no ballot is accepted with two epochs. Every run checks
    /// it, also those of the other laws.
    #[test]
    fn epoch_ballots_are_unique(steps in epoch_steps()) {
        run_epochs(&steps);
    }

    /// R10 law 2: no two completed increments (or swaps) return the same
    /// epoch, and each names its maker and the maker's incarnation.
    #[test]
    fn epoch_increments_are_unique(steps in epoch_steps()) {
        let run = run_epochs(&steps);
        let mut made_epochs = BTreeSet::new();
        for c in &run.calls {
            if let Some((_, e)) = made(c) {
                prop_assert!(made_epochs.insert(e), "{e:?} made twice");
                prop_assert_eq!(e.maker, CLIENT_IDS[c.client]);
                prop_assert_eq!(e.incarnation, 1);
            }
        }
    }

    /// R10 law 3: an increment that completes before another starts returns
    /// a smaller epoch with a smaller number.
    #[test]
    fn epoch_increments_are_ordered_in_real_time(steps in epoch_steps()) {
        let run = run_epochs(&steps);
        for a in &run.calls {
            for b in &run.calls {
                if let (Some((ta, ea)), Some(_)) = (made(a), made(b))
                    && ta < b.call
                {
                    let (_, eb) = made(b).unwrap();
                    prop_assert!(ea.number < eb.number, "{ea:?} then {eb:?}");
                }
            }
        }
    }

    /// R10 law 4: a read that starts after an increment completed returns
    /// that epoch or a larger one; reads never go back in real time; and a
    /// compare-and-set swaps only from the epoch the counter held.
    #[test]
    fn epoch_reads_see_completed_increments(steps in epoch_steps()) {
        let run = run_epochs(&steps);
        for r in &run.calls {
            let Some((tr, er)) = found(r) else { continue };
            for w in &run.calls {
                if let Some((tw, ew)) = made(w).or(found(w))
                    && tw < r.call
                {
                    prop_assert!(er >= ew, "read {er:?} after {ew:?}");
                }
                if let Some((_, ew)) = made(w)
                    && tr < w.call
                {
                    prop_assert!(er < ew, "read {er:?} before {ew:?} was made");
                }
            }
            if r.kind == 2 {
                prop_assert_ne!(er, r.expected, "a mismatch found what it expected");
            }
        }
        for s in &run.calls {
            let Some((_, es)) = made(s).filter(|_| s.kind == 2) else { continue };
            // Nothing completed between the expected epoch and the swap's.
            for o in &run.calls {
                if let Some((_, eo)) = made(o).or(found(o)) {
                    prop_assert!(!(s.expected < eo && eo < es), "{eo:?} inside a swap from {:?} to {es:?}", s.expected);
                }
            }
        }
    }

    /// R10 law 5: a side of a partition without a quorum of the replicas
    /// completes nothing, however long it runs.
    #[test]
    fn epoch_needs_a_quorum(steps in epoch_steps(), lone in 0usize..3, kinds in prop::collection::vec(0u8..3, 3)) {
        let mut run = run_epochs(&steps);
        // Replica `lone` and every client on one side; the rest away.
        run.side = (1 << lone) | (0b111 << 3);
        run.net.clear();
        let start = run.calls.len();
        let mut now = 100_000;
        for (c, &kind) in kinds.iter().enumerate() {
            run.step(now, &EpochStep::Start { c, kind });
        }
        for _ in 0..4 {
            now += 1;
            run.step(now, &EpochStep::Resend);
            drain(&mut run, &mut now);
        }
        for c in &run.calls[start..] {
            prop_assert!(c.ret.is_none(), "{c:?} completed on a minority");
        }
    }

    /// R10 law 6: a replica that lost its state answers only `recovering`
    /// until it has read a quorum of the others, and then holds every epoch
    /// completed before its recovery started.
    #[test]
    fn epoch_recovery_reads_a_quorum_first(steps in epoch_steps()) {
        let run = run_epochs(&steps);
        prop_assert!(!run.answered_while_recovering);
        prop_assert!(!run.recovered_short);
    }

    /// R10 law 7: once healed, every operation completes, whatever rounds
    /// and claims the faults left behind. (Replicas that lost their state
    /// together may never recover: then nothing has to complete.) The law
    /// under endless contention is checked in `epoch_contention.rs`.
    #[test]
    fn epoch_operations_complete(steps in epoch_steps()) {
        let run = run_epochs(&steps);
        if run.recoveries.iter().all(Option::is_none) {
            prop_assert!(run.running.iter().all(Option::is_none), "{:?}", run.calls);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// R10 law 7, with a worker that breaks the rules: a claim that no
    /// operation can have made holds nobody up. Honest claims pass the same
    /// check: every run asserts it of every prepare it sends.
    #[test]
    fn epoch_false_claims_hold_nobody_up(steps in epoch_steps(), since in any::<u64>(), bids in any::<u64>()) {
        // Replicas that lose their state together may never answer again.
        let keeps = |s: &EpochStep| !matches!(s, EpochStep::Lose { .. });
        let mut run = run_epochs(&steps.into_iter().filter(keeps).collect::<Vec<_>>());
        let promised = run.replicas.iter().map(|r| r.durable().promised).max();
        let number = promised.unwrap().number + 1;
        let since = since % (number + 1);
        let claim = Claim {
            ballot: Epoch { number, maker: 99, incarnation: 1, op: 1 },
            since,
            bids: bids.max((number - since).isqrt() + 1),
        };
        prop_assert!(!claim.is_possible());
        let Claim { ballot, bids, .. } = claim;
        let id = RequestId::default();
        for r in &mut run.replicas {
            r.handle(99, EpochRequest::Prepare { id, ballot, since, bids });
        }
        let (start, mut now) = (run.calls.len(), 100_000);
        for c in 0..CLIENTS {
            run.step(now, &EpochStep::Start { c, kind: 1 });
        }
        for _ in 0..16 {
            run.step(now, &EpochStep::Resend);
            drain(&mut run, &mut now);
        }
        prop_assert_eq!(run.calls.len() - start, CLIENTS);
        prop_assert!(run.running.iter().all(Option::is_none), "{:?}", run.calls);
    }
}

/// The epoch counter's runs must exercise what the laws are about: losses
/// of state, recoveries, swaps and mismatches.
#[test]
fn epoch_runs_cover_recovery_and_compare_and_set() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let (mut recovered, mut swapped, mut mismatched, mut incremented) = (0, 0, 0, 0);
    for _ in 0..200 {
        let steps = epoch_steps().new_tree(&mut runner).unwrap().current();
        let run = run_epochs(&steps);
        recovered += steps
            .iter()
            .filter(|s| matches!(s, EpochStep::Lose { .. }))
            .count()
            * usize::from(run.recoveries.iter().all(Option::is_none));
        for c in &run.calls {
            match c.ret {
                Some((_, EpochOutcome::Swapped(_))) => swapped += 1,
                Some((_, EpochOutcome::Mismatch(_))) => mismatched += 1,
                Some((_, EpochOutcome::Incremented(_))) => incremented += 1,
                _ => {}
            }
        }
    }
    assert!(recovered > 20, "{recovered} recoveries");
    assert!(
        swapped > 20 && mismatched > 5 && incremented > 20,
        "{swapped} {mismatched} {incremented}"
    );
}

/// A replica's stored state round-trips: a restart with it answers as
/// before.
#[test]
fn an_epoch_replica_restarts_from_its_durable_state() {
    let mut r = EpochReplica::new(1);
    let e = Epoch {
        number: 3,
        maker: 7,
        incarnation: 2,
        op: 4,
    };
    let id = RequestId::default();
    r.handle(
        9,
        EpochRequest::Store {
            id,
            epoch: e,
            ballot: e,
        },
    );
    r.handle(
        2,
        EpochRequest::Recover {
            id: RequestId {
                incarnation: 5,
                ..id
            },
        },
    );
    let back = EpochReplica::from_durable(r.durable().clone(), 2);
    assert_eq!(back.durable(), r.durable());
    assert_eq!(back.durable().recovered, vec![(2, 5)]);
}
