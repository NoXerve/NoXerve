//! Measured values, their limits, and the report as Markdown and JSON.

use std::fmt::Write as _;

/// One measured value and its limit.
pub struct Check {
    pub scenario: &'static str,
    pub metric: String,
    pub value: f64,
    pub unit: &'static str,
    pub limit: Limit,
}

/// What a value must stay within.
#[derive(Clone, Copy)]
pub enum Limit {
    AtMost(f64),
    AtLeast(f64),
    /// Measured and reported, with no limit: a baseline.
    Report,
}

impl Check {
    pub fn passed(&self) -> bool {
        match self.limit {
            Limit::AtMost(l) => self.value <= l,
            Limit::AtLeast(l) => self.value >= l,
            Limit::Report => true,
        }
    }

    fn limit_text(&self) -> String {
        match self.limit {
            Limit::AtMost(l) => format!("≤ {}", fmt(l)),
            Limit::AtLeast(l) => format!("≥ {}", fmt(l)),
            Limit::Report => "–".into(),
        }
    }
}

pub fn fmt(v: f64) -> String {
    if v.abs() >= 100.0 {
        format!("{v:.0}")
    } else if v.abs() >= 1.0 {
        format!("{v:.2}")
    } else {
        format!("{v:.4}")
    }
}

/// Every check of one run.
#[derive(Default)]
pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    pub fn add(
        &mut self,
        scenario: &'static str,
        metric: impl Into<String>,
        value: f64,
        unit: &'static str,
        limit: Limit,
    ) {
        self.checks.push(Check {
            scenario,
            metric: metric.into(),
            value,
            unit,
            limit,
        });
    }

    pub fn failed(&self) -> usize {
        self.checks.iter().filter(|c| !c.passed()).count()
    }

    pub fn markdown(&self, title: &str) -> String {
        let mut s = format!(
            "### {title}\n\n| Scenario | Metric | Value | Limit | |\n|---|---|---|---|---|\n"
        );
        for c in &self.checks {
            let mark = match (c.limit, c.passed()) {
                (Limit::Report, _) => "",
                (_, true) => "✅",
                (_, false) => "❌",
            };
            let _ = writeln!(
                s,
                "| {} | {} | {} {} | {} | {} |",
                c.scenario,
                c.metric,
                fmt(c.value),
                c.unit,
                c.limit_text(),
                mark
            );
        }
        s
    }

    /// The checks as JSON, after `header` (the run's settings, as JSON
    /// members without the braces).
    pub fn json(&self, header: &str) -> String {
        let items: Vec<String> = self
            .checks
            .iter()
            .map(|c| {
                let limit = match c.limit {
                    Limit::AtMost(l) => format!("{{\"at_most\":{}}}", number(l)),
                    Limit::AtLeast(l) => format!("{{\"at_least\":{}}}", number(l)),
                    Limit::Report => "null".into(),
                };
                format!(
                    "{{\"scenario\":{},\"metric\":{},\"value\":{},\"unit\":{},\"limit\":{},\"passed\":{}}}",
                    text(c.scenario),
                    text(&c.metric),
                    number(c.value),
                    text(c.unit),
                    limit,
                    c.passed()
                )
            })
            .collect();
        format!("{{{header},\"checks\":[{}]}}\n", items.join(","))
    }
}

/// A JSON number; JSON has no infinities or NaN, so those become null.
fn number(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        "null".into()
    }
}

/// A JSON string.
pub fn text(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
