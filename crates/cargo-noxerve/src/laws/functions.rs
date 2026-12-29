//! The checks of `read-only` and `idempotent` functions.
//!
//! A walk of [`ROUNDS`] rounds: in each, every `read-only` function, then
//! every `idempotent` one, in the order of their keys, takes the round's
//! input. A `read-only` function runs twice on one state, and both runs
//! must give the same result. An `idempotent` one runs once, then again,
//! and both runs must give the same result and leave the same state: the
//! same entries in every declared `map`, and the same answers from every
//! `read-only` function on its [`PROBES`] probe inputs. Its runs are what
//! moves the state that later rounds start from. A `once` function is
//! never run: nothing licenses running it twice, so nothing is compared.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_pkg::Law;
use noxerve_runtime::Value;

use super::draw::{Stream, Values};
use super::same::{Outcome, same, same_outcome, show, show_args, show_outcome};
use super::{Check, Function, Report, Scratch};

/// The rounds of the walk.
pub(crate) const ROUNDS: u64 = 8;
/// The probe inputs of each `read-only` function, which observe the state
/// after each run of an `idempotent` one.
pub(crate) const PROBES: u64 = 3;

/// What the service shows of its state: every declared map's entries, and
/// what each `read-only` function answers to each of its probes.
struct Seen {
    maps: BTreeMap<String, Vec<(Vec<u8>, Value)>>,
    reads: BTreeMap<(usize, u64), Outcome>,
}

/// One difference between two [`Seen`]: where, and what each side shows.
struct Difference {
    what: String,
    this: String,
    other: String,
    /// The function whose read differs, if it is a read.
    read: Option<usize>,
}

impl Seen {
    /// The first difference from `other`, among the reads both made.
    fn differs(
        &self,
        other: &Seen,
        functions: &[&Function],
        probes: &[Vec<Vec<Value>>],
    ) -> Option<Difference> {
        for (name, entries) in &self.maps {
            let theirs = other.maps.get(name).map(Vec::as_slice).unwrap_or_default();
            let ours: BTreeMap<&[u8], &Value> =
                entries.iter().map(|(k, v)| (k.as_slice(), v)).collect();
            let theirs: BTreeMap<&[u8], &Value> =
                theirs.iter().map(|(k, v)| (k.as_slice(), v)).collect();
            for key in ours.keys().chain(theirs.keys()).collect::<BTreeSet<_>>() {
                let (a, b) = (ours.get(key), theirs.get(key));
                let differ = match (a, b) {
                    (Some(a), Some(b)) => !same(a, b),
                    _ => true,
                };
                if differ {
                    let side = |v: Option<&&Value>| v.map_or("nothing".into(), |v| show(v));
                    return Some(Difference {
                        what: format!("map `{name}` at key {}", show_key(key)),
                        this: side(a),
                        other: side(b),
                        read: None,
                    });
                }
            }
        }
        for (&(i, p), a) in &self.reads {
            let Some(b) = other.reads.get(&(i, p)) else {
                continue;
            };
            if !same_outcome(a, b) {
                return Some(Difference {
                    what: format!(
                        "`{}`{}",
                        functions[i].key,
                        show_args(&probes[i][p as usize])
                    ),
                    this: show_outcome(a),
                    other: show_outcome(b),
                    read: Some(i),
                });
            }
        }
        None
    }
}

fn show_key(key: &[u8]) -> String {
    match std::str::from_utf8(key) {
        Ok(text) => format!("{text:?}"),
        Err(_) => show(&Value::Bytes(key.to_vec())),
    }
}

/// Runs the walk over `functions`, which are `read-only` or `idempotent`
/// and whose parameters can be drawn. Returns the refusal of the first law
/// broken, if one is.
pub(crate) async fn check(
    s: &mut Scratch,
    functions: &[&Function],
    values: &Values<'_>,
    report: &mut Report,
) -> Option<String> {
    let seed = report.seed;
    let mut order: Vec<usize> = (0..functions.len())
        .filter(|&i| functions[i].law == Law::ReadOnly)
        .collect();
    order.extend((0..functions.len()).filter(|&i| functions[i].law == Law::Idempotent));
    let probes: Vec<Vec<Vec<Value>>> = functions
        .iter()
        .map(|f| match f.law {
            Law::ReadOnly => (0..PROBES)
                .map(|p| {
                    let mut draws = Stream::new(&seed, &format!("probe {}", f.key), p);
                    values.args(&f.params, &mut draws)
                })
                .collect(),
            _ => Vec::new(),
        })
        .collect();
    let mut gone: BTreeMap<usize, String> = BTreeMap::new();
    for round in 0..ROUNDS {
        for &i in &order {
            if gone.contains_key(&i) {
                continue;
            }
            let f = functions[i];
            let args = values.args(&f.params, &mut Stream::new(&seed, &f.key, round));
            let checked = match f.law {
                Law::ReadOnly => read_only(s, f, &args).await,
                _ => idempotent(s, functions, i, &args, &probes, &mut gone).await,
            };
            match checked {
                Ok(()) => {}
                Err(Check::Unknown(why)) => {
                    gone.insert(i, why);
                }
                Err(Check::Broken(refusal)) => return Some(refusal),
            }
        }
    }
    for (i, f) in functions.iter().enumerate() {
        match gone.remove(&i) {
            Some(why) => report.not_checked.push((f.key.clone(), why)),
            None => report.checked.push((f.key.clone(), f.law.to_string())),
        }
    }
    None
}

async fn read_only(s: &mut Scratch, f: &Function, args: &[Value]) -> Result<(), Check> {
    let first = s.call(f, args).await?;
    let second = s.call(f, args).await?;
    if same_outcome(&first, &second) {
        return Ok(());
    }
    Err(Check::Broken(format!(
        "`{}` is declared read-only, but two runs on one state gave different results\n    \
         arguments:  {}\n    first run:  {}\n    second run: {}",
        f.key,
        show_args(args),
        show_outcome(&first),
        show_outcome(&second)
    )))
}

async fn idempotent(
    s: &mut Scratch,
    functions: &[&Function],
    i: usize,
    args: &[Value],
    probes: &[Vec<Vec<Value>>],
    gone: &mut BTreeMap<usize, String>,
) -> Result<(), Check> {
    let f = functions[i];
    let once = s.call(f, args).await?;
    let after_once = observe(s, functions, probes, gone).await?;
    let twice = s.call(f, args).await?;
    let after_twice = observe(s, functions, probes, gone).await?;
    if !same_outcome(&once, &twice) {
        return Err(Check::Broken(format!(
            "`{}` is declared idempotent, but its second run gave another result than its first\n    \
             arguments:  {}\n    first run:  {}\n    second run: {}",
            f.key,
            show_args(args),
            show_outcome(&once),
            show_outcome(&twice)
        )));
    }
    let Some(d) = after_once.differs(&after_twice, functions, probes) else {
        return Ok(());
    };
    // A read that answers two ways on one state is at fault itself.
    let again = observe(s, functions, probes, gone).await?;
    if let Some(d) = after_twice.differs(&again, functions, probes)
        && let Some(r) = d.read
    {
        return Err(Check::Broken(format!(
            "`{}` is declared read-only, but two runs on one state gave different results\n    \
             arguments:  {}\n    first run:  {}\n    second run: {}",
            functions[r].key,
            d.what
                .trim_start_matches(&format!("`{}`", functions[r].key)),
            d.this,
            d.other
        )));
    }
    Err(Check::Broken(format!(
        "`{}` is declared idempotent, but two runs leave another state than one\n    \
         arguments:      {}\n    where:          {}\n    after one run:  {}\n    after two runs: {}",
        f.key,
        show_args(args),
        d.what,
        d.this,
        d.other
    )))
}

/// What the service shows of its state now. A read the scratch worker
/// cannot run takes its function out of the walk.
async fn observe(
    s: &mut Scratch,
    functions: &[&Function],
    probes: &[Vec<Vec<Value>>],
    gone: &mut BTreeMap<usize, String>,
) -> Result<Seen, Check> {
    let maps = s.maps().await?;
    let mut reads = BTreeMap::new();
    for (i, inputs) in probes.iter().enumerate() {
        for (p, args) in inputs.iter().enumerate() {
            if gone.contains_key(&i) {
                break;
            }
            match s.call(functions[i], args).await {
                Ok(outcome) => {
                    reads.insert((i, p as u64), outcome);
                }
                Err(Check::Unknown(why)) => {
                    gone.insert(i, why);
                }
                Err(broken) => return Err(broken),
            }
        }
    }
    Ok(Seen { maps, reads })
}
