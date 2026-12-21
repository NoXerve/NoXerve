//! Sweeps over runs in which sets grow.

use super::growing::*;
use super::*;

/// Runs a growing group for each seed of `NOXERVE_SIM_SEEDS` (default 300):
/// `first` workers use the key, then workers join up to `total`; every
/// history must be linearizable and every operation complete.
/// What a sweep of growth runs saw.
struct Swept {
    runs: usize,
    /// Growths completed.
    grown: usize,
    /// Runs in which a replica reached the declared replica count.
    full: usize,
    /// Joiners that a growth added before they caught up.
    awaited: usize,
    /// States lost, and growths given up for now.
    lost: usize,
    given_up: usize,
    /// Runs whose key stopped before anything was written to it.
    stopped: usize,
}

/// Runs `sim` until `until`, and checks what a recovery relies on at every
/// step: a replica holds a value or a seal of a first set only if a quorum
/// of the set was pinned to it. That covers a value of a write, of a read
/// or a compare-and-set that stores what it found, one taken in a growth or
/// in a recovery, and one that a replica had before it lost its state.
fn run_checked(sim: &mut GrowSim, until: u64) {
    let mut pinned: BTreeMap<Vec<u64>, BTreeSet<u64>> = BTreeMap::new();
    while sim.now < until && sim.step() {
        for (id, s) in (1..).zip(&sim.servers) {
            let d = s.replica.durable();
            if d.set.is_empty() || !d.from.is_empty() || s.replica.is_recovering() {
                continue;
            }
            if !pinned.contains_key(&d.set) {
                pinned.insert(d.set.clone(), BTreeSet::new());
            }
            let on = pinned.get_mut(&d.set).expect("just inserted");
            if d.set.contains(&id) {
                on.insert(id);
            }
            let holds = d.tag != Tag::default() || d.sealed.is_some();
            assert!(
                !holds || on.len() > d.set.len() / 2,
                "server {id} holds a value of {:?}, which only {on:?} pinned",
                d.set
            );
        }
    }
}

/// Whether the key of `sim` stopped before its first value was stored: some
/// operations never end, and no write, swap or value was ever told to a
/// client. A replica that lost its state cannot tell a first set that no
/// value was stored on from one that too few replicas took, until the
/// agreed stem set (protocol.md, section 13, item 26).
fn stopped_unwritten(sim: &GrowSim) -> bool {
    let told = |h: &HistOp| {
        h.response.is_some()
            && match h.action {
                Action::Write(_) => true,
                Action::Read(value) => value.is_some(),
                Action::Cas { found, .. } => !matches!(found, Some(None)),
            }
    };
    let unwritten = |s: &Server| s.replica.durable().tag == Tag::default();
    !sim.all_done() && sim.servers.iter().all(unwritten) && !sim.history.iter().any(told)
}

fn grow_sweep(first: usize, total: usize, replicas: usize, crash_one: bool) -> Swept {
    grow_sweep_with(first, total, replicas, crash_one, 0)
}

fn grow_sweep_with(
    first: usize,
    total: usize,
    replicas: usize,
    crash_one: bool,
    losses: usize,
) -> Swept {
    let seeds = std::env::var("NOXERVE_SIM_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    let start: u64 = std::env::var("NOXERVE_SIM_FIRST")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut swept = Swept {
        runs: usize::try_from(seeds).expect("seeds"),
        grown: 0,
        full: 0,
        awaited: 0,
        lost: 0,
        given_up: 0,
        stopped: 0,
    };
    for seed in start..start + seeds {
        let mut sim = GrowSim::new(seed, first, total, replicas, 3);
        if crash_one {
            // One worker that joined crashes, once every worker joined: the
            // grown set keeps a majority.
            let id = (first + 1 + sim.rng.below((total - first) as u64) as usize) as u64;
            let at = 2_000 + 500 * total as u64 + sim.rng.below(2_000);
            sim.at(at, GrowEvent::Crash(id));
        }
        if losses > 0 {
            sim.losses = losses;
            let at = sim.rng.below(1_500);
            sim.at(at, GrowEvent::Lose);
        }
        run_checked(&mut sim, 2_000_000);
        // Only for losses, and only until the agreed stem set.
        let stops = losses > 0 && stopped_unwritten(&sim);
        swept.stopped += usize::from(stops);
        assert!(
            sim.all_done() || stops,
            "seed {seed}: an operation did not complete\n{}",
            sim.dump()
        );
        assert!(
            linearizable(&sim.history),
            "seed {seed}: not linearizable:\n{}",
            sim.history
                .iter()
                .map(|h| format!("{:?}..{:?} {:?}", h.invoke, h.response, h.action))
                .collect::<Vec<_>>()
                .join("\n")
        );
        swept.grown += sim.grown;
        swept.full += usize::from(sim.widest == replicas.min(total));
        swept.awaited += sim.awaited;
        swept.lost += sim.lost;
        swept.given_up += sim.given_up;
    }
    eprintln!(
        "{first} to {total}: {} growths, {} of {} runs reached the replica count, \
         {} joiners awaited an install, {} states were lost, {} growths given up, \
         {} keys stopped unwritten",
        swept.grown,
        swept.full,
        swept.runs,
        swept.awaited,
        swept.lost,
        swept.given_up,
        swept.stopped
    );
    swept
}

#[test]
fn a_key_used_alone_grows_to_three_and_stays_linearizable() {
    let swept = grow_sweep(1, 3, 3, false);
    assert_eq!(swept.full, swept.runs);
    assert!(swept.awaited > 0);
}

#[test]
fn a_key_used_by_two_grows_to_five_and_stays_linearizable() {
    let swept = grow_sweep(2, 5, 5, false);
    assert_eq!(swept.full, swept.runs);
    assert!(swept.awaited > 0);
}

#[test]
fn a_grown_set_survives_a_crashed_joiner() {
    grow_sweep(1, 3, 3, true);
    grow_sweep(2, 5, 5, true);
}

/// Workers lose their state one after another while the group grows, each
/// as soon as every set in use can spare it. A key may stop only before its
/// first value is stored, and then in few of the runs, though every loss
/// here comes within seconds of its first use. The agreed stem set ends
/// that: then no key may stop.
#[test]
fn a_growing_set_survives_states_lost_one_after_another() {
    for (first, total) in [(1, 3), (2, 5), (3, 5)] {
        let swept = grow_sweep_with(first, total, total, false, 12);
        assert!(swept.lost > 4 * swept.runs, "{}", swept.lost);
        assert!(swept.stopped * 20 < swept.runs, "{}", swept.stopped);
        assert!(swept.grown > 0);
    }
}

/// What a sweep of runs with slow stores saw.
#[derive(Debug, Default)]
struct Slow {
    /// Runs with an operation that never completed.
    stuck: usize,
    /// Runs in which a client was killed during a growth.
    killed: usize,
    /// The longest growth, in ms, and the most ballots one took.
    longest: u64,
    ballots: usize,
}

/// A group whose replicas take 100 to 500 ms to store a change, in the
/// runtime library's times: a link delivers within 5 ms, and a client ticks
/// every 300 ms.
fn slow_stores(first: usize, total: usize, clients: usize, set: impl Fn(&mut GrowSim)) -> Slow {
    let mut seen = Slow::default();
    for seed in 0..200 {
        let mut sim = GrowSim::new(seed, first, total, total, clients);
        sim.loss = 0;
        sim.max_delay = 5;
        sim.resend_after = 300;
        sim.store = (100, 400);
        set(&mut sim);
        sim.run(300_000);
        assert!(linearizable(&sim.history), "seed {seed}");
        if !sim.survivors_done() {
            if seen.stuck == 0 {
                eprintln!("seed {seed} is stuck:\n{}", sim.dump());
            }
            seen.stuck += 1;
        }
        seen.killed += usize::from(sim.killed.is_some());
        seen.longest = seen.longest.max(sim.longest);
        seen.ballots = seen.ballots.max(sim.ballots);
    }
    eprintln!("{first} to {total}, {clients} clients: {seen:?}");
    seen
}

/// Growths that several clients run at once end, also when every store is
/// slow, and when the client that runs one of them is gone for good at any
/// step of it.
#[test]
fn growths_at_once_end_with_slow_stores() {
    for (first, total) in [(1, 3), (2, 3), (3, 5)] {
        for clients in [2, 3] {
            let seen = slow_stores(first, total, clients, |_| {});
            assert_eq!(seen.stuck, 0);
            // The deadline of an operation in the runtime library.
            assert!(seen.longest < 5_000, "{seen:?}");
            let seen = slow_stores(first, total, clients, |s| s.kill = true);
            assert_eq!(seen.stuck, 0);
            assert!(seen.killed > 50, "{seen:?}");
        }
    }
}

/// Without the catch-up, a joiner accepts the set placement gives over the
/// grown group, and a quorum of joiners answers without the replica that
/// holds the key: the checker must find reads that miss completed writes.
#[test]
fn joiners_that_skip_the_catch_up_break_linearizability() {
    let broken = (0..200).any(|seed| {
        let mut sim = GrowSim::new(seed, 1, 3, 3, 3);
        sim.skip_catch_up = true;
        sim.run(2_000_000);
        !linearizable(&sim.history)
    });
    assert!(
        broken,
        "the simulation does not find the bug it guards against"
    );
}
