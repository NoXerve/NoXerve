//! Whether new counts are still the committed ones, within a tolerance.
//!
//! The document's tables are written from the committed counts, so a count
//! that left its tolerance, in either direction, makes them wrong.

use crate::counts::{Counts, Declared};
use crate::graph::short;
use crate::instructions::METRIC;

/// How far an instruction count may move: compilers and libraries change it
/// a little.
pub const INSTRUCTIONS: f64 = 0.05;

/// How far a seeded count may move: any change of a program's order of
/// events draws other workers and delays.
pub const SEEDED: f64 = 0.10;

/// Changes below this are none: a tenth of a frame in a round.
const LEAST: f64 = 0.1;

/// The tolerance of a declared cost.
pub fn tolerance(declared: &Declared) -> f64 {
    match declared.metric == METRIC {
        true => INSTRUCTIONS,
        false => SEEDED,
    }
}

/// What `new` counts otherwise than `old`, at the sizes of `new`. The kinds
/// of message are for people, and may move: their sums may not. Nor is it
/// told of a frame that is sent as its operation returns, and falls on the
/// other side of it.
pub fn drift(old: &Counts, new: &Counts) -> Vec<String> {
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
                if (now - then).abs() > LEAST.max(SEEDED * then.abs()) {
                    let (then, now) = (short(then), short(now));
                    found.push(format!(
                        "{cost} at {n} workers: {metric} was {then}, and is {now}"
                    ));
                }
            }
        }
    }
    found
}

fn is_held(metric: &str) -> bool {
    !["kinds/", "before/"].iter().any(|p| metric.starts_with(p))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn counts(frames: f64, kind: f64) -> Counts {
        let metrics = [("frames", frames), ("kinds/a/frames", kind)];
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
                drift(&old, &counts(frames, 50.0)).len(),
                changes,
                "{frames}"
            );
        }
        assert_eq!(drift(&Counts::default(), &old).len(), 1);
        assert_eq!(drift(&counts(0.02, 0.0), &counts(0.05, 0.0)).len(), 0);
    }
}
