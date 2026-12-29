//! What whole workers cost, counted in the simulated world of
//! `noxerve-runtime` (`src/sim/tests/costs.rs`): reads the runs, takes the
//! median of the seeds, and keeps the result in `counts.json`. Of a metric
//! under `share/`, it takes the mean: in which part of the runs it was so.
//!
//! Each run names a size, a seed, and the costs it counted. A cost is a tree
//! of numbers; here it is flat, with the path as the metric's name, such as
//! `busiest bytes` or `kinds/hold.holder/frames`. What each cost promises is
//! declared next to its scenario, and comes with the runs.
//!
//! A committed value that the last runs taken in did not measure is
//! **stale**: it is kept and shown as such, and no promise is judged on it,
//! so that a size that is not counted for a while neither breaks a promise
//! nor keeps one.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::growth::{Bound, Growth, Series};

/// The numbers of one cost, by metric.
pub type Metrics = BTreeMap<String, f64>;

/// The metric that tells how many seeds the other metrics of a cost at a
/// size are the medians of.
pub const SEEDS: &str = "seeds";

/// Before a metric, the least value of its seeds, as in `least seed/frames`.
/// Not `least/`, which names the least that an operation can cost.
pub const LEAST: &str = "least seed/";

/// Before a metric, the most value of its seeds, as in `most seed/frames`.
pub const MOST: &str = "most seed/";

/// The size above which a median of several seeds keeps its least and its
/// most seed beside it. Up to 300 workers a seed of the losses is the mean
/// of four draws, and most sizes count ten seeds; above, a seed is one draw
/// of few, so that one of them can stand far from the median.
pub const SPREAD_ABOVE: u64 = 300;

/// A promise about one metric of a cost.
#[derive(Clone, Debug, PartialEq)]
pub struct Declared {
    /// The cost, such as `register, write`.
    pub cost: String,
    /// The metric, such as `bytes`.
    pub metric: String,
    /// What it promises.
    pub bound: Bound,
    /// Why it can.
    pub why: String,
    /// What has to change before the promise holds, if it is known not to.
    pub known: Option<String>,
    /// Of bytes that may grow, the count whose one item they measure.
    pub item: Option<Item>,
}

/// The count that bytes measure one item of. One item of the bytes is their
/// number over `scale` × `metric`, as one item of `list bytes` is the bytes
/// over the `lists`, or of bytes per pair the bytes over the `lists per 100
/// pairs` ÷ 100.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// The count, such as `frames` or `lists`, of the same cost.
    pub metric: String,
    /// How many items one of the count is.
    pub scale: f64,
}

/// Whether a metric counts bytes, such as `bytes`, `list bytes` or
/// `catch-up/list bytes per worker`.
pub fn is_bytes(metric: &str) -> bool {
    let last = metric.rsplit('/').next().unwrap_or(metric);
    last.split(' ').any(|word| word == "bytes")
}

/// Costs by name and size.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Counts {
    /// The costs, by name, then size.
    pub costs: BTreeMap<String, BTreeMap<u64, Metrics>>,
    /// What they promise, in the order it is declared.
    pub declared: Vec<Declared>,
    /// The sizes of each cost that the last runs taken in did not measure.
    pub stale: BTreeMap<String, BTreeSet<u64>>,
}

impl Counts {
    /// Whether the value of `cost` at size `n` is stale.
    pub fn is_stale(&self, cost: &str, n: u64) -> bool {
        self.stale.get(cost).is_some_and(|sizes| sizes.contains(&n))
    }

    /// The metric `metric` of `cost` by size, of the sizes that the last
    /// runs measured: what a promise is judged on.
    pub fn fresh(&self, cost: &str, metric: &str) -> Series {
        let series = self.series(cost, metric).into_iter();
        series.filter(|&(n, _)| !self.is_stale(cost, n)).collect()
    }

    /// The metric `metric` of `cost` by size, of the stale sizes.
    pub fn stale_series(&self, cost: &str, metric: &str) -> Series {
        let series = self.series(cost, metric).into_iter();
        series.filter(|&(n, _)| self.is_stale(cost, n)).collect()
    }

    /// The metric `metric` of `cost` by size.
    pub fn series(&self, cost: &str, metric: &str) -> Series {
        let sizes = self.costs.get(cost).into_iter().flatten();
        sizes
            .filter_map(|(&n, metrics)| Some((n, *metrics.get(metric)?)))
            .collect()
    }

    /// The median of the runs in `texts`, each a file of runs.
    pub fn of_runs(texts: &[String]) -> Result<Self, String> {
        let mut found: BTreeMap<(String, u64), BTreeMap<String, Vec<f64>>> = BTreeMap::new();
        let mut declared = Vec::new();
        for text in texts {
            let file: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
            if declared.is_empty() {
                declared = declarations(&file["declared"])?;
            }
            for run in file["runs"].as_array().ok_or("no runs")? {
                let n = run["members"].as_u64().ok_or("a run without members")?;
                for (cost, tree) in run["costs"].as_object().ok_or("a run without costs")? {
                    let metrics = found.entry((cost.clone(), n)).or_default();
                    for (metric, value) in flat(tree) {
                        if is_kept(&metric) {
                            return Err(format!(
                                "{cost}: a metric named {metric:?}, a name that the counts keep for their seeds"
                            ));
                        }
                        metrics.entry(metric).or_default().push(value);
                    }
                }
            }
        }
        let mut costs: BTreeMap<String, BTreeMap<u64, Metrics>> = BTreeMap::new();
        for ((cost, n), metrics) in found {
            // A kind of message that only some seeds have counts as none in
            // the others, wherever the kinds are, so that each median is of
            // every seed. Any other number that is missing is not known.
            let runs = metrics.values().map(Vec::len).max().unwrap_or(0);
            let mut medians = Metrics::new();
            for (metric, mut values) in metrics {
                if of_a_kind(&metric) {
                    values.resize(runs, 0.0);
                }
                let value = match metric.starts_with("share/") {
                    true => values.iter().sum::<f64>() / values.len() as f64,
                    false => {
                        spread(&mut medians, &metric, n, &values);
                        median(values)
                    }
                };
                medians.insert(metric, rounded(value));
            }
            medians.insert(SEEDS.into(), runs as f64);
            costs.entry(cost).or_default().insert(n, medians);
        }
        Ok(Self {
            costs,
            declared,
            stale: BTreeMap::new(),
        })
    }

    /// The counts in a file that [`Counts::json`] wrote.
    pub fn read(text: &str) -> Result<Self, String> {
        let file: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let mut costs: BTreeMap<String, BTreeMap<u64, Metrics>> = BTreeMap::new();
        for (cost, sizes) in file["costs"].as_object().ok_or("no costs")? {
            for (n, metrics) in sizes
                .as_object()
                .ok_or_else(|| format!("{cost}: no sizes"))?
            {
                let n = n.parse().map_err(|e| format!("{cost}, {n}: {e}"))?;
                let sizes = costs.entry(cost.clone()).or_default();
                sizes.insert(n, flat(metrics).into_iter().collect());
            }
        }
        let declared = declarations(&file["declared"])?;
        let mut stale: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
        if let Some(of) = file.get("stale").and_then(Value::as_object) {
            for (cost, sizes) in of {
                let sizes = sizes
                    .as_array()
                    .ok_or_else(|| format!("{cost}: no stale sizes"))?;
                let sizes = (sizes.iter())
                    .map(|n| {
                        n.as_u64()
                            .ok_or_else(|| format!("{cost}: a stale size {n}"))
                    })
                    .collect::<Result<_, _>>()?;
                stale.insert(cost.clone(), sizes);
            }
        }
        Ok(Self {
            costs,
            declared,
            stale,
        })
    }

    /// The file that keeps these counts.
    pub fn json(&self) -> String {
        let costs: Map<String, Value> = (self.costs.iter())
            .map(|(cost, sizes)| {
                let sizes: Map<String, Value> = (sizes.iter())
                    .map(|(n, metrics)| (n.to_string(), json!(metrics)))
                    .collect();
                (cost.clone(), sizes.into())
            })
            .collect();
        let declared: Vec<Value> = (self.declared.iter())
            .map(|d| {
                let mut entry = json!({"cost": d.cost, "metric": d.metric, "why": d.why});
                match d.bound {
                    Bound::Grows(g) => entry["grows"] = g.to_string().into(),
                    Bound::AtMost(most) => entry["at most"] = most.into(),
                    Bound::AtMostFrom(most, from) => {
                        entry["at most"] = most.into();
                        entry["from"] = from.into();
                    }
                    Bound::AtMostUpTo(most, to) => {
                        entry["at most"] = most.into();
                        entry["to"] = to.into();
                    }
                }
                if let Some(known) = &d.known {
                    entry["known"] = known.clone().into();
                }
                if let Some(item) = &d.item {
                    entry["item"] = item.metric.clone().into();
                    if item.scale != 1.0 {
                        entry["item scale"] = item.scale.into();
                    }
                }
                entry
            })
            .collect();
        let mut file = json!({"costs": costs, "declared": declared});
        if !self.stale.is_empty() {
            file["stale"] = json!(self.stale);
        }
        serde_json::to_string_pretty(&file).expect("JSON") + "\n"
    }

    /// Takes in the counts of new runs, `other`, as [`Counts::update`]
    /// does: a size of a cost that `other` measured is fresh, and one that
    /// only these counts have is stale from now on.
    pub fn renew(&mut self, other: Self) {
        for (cost, sizes) in &self.costs {
            let measured = other.costs.get(cost);
            let stale = self.stale.entry(cost.clone()).or_default();
            for &n in sizes.keys() {
                match measured.is_some_and(|m| m.contains_key(&n)) {
                    true => stale.remove(&n),
                    false => stale.insert(n),
                };
            }
        }
        self.stale.retain(|_, sizes| !sizes.is_empty());
        self.update(other);
    }

    /// Adds the sizes that only `other` has, and takes its values and
    /// promises where both have them.
    pub fn update(&mut self, other: Self) {
        for (cost, sizes) in other.costs {
            self.costs.entry(cost).or_default().extend(sizes);
        }
        // In the place of the old ones, so that the tables keep their order.
        let old = |d: &Declared| other.declared.iter().any(|o| o.cost == d.cost);
        let first = self.declared.iter().position(old);
        let first = first.unwrap_or(self.declared.len());
        self.declared.retain(|d| !old(d));
        self.declared.splice(first..first, other.declared);
    }
}

/// The value of each seed, by cost, metric and size: what a median was
/// taken of.
pub type BySeed = BTreeMap<(String, String, u64), Vec<(u64, f64)>>;

/// The values of each seed in the runs in `texts`, each a file of runs.
pub fn by_seed(texts: &[String]) -> Result<BySeed, String> {
    let mut found = BySeed::new();
    for text in texts {
        let file: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        for run in file["runs"].as_array().ok_or("no runs")? {
            let n = run["members"].as_u64().ok_or("a run without members")?;
            let seed = run["seed"].as_u64().ok_or("a run without a seed")?;
            for (cost, tree) in run["costs"].as_object().ok_or("a run without costs")? {
                for (metric, value) in flat(tree) {
                    let values = found.entry((cost.clone(), metric, n)).or_default();
                    values.push((seed, rounded(value)));
                }
            }
        }
    }
    for values in found.values_mut() {
        values.sort_by_key(|&(seed, _)| seed);
    }
    Ok(found)
}

/// The values of each seed of `metric` of `cost`, at each size, as text:
/// `at 30: 10.28, 10.68 (seeds 1, 2)`.
pub fn seeds_of(found: &BySeed, cost: &str, metric: &str) -> String {
    let sizes = found
        .iter()
        .filter(|((c, m, _), _)| c == cost && m == metric);
    let text = sizes.map(|((_, _, n), values)| format!("at {n}: {}", listed(values)));
    text.collect::<Vec<_>>().join("; ")
}

/// The values of each seed of `metric` of `cost` at size `n`, as text, if
/// there are several, such as `4, 1, 2 (seeds 1, 2, 3)`.
pub fn seeds_at(found: &BySeed, cost: &str, metric: &str, n: u64) -> Option<String> {
    let values = found.get(&(cost.to_string(), metric.to_string(), n))?;
    (values.len() > 1).then(|| listed(values))
}

/// Keeps the least and the most of `values`, the seeds of `metric` at size
/// `n`, beside its median, above [`SPREAD_ABOVE`] workers and if there are
/// several. Kinds of message and shares are for people, and keep none.
pub(crate) fn spread(metrics: &mut Metrics, metric: &str, n: u64, values: &[f64]) {
    let told = ["before/", "share/"];
    let told = of_a_kind(metric) || told.iter().any(|p| metric.starts_with(p));
    if n <= SPREAD_ABOVE || values.len() < 2 || told {
        return;
    }
    let least = values.iter().copied().fold(f64::INFINITY, f64::min);
    let most = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    metrics.insert(format!("{LEAST}{metric}"), rounded(least));
    metrics.insert(format!("{MOST}{metric}"), rounded(most));
}

/// Whether `metric` counts one kind of message, as `kinds/hold.ask/frames`
/// or `undelivered/kinds/hold.ask/frames` do.
pub fn of_a_kind(metric: &str) -> bool {
    metric.starts_with("kinds/") || metric.contains("/kinds/")
}

/// Whether the counts name `metric` themselves, for the number of seeds or
/// the least and the most of them, so that no run may count it.
fn is_kept(metric: &str) -> bool {
    metric == SEEDS || metric.starts_with(LEAST) || metric.starts_with(MOST)
}

/// The metric whose least or most seed `metric` is, or `metric` itself.
pub fn spread_of(metric: &str) -> &str {
    let of = metric.strip_prefix(LEAST);
    of.or_else(|| metric.strip_prefix(MOST)).unwrap_or(metric)
}

/// Values by seed, without separators of thousands, so that the commas
/// part only the seeds, as in `1873, 2288 (seeds 1, 2)`.
fn listed(values: &[(u64, f64)]) -> String {
    let numbers: Vec<String> = values.iter().map(|(_, v)| v.to_string()).collect();
    let seeds: Vec<String> = values.iter().map(|(s, _)| s.to_string()).collect();
    format!("{} (seeds {})", numbers.join(", "), seeds.join(", "))
}

fn declarations(list: &Value) -> Result<Vec<Declared>, String> {
    let list = list.as_array().ok_or("nothing is declared")?;
    let text = |v: &Value, name: &str| {
        let found = v[name].as_str().map(str::to_string);
        found.ok_or_else(|| format!("a declaration without {name:?}: {v}"))
    };
    list.iter()
        .map(|v| {
            let declared = Declared {
                cost: text(v, "cost")?,
                metric: text(v, "metric")?,
                bound: match (v["at most"].as_f64(), v["from"].as_u64(), v["to"].as_u64()) {
                    (Some(most), Some(from), _) => Bound::AtMostFrom(most, from),
                    (Some(most), None, Some(to)) => Bound::AtMostUpTo(most, to),
                    (Some(most), None, None) => Bound::AtMost(most),
                    (None, ..) => Bound::Grows(Growth::named(&text(v, "grows")?)?),
                },
                why: text(v, "why")?,
                known: v["known"].as_str().map(str::to_string),
                item: v["item"].as_str().map(|metric| Item {
                    metric: metric.to_string(),
                    scale: v["item scale"].as_f64().unwrap_or(1.0),
                }),
            };
            itemized(&declared).map(|()| declared)
        })
        .collect()
}

/// Whether a declaration names the count of its bytes as it must: bytes
/// that may grow name a count, so that the judge knows one item of them,
/// and nothing else names one.
fn itemized(declared: &Declared) -> Result<(), String> {
    let Declared { cost, metric, .. } = declared;
    let grows = matches!(declared.bound, Bound::Grows(_));
    match &declared.item {
        None if grows && is_bytes(metric) => Err(format!(
            "{cost}: {metric} may grow, and names no count that its bytes measure one item of"
        )),
        Some(item) if !grows || !is_bytes(metric) => Err(format!(
            "{cost}: {metric} names a count, {}, and only bytes that may grow name one",
            item.metric
        )),
        Some(item) if is_bytes(&item.metric) || item.scale <= 0.0 => Err(format!(
            "{cost}: {metric} names {} × {}, which is no count",
            item.scale, item.metric
        )),
        _ => Ok(()),
    }
}

/// The numbers in a tree, each named by its path.
fn flat(tree: &Value) -> Vec<(String, f64)> {
    fn walk(path: &str, tree: &Value, out: &mut Vec<(String, f64)>) {
        if let Some(value) = tree.as_f64() {
            out.push((path.to_string(), value));
        }
        for (name, below) in tree.as_object().into_iter().flatten() {
            let path = match path {
                "" => name.clone(),
                path => format!("{path}/{name}"),
            };
            walk(&path, below, out);
        }
    }
    let mut out = Vec::new();
    walk("", tree, &mut out);
    out
}

pub(crate) fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    match n % 2 {
        _ if n == 0 => 0.0,
        1 => values[n / 2],
        _ => f64::midpoint(values[n / 2 - 1], values[n / 2]),
    }
}

/// Five digits that count, so that the file stays small.
pub(crate) fn rounded(value: f64) -> f64 {
    format!("{value:.4e}").parse().expect("a number")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(members: u64, seed: u64, frames: f64, extra: Value) -> Value {
        let mut cost = json!({"frames": frames, "busiest": {"frames": 2.0 * frames}});
        cost["undelivered"] = json!({"frames": 0, "kinds": extra.clone()});
        cost["kinds"] = extra;
        cost["share"] = json!({"wrong": u64::from(seed == 2)});
        json!({"members": members, "seed": seed, "costs": {"a call": cost}})
    }

    fn file() -> String {
        let runs = [
            run(3, 1, 4.0, json!({})),
            run(3, 2, 1.0, json!({})),
            run(3, 3, 2.0, json!({"x": {"frames": 5}})),
            run(30, 1, 7.0, json!({})),
        ];
        let declared = json!([
            {"cost": "a call", "metric": "frames", "grows": "log n", "why": "it does"},
            {"cost": "a call", "metric": "busiest/frames", "at most": 2.0, "why": "shared", "known": "t"},
            {"cost": "a call", "metric": "both", "at most": 0.0, "from": 30, "why": "stops"},
        ]);
        json!({"runs": runs, "declared": declared}).to_string()
    }

    #[test]
    fn takes_the_median_of_the_seeds() {
        let counts = Counts::of_runs(&[file()]).unwrap();
        let frames = counts.series("a call", "frames");
        assert_eq!(frames, [(3, 2.0), (30, 7.0)].into());
        let busiest = counts.series("a call", "busiest/frames");
        assert_eq!(busiest, [(3, 4.0), (30, 14.0)].into());
        // One seed of three.
        assert_eq!(counts.series("a call", "share/wrong")[&3], 0.33333);
        // Only one seed of three sent any.
        assert_eq!(counts.series("a call", "kinds/x/frames"), [(3, 0.0)].into());
        // Wherever the kinds are.
        let undelivered = counts.series("a call", "undelivered/kinds/x/frames");
        assert_eq!(undelivered, [(3, 0.0)].into());
        assert_eq!(counts.declared[0].bound, Bound::Grows(Growth::Log));
        assert_eq!(counts.declared[1].known.as_deref(), Some("t"));
        assert_eq!(counts.declared[2].bound, Bound::AtMostFrom(0.0, 30));
        // How many seeds each size's medians are of.
        assert_eq!(counts.series("a call", SEEDS), [(3, 3.0), (30, 1.0)].into());
    }

    #[test]
    fn keeps_the_least_and_the_most_seed_above_300_workers() {
        let run = |members: u64, seed: u64, frames: f64| {
            json!({"members": members, "seed": seed, "costs": {"a call": {
                "frames": frames, "kinds": {"x": {"frames": frames}}, "share": {"wrong": 0.0},
            }}})
        };
        let runs = [
            run(300, 1, 4.0),
            run(300, 2, 9.0),
            run(1000, 1, 4.0),
            run(1000, 2, 1.0),
            run(1000, 3, 9.0),
            run(3000, 1, 5.0),
        ];
        let file = json!({"runs": runs, "declared": []}).to_string();
        let counts = Counts::of_runs(&[file]).unwrap();
        let at = |n: u64| &counts.costs["a call"][&n];
        assert_eq!(at(1000)["frames"], 4.0);
        assert_eq!(at(1000)["least seed/frames"], 1.0);
        assert_eq!(at(1000)["most seed/frames"], 9.0);
        // Not up to 300 workers, nor of one seed, kinds or shares.
        assert!(!at(300).contains_key("least seed/frames"));
        assert!(!at(3000).contains_key("least seed/frames"));
        assert!(!at(1000).contains_key("least seed/kinds/x/frames"));
        assert!(!at(1000).contains_key("least seed/share/wrong"));
        assert_eq!(spread_of("least seed/frames"), "frames");
        assert_eq!(spread_of("most seed/rounds/known"), "rounds/known");
        assert_eq!(spread_of("frames"), "frames");
    }

    #[test]
    fn refuses_a_metric_named_as_the_counts_name_their_seeds() {
        for name in [SEEDS, "least seed/frames", "most seed/frames"] {
            let mut cost = Map::new();
            cost.insert(name.to_string(), json!(2));
            let runs = [json!({"members": 3, "seed": 1, "costs": {"a call": cost}})];
            let file = json!({"runs": runs, "declared": []}).to_string();
            let refused = Counts::of_runs(&[file]).unwrap_err();
            assert!(refused.contains(&format!("{name:?}")), "{refused}");
        }
    }

    #[test]
    fn keeps_each_seed() {
        let found = by_seed(&[file()]).unwrap();
        let text = seeds_of(&found, "a call", "frames");
        assert_eq!(text, "at 3: 4, 1, 2 (seeds 1, 2, 3); at 30: 7 (seeds 1)");
        let at = seeds_at(&found, "a call", "frames", 3);
        assert_eq!(at.as_deref(), Some("4, 1, 2 (seeds 1, 2, 3)"));
        // One seed is no spread.
        assert_eq!(seeds_at(&found, "a call", "frames", 30), None);
    }

    /// Bytes that may grow name the count whose one item they measure, in
    /// the committed counts as in every declaration read; nothing else
    /// names one.
    #[test]
    fn every_byte_promise_that_may_grow_names_its_count() {
        let committed = Counts::read(include_str!("../counts.json")).unwrap();
        let bytes = (committed.declared.iter())
            .filter(|d| matches!(d.bound, Bound::Grows(_)) && is_bytes(&d.metric));
        for declared in bytes {
            assert!(declared.item.is_some(), "{declared:?}");
        }
        let promise = |metric: &str, bound: Value, item: Option<&str>| {
            let mut promise = json!({"cost": "a call", "metric": metric, "why": "it does"});
            let key = if bound.is_string() {
                "grows"
            } else {
                "at most"
            };
            promise[key] = bound;
            if let Some(item) = item {
                promise["item"] = item.into();
            }
            declarations(&json!([promise]))
        };
        let grows = || json!("log n");
        assert!(promise("bytes", grows(), Some("frames")).is_ok());
        assert!(promise("catch-up/list bytes per worker", grows(), None).is_err());
        assert!(promise("bytes", grows(), None).is_err());
        assert!(promise("bytes", json!(2.0), None).is_ok());
        assert!(promise("bytes", json!(2.0), Some("frames")).is_err());
        assert!(promise("frames", grows(), Some("rounds")).is_err());
        assert!(promise("bytes", grows(), Some("list bytes")).is_err());
        assert!(!is_bytes("busiest/frames"));
        assert!(is_bytes("balance/bytes") && is_bytes("list bytes per pair"));
    }

    #[test]
    fn the_file_is_read_back() {
        let counts = Counts::of_runs(&[file()]).unwrap();
        assert_eq!(Counts::read(&counts.json()).unwrap(), counts);
    }

    #[test]
    fn an_update_keeps_the_other_sizes() {
        let mut counts = Counts::of_runs(&[file()]).unwrap();
        let mut newer = counts.clone();
        newer.costs.get_mut("a call").unwrap().remove(&30);
        newer
            .costs
            .get_mut("a call")
            .unwrap()
            .get_mut(&3)
            .unwrap()
            .insert("frames".into(), 9.0);
        counts.update(newer);
        let frames = counts.series("a call", "frames");
        assert_eq!(frames, [(3, 9.0), (30, 7.0)].into());
        assert!(counts.stale.is_empty());
    }

    #[test]
    fn a_size_the_new_runs_did_not_measure_is_stale() {
        let mut counts = Counts::of_runs(&[file()]).unwrap();
        let mut newer = counts.clone();
        newer.costs.get_mut("a call").unwrap().remove(&30);
        counts.renew(newer.clone());
        assert!(counts.is_stale("a call", 30) && !counts.is_stale("a call", 3));
        assert_eq!(counts.fresh("a call", "frames"), [(3, 2.0)].into());
        assert_eq!(counts.stale_series("a call", "frames"), [(30, 7.0)].into());
        // Kept in the file.
        assert_eq!(Counts::read(&counts.json()).unwrap(), counts);
        // Fresh again once a run measures it.
        let all = Counts::of_runs(&[file()]).unwrap();
        counts.renew(all);
        assert!(counts.stale.is_empty());
        assert!(!counts.json().contains("stale"));
    }
}
