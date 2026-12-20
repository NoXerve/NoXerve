//! Laws over cuts of a group of 3 to 7 members: what each side may decide
//! about the other while members leave or crash on either side.

use noxerve_membership::sim::{NetConfig, Sim};
use noxerve_membership::{Config, Event};
use noxerve_placement::WorkerId;

/// A converged group of `n` members, 60 rounds after it started.
fn group(seed: u64, n: u64) -> Sim {
    let mut sim = Sim::new(seed, NetConfig::default());
    for id in 0..n {
        sim.add(id, Config::default());
    }
    sim.start(0, vec![]);
    for id in 1..n {
        sim.start(id, vec![Sim::addr(0)]);
    }
    sim.run_for(sim.round() * 60);
    assert!(sim.converged(), "{n} members, seed {seed}");
    sim
}

/// How a member goes.
#[derive(Clone, Copy, Debug)]
enum Goes {
    Leaves,
    Crashes,
}

fn go(sim: &mut Sim, id: WorkerId, how: Goes) {
    match how {
        Goes::Leaves => sim.leave(id),
        Goes::Crashes => sim.crash(id),
    }
}

/// The members of `by` that declared a member of `of` dead, from record
/// `from` on.
fn convictions(
    sim: &Sim,
    from: usize,
    by: &[WorkerId],
    of: &[WorkerId],
) -> Vec<(WorkerId, WorkerId)> {
    let found = |r: &&noxerve_membership::sim::Record| match r.event {
        Event::Died(id) => by.contains(&r.observer) && of.contains(&id),
        _ => false,
    };
    sim.records()[from..]
        .iter()
        .filter(found)
        .map(|r| match r.event {
            Event::Died(id) => (r.observer, id),
            _ => unreachable!(),
        })
        .collect()
}

/// Never do both sides of a cut of 3 to 7 members each declare a member of
/// the other dead, whatever leaves or crashes on either side, and when. A
/// verdict needs a majority of the view of now, and a view shrinks only by
/// verdicts of such a majority or by departures that were announced, so at
/// most one side ever gives the first verdict. From 8 members on, a verdict
/// needs four members, not a majority: two halves both convict.
#[test]
fn two_sides_of_a_cut_never_both_convict() {
    let mut wrong = Vec::new();
    let mut runs = 0;
    for n in 3u64..=7 {
        for m in 1..=n / 2 {
            let a: Vec<WorkerId> = (0..m).collect();
            let b: Vec<WorkerId> = (m..n).collect();
            // Nothing, or the last of a side goes, early or late.
            let events: [Option<(bool, Goes)>; 5] = [
                None,
                Some((true, Goes::Leaves)),
                Some((true, Goes::Crashes)),
                Some((false, Goes::Leaves)),
                Some((false, Goes::Crashes)),
            ];
            for event in events {
                for after in [2u32, 10] {
                    let seed = n * 100 + m * 10 + u64::from(after);
                    runs += 1;
                    let mut sim = group(seed, n);
                    sim.partition(&[&a]);
                    let start = sim.records().len();
                    sim.run_for(sim.round() * after);
                    if let Some((in_a, how)) = event {
                        let side = if in_a { &a } else { &b };
                        if side.len() > 1 {
                            go(&mut sim, side[side.len() - 1], how);
                        }
                    }
                    sim.run_for(sim.round() * 150);
                    let ab = convictions(&sim, start, &a, &b);
                    let ba = convictions(&sim, start, &b, &a);
                    if !ab.is_empty() && !ba.is_empty() {
                        wrong.push(format!(
                            "{n} members, cut {m}, {event:?} after {after}: {ab:?} and {ba:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(runs > 100);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
