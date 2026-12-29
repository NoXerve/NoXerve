//! Whether new counts are still the committed ones, within a tolerance.
//!
//! The document's tables are written from the committed counts, so a count
//! that left its tolerance, in either direction, makes them wrong.

use std::collections::BTreeSet;

use crate::counts::{BySeed, Counts, Declared, SEEDS, of_a_kind, seeds_at, spread_of};
use crate::graph::short;
use crate::growth::Tolerance;
use crate::instructions::METRIC;

/// How far an instruction count may move: compilers and libraries change it
/// a little.
pub const INSTRUCTIONS: f64 = 0.05;

/// How far a seeded count may move: any change of a program's order of
/// events draws other workers and delays.
pub const SEEDED: f64 = 0.10;

/// Changes below this are none: a tenth of a frame in a round.
const LEAST: f64 = 0.1;

/// What a count of rounds may be above its bound on top of its share: one
/// round. Rounds pass in whole protocol periods (a probe, a verdict, a
/// gossip hop take one each), so one draw moves a median by about a round,
/// and the rule over three sizes multiplies that: an improvement of one
/// round at 300 workers lowers what 1,000 may count by 1 + 0.52 rounds
/// under log n. Less than a round above the bound is no evidence that the
/// rounds grow faster than declared; a growth that is, shows by more than a
/// round once the sizes are ten times apart.
pub const ROUND: f64 = 1.0;

/// One frame, what a count of frames may be above its bound on top of its
/// share, and how far it may move from its committed count where its share
/// is less. Frames are whole, so a median of a few seeds moves in steps of a
/// frame or a part of one, and a tenth of a cost near 9 frames leaves less
/// room than one step. A frame above the bound is no evidence that the
/// frames grow faster than declared; a growth that is, shows by more than a
/// frame once the sizes are ten times apart.
pub const FRAME: f64 = 1.0;

/// The tolerance of a declared cost.
pub fn tolerance(declared: &Declared) -> Tolerance {
    match declared.metric.as_str() {
        METRIC => Tolerance::share(INSTRUCTIONS),
        m if is_rounds(m) => Tolerance {
            share: SEEDED,
            least: ROUND,
        },
        m if is_frames(m) => Tolerance {
            share: SEEDED,
            least: FRAME,
        },
        _ => Tolerance::share(SEEDED),
    }
}

/// Whether a metric counts rounds, such as `rounds`, `rounds/known` or
/// `rounds after whole`.
fn is_rounds(metric: &str) -> bool {
    metric == "rounds" || metric.starts_with("rounds/") || metric.starts_with("rounds ")
}

/// Whether a metric counts frames, such as `frames`, `asked/frames` or
/// `most seed/frames`. A balance of frames is a ratio, not a count.
fn is_frames(metric: &str) -> bool {
    metric.rsplit('/').next() == Some("frames") && !metric.starts_with("balance/")
}

/// What `old` counts at a size of `sizes`, which the runs counted, and `new`
/// does not: a part of the count that did not run, whose committed numbers
/// would otherwise be judged as if they were new.
pub fn missing(old: &Counts, new: &Counts, sizes: &BTreeSet<u64>) -> Vec<String> {
    let mut found = Vec::new();
    for (cost, counted) in &old.costs {
        for n in counted.keys().filter(|n| sizes.contains(n)) {
            if !new.costs.get(cost).is_some_and(|now| now.contains_key(n)) {
                found.push(format!("{cost} at {n} workers: not in these runs"));
            }
        }
    }
    found
}

/// What `new` counts otherwise than `old`, at the sizes of `new`. The kinds
/// of message are for people, and may move, but their sums may not. Nor is
/// it told of a frame that is sent as its operation returns, and falls on
/// the other side of it. The least and the most seed of a median are held
/// like the median, so that the tables that show them stay true.
pub fn drift(old: &Counts, new: &Counts, seeds: &BySeed) -> Vec<String> {
    let mut found = Vec::new();
    for (cost, sizes) in &new.costs {
        for (n, metrics) in sizes {
            let then = old.costs.get(cost).and_then(|sizes| sizes.get(n));
            let Some(then) = then else {
                found.push(format!("{cost} at {n} workers: not counted before"));
                continue;
            };
            for (metric, &now) in metrics.iter().filter(|(m, _)| is_held(m)) {
                let then = then.get(metric).copied().unwrap_or(0.0);
                let least = if is_frames(metric) { FRAME } else { LEAST };
                if (now - then).abs() > least.max(SEEDED * then.abs()) {
                    let (then, now) = (short(then), short(now));
                    let of = seeds_at(seeds, cost, spread_of(metric), *n);
                    let of = of.map_or_else(String::new, |s| format!("; by seed {s}"));
                    found.push(format!(
                        "{cost} at {n} workers: {metric} was {then}, and is {now}{of}"
                    ));
                }
            }
        }
    }
    found
}

/// Each cost at a size that the runs counted over another number of seeds
/// than the committed counts. A median of fewer seeds is not the median
/// that was committed, as when an edit of CI's matrix drops the jobs of
/// some seeds. Counts committed without a number of seeds are not judged.
pub fn seed_counts(old: &Counts, new: &Counts) -> Vec<String> {
    let mut found = Vec::new();
    for (cost, sizes) in &new.costs {
        for (n, metrics) in sizes {
            let then = old.costs.get(cost).and_then(|sizes| sizes.get(n));
            let then = then.and_then(|metrics| metrics.get(SEEDS));
            if let (Some(&then), Some(&now)) = (then, metrics.get(SEEDS))
                && then != now
            {
                let of = |k: f64| format!("{k} seed{}", if k == 1.0 { "" } else { "s" });
                let (now, then) = (of(now), of(then));
                found.push(format!(
                    "{cost} at {n} workers: counted over {now}, and its committed counts are the medians of {then}"
                ));
            }
        }
    }
    found
}

fn is_held(metric: &str) -> bool {
    metric != SEEDS && !of_a_kind(metric) && !metric.starts_with("before/")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn counts(frames: f64, kind: f64) -> Counts {
        let metrics = [
            ("frames", frames),
            ("kinds/a/frames", kind),
            ("undelivered/kinds/a/frames", kind),
        ];
        let metrics: BTreeMap<String, f64> = metrics.map(|(m, v)| (m.into(), v)).into();
        Counts {
            costs: [("a call".into(), [(30, metrics)].into())].into(),
            declared: Vec::new(),
        }
    }

    #[test]
    fn tells_of_changes_beyond_the_tolerance_both_ways() {
        let old = counts(100.0, 1.0);
        for (frames, changes) in [(100.0, 0), (109.0, 0), (91.0, 0), (111.0, 1), (89.0, 1)] {
            assert_eq!(
                drift(&old, &counts(frames, 50.0), &BySeed::new()).len(),
                changes,
                "{frames}"
            );
        }
        assert_eq!(drift(&Counts::default(), &old, &BySeed::new()).len(), 1);
        assert_eq!(
            drift(&counts(0.02, 0.0), &counts(0.05, 0.0), &BySeed::new()).len(),
            0
        );
    }

    #[test]
    fn names_the_seeds_of_a_median_that_moved() {
        let old = counts(100.0, 1.0);
        let one = BySeed::from([(("a call".into(), "frames".into(), 30), vec![(1, 120.0)])]);
        let found = drift(&old, &counts(120.0, 1.0), &one);
        assert_eq!(found, ["a call at 30 workers: frames was 100, and is 120"]);
        let values = vec![(1, 90.0), (2, 120.0), (3, 130.0)];
        let three = BySeed::from([(("a call".into(), "frames".into(), 30), values)]);
        let found = drift(&old, &counts(120.0, 1.0), &three);
        let told = "a call at 30 workers: frames was 100, and is 120; by seed 90, 120, 130 (seeds 1, 2, 3)";
        assert_eq!(found, [told]);
        // Thousands without separators, so that the commas part the seeds.
        let values = vec![(1, 1873.0), (2, 2288.0)];
        let two = BySeed::from([(("a call".into(), "frames".into(), 30), values)]);
        let found = drift(&old, &counts(2000.0, 1.0), &two);
        assert!(
            found[0].ends_with("by seed 1873, 2288 (seeds 1, 2)"),
            "{found:?}"
        );
    }

    #[test]
    fn tells_of_fewer_seeds_than_committed() {
        let with = |seeds: f64| {
            let mut c = counts(100.0, 1.0);
            let metrics = c.costs.get_mut("a call").unwrap().get_mut(&30).unwrap();
            metrics.insert(SEEDS.into(), seeds);
            c
        };
        assert!(seed_counts(&with(5.0), &with(5.0)).is_empty());
        let told = "a call at 30 workers: counted over 1 seed, and its committed counts are the medians of 5 seeds";
        assert_eq!(seed_counts(&with(5.0), &with(1.0)), [told]);
        // The number of seeds is not a count that drifts.
        assert!(drift(&with(5.0), &with(1.0), &BySeed::new()).is_empty());
        // Counts committed before they named their seeds.
        assert!(seed_counts(&counts(100.0, 1.0), &with(1.0)).is_empty());
    }

    #[test]
    fn holds_the_least_and_the_most_seed() {
        let with = |most: f64| {
            let mut c = counts(100.0, 1.0);
            let metrics = c.costs.get_mut("a call").unwrap().get_mut(&30).unwrap();
            metrics.insert("most seed/frames".into(), most);
            c
        };
        assert!(drift(&with(150.0), &with(160.0), &BySeed::new()).is_empty());
        let values = vec![(1, 90.0), (2, 100.0), (3, 200.0)];
        let three = BySeed::from([(("a call".into(), "frames".into(), 30), values)]);
        let told = "a call at 30 workers: most seed/frames was 150, and is 200; by seed 90, 100, 200 (seeds 1, 2, 3)";
        assert_eq!(drift(&with(150.0), &with(200.0), &three), [told]);
    }

    #[test]
    fn tells_of_a_part_that_did_not_run() {
        let old = counts(100.0, 1.0);
        let thirty = BTreeSet::from([30]);
        assert_eq!(missing(&old, &old, &thirty), Vec::<String>::new());
        let found = missing(&old, &Counts::default(), &thirty);
        assert_eq!(found, ["a call at 30 workers: not in these runs"]);
        // A size that the runs did not count, such as 1,000 but nightly.
        assert!(missing(&old, &Counts::default(), &BTreeSet::from([300])).is_empty());
    }

    #[test]
    fn rounds_may_be_a_round_above() {
        let declared = |metric: &str| Declared {
            cost: "a crash".into(),
            metric: metric.into(),
            bound: crate::growth::Bound::AtMost(1.0),
            why: String::new(),
            known: None,
        };
        for metric in ["rounds", "rounds/known", "rounds after whole"] {
            assert_eq!(tolerance(&declared(metric)).most(10.0), 12.0, "{metric}");
        }
        assert_eq!(tolerance(&declared("roundsome")).most(10.0), 11.0);
    }

    #[test]
    fn frames_may_be_a_frame_above() {
        let declared = |metric: &str| Declared {
            cost: "a crash".into(),
            metric: metric.into(),
            bound: crate::growth::Bound::AtMost(1.0),
            why: String::new(),
            known: None,
        };
        for metric in ["frames", "asked/frames", "busiest/frames"] {
            assert_eq!(tolerance(&declared(metric)).most(10.0), 12.0, "{metric}");
        }
        for metric in ["balance/frames", "bytes", "framesome"] {
            assert_eq!(tolerance(&declared(metric)).most(10.0), 11.0, "{metric}");
        }
        // A count of a few frames may move by one; a large one by its share.
        let small = drift(&counts(3.0, 1.0), &counts(4.0, 1.0), &BySeed::new());
        assert!(small.is_empty(), "{small:?}");
        assert_eq!(
            drift(&counts(3.0, 1.0), &counts(4.25, 1.0), &BySeed::new()).len(),
            1
        );
        assert_eq!(
            drift(&counts(100.0, 1.0), &counts(111.0, 1.0), &BySeed::new()).len(),
            1
        );
    }
}
