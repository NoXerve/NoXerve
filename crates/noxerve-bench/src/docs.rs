//! The tables and graphs of docs/benchmarks.md, written from the committed
//! counts.
//!
//! A table stands between two comments of the document, `<!-- counted: name
//! -->` and `<!-- end -->`, and nothing else in the document is touched. So
//! what the document says about a count is what the counts say.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::compare::Counts as Instructions;
use crate::counts::{Counts, Declared};
use crate::graph::{Graph, short};
use crate::growth::{Bound, Excess, Series, Tolerance, excesses, exponent};
use crate::replaced::{REPLACED, replaced, replaced_at_most};

/// The sizes of the tables.
const SIZES: [u64; 3] = [3, 30, 300];

/// The costs of a worker that does nothing.
pub const IDLE: &str = "idle worker, each round";
/// The same while every worker waits for one hold.
pub const CONTESTED: &str = "idle worker, hold contested, each round";
/// A group from the start of its first worker until it is quiet.
pub const FORMS: &str = "a group forms";

/// What became of a promise.
pub enum Verdict {
    /// Too few sizes to judge.
    Unknown,
    /// It holds.
    Holds,
    /// It is broken.
    Broken(Vec<Excess>),
}

/// A promise with what was measured.
pub struct Judged<'a> {
    /// The promise.
    pub declared: &'a Declared,
    /// What was measured, by size, of the sizes that it is judged on.
    pub series: Series,
    /// What was measured at sizes that the last runs did not count, shown
    /// as stale and not judged.
    pub stale: Series,
    /// Whether it holds.
    pub verdict: Verdict,
}

impl Judged<'_> {
    /// What is wrong with it, if anything is: a promise that is broken and
    /// not known to be, or kept though it is listed as broken.
    pub fn fault(&self) -> Option<String> {
        let Declared { cost, metric, .. } = self.declared;
        let promise = self.declared.bound;
        match (&self.verdict, &self.declared.known) {
            (Verdict::Broken(found), None) => {
                let found: Vec<String> = (found.iter())
                    .map(|e| {
                        let (is, most) = (short(e.measured), short(e.allowed));
                        format!("{is} at {} workers, where it allows {most}", e.size)
                    })
                    .collect();
                Some(format!(
                    "{cost}: {metric} breaks its promise ({promise}): {}",
                    found.join("; ")
                ))
            }
            (Verdict::Holds, Some(known)) => Some(format!(
                "{cost}: {metric} keeps its promise ({promise}) now: take it off the known excesses ({known})"
            )),
            _ => None,
        }
    }
}

/// Judges every promise of `counts`, on the sizes that are not stale, each
/// with its tolerance at a size.
pub fn judge(
    counts: &Counts,
    tolerance: impl Fn(&Counts, &Declared, u64) -> Tolerance,
) -> Vec<Judged<'_>> {
    let judged = counts.declared.iter().map(|declared| {
        let series = counts.fresh(&declared.cost, &declared.metric);
        let stale = counts.stale_series(&declared.cost, &declared.metric);
        let at = |n| tolerance(counts, declared, n);
        let verdict = match excesses(&series, declared.bound, at) {
            None => Verdict::Unknown,
            Some(found) if found.is_empty() => Verdict::Holds,
            Some(found) => Verdict::Broken(found),
        };
        Judged {
            declared,
            series,
            stale,
            verdict,
        }
    });
    judged.collect()
}

/// The tables by name, with the instructions of every workload.
pub fn tables(
    counts: &Counts,
    judged: &[Judged<'_>],
    instructions: &Instructions,
) -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        ("operations", operations(counts)),
        ("idle", idle(counts)),
        ("idle-kinds", idle_kinds(counts)),
        ("forms", forms(counts)),
        ("growths", growths(judged)),
        ("limits", limits(judged)),
        ("excesses", known(counts, judged)),
        ("operation-kinds", operation_kinds(counts)),
        ("stayed", stayed(counts)),
        ("replaced", replaced(counts)),
        ("replaced-1000", replaced_at_most(counts)),
        ("instructions", workloads(instructions)),
        ("graphs", gallery(judged)),
    ])
}

/// The graphs by file name: one for each growth that enough sizes show.
pub fn graphs(judged: &[Judged<'_>]) -> BTreeMap<String, String> {
    let drawn = judged.iter().filter_map(|j| {
        let title = title(j.declared);
        let graph = graph(j, &title)?;
        Some((file(j.declared), graph.svg()))
    });
    drawn.collect()
}

fn graph<'a>(judged: &'a Judged<'_>, title: &'a str) -> Option<Graph<'a>> {
    let Bound::Grows(growth) = judged.declared.bound else {
        return None;
    };
    let excesses = match &judged.verdict {
        Verdict::Unknown => return None,
        Verdict::Holds => &[][..],
        Verdict::Broken(found) => found,
    };
    Some(Graph {
        title,
        series: &judged.series,
        stale: &judged.stale,
        growth,
        excesses,
    })
}

fn title(d: &Declared) -> String {
    let metric = match d.metric.split_once('/') {
        Some(("busiest", metric)) => format!("{metric} of the busiest"),
        Some(("balance", metric)) => format!("{metric}, busiest ÷ mean"),
        Some(("asked", metric)) => format!("{metric} but for the announcement"),
        Some(("asked after", metric)) => format!("{metric} once the loss is known"),
        Some(("rounds", "known")) => "rounds until the loss is known".into(),
        Some(("rounds", "both")) => "rounds in which both believed that they held".into(),
        Some(("share", "out of order")) => {
            "share of runs where another than the next in order got it".into()
        }
        _ => d.metric.clone(),
    };
    format!("{}: {metric}", d.cost)
}

/// The name of a promise's graph.
fn file(d: &Declared) -> String {
    let words = title(d);
    let words: Vec<&str> = (words.split(|c: char| !c.is_ascii_alphanumeric()))
        .filter(|w| !w.is_empty())
        .collect();
    words.join("-").to_lowercase() + ".svg"
}

/// The costs at the table's sizes, or a dash where there is none.
pub(crate) fn cells(series: &Series) -> String {
    let cells: Vec<String> = (SIZES.iter())
        .map(|n| series.get(n).map_or("–".into(), |&c| short(c)))
        .collect();
    match cells.windows(2).all(|c| c[0] == c[1]) {
        true => cells[0].clone(),
        false => cells.join(", "),
    }
}

/// The operations: every cost but those that have tables of their own.
fn named(counts: &Counts) -> Vec<&str> {
    let names = counts.costs.keys().map(String::as_str);
    names
        .filter(|cost| ![IDLE, CONTESTED, FORMS].contains(cost) && !cost.starts_with(REPLACED))
        .filter(|cost| !counts.series(cost, "frames").is_empty())
        .collect()
}

fn operations(counts: &Counts) -> String {
    let mut s = String::from(
        "| Operation | Frames until it returns | Frames after it | Least possible | Bytes until it returns | Bytes after it | Chain | Shortest possible | Rounds | Syncs |\n\
         |---|---|---|---|---|---|---|---|---|---|\n",
    );
    for cost in named(counts) {
        let of = |metric: &str| counts.series(cost, metric);
        // What nobody waits for has no part before.
        let after = |metric: &str| -> Series {
            let before = of(&format!("before/{metric}"));
            let all = of(metric).into_iter();
            all.map(|(n, c)| (n, (c - before.get(&n).unwrap_or(&0.0)).max(0.0)))
                .collect()
        };
        let cell = |metric| cells(&of(metric));
        let _ = writeln!(
            s,
            "| {cost} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            cell("before/frames"),
            cells(&after("frames")),
            cell("least/frames"),
            cell("before/bytes"),
            cells(&after("bytes")),
            cell("chain"),
            cell("least/chain"),
            cell("rounds"),
            cell("syncs"),
        );
    }
    s
}

/// The workloads that count instructions, each at all its sizes.
fn workloads(instructions: &Instructions) -> String {
    let mut sizes: BTreeMap<&str, Vec<(u64, String)>> = BTreeMap::new();
    for (name, &count) in instructions {
        let (workload, of) = name.split_once('.').unwrap_or((name, ""));
        let size = of.rsplit('_').next().and_then(|n| n.parse().ok());
        let of = of.replace('_', " ").replace("n ", "n = ");
        let cell = format!("{} ({of})", thousands(count));
        sizes
            .entry(workload)
            .or_default()
            .push((size.unwrap_or(0), cell));
    }
    let mut s = String::from("| Workload | Instructions |\n|---|---|\n");
    for (workload, mut counts) in sizes {
        counts.sort();
        let counts: Vec<String> = counts.into_iter().map(|(_, cell)| cell).collect();
        let _ = writeln!(s, "| `{workload}` | {} |", counts.join("; "));
    }
    s
}

/// A number with its thousands apart.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// How many calls their own worker served.
fn stayed(counts: &Counts) -> String {
    let mut s = String::from("| Call | Served by the caller itself, % |\n|---|---|\n");
    for cost in counts.costs.keys() {
        let stayed = counts.series(cost, "stayed");
        if !stayed.is_empty() {
            let percent = stayed.into_iter().map(|(n, part)| (n, 100.0 * part));
            let _ = writeln!(s, "| {cost} | {} |", cells(&percent.collect()));
        }
    }
    s
}

fn operation_kinds(counts: &Counts) -> String {
    let mut s =
        String::from("| Operation | Kinds of message, by their share of the bytes |\n|---|---|\n");
    for cost in named(counts) {
        let _ = writeln!(s, "| {cost} | {} |", largest(counts, cost));
    }
    s
}

/// The kinds of message that make up most of a cost's bytes at the largest
/// size of the tables, with their shares.
fn largest(counts: &Counts, cost: &str) -> String {
    let size = &SIZES[SIZES.len() - 1];
    let Some(metrics) = counts.costs.get(cost).and_then(|sizes| sizes.get(size)) else {
        return "–".into();
    };
    let mut kinds: Vec<(&str, f64)> = (metrics.iter())
        .filter_map(|(metric, &bytes)| {
            let kind = metric.strip_prefix("kinds/")?.strip_suffix("/bytes")?;
            Some((kind, bytes))
        })
        .collect();
    kinds.sort_by(|a, b| b.1.total_cmp(&a.1));
    let all: f64 = kinds.iter().map(|(_, bytes)| bytes).sum();
    if all == 0.0 {
        return "–".into();
    }
    let mut named = 0.0;
    let mut shares = Vec::new();
    for (kind, bytes) in kinds {
        if named > 0.9 * all {
            break;
        }
        named += bytes;
        shares.push(format!("{kind} {:.0}%", 100.0 * bytes / all));
    }
    shares.join(", ")
}

/// Every kind of message that an idle worker sends, at each size.
fn idle_kinds(counts: &Counts) -> String {
    let mut s = String::from(
        "| Kind of message | Frames | Bytes | Frames, hold contested | Bytes, hold contested |\n\
         |---|---|---|---|---|\n",
    );
    let sizes = counts.costs.get(CONTESTED).into_iter().flatten();
    let kinds: BTreeSet<&str> = sizes
        .flat_map(|(_, metrics)| metrics.keys())
        .filter_map(|metric| metric.strip_prefix("kinds/")?.strip_suffix("/frames"))
        .collect();
    for kind in kinds {
        let cell = |cost, of| cells(&counts.series(cost, &format!("kinds/{kind}/{of}")));
        let _ = writeln!(
            s,
            "| {kind} | {} | {} | {} | {} |",
            cell(IDLE, "frames"),
            cell(IDLE, "bytes"),
            cell(CONTESTED, "frames"),
            cell(CONTESTED, "bytes"),
        );
    }
    s
}

fn idle(counts: &Counts) -> String {
    let mut s = String::from(
        "| One worker in a round | Mean | Busiest | Mean, hold contested | Busiest, hold contested |\n\
         |---|---|---|---|---|\n",
    );
    for metric in ["frames", "bytes", "links"] {
        let name = match metric {
            "links" => "open links".to_string(),
            sent => format!("{sent} sent"),
        };
        let cell = |cost, metric: &str| cells(&counts.series(cost, metric));
        let busiest = format!("busiest/{metric}");
        let _ = writeln!(
            s,
            "| {name} | {} | {} | {} | {} |",
            cell(IDLE, metric),
            cell(IDLE, &busiest),
            cell(CONTESTED, metric),
            cell(CONTESTED, &busiest),
        );
    }
    s
}

/// What one worker of a group that forms sends, and how long it takes.
fn forms(counts: &Counts) -> String {
    let mut s =
        String::from("| Until the group is quiet | At 3, 30 and 300 workers |\n|---|---|\n");
    let rows = [
        ("new records that a worker announced of itself", "rumors"),
        ("frames sent by a worker", "frames"),
        ("bytes sent by a worker", "bytes"),
        ("bytes sent by the busiest worker", "busiest/bytes"),
        (
            "rounds until every worker sees every other",
            "rounds until whole",
        ),
        (
            "rounds from then until the group is quiet",
            "rounds after whole",
        ),
        (
            "catch-up questions a worker sends as it joins",
            "kinds/pins.query/frames",
        ),
        ("catch-up questions of all joins", "catch-up/questions"),
        (
            "bytes of the catch-up questions of all joins",
            "catch-up/bytes",
        ),
        (
            "catch-up questions of all joins that no link took",
            "catch-up/not sent",
        ),
    ];
    for (name, metric) in rows {
        let _ = writeln!(s, "| {name} | {} |", cells(&counts.series(FORMS, metric)));
    }
    s
}

/// What a promise measured at every size, a stale value marked so.
fn list(j: &Judged<'_>) -> String {
    let fresh = j.series.iter().map(|(&n, &c)| (n, short(c)));
    let stale = (j.stale.iter()).map(|(&n, &c)| (n, format!("{} (stale)", short(c))));
    let all: BTreeMap<u64, String> = fresh.chain(stale).collect();
    let costs: Vec<&str> = all.values().map(String::as_str).collect();
    let sizes: Vec<String> = all.keys().map(|&n| short(n as f64)).collect();
    format!("{} at {}", costs.join("; "), sizes.join("; "))
}

fn growths(judged: &[Judged<'_>]) -> String {
    let mut s = String::from(
        "| Cost | Declared | Why | Measured, at workers | Local exponent | Holds |\n|---|---|---|---|---|---|\n",
    );
    for j in judged {
        let Bound::Grows(growth) = j.declared.bound else {
            continue;
        };
        let holds = match &j.verdict {
            Verdict::Unknown => "too few sizes",
            Verdict::Holds => "yes",
            Verdict::Broken(_) => "**no**",
        };
        let slope =
            exponent(&j.series).map_or("–".into(), |e| format!("{e:.2}").replace('-', "−"));
        let _ = writeln!(
            s,
            "| {} | {growth} | {} | {} | {slope} | {holds} |",
            title(j.declared),
            j.declared.why,
            list(j),
        );
    }
    s
}

fn limits(judged: &[Judged<'_>]) -> String {
    let mut s = String::from(
        "| Cost | Limit | Why | Measured, at workers | Holds |\n|---|---|---|---|---|\n",
    );
    for j in judged {
        if matches!(j.declared.bound, Bound::Grows(_)) {
            continue;
        }
        let holds = match &j.verdict {
            Verdict::Unknown => "not measured yet".to_string(),
            Verdict::Holds => "yes".into(),
            Verdict::Broken(found) => {
                let sizes: Vec<String> = found.iter().map(|e| short(e.size as f64)).collect();
                format!("**not at {}**", sizes.join(", "))
            }
        };
        let measured = match j.series.is_empty() && j.stale.is_empty() {
            true => "–".into(),
            false => list(j),
        };
        let _ = writeln!(
            s,
            "| {} | {} | {} | {measured} | {holds} |",
            title(j.declared),
            j.declared.bound,
            j.declared.why,
        );
    }
    s
}

fn known(counts: &Counts, judged: &[Judged<'_>]) -> String {
    let mut tasks: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for j in judged {
        if let (Some(task), Verdict::Broken(_)) = (&j.declared.known, &j.verdict) {
            let name = title(j.declared);
            let measured = list(j);
            let of = j.declared.metric.split(" for ").next().unwrap_or_default();
            let kinds = match largest(counts, &j.declared.cost) {
                // Only what all send together has the kinds that are counted.
                kinds if kinds != "–" && ["frames", "bytes"].contains(&of) => {
                    format!("; mostly {kinds}")
                }
                _ => String::new(),
            };
            let promise = j.declared.bound;
            tasks
                .entry(task)
                .or_default()
                .push(format!("{name}: {measured}, declared {promise}{kinds}"));
        }
    }
    let mut s = String::from("| What has to change | Promises it breaks today |\n|---|---|\n");
    for (task, costs) in tasks {
        let _ = writeln!(s, "| {task} | {} |", costs.join("<br>"));
    }
    s
}

fn gallery(judged: &[Judged<'_>]) -> String {
    let mut s = String::new();
    let shown: Vec<String> = (judged.iter())
        .filter_map(|j| {
            let title = title(j.declared);
            let alt = graph(j, &title)?.alt();
            let file = file(j.declared);
            Some(format!(
                "<img width=\"440\" src=\"../imgs/growth/{file}\" alt=\"{alt}\"/>"
            ))
        })
        .collect();
    for two in shown.chunks(2) {
        let _ = writeln!(s, "<p align=\"center\">{}</p>\n", two.join(" "));
    }
    s.trim_end().to_string() + "\n"
}

/// `document` with each table between its comments replaced.
pub fn filled(document: &str, tables: &BTreeMap<&str, String>) -> Result<String, String> {
    const END: &str = "<!-- end -->";
    let mut text = document.to_string();
    for (name, table) in tables {
        let begin = format!("<!-- counted: {name} -->");
        let Some(from) = text.find(&begin).map(|at| at + begin.len()) else {
            return Err(format!("the document has no {begin}"));
        };
        let Some(to) = text[from..].find(END).map(|at| from + at) else {
            return Err(format!("{begin} has no {END}"));
        };
        // A blank line, or Markdown takes the table for part of the comment.
        text.replace_range(from..to, &format!("\n\n{table}\n"));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::growth::Growth;

    fn counts(known: bool) -> Counts {
        let declared = |metric: &str, bound, known: bool| Declared {
            cost: "a call".into(),
            metric: metric.into(),
            bound,
            why: "it does".into(),
            known: known.then(|| "a task".into()),
            item: None,
        };
        let metrics = |n: u64| {
            let n = n as f64;
            BTreeMap::from([("frames".into(), 2.0), ("busiest/links".into(), n)])
        };
        let sizes = SIZES.iter().map(|&n| (n, metrics(n))).collect();
        Counts {
            stale: BTreeMap::new(),
            costs: BTreeMap::from([("a call".into(), sizes)]),
            declared: vec![
                declared("frames", Bound::Grows(Growth::Constant), false),
                declared("busiest/links", Bound::Grows(Growth::Log), known),
                declared("busiest/links", Bound::AtMost(2.0), known),
            ],
        }
    }

    fn faults(counts: &Counts) -> usize {
        let judged = judge(counts, |_, _, _| Tolerance::share(0.1));
        judged.iter().filter_map(Judged::fault).count()
    }

    /// CI fails on an excess that is not listed, and on a listed one that
    /// is gone.
    #[test]
    fn only_a_known_excess_is_no_fault() {
        assert_eq!(faults(&counts(false)), 2);
        let mut listed = counts(true);
        assert_eq!(faults(&listed), 0);
        for metrics in listed.costs.get_mut("a call").unwrap().values_mut() {
            metrics.insert("busiest/links".into(), 2.0);
        }
        assert_eq!(faults(&listed), 2);
    }

    /// A size that the last runs did not count breaks no promise, and the
    /// tables and graphs show its value as stale.
    #[test]
    fn a_stale_size_is_shown_and_not_judged() {
        let mut counts = counts(false);
        let sizes = counts.costs.get_mut("a call").unwrap();
        sizes.insert(1000, sizes[&300].clone());
        for (&n, metrics) in sizes {
            let links = if n == 1000 { 1e6 } else { 2.0 };
            metrics.insert("busiest/links".into(), links);
        }
        assert_eq!(faults(&counts), 2);
        counts.stale.insert("a call".into(), [1000].into());
        assert_eq!(faults(&counts), 0);
        let judged = judge(&counts, |_, _, _| Tolerance::share(0.1));
        let tables = tables(&counts, &judged, &BTreeMap::new());
        let measured = "2; 2; 2; 1 M (stale) at 3; 30; 300; 1,000";
        assert!(
            tables["growths"].contains(measured),
            "{}",
            tables["growths"]
        );
        assert!(tables["graphs"].contains("1 M at 1,000 (stale)"));
    }

    #[test]
    fn fills_a_table_twice_the_same() {
        let counts = counts(true);
        let judged = judge(&counts, |_, _, _| Tolerance::share(0.1));
        let workloads = [("a.n_30".into(), 1_234_567), ("a.n_3".into(), 12)];
        let tables = tables(&counts, &judged, &workloads.into());
        let sizes = "12 (n = 3); 1,234,567 (n = 30)";
        assert!(tables["instructions"].contains(sizes));
        let mut document = String::from("before\n");
        for name in tables.keys() {
            let _ = writeln!(
                document,
                "<!-- counted: {name} -->\nstale\n<!-- end -->\nkept"
            );
        }
        let once = filled(&document, &tables).unwrap();
        assert!(!once.contains("stale") && once.matches("kept").count() == tables.len());
        assert_eq!(filled(&once, &tables).unwrap(), once);
        assert!(filled("nothing", &tables).is_err());
        let graphs = graphs(&judged);
        let names: Vec<&String> = graphs.keys().collect();
        assert_eq!(
            names,
            ["a-call-frames.svg", "a-call-links-of-the-busiest.svg"]
        );
        for name in names {
            assert!(tables["graphs"].contains(name));
        }
    }
}
