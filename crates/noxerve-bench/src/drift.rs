//! Whether new counts are still the committed ones, within a tolerance.
//!
//! The document's tables are written from the committed counts, so a count
//! that left its tolerance, in either direction, makes them wrong.

use std::collections::BTreeSet;

use crate::counts::{BySeed, Counts, Declared, Item, SEEDS, of_a_kind, seeds_at, spread_of};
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

/// One frame, how far a count of frames may move from its committed count
/// where its share is less. Frames are whole, so a median of a few seeds
/// moves in steps of a frame or a part of one, and a tenth of a cost near 9
/// frames leaves less room than one step.
pub const FRAME: f64 = 1.0;

/// The tolerance of a declared cost at `n` workers: its share, and one item
/// of what it counts there ([`item`]).
pub fn tolerance(counts: &Counts, declared: &Declared, n: u64) -> Tolerance {
    let share = match declared.metric.as_str() {
        METRIC => INSTRUCTIONS,
        _ => SEEDED,
    };
    Tolerance {
        share,
        least: item(counts, declared, n),
    }
}

/// One item of what a declared cost counts, at `n` workers. Of a count, such
/// as frames, rounds or lists, it is one. Counts are whole, so one draw
/// moves a median by about one, and less than one above the bound is no
/// evidence of a faster growth, while a growth that is faster shows by more
/// once the sizes are ten times apart. Of bytes, it is the bytes of one item
/// of the count that the declaration names, at that size, which is the
/// bytes over that count, so that one list more is the bytes of one list. A
/// count of none measures no bytes, so that its item is none too.
pub fn item(counts: &Counts, declared: &Declared, n: u64) -> f64 {
    let Some(Item { metric, scale }) = &declared.item else {
        return 1.0;
    };
    let metrics = counts.costs.get(&declared.cost).and_then(|s| s.get(&n));
    let at = |m: &str| metrics.and_then(|ms| ms.get(m)).copied().unwrap_or(0.0);
    let items = at(metric) * scale;
    if items == 0.0 {
        return 0.0;
    }
    at(&declared.metric) / items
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
    use crate::docs::{Verdict, judge};
    use crate::growth::{Bound, Growth};

    fn counts(frames: f64, kind: f64) -> Counts {
        let metrics = [
            ("frames", frames),
            ("kinds/a/frames", kind),
            ("undelivered/kinds/a/frames", kind),
        ];
        let metrics: BTreeMap<String, f64> = metrics.map(|(m, v)| (m.into(), v)).into();
        Counts {
            costs: [("a call".into(), [(30, metrics)].into())].into(),
            ..Counts::default()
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

    /// A promise on `metric` of a group forming, of bytes if `item` names
    /// their count.
    fn declared(metric: &str, bound: Bound, item: Option<(&str, f64)>) -> Declared {
        Declared {
            cost: "a group forms".into(),
            metric: metric.into(),
            bound,
            why: String::new(),
            known: None,
            item: item.map(|(metric, scale)| Item {
                metric: metric.into(),
                scale,
            }),
        }
    }

    /// Counts of `a group forms` by size: each a metric and its value.
    fn formed(sizes: &[(u64, &[(&str, f64)])], declared: Vec<Declared>) -> Counts {
        let mut by_size = BTreeMap::new();
        for &(n, metrics) in sizes {
            let metrics = metrics.iter().map(|&(m, v)| (m.to_string(), v));
            by_size.insert(n, metrics.collect::<BTreeMap<String, f64>>());
        }
        Counts {
            costs: BTreeMap::from([("a group forms".to_string(), by_size)]),
            declared,
            ..Counts::default()
        }
    }

    /// Whether each promise of `counts` is broken.
    fn broken(counts: &Counts) -> Vec<bool> {
        let judged = judge(counts, tolerance);
        let broken = judged
            .iter()
            .map(|j| matches!(j.verdict, Verdict::Broken(_)));
        broken.collect()
    }

    #[test]
    fn a_count_may_be_one_item_above_and_its_share() {
        let counts = Counts::default();
        for metric in ["rounds", "rounds/known", "frames", "lists", "rumors"] {
            let declared = declared(metric, Bound::AtMost(1.0), None);
            let tolerance = tolerance(&counts, &declared, 30);
            let near = |is: f64, to: f64| (is - to).abs() < 1e-9;
            assert!(near(tolerance.most(10.0, 1.0), 12.1), "{metric}");
            assert!(near(tolerance.most(10.0, 2.0), 13.2), "{metric}");
        }
        let declared = declared(METRIC, Bound::AtMost(1.0), None);
        assert_eq!(tolerance(&counts, &declared, 30).share, INSTRUCTIONS);
    }

    /// One item of bytes is the bytes of one item of their count at that
    /// size, and none where that count is none, since a count of none
    /// measures no bytes.
    #[test]
    fn one_item_of_bytes_is_the_bytes_of_one_of_their_count() {
        let bytes = declared("list bytes", Bound::AtMost(1.0), Some(("lists", 1.0)));
        let per_pair = Some(("lists per 100 pairs", 0.01));
        let per_pair = declared("list bytes per pair", Bound::AtMost(1.0), per_pair);
        let counts = formed(
            &[
                (30, &[("lists", 0.0), ("list bytes", 0.0)]),
                (300, &[("lists", 2.0), ("list bytes", 243.0)]),
                (
                    1_000,
                    &[("lists per 100 pairs", 50.0), ("list bytes per pair", 17.0)],
                ),
            ],
            vec![],
        );
        assert_eq!(item(&counts, &bytes, 30), 0.0);
        assert_eq!(item(&counts, &bytes, 300), 121.5);
        assert_eq!(item(&counts, &bytes, 3), 0.0, "nothing counted");
        assert_eq!(item(&counts, &per_pair, 1_000), 34.0);
    }

    /// A count of none at 30 workers is one of less than one item, so that
    /// a few at 300 keep a growth, of a count as of its bytes; a cost that
    /// grows faster than declared from a count above none still breaks it.
    #[test]
    fn a_few_items_after_none_keep_a_growth_and_a_square_does_not() {
        let leaves = Bound::Grows(Growth::named("log (n ÷ 16)").unwrap());
        let verdicts = |sizes: &[(u64, &[(&str, f64)])]| {
            let promises = vec![
                declared("lists", leaves, None),
                declared("list bytes", leaves, Some(("lists", 1.0))),
            ];
            broken(&formed(sizes, promises))
        };
        let few = verdicts(&[
            (3, &[("lists", 0.0), ("list bytes", 0.0)]),
            (30, &[("lists", 0.0), ("list bytes", 0.0)]),
            (300, &[("lists", 2.0), ("list bytes", 243.0)]),
        ]);
        assert_eq!(few, [false, false]);
        let square = verdicts(&[
            (30, &[("lists", 2.0), ("list bytes", 243.0)]),
            (300, &[("lists", 200.0), ("list bytes", 24_300.0)]),
        ]);
        assert_eq!(square, [true, true]);
    }

    #[test]
    fn frames_move_by_a_frame_or_their_share() {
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
