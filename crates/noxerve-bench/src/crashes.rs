//! How long a group takes to drop members that crash at the same moment,
//! as `noxerve-sim --only crashes` simulates it with membership alone, and
//! what that promises.

use serde_json::Value;

use crate::counts::{BySeed, Counts, Declared, SEEDS, median, spread};
use crate::growth::{Bound, Growth};

/// The scenario, as its report names it.
const SCENARIO: &str = "crashes at once";

/// The metric of these counts.
const METRIC: &str = "rounds";

/// What has to change before the news of many crashes spreads like that of
/// one.
const ROOM: &str = "a message has room for 16 updates, so the news of many crashes waits in line";

/// Each cost, the members that crash in a group of n, and whether the
/// promise is known to be broken.
type Crash = (&'static str, fn(u64) -> u64, Option<&'static str>);
const CRASHES: &[Crash] = &[
    ("one worker crashes, all others drop it", |_| 1, None),
    (
        "a tenth of the group crashes, all others drop it",
        |n| n / 10,
        Some(ROOM),
    ),
    (
        "almost half of the group crashes, all others drop it",
        |n| (n - 1) / 2,
        Some(ROOM),
    ),
];

/// The costs and promises in a report of `noxerve-sim`.
pub fn read(text: &str) -> Result<Counts, String> {
    let report: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let checks = report["checks"]
        .as_array()
        .ok_or("a report without checks")?;
    let mut counts = Counts::default();
    for check in checks.iter().filter(|c| c["scenario"] == SCENARIO) {
        let Some((n, crashed)) = check["metric"].as_str().and_then(calm_median) else {
            continue;
        };
        let rounds = check["value"].as_f64().ok_or("a check without a value")?;
        for (cost, of, _) in CRASHES {
            // In the smallest groups a tenth is nobody.
            if of(n) == crashed && (crashed > 1 || of(1_000) == 1) {
                let sizes = counts.costs.entry(cost.to_string()).or_default();
                sizes.entry(n).or_default().insert(METRIC.into(), rounds);
            }
        }
    }
    if counts.costs.is_empty() {
        return Err(format!("a report without the scenario {SCENARIO:?}"));
    }
    let promises = CRASHES.iter().map(|&(cost, _, known)| Declared {
        cost: cost.into(),
        metric: METRIC.into(),
        bound: Bound::Grows(Growth::Log),
        why: "a probe, the wait for others' progress, then gossip".into(),
        known: known.map(str::to_string),
        item: None,
    });
    counts.declared = promises.collect();
    Ok(counts)
}

/// Whether `noxerve-sim` counts `cost`, not the runs of `count_costs`.
pub fn counts(cost: &str) -> bool {
    CRASHES.iter().any(|(name, ..)| *name == cost)
}

/// The medians of reports of several seeds, and the value of each seed,
/// so that no one seed's draws decide whether a promise holds. Each size
/// names how many seeds its medians are of, as the counts of the runs do.
pub fn of_reports(texts: &[String]) -> Result<(Counts, BySeed), String> {
    let mut found = BySeed::new();
    let mut counts = Counts::default();
    for text in texts {
        let report: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let seed = report["seed"].as_u64().ok_or("a report without a seed")?;
        let one = read(text)?;
        for (cost, sizes) in one.costs {
            for (n, metrics) in sizes {
                for (metric, value) in metrics {
                    let values = found.entry((cost.clone(), metric, n)).or_default();
                    values.push((seed, value));
                }
            }
        }
        counts.declared = one.declared;
    }
    for ((cost, metric, n), values) in &mut found {
        values.sort_by_key(|&(seed, _)| seed);
        let all: Vec<f64> = values.iter().map(|&(_, v)| v).collect();
        let sizes = counts.costs.entry(cost.clone()).or_default();
        let metrics = sizes.entry(*n).or_default();
        spread(metrics, metric, *n, &all);
        metrics.insert(metric.clone(), median(all));
        metrics.insert(SEEDS.into(), values.len() as f64);
    }
    Ok((counts, found))
}

/// The members and the crashed in the name of a median without stress, such
/// as `30 members, 3 crash, calm: dropped by all, median`.
fn calm_median(metric: &str) -> Option<(u64, u64)> {
    let counts = metric.strip_suffix(" crash, calm: dropped by all, median")?;
    let (n, crashed) = counts.split_once(" members, ")?;
    Some((n.parse().ok()?, crashed.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_medians_of_the_calm_runs() {
        let check = |metric: &str, value: u32| {
            format!("{{\"scenario\":\"{SCENARIO}\",\"metric\":\"{metric}\",\"value\":{value}}}")
        };
        let checks = [
            check("3 members, 1 crash, calm: dropped by all, median", 9),
            check("30 members, 1 crash, calm: dropped by all, median", 11),
            check("30 members, 3 crash, calm: dropped by all, median", 12),
            check("30 members, 3 crash, calm: dropped by all, slowest", 17),
            check("30 members, 3 crash, 5% loss: dropped by all, median", 50),
        ];
        let counts = read(&format!("{{\"checks\":[{}]}}", checks.join(","))).unwrap();
        let of = |cost: &Crash| counts.series(cost.0, METRIC);
        assert_eq!(of(&CRASHES[0]), [(3, 9.0), (30, 11.0)].into());
        assert_eq!(of(&CRASHES[1]), [(30, 12.0)].into());
        assert_eq!(of(&CRASHES[2]), [].into());
        assert!(read("{\"checks\":[]}").is_err());
    }

    #[test]
    fn takes_the_median_of_the_seeds() {
        let report = |seed: u64, value: u32| {
            let metric = "300 members, 1 crash, calm: dropped by all, median";
            format!(
                "{{\"seed\":{seed},\"checks\":[{{\"scenario\":\"{SCENARIO}\",\"metric\":\"{metric}\",\"value\":{value}}}]}}"
            )
        };
        let reports = [report(2, 20), report(1, 16), report(3, 17)];
        let (counts, seeds) = of_reports(&reports).unwrap();
        assert_eq!(counts.series(CRASHES[0].0, METRIC), [(300, 17.0)].into());
        assert_eq!(counts.series(CRASHES[0].0, SEEDS), [(300, 3.0)].into());
        let key = (CRASHES[0].0.to_string(), METRIC.to_string(), 300);
        assert_eq!(seeds[&key], [(1, 16.0), (2, 20.0), (3, 17.0)]);
        assert_eq!(counts.declared.len(), CRASHES.len());
        // Up to 300 workers a median keeps no least and most seed.
        assert!(counts.series(CRASHES[0].0, "least seed/rounds").is_empty());
    }

    #[test]
    fn keeps_the_least_and_the_most_seed_above_300_workers() {
        let report = |seed: u64, value: u32| {
            let metric = "1000 members, 1 crash, calm: dropped by all, median";
            format!(
                "{{\"seed\":{seed},\"checks\":[{{\"scenario\":\"{SCENARIO}\",\"metric\":\"{metric}\",\"value\":{value}}}]}}"
            )
        };
        let reports = [report(1, 19), report(2, 17), report(3, 22)];
        let (counts, _) = of_reports(&reports).unwrap();
        let of = |metric: &str| counts.series(CRASHES[0].0, metric);
        assert_eq!(of(METRIC), [(1_000, 19.0)].into());
        assert_eq!(of("least seed/rounds"), [(1_000, 17.0)].into());
        assert_eq!(of("most seed/rounds"), [(1_000, 22.0)].into());
        assert_eq!(of(SEEDS), [(1_000, 3.0)].into());
    }
}
