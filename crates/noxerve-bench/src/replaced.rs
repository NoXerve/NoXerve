//! The table of what it costs to replace the worker that has a hold.

use std::fmt::Write as _;

use crate::counts::{Counts, LEAST, MOST, Metrics};
use crate::docs::cells;
use crate::graph::short;
use crate::growth::Series;

/// How the names of these costs begin.
pub const REPLACED: &str = "hold, replaced ";

/// The size of the table of its own, whose medians are of seeds of one draw
/// each and show their least and most seed.
const LARGEST: u64 = 1_000;

/// Each row of both tables, and its metric.
const ROWS: [(&str, &str); 11] = [
    ("rounds until it is known to be lost", "rounds/known"),
    ("rounds from then until the next one holds", "rounds/held"),
    (
        "frames of the hold until it is known",
        "asked until known/frames",
    ),
    ("frames of the hold after that", "asked after/frames"),
    (
        "bytes of the hold until it is known",
        "asked until known/bytes",
    ),
    ("bytes of the hold after that", "asked after/bytes"),
    ("frames to announce the new holder", "announced/frames"),
    ("bytes to announce the new holder", "announced/bytes"),
    ("syncs of all workers", "syncs"),
    (
        "rounds from the loss until the lost holder stops",
        "rounds/stopped",
    ),
    (
        "rounds in which both believed that they held",
        "rounds/both",
    ),
];

/// The last row of both tables.
const IN_ORDER: &str = "runs where the next one is the next in order, %";

/// The metric that a row shows of a way. A planned handover waits for no
/// news, so all that it asks is after that.
fn shown(metrics: impl Fn(&str) -> bool, metric: &str) -> String {
    match metric.strip_prefix("asked after/") {
        Some(rest) if !metrics(metric) => format!("asked/{rest}"),
        _ => metric.to_string(),
    }
}

/// Each way to replace a holder is a column, so that a planned handover
/// stands next to a loss.
pub(crate) fn replaced(counts: &Counts) -> String {
    let ways: Vec<&String> = (counts.costs.keys())
        .filter(|cost| cost.starts_with(REPLACED))
        .collect();
    let mut s = header("From the loss until the next worker holds", &ways);
    for (name, metric) in ROWS {
        let _ = write!(s, "| {name} |");
        for way in &ways {
            let metric = shown(|m| !counts.series(way, m).is_empty(), metric);
            let _ = write!(s, " {} |", cells(&counts.series(way, &metric)));
        }
        s.push('\n');
    }
    let _ = write!(s, "| {IN_ORDER} |");
    for way in &ways {
        let out = counts.series(way, "share/out of order").into_iter();
        let in_order: Series = out.map(|(n, out)| (n, 100.0 * (1.0 - out))).collect();
        let _ = write!(s, " {} |", cells(&in_order));
    }
    s.push('\n');
    s
}

/// The ways counted at 1,000 workers, each cell the median of the seeds
/// with the least and the most of them, and the rows that any way counts.
pub(crate) fn replaced_at_most(counts: &Counts) -> String {
    let ways: Vec<(&String, &Metrics)> = (counts.costs.iter())
        .filter(|(cost, _)| cost.starts_with(REPLACED))
        .filter_map(|(cost, sizes)| Some((cost, sizes.get(&LARGEST)?)))
        .collect();
    let names: Vec<&String> = ways.iter().map(|&(way, _)| way).collect();
    let mut s = header(
        "At 1,000 workers, the median of the seeds (the least to the most)",
        &names,
    );
    // A value that the last runs did not count is marked stale.
    let mark = |way: &str, cell: String| match cell != "–" && counts.is_stale(way, LARGEST) {
        true => format!("{cell} (stale)"),
        false => cell,
    };
    for (name, metric) in ROWS {
        let row: Vec<String> = (ways.iter())
            .map(|(way, metrics)| {
                mark(
                    way,
                    spread(metrics, &shown(|m| metrics.contains_key(m), metric)),
                )
            })
            .collect();
        if row.iter().any(|c| c != "–") {
            let _ = writeln!(s, "| {name} | {} |", row.join(" | "));
        }
    }
    let _ = write!(s, "| {IN_ORDER} |");
    for (way, metrics) in &ways {
        let cell = (metrics.get("share/out of order"))
            .map_or("–".into(), |out| short(100.0 * (1.0 - out)));
        let cell = mark(way, cell);
        let _ = write!(s, " {cell} |");
    }
    s.push('\n');
    s
}

/// A median with the least and the most of its seeds, if they differ.
fn spread(metrics: &Metrics, metric: &str) -> String {
    let Some(&median) = metrics.get(metric) else {
        return "–".into();
    };
    let of = |end: &str| metrics.get(&format!("{end}{metric}")).copied();
    match (of(LEAST), of(MOST)) {
        (Some(least), Some(most)) if least == most => format!("{} on every seed", short(median)),
        (Some(least), Some(most)) => {
            format!("{} ({} to {})", short(median), short(least), short(most))
        }
        _ => short(median),
    }
}

fn header(first: &str, ways: &[&String]) -> String {
    let mut s = format!("| {first} |");
    for way in ways {
        let _ = write!(s, " {} |", &way[REPLACED.len()..]);
    }
    s.push_str("\n|---|");
    s.push_str(&"---|".repeat(ways.len()));
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn a_run_out_of_order_shows() {
        let metrics = |out: f64| BTreeMap::from([("share/out of order".to_string(), out)]);
        let mut counts = Counts::default();
        let sizes = [(3, metrics(0.0)), (30, metrics(0.2)), (300, metrics(0.0))];
        counts
            .costs
            .insert(format!("{REPLACED}by plan"), sizes.into());
        assert!(replaced(&counts).contains("next in order, % | 100, 80, 100 |"));
    }

    #[test]
    fn shows_the_spread_at_1000_workers() {
        let metrics = |pairs: &[(&str, f64)]| -> Metrics {
            pairs.iter().map(|&(m, v)| (m.to_string(), v)).collect()
        };
        let crash = metrics(&[
            ("rounds/known", 17.01),
            ("least seed/rounds/known", 14.95),
            ("most seed/rounds/known", 26.52),
            ("syncs", 6.0),
            ("least seed/syncs", 6.0),
            ("most seed/syncs", 6.0),
        ]);
        let plan = metrics(&[
            ("asked/frames", 42.0),
            ("least seed/asked/frames", 40.0),
            ("most seed/asked/frames", 71.0),
            ("share/out of order", 0.0),
        ]);
        let mut counts = Counts::default();
        let mut add = |way: &str, n: u64, m: Metrics| {
            let sizes = counts.costs.entry(format!("{REPLACED}{way}")).or_default();
            sizes.insert(n, m);
        };
        add("after a crash", 1_000, crash);
        add("by plan", 1_000, plan);
        add("after a cut", 300, metrics(&[("rounds/known", 9.0)]));
        let table = replaced_at_most(&counts);
        assert!(table.contains("| after a crash | by plan |\n"), "{table}");
        assert!(!table.contains("after a cut"), "{table}");
        let known = "| rounds until it is known to be lost | 17 (14.9 to 26.5) | – |";
        assert!(table.contains(known), "{table}");
        assert!(table.contains("| frames of the hold after that | – | 42 (40 to 71) |"));
        assert!(table.contains("| syncs of all workers | 6 on every seed | – |"));
        assert!(table.contains("next in order, % | – | 100 |"));
        // A row that no way counts at 1,000 workers.
        assert!(!table.contains("lost holder stops"), "{table}");
    }
}
