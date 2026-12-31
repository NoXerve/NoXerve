//! Declared growths: how a cost may grow with the size of the group, and
//! whether what was measured keeps to it.
//!
//! A cost c measured at sizes a < b < d keeps to the growth f if
//!
//! 1. **step:** c(b) is at most c(a) × f(b) / f(a), and
//! 2. **difference:** c(d) is at most c(b) + (c(b) − c(a)) × (f(d) − f(b)) /
//!    (f(b) − f(a)),
//!
//! each with the tolerance of the measurement. That is a share, for the
//! noise of draws, and one item of what the cost counts on each cost that a
//! rule carries forward, for the resolution of the count. A constant part of the
//! cost makes the first rule generous; in the second it cancels. No curve is
//! fitted. The sizes below [`FROM`] are left out: a group that small does
//! without some mechanisms, so its costs say nothing about growth.

use std::collections::BTreeMap;
use std::fmt;

/// The least size that growth is judged from.
pub const FROM: u64 = 30;

/// A cost by the size of the group.
pub type Series = BTreeMap<u64, f64>;

/// How a cost may grow with the size n.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Growth {
    /// Not at all.
    Constant,
    /// With log n.
    Log,
    /// With log (n ÷ 3): what begins at three replicas and doubles.
    LogCopies,
    /// With log (n ÷ 16): the rounds of a fetch over a tree of digests that
    /// names a range of at most 16 entries whole.
    LogLeaves,
    /// With n.
    Linear,
    /// With n log n.
    LinearLog,
    /// With n².
    Square,
}

impl Growth {
    const NAMES: [(Growth, &'static str); 7] = [
        (Growth::Constant, "constant"),
        (Growth::Log, "log n"),
        (Growth::LogCopies, "log (n ÷ 3)"),
        (Growth::LogLeaves, "log (n ÷ 16)"),
        (Growth::Linear, "n"),
        (Growth::LinearLog, "n log n"),
        (Growth::Square, "n²"),
    ];

    /// The growth of this name.
    pub fn named(name: &str) -> Result<Self, String> {
        let found = Self::NAMES.iter().find(|(_, n)| *n == name);
        found
            .map(|&(g, _)| g)
            .ok_or_else(|| format!("no growth is named {name:?}"))
    }

    /// Its value at the size `n`.
    pub fn at(self, n: u64) -> f64 {
        let n = n as f64;
        match self {
            Growth::Constant => 1.0,
            Growth::Log => n.ln(),
            Growth::LogCopies => (n / 3.0).ln(),
            Growth::LogLeaves => (n / 16.0).ln(),
            Growth::Linear => n,
            Growth::LinearLog => n * n.ln(),
            Growth::Square => n * n,
        }
    }
}

impl fmt::Display for Growth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let named = Self::NAMES.iter().find(|(g, _)| g == self);
        f.write_str(named.expect("every growth has a name").1)
    }
}

/// What a cost promises.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Bound {
    /// To grow no faster than this.
    Grows(Growth),
    /// To be at most this, at every size.
    AtMost(f64),
    /// To be at most this in groups of at least so many workers. Smaller
    /// groups are measured and shown, but not held to it.
    AtMostFrom(f64, u64),
    /// To be at most this in groups of at most so many workers. Larger
    /// groups are measured and shown, but not held to it.
    AtMostUpTo(f64, u64),
}

impl fmt::Display for Bound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Bound::Grows(g) => g.fmt(f),
            Bound::AtMost(most) => write!(f, "at most {most}"),
            Bound::AtMostFrom(most, from) => write!(f, "at most {most} from {from} workers"),
            Bound::AtMostUpTo(most, to) => write!(f, "at most {most} up to {to} workers"),
        }
    }
}

/// How far above what its bound allows a cost may be before it breaks the
/// bound: a share of the allowance, for the noise of draws, and one item of
/// what the cost counts, for the resolution of the count.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tolerance {
    /// The share of the allowance, such as 0.1 for 10%.
    pub share: f64,
    /// One item of what the cost counts, in the cost's own unit, such as a
    /// frame, a round, or the bytes of one list.
    pub least: f64,
}

impl Tolerance {
    /// A share of the allowance alone.
    pub const fn share(share: f64) -> Self {
        Self { share, least: 0.0 }
    }

    /// The most that a cost may be where `allowed` is allowed by a rule that
    /// carries the costs it starts from `carried` times forward. Each of
    /// those costs might have been one item more, as a count is whole, so a
    /// cost of none at 30 workers is one of less than one item, and allows
    /// that one item, grown, at 300.
    pub fn most(self, allowed: f64, carried: f64) -> f64 {
        (allowed + self.least * carried) * (1.0 + self.share)
    }
}

/// A measured cost that is above what its bound allows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Excess {
    /// The size it was measured at.
    pub size: u64,
    /// The cost there.
    pub measured: f64,
    /// The most that the bound allows there, without the tolerance.
    pub allowed: f64,
}

/// Where `series` is above `bound` by more than its tolerance at a size,
/// `tolerance`. `None` if too few sizes were measured to say.
pub fn excesses(
    series: &Series,
    bound: Bound,
    tolerance: impl Fn(u64) -> Tolerance,
) -> Option<Vec<Excess>> {
    let mut found = Vec::new();
    let mut judge = |size, measured: f64, allowed: f64, carried: f64| {
        if measured > tolerance(size).most(allowed, carried) {
            found.push(Excess {
                size,
                measured,
                allowed,
            });
        }
    };
    match bound {
        Bound::AtMost(_) | Bound::AtMostFrom(..) | Bound::AtMostUpTo(..) => {
            let (most, sizes) = match bound {
                Bound::AtMostFrom(most, from) => (most, from..=u64::MAX),
                Bound::AtMostUpTo(most, to) => (most, 0..=to),
                Bound::AtMost(most) => (most, 0..=u64::MAX),
                Bound::Grows(_) => unreachable!(),
            };
            // Nothing measured where the limit holds: nothing to say.
            series.range(sizes.clone()).next()?;
            // A limit holds as it is stated.
            let above = series.range(sizes).filter(|&(_, &c)| c > most);
            return Some(
                above
                    .map(|(&size, &measured)| Excess {
                        size,
                        measured,
                        allowed: most,
                    })
                    .collect(),
            );
        }
        Bound::Grows(f) => {
            let costs: Vec<(u64, f64)> = series.range(FROM..).map(|(&n, &c)| (n, c)).collect();
            if costs.len() < 2 {
                return None;
            }
            for two in costs.windows(2) {
                let [(a, at_a), (b, at_b)] = [two[0], two[1]];
                let grown = f.at(b) / f.at(a);
                judge(b, at_b, at_a * grown, grown);
            }
            for three in costs.windows(3) {
                let [(a, at_a), (b, at_b), (d, at_d)] = [three[0], three[1], three[2]];
                if f != Growth::Constant {
                    let rise = (f.at(d) - f.at(b)) / (f.at(b) - f.at(a));
                    // The two costs it starts from, each one item more,
                    // carry the item once.
                    judge(d, at_d, at_b + (at_b - at_a).max(0.0) * rise, 1.0);
                }
            }
        }
    }
    Some(found)
}

/// The slope between the last two sizes on logarithmic axes: 0 for a
/// constant, 1 for a linear cost. For people; no rule uses it.
pub fn exponent(series: &Series) -> Option<f64> {
    let mut last = series.iter().rev();
    let ((&b, &at_b), (&a, &at_a)) = (last.next()?, last.next()?);
    (at_a > 0.0 && at_b > 0.0).then(|| (at_b / at_a).ln() / (b as f64 / a as f64).ln())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Growth; 4] = [
        Growth::Constant,
        Growth::Log,
        Growth::Linear,
        Growth::LinearLog,
    ];

    fn series(f: impl Fn(u64) -> f64) -> Series {
        [3, 30, 300, 3_000].map(|n| (n, f(n))).into()
    }

    fn keeps(c: impl Fn(u64) -> f64, to: Growth) -> bool {
        excesses(&series(c), Bound::Grows(to), |_| Tolerance::share(0.05))
            .unwrap()
            .is_empty()
    }

    /// Each growth keeps to itself and to every faster one, and to no
    /// slower one, with and without a constant part that is not larger than
    /// the rest at the last sizes.
    #[test]
    fn a_growth_keeps_to_itself_and_to_the_faster_ones() {
        for is in ALL {
            for declared in ALL {
                for constant in [0.0, 100.0] {
                    let cost = |n| constant + 7.0 * is.at(n);
                    let kept = keeps(cost, declared);
                    assert_eq!(kept, is <= declared, "{constant} + {is} as {declared}");
                }
            }
        }
    }

    /// The step rule alone would let a linear cost below a large constant
    /// pass as logarithmic: from 300 to 3,000 a logarithm grows by 1.4.
    #[test]
    fn a_constant_part_does_not_hide_a_growth() {
        let cost = |n| 10_000.0 + n as f64;
        let found = excesses(&series(cost), Bound::Grows(Growth::Log), |_| {
            Tolerance::share(0.05)
        })
        .unwrap();
        let sizes: Vec<u64> = found.iter().map(|e| e.size).collect();
        assert_eq!(sizes, [3_000]);
        assert!(found[0].allowed < 11_000.0, "{found:?}");
    }

    /// Noise within the tolerance on a flat cost is no growth, whichever
    /// way it goes.
    #[test]
    fn noise_is_no_growth() {
        for [a, b, d] in [[100.0, 101.0, 104.0], [104.0, 100.0, 103.0]] {
            let cost: Series = [(30, a), (300, b), (3_000, d)].into();
            for declared in ALL {
                let found =
                    excesses(&cost, Bound::Grows(declared), |_| Tolerance::share(0.05)).unwrap();
                assert_eq!(found, [], "{declared}");
            }
        }
    }

    #[test]
    fn small_groups_say_nothing_about_growth() {
        let cost: Series = [(3, 1.0), (30, 50.0)].into();
        let bound = Bound::Grows(Growth::Constant);
        assert_eq!(excesses(&cost, bound, |_| Tolerance::share(0.05)), None);
        assert_eq!(
            excesses(&Series::new(), Bound::AtMost(2.0), |_| Tolerance::share(
                0.05
            )),
            None
        );
        let from = Bound::AtMostFrom(2.0, 1_000);
        assert_eq!(excesses(&cost, from, |_| Tolerance::share(0.05)), None);
        let above = excesses(&cost, Bound::AtMost(2.0), |_| Tolerance::share(0.05)).unwrap();
        assert_eq!(above.len(), 1); // Above at 30 workers, but held to the limit only from 30 on.
        let from = |from| {
            excesses(&cost, Bound::AtMostFrom(2.0, from), |_| {
                Tolerance::share(0.05)
            })
            .unwrap()
        };
        assert_eq!(from(30).len(), 1);
        assert_eq!(from(4), from(30));
        let up_to = |to| {
            excesses(&cost, Bound::AtMostUpTo(2.0, to), |_| {
                Tolerance::share(0.05)
            })
        };
        assert_eq!(up_to(3), Some(vec![]), "only 3 is held to it");
        assert_eq!(up_to(30).unwrap().len(), 1);
        assert_eq!(up_to(2), None, "nothing measured up to 2");
        assert_eq!(
            excesses(
                &[(3, 9.0), (30, 1.0)].into(),
                Bound::AtMostFrom(2.0, 30),
                |_| Tolerance::share(0.05)
            ),
            Some(vec![])
        );
    }

    #[test]
    fn names_are_read_back() {
        for (g, _) in Growth::NAMES {
            assert_eq!(Growth::named(&g.to_string()), Ok(g));
        }
        assert!(Growth::named("n^2").is_err());
    }

    #[test]
    fn the_exponent_is_the_slope_at_the_end() {
        let linear = exponent(&series(|n| 5.0 * n as f64)).unwrap();
        assert!((linear - 1.0).abs() < 1e-9);
        assert_eq!(exponent(&[(3, 1.0)].into()), None);
    }

    #[test]
    fn one_round_more_keeps_an_improvement_from_breaking_a_larger_size() {
        // Rounds of one crash: 300 workers one round better than 16 leave
        // 1,000 workers 15 + 4 x 0.523 = 17.1, or 18.8 with 10%, and 19.9
        // with one round more as well.
        let cost: Series = [(30, 11.0), (300, 15.0), (1_000, 19.0)].into();
        let log = Bound::Grows(Growth::Log);
        assert_eq!(
            excesses(&cost, log, |_| Tolerance::share(0.1))
                .unwrap()
                .len(),
            1
        );
        let round = Tolerance {
            share: 0.1,
            least: 1.0,
        };
        assert!(excesses(&cost, log, |_| round).unwrap().is_empty());
        // A growth faster than log n still shows.
        let linear: Series = [(30, 11.0), (300, 15.0), (1_000, 30.0)].into();
        assert!(!excesses(&linear, log, |_| round).unwrap().is_empty());
    }
}
