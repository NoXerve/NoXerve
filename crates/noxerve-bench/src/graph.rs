//! A measured cost and its declared growth, as an SVG file.
//!
//! Both axes are logarithmic, so a power of n is a straight line. The
//! numbers stand in rows below the axis and nothing is written into the
//! plot, so no text can meet a line or another text. The colours are those
//! of docs/style.md, and read on light and on dark pages.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::growth::{Excess, FROM, Growth, Series};

const MEASURED: &str = "#f8c02c";
const DECLARED: &str = "#8c959f";
const ABOVE: &str = "#fc9c18";

/// The page, and the plot's edges in it.
const WIDTH: f64 = 480.0;
const HEIGHT: f64 = 330.0;
const LEFT: f64 = 92.0;
const RIGHT: f64 = 446.0;
const TOP: f64 = 70.0;
const BOTTOM: f64 = 258.0;

/// What a graph shows.
pub struct Graph<'a> {
    /// What was measured, for people.
    pub title: &'a str,
    /// The cost by size, of the sizes that it is judged on.
    pub series: &'a Series,
    /// The cost at sizes that the last runs did not count: not drawn, and
    /// named stale in words.
    pub stale: &'a Series,
    /// The growth it declares.
    pub growth: Growth,
    /// Where it is above.
    pub excesses: &'a [Excess],
}

impl Graph<'_> {
    /// The declared growth through the cost at the first size that growth
    /// is judged from.
    fn declared(&self) -> Series {
        let judged = self.series.range(FROM..);
        let Some((&from, &cost)) = judged.clone().next() else {
            return Series::new();
        };
        judged
            .map(|(&n, _)| (n, cost * self.growth.at(n) / self.growth.at(from)))
            .collect()
    }

    /// The file.
    pub fn svg(&self) -> String {
        let declared = self.declared();
        let x = Scale::over(
            self.series.keys().map(|&n| n as f64),
            LEFT + 24.0,
            RIGHT - 24.0,
        );
        let costs = self.series.values().chain(declared.values()).copied();
        let y = Scale::decades(costs, BOTTOM, TOP);
        let mut svg = String::new();
        let mut line = |text: String| {
            svg.push_str(&text);
            svg.push('\n');
        };
        line(format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {WIDTH} {HEIGHT}\" \
             width=\"{WIDTH}\" height=\"{HEIGHT}\" font-family=\"-apple-system, \
             BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif\" \
             font-size=\"12\" fill=\"{DECLARED}\">"
        ));
        line(format!("<title>{}</title>", self.alt()));
        line(format!(
            "<text x=\"10\" y=\"22\" font-size=\"13\" font-weight=\"600\">{}</text>",
            escaped(&self.title.replace('`', ""))
        ));
        self.legend(&mut line);
        for (value, at) in y.ticks() {
            line(format!(
                "<path d=\"M{LEFT},{at:.1} H{RIGHT}\" stroke=\"{DECLARED}\" stroke-opacity=\"0.3\"/>"
            ));
            line(text(LEFT - 8.0, at + 4.0, "end", &short(value)));
        }
        if let (Some((&first, _)), Some((&last, _))) =
            (declared.first_key_value(), declared.last_key_value())
        {
            let points = (declared.iter()).map(|(&n, &c)| (x.at(n as f64), y.at(c)));
            debug_assert!(first < last);
            line(path(points, DECLARED, "1.5", " stroke-dasharray=\"5 4\""));
        }
        let points: Vec<(u64, f64, f64)> = (self.series.iter())
            .map(|(&n, &c)| (n, x.at(n as f64), y.at(c)))
            .collect();
        for two in points.windows(2) {
            let colour = self.colour(two[1].0);
            let ends = [(two[0].1, two[0].2), (two[1].1, two[1].2)];
            line(path(ends.into_iter(), colour, "2.5", ""));
        }
        for &(n, at_x, at_y) in &points {
            line(self.mark(self.colour(n), at_x, at_y));
        }
        self.rows(&declared, &x, &mut line);
        svg.push_str("</svg>\n");
        svg
    }

    fn colour(&self, size: u64) -> &'static str {
        match self.excesses.iter().any(|e| e.size == size) {
            true => ABOVE,
            false => MEASURED,
        }
    }

    /// A disc, or, where a rule is broken, a larger diamond.
    fn mark(&self, colour: &str, x: f64, y: f64) -> String {
        match colour == ABOVE {
            false => format!("<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"4.5\" fill=\"{colour}\"/>"),
            true => format!(
                "<path d=\"M{x:.1},{:.1} l7,7 l-7,7 l-7,-7 z\" fill=\"{colour}\"/>",
                y - 7.0
            ),
        }
    }

    fn legend(&self, line: &mut impl FnMut(String)) {
        let y = 44.0;
        line(path(
            [(10.0, y), (34.0, y)].into_iter(),
            MEASURED,
            "2.5",
            "",
        ));
        line(self.mark(MEASURED, 22.0, y));
        line(text(42.0, y + 4.0, "start", "measured"));
        let dashed = " stroke-dasharray=\"5 4\"";
        line(path(
            [(118.0, y), (142.0, y)].into_iter(),
            DECLARED,
            "1.5",
            dashed,
        ));
        line(text(
            150.0,
            y + 4.0,
            "start",
            &format!("declared: {}", self.growth),
        ));
        if !self.excesses.is_empty() {
            line(self.mark(ABOVE, 326.0, y));
            line(text(340.0, y + 4.0, "start", "breaks a rule"));
        }
    }

    /// The sizes and the costs below the axis.
    fn rows(&self, declared: &Series, x: &Scale, line: &mut impl FnMut(String)) {
        for (row, name) in ["workers", "measured", "declared"].iter().enumerate() {
            let y = BOTTOM + 24.0 + 18.0 * row as f64;
            line(text(10.0, y, "start", name));
            for (&n, &cost) in self.series {
                let value = match (row, declared.get(&n)) {
                    (0, _) => short(n as f64),
                    (1, _) => short(cost),
                    (_, Some(&cost)) => short(cost),
                    (_, None) => "–".into(),
                };
                line(text(x.at(n as f64), y, "middle", &value));
            }
        }
    }

    /// What the graph says, in words.
    pub fn alt(&self) -> String {
        let fresh = (self.series.iter()).map(|(&n, &c)| (n, (c, "")));
        let stale = (self.stale.iter()).map(|(&n, &c)| (n, (c, " (stale)")));
        let all: BTreeMap<u64, (f64, &str)> = fresh.chain(stale).collect();
        let costs: Vec<String> = (all.iter())
            .map(|(&n, &(c, mark))| format!("{} at {}{mark}", short(c), short(n as f64)))
            .collect();
        let above: Vec<String> = (self.excesses.iter())
            .map(|e| short(e.size as f64))
            .collect();
        let end = match above.is_empty() {
            true => String::new(),
            false => format!(", broken at {}", above.join(" and ")),
        };
        escaped(&format!(
            "{}: {} workers. Declared growth: {}{end}.",
            self.title.replace('`', ""),
            costs.join(", "),
            self.growth
        ))
    }
}

/// Positions on a logarithmic axis.
struct Scale {
    /// The logarithms at the two ends.
    ends: (f64, f64),
    /// The positions of the two ends.
    to: (f64, f64),
}

impl Scale {
    fn over(values: impl Iterator<Item = f64>, from: f64, to: f64) -> Self {
        let logs: Vec<f64> = values.map(|v| v.max(1e-6).log10()).collect();
        let low = logs.iter().copied().fold(f64::INFINITY, f64::min);
        let high = logs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        Self {
            ends: (low, high.max(low + 1e-9)),
            to: (from, to),
        }
    }

    /// From a whole power of ten to another, two at least apart, so that a
    /// constant cost looks flat.
    fn decades(values: impl Iterator<Item = f64>, from: f64, to: f64) -> Self {
        let Self {
            ends: (low, high), ..
        } = Self::over(values, from, to);
        let (low, high) = (low.floor(), (high + 0.05).ceil());
        let high = high.max(low + 2.0);
        Self {
            ends: (low, high),
            to: (from, to),
        }
    }

    fn at(&self, value: f64) -> f64 {
        let (low, high) = self.ends;
        let part = (value.max(1e-6).log10() - low) / (high - low);
        self.to.0 + part * (self.to.1 - self.to.0)
    }

    /// The powers of ten, with their positions.
    fn ticks(&self) -> Vec<(f64, f64)> {
        let (low, high) = (self.ends.0 as i32, self.ends.1 as i32);
        (low..=high)
            .map(|p| 10f64.powi(p))
            .map(|v| (v, self.at(v)))
            .collect()
    }
}

/// A number with at most three digits that count: 0.53, 12, 1.97 M.
pub fn short(value: f64) -> String {
    let (value, unit) = match value {
        v if v >= 999_500.0 => (v / 1e6, " M"),
        v if v >= 9_999.5 => (v / 1e3, " k"),
        v => (v, ""),
    };
    let digits = match value {
        v if v == v.trunc() => 0,
        v if v >= 100.0 => 0,
        v if v >= 10.0 => 1,
        _ => 2,
    };
    let text = format!("{value:.digits$}");
    let (whole, part) = match text.split_once('.') {
        Some((whole, part)) => (whole.to_string(), part.trim_end_matches('0')),
        None => (text, ""),
    };
    let whole = match whole.len() {
        4 => format!("{},{}", &whole[..1], &whole[1..]),
        _ => whole,
    };
    match part {
        "" => format!("{whole}{unit}"),
        part => format!("{whole}.{part}{unit}"),
    }
}

fn path(points: impl Iterator<Item = (f64, f64)>, colour: &str, width: &str, more: &str) -> String {
    let mut d = String::new();
    for (i, (x, y)) in points.enumerate() {
        let _ = write!(d, "{}{x:.1},{y:.1}", if i == 0 { "M" } else { " L" });
    }
    format!("<path d=\"{d}\" fill=\"none\" stroke=\"{colour}\" stroke-width=\"{width}\"{more}/>")
}

fn text(x: f64, y: f64, anchor: &str, text: &str) -> String {
    let text = escaped(text);
    format!("<text x=\"{x:.1}\" y=\"{y:.1}\" text-anchor=\"{anchor}\">{text}</text>")
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_short() {
        let cases = [
            (0.0, "0"),
            (0.534, "0.53"),
            (2.0, "2"),
            (12.34, "12.3"),
            (300.0, "300"),
            (4_870.0, "4,870"),
            (9_999.0, "9,999"),
            (10_000.0, "10 k"),
            (67_413.0, "67.4 k"),
            (999_900.0, "1 M"),
            (1_973_532.0, "1.97 M"),
        ];
        for (value, text) in cases {
            assert_eq!(short(value), text, "{value}");
        }
    }

    #[test]
    fn a_size_above_the_growth_is_marked() {
        let series: Series = [(3, 1.0), (30, 10.0), (300, 100.0)].into();
        let excess = Excess {
            size: 300,
            measured: 100.0,
            allowed: 10.0,
        };
        let graph = |excesses: &[Excess]| {
            let graph = Graph {
                title: "A <cost>",
                series: &series,
                stale: &Series::new(),
                growth: Growth::Constant,
                excesses,
            };
            graph.svg()
        };
        let (kept, above) = (graph(&[]), graph(&[excess]));
        assert!(!kept.contains(ABOVE) && above.contains(ABOVE));
        assert!(above.contains("A &lt;cost>: 1 at 3, 10 at 30, 100 at 300 workers."));
        assert!(above.contains("Declared growth: constant, broken at 300."));
    }

    #[test]
    fn a_stale_size_is_named_and_not_drawn() {
        let series: Series = [(30, 10.0), (300, 10.0)].into();
        let stale: Series = [(1000, 50.0)].into();
        let graph = Graph {
            title: "A cost",
            series: &series,
            stale: &stale,
            growth: Growth::Constant,
            excesses: &[],
        };
        let alt = "A cost: 10 at 30, 10 at 300, 50 at 1,000 (stale) workers.";
        assert!(graph.alt().starts_with(alt), "{}", graph.alt());
        let svg = graph.svg();
        assert!(svg.contains(alt));
        // Only the sizes judged are drawn, and their costs stand below the
        // axis.
        assert!(svg.contains(">10<") && !svg.contains(">50<"));
    }
}
