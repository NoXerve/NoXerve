//! Holds a benchmark run's instruction counts to the committed baseline.
//!
//! Gungraun writes one `summary.json` per benchmark (with
//! `--save-summary=json`). [`read_counts`] collects the instruction count of
//! each, [`compare`] compares them with a baseline, and [`baseline_json`]
//! writes a new baseline. A benchmark regresses when it executes more than
//! the threshold above its baseline count.

use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// Instruction counts by benchmark name.
pub type Counts = BTreeMap<String, u64>;

/// Every `summary.json` under `dir`, as instruction counts by benchmark
/// name: `function` or `function.id`.
pub fn read_counts(dir: &Path) -> Result<Counts, String> {
    let mut counts = Counts::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        for entry in entries {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n == "summary.json") {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                let (name, count) =
                    summary_count(&text).map_err(|e| format!("{}: {e}", path.display()))?;
                if counts.insert(name.clone(), count).is_some() {
                    return Err(format!("two benchmarks are named {name}"));
                }
            }
        }
    }
    Ok(counts)
}

/// The benchmark name and instruction count (Callgrind's `Ir`) in one
/// Gungraun summary.
pub fn summary_count(text: &str) -> Result<(String, u64), String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let function = v["function_name"]
        .as_str()
        .ok_or("no function_name in the summary")?;
    let name = match v["id"].as_str() {
        Some(id) => format!("{function}.{id}"),
        None => function.to_string(),
    };
    let profiles = v["profiles"].as_array().ok_or("no profiles")?;
    let callgrind = profiles
        .iter()
        .find(|p| {
            p["tool"]
                .as_str()
                .is_some_and(|t| t.eq_ignore_ascii_case("callgrind"))
        })
        .ok_or("no Callgrind profile")?;
    let ir = &callgrind["data"]["total"]["metrics"]["Ir"];
    let new = &ir["values"]["new"];
    let count = metric(new)
        .or_else(|| metric(&ir["new"]))
        .ok_or_else(|| format!("no instruction count in {ir}"))?;
    Ok((name, count))
}

/// A metric value: a number, or `{"Int": n}`.
fn metric(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.get("Int").and_then(Value::as_u64))
}

/// The counts in a baseline file.
pub fn read_baseline(text: &str) -> Result<Counts, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let map = v["instructions"]
        .as_object()
        .ok_or("no \"instructions\" object in the baseline")?;
    map.iter()
        .map(|(k, v)| {
            v.as_u64()
                .map(|c| (k.clone(), c))
                .ok_or_else(|| format!("{k}: not a count"))
        })
        .collect()
}

/// A baseline file holding `counts`, measured with Rust `rust`.
pub fn baseline_json(counts: &Counts, rust: &str) -> String {
    let mut s = format!(
        "{{\n  \"rust\": {},\n  \"instructions\": {{\n",
        Value::String(rust.into())
    );
    let lines: Vec<String> = counts
        .iter()
        .map(|(k, c)| format!("    {}: {c}", Value::String(k.clone())))
        .collect();
    s.push_str(&lines.join(",\n"));
    s.push_str("\n  }\n}\n");
    s
}

/// How one benchmark compares.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// Within the threshold.
    Same,
    /// Above the baseline by more than the threshold.
    Regressed,
    /// Below the baseline by more than the threshold: update the baseline.
    Improved,
    /// Not in the baseline yet.
    New,
    /// In the baseline, not in this run.
    Missing,
}

/// One row of the comparison.
#[derive(Debug)]
pub struct Row {
    /// The benchmark.
    pub name: String,
    /// Its count in the baseline.
    pub baseline: Option<u64>,
    /// Its count in this run.
    pub now: Option<u64>,
    /// The change from the baseline, in percent.
    pub change_percent: Option<f64>,
    /// What the change means.
    pub verdict: Verdict,
}

/// Compares `now` with `baseline`, allowing `threshold` percent either way.
pub fn compare(baseline: &Counts, now: &Counts, threshold: f64) -> Vec<Row> {
    let mut names: Vec<&String> = baseline.keys().chain(now.keys()).collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .map(|name| {
            let (b, n) = (baseline.get(name).copied(), now.get(name).copied());
            let change = match (b, n) {
                (Some(b), Some(n)) if b > 0 => Some((n as f64 - b as f64) * 100.0 / b as f64),
                _ => None,
            };
            let verdict = match (b, n, change) {
                (None, _, _) => Verdict::New,
                (_, None, _) => Verdict::Missing,
                (_, _, Some(c)) if c > threshold => Verdict::Regressed,
                (_, _, Some(c)) if c < -threshold => Verdict::Improved,
                _ => Verdict::Same,
            };
            Row {
                name: name.clone(),
                baseline: b,
                now: n,
                change_percent: change,
                verdict,
            }
        })
        .collect()
}

/// The comparison as a Markdown table.
pub fn markdown(rows: &[Row], threshold: f64) -> String {
    let mut s = format!(
        "### Benchmarks: instructions against the baseline (±{threshold}%)\n\n| Benchmark | Baseline | Now | Change | |\n|---|---|---|---|---|\n"
    );
    let num = |c: Option<u64>| c.map_or("–".to_string(), |c| c.to_string());
    for r in rows {
        let mark = match r.verdict {
            Verdict::Same => "✅",
            Verdict::Regressed => "❌ slower",
            Verdict::Improved => "faster: update the baseline",
            Verdict::New => "new: add it to the baseline",
            Verdict::Missing => "not run",
        };
        let change = r
            .change_percent
            .map_or("–".to_string(), |c| format!("{c:+.2}%"));
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {} |",
            r.name,
            num(r.baseline),
            num(r.now),
            change,
            mark
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_gungraun_summary() {
        let summary = r#"{
            "function_name": "place_3", "id": "n_1000",
            "profiles": [{"tool": "Callgrind", "data": {"total": {
                "metrics": {"Ir": {"values": {"new": {"Int": 12345}}}},
                "regressions": []}}}]
        }"#;
        assert_eq!(
            summary_count(summary).unwrap(),
            ("place_3.n_1000".to_string(), 12345)
        );
        let plain = summary.replace(r#"{"Int": 12345}"#, "777");
        assert_eq!(summary_count(&plain).unwrap().1, 777);
    }

    #[test]
    fn compares_with_a_threshold() {
        let baseline: Counts = [("a".into(), 1000), ("b".into(), 1000), ("c".into(), 1000)].into();
        let now: Counts = [("a".into(), 1049), ("b".into(), 1051), ("d".into(), 5)].into();
        let rows = compare(&baseline, &now, 5.0);
        let verdicts: Vec<_> = rows.iter().map(|r| (&r.name[..], &r.verdict)).collect();
        assert_eq!(
            verdicts,
            [
                ("a", &Verdict::Same),
                ("b", &Verdict::Regressed),
                ("c", &Verdict::Missing),
                ("d", &Verdict::New)
            ]
        );
        let back = read_baseline(&baseline_json(&now, "1.0.0")).unwrap();
        assert_eq!(back, now);
    }
}
