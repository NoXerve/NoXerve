//! The instruction counts of the workloads that run at several sizes, and
//! what they promise: the declared growth of each stands here, next to the
//! workloads, and `baseline.json` has the counts as `workload.n_<size>`.

use crate::compare::Counts as Instructions;
use crate::counts::{Counts, Declared};
use crate::growth::{Bound, Growth};

/// The metric of these counts.
pub const METRIC: &str = "instructions";

/// The workloads that run at several sizes: the benchmark's function, what
/// it counts, its growth, and why.
const GROWTHS: &[(&str, &str, Growth, &str)] = &[
    (
        "any_call",
        "choosing a worker for a call without a key",
        Growth::Constant,
        "two workers are drawn and compared, whatever the size",
    ),
    (
        "keyed_call",
        "choosing a worker for a call by key, its ranking not kept",
        Growth::Linear,
        "one hash for each member",
    ),
    (
        "place_3",
        "`place` of 3 replicas",
        Growth::Linear,
        "one hash for each member",
    ),
];

/// Adds these workloads to `counts`.
pub fn add(counts: &mut Counts, counted: &Instructions) {
    let mut promises = Vec::new();
    for &(function, cost, growth, why) in GROWTHS {
        for (name, &count) in counted {
            let size = name
                .strip_prefix(function)
                .and_then(|n| n.strip_prefix(".n_"));
            if let Some(n) = size.and_then(|n| n.parse().ok()) {
                let sizes = counts.costs.entry(cost.into()).or_default();
                let metrics = sizes.entry(n).or_default();
                metrics.insert(METRIC.into(), count as f64);
            }
        }
        promises.push(Declared {
            cost: cost.into(),
            metric: METRIC.into(),
            bound: Bound::Grows(growth),
            why: why.into(),
            known: None,
            item: None,
        });
    }
    promises.append(&mut counts.declared);
    counts.declared = promises;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docs::{Judged, judge};

    /// The committed baseline keeps to every declared growth.
    #[test]
    fn the_baseline_keeps_its_growths() {
        let baseline = crate::compare::read_baseline(include_str!("../baseline.json")).unwrap();
        let mut counts = Counts::default();
        add(&mut counts, &baseline);
        let judged = judge(&counts, crate::drift::tolerance);
        let faults: Vec<String> = judged.iter().filter_map(Judged::fault).collect();
        assert_eq!(faults, Vec::<String>::new());
        assert!(judged.iter().all(|j| j.series.len() > 2));
    }
}
