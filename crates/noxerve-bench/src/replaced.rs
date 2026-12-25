//! The table of what it costs to replace the worker that has a hold.

use std::fmt::Write as _;

use crate::counts::Counts;
use crate::docs::cells;
use crate::growth::Series;

/// How the names of these costs begin.
pub const REPLACED: &str = "hold, replaced ";

/// Each way to replace a holder is a column, so that a planned handover
/// stands next to a loss.
pub(crate) fn replaced(counts: &Counts) -> String {
    let ways: Vec<&String> = (counts.costs.keys())
        .filter(|cost| cost.starts_with(REPLACED))
        .collect();
    let mut s = String::from("| From the loss until the next worker holds |");
    for way in &ways {
        let _ = write!(s, " {} |", &way[REPLACED.len()..]);
    }
    s.push_str("\n|---|");
    s.push_str(&"---|".repeat(ways.len()));
    s.push('\n');
    let rows = [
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
    for (name, metric) in rows {
        let _ = write!(s, "| {name} |");
        for way in &ways {
            let mut series = counts.series(way, metric);
            if series.is_empty() && metric.starts_with("asked after/") {
                // A planned handover waits for no news.
                let all = metric.replace("asked after/", "asked/");
                series = counts.series(way, &all);
            }
            let _ = write!(s, " {} |", cells(&series));
        }
        s.push('\n');
    }
    s.push_str("| runs where the next one is the next in order, % |");
    for way in &ways {
        let out = counts.series(way, "share/out of order").into_iter();
        let in_order: Series = out.map(|(n, out)| (n, 100.0 * (1.0 - out))).collect();
        let _ = write!(s, " {} |", cells(&in_order));
    }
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
}
