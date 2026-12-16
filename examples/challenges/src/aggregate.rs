//! # 8. Scatter-gather aggregation
//!
//! **Problem.** Readings are spread over the workers; a query asks for
//! their count, sum, smallest and largest. Each worker summarizes the
//! readings it is responsible for, and the caller combines the parts.
//!
//! **Property.** The answer is exact, or it says which part is missing; it
//! is never silently wrong. In particular, a reading summarized by two
//! workers, while their views disagree on who is responsible, counts once.
//!
//! **Solution.** A broadcast of `agg.part` to every other worker, the
//! caller's own part, and a reduction by a declared monoid. The parts
//! arrive in any order and may overlap, so the combiner must be
//! commutative and idempotent: the parts are keyed by reading
//! ([`Part`], a union of maps, a lattice), and the statistics
//! ([`Stats`], a commutative monoid) are computed from the union at the
//! end. Summing [`Stats`] directly is shown too: it double counts.

use std::collections::BTreeMap;

use noxerve_runtime::{Failure, Functions, Law, Reply, Value, Worker, WorkerBuilder};

use crate::values::int;

/// The map the readings live in.
pub const READINGS: &str = "readings";

/// A combiner and its laws. `combine` must be associative, with
/// `identity` as its identity element; the marker traits state more.
pub trait Monoid: Sized {
    /// The identity.
    fn identity() -> Self;
    /// Combines two parts.
    fn combine(self, other: Self) -> Self;
    /// Combines any number of parts, in the order given.
    fn reduce(parts: impl IntoIterator<Item = Self>) -> Self {
        parts.into_iter().fold(Self::identity(), Self::combine)
    }
}

/// `combine` is commutative: parts may arrive in any order.
pub trait Commutative: Monoid {}

/// `combine` is idempotent: a part may arrive twice.
pub trait Idempotent: Monoid {}

/// Count, sum, smallest and largest: a commutative monoid, not idempotent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    /// How many readings.
    pub count: u64,
    /// Their sum.
    pub sum: i64,
    /// The smallest.
    pub min: i64,
    /// The largest.
    pub max: i64,
}

impl Monoid for Stats {
    fn identity() -> Self {
        Stats {
            count: 0,
            sum: 0,
            min: i64::MAX,
            max: i64::MIN,
        }
    }
    fn combine(self, o: Self) -> Self {
        Stats {
            count: self.count + o.count,
            sum: self.sum.wrapping_add(o.sum),
            min: self.min.min(o.min),
            max: self.max.max(o.max),
        }
    }
}
impl Commutative for Stats {}

/// Readings by key: union of maps, a lattice (each key has one value).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Part(pub BTreeMap<String, i64>);

impl Monoid for Part {
    fn identity() -> Self {
        Part::default()
    }
    fn combine(mut self, o: Self) -> Self {
        self.0.extend(o.0);
        self
    }
}
impl Commutative for Part {}
impl Idempotent for Part {}

impl Part {
    /// The statistics of the readings in the part.
    pub fn stats(&self) -> Stats {
        Stats::reduce(self.0.values().map(|&v| Stats {
            count: 1,
            sum: v,
            min: v,
            max: v,
        }))
    }
}

/// Reduces parts that arrive in any order and may repeat: only a
/// combiner that states both laws.
pub fn gather<M: Commutative + Idempotent>(parts: impl IntoIterator<Item = M>) -> M {
    M::reduce(parts)
}

/// Declares the readings and the function that summarizes a worker's part.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.map(READINGS).functions(Functions::new().add_with(
        "agg.part",
        Law::ReadOnly,
        |req| async move {
            let part = part(&req.worker).await?;
            Ok(Reply::new(Value::Map(
                part.0
                    .into_iter()
                    .map(|(k, v)| (k, Value::Int(v)))
                    .collect(),
            )))
        },
    ))
}

/// The readings `worker` is responsible for, by its view.
pub async fn part(worker: &Worker) -> Result<Part, Failure> {
    let readings = worker.map(READINGS)?;
    let mut part = Part::default();
    let mut after: Option<Vec<u8>> = None;
    loop {
        let page = readings.keys(b"", after.as_deref(), 256).await?;
        for key in &page.keys {
            if worker.place(key, 1).first() == Some(&worker.id())
                && let Some(r) = readings.get(key).await?
            {
                part.0
                    .insert(String::from_utf8_lossy(key).into_owned(), int(&r.value)?);
            }
        }
        match page.next {
            Some(next) => after = Some(next),
            None => return Ok(part),
        }
    }
}

/// What a query found.
#[derive(Debug)]
pub struct Answer {
    /// The statistics of the readings found.
    pub stats: Stats,
    /// Workers whose part did not come back.
    pub missing: Vec<u64>,
}

/// Asks every worker for its part, and combines them.
pub async fn query(worker: &Worker) -> Result<Answer, Failure> {
    let mut parts = vec![part(worker).await?];
    let mut missing = Vec::new();
    for (from, answer) in worker.broadcast("agg.part", vec![], vec![]).await {
        match answer {
            Ok(r) => parts.push(part_of(&r.value)?),
            Err(_) => missing.push(from),
        }
    }
    Ok(Answer {
        stats: gather(parts).stats(),
        missing,
    })
}

fn part_of(v: &Value) -> Result<Part, Failure> {
    match v {
        Value::Map(m) => Ok(Part(
            m.iter()
                .map(|(k, v)| Ok((k.clone(), int(v)?)))
                .collect::<Result<_, Failure>>()?,
        )),
        other => Err(crate::values::invalid("a part", other)),
    }
}
