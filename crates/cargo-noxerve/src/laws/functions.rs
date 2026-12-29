//! The checks of `read-only` and `idempotent` functions.
//!
//! The walk has [`ROUNDS`] rounds. In each, every `read-only` function,
//! then every `idempotent` one, in the order of their keys, takes the
//! round's input. A `read-only` function runs twice on one state, and both
//! runs must give the same result. An `idempotent` one runs once, then
//! again, and both runs must give the same result and leave the same
//! state, as [`super::state`] reads it, and the same answers from every
//! `read-only` function on its [`PROBES`] probe inputs. Its runs are what
//! moves the state that later rounds start from. A `once` function is
//! never run, since nothing licenses running it twice, so nothing is
//! compared.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_pkg::Law;
use noxerve_runtime::Value;

use super::draw::{Stream, Values};
use super::same::{Outcome, Verdict, compare_outcomes, show_args, show_outcome};
use super::state::{State, compare_entries, show_entry};
use super::{Check, Function, Report, Scratch};

/// The rounds of the walk.
pub(crate) const ROUNDS: u64 = 8;
/// The probe inputs of each `read-only` function, which observe the state
/// after each run of an `idempotent` one.
pub(crate) const PROBES: u64 = 3;

/// What the service shows, its state and what each `read-only` function
/// answers to each of its probes.
struct Seen {
    state: State,
    reads: BTreeMap<(usize, u64), Outcome>,
}

/// One difference between two [`Seen`], where it is and what each side
/// shows.
struct Difference {
    what: String,
    this: String,
    other: String,
    /// The function whose read differs, if it is a read.
    read: Option<usize>,
}

/// Why two [`Seen`] cannot be told the same or different.
const CALLABLES: &str = "holds callables of other names than before, and the checks cannot tell \
                         whether they do the same";

impl Seen {
    /// The first difference from `other`, among the reads both made, or
    /// why the two cannot be compared.
    fn differs(
        &self,
        other: &Seen,
        functions: &[&Function],
        probes: &[Vec<Vec<Value>>],
    ) -> Result<Option<Difference>, String> {
        let wheres: BTreeSet<&String> = self.state.keys().chain(other.state.keys()).collect();
        for at in wheres {
            let (a, b) = (self.state.get(at), other.state.get(at));
            match compare_entries(a, b) {
                Verdict::Same => {}
                Verdict::Unknown => return Err(format!("{at} {CALLABLES}")),
                Verdict::Differ => {
                    return Ok(Some(Difference {
                        what: at.clone(),
                        this: show_entry(a),
                        other: show_entry(b),
                        read: None,
                    }));
                }
            }
        }
        for (&(i, p), a) in &self.reads {
            let Some(b) = other.reads.get(&(i, p)) else {
                continue;
            };
            let what = format!(
                "`{}`{}",
                functions[i].key,
                show_args(&probes[i][p as usize])
            );
            match compare_outcomes(a, b) {
                Verdict::Same => {}
                Verdict::Unknown => return Err(format!("{what} {CALLABLES}")),
                Verdict::Differ => {
                    return Ok(Some(Difference {
                        what,
                        this: show_outcome(a),
                        other: show_outcome(b),
                        read: Some(i),
                    }));
                }
            }
        }
        Ok(None)
    }
}

/// Every text and byte string in `v`, the keys a function may be given.
fn keys_in(v: &Value, out: &mut BTreeSet<Vec<u8>>) {
    match v {
        Value::Text(t) => {
            out.insert(t.as_bytes().to_vec());
        }
        Value::Bytes(b) => {
            out.insert(b.clone());
        }
        Value::List(items) => items.iter().for_each(|v| keys_in(v, out)),
        Value::Map(entries) => entries.values().for_each(|v| keys_in(v, out)),
        _ => {}
    }
}

/// Runs the walk over `functions`, which are `read-only` or `idempotent`
/// and whose parameters can be drawn. Returns what ended it early, the
/// refusal of the first law broken or the call that could not run, if
/// anything did.
pub(crate) async fn check(
    s: &mut Scratch,
    functions: &[&Function],
    values: &Values<'_>,
    report: &mut Report,
) -> Option<Check> {
    let seed = report.seed;
    let mut gone: BTreeMap<usize, String> = BTreeMap::new();
    let mut order: Vec<usize> = (0..functions.len())
        .filter(|&i| functions[i].law == Law::ReadOnly)
        .collect();
    order.extend((0..functions.len()).filter(|&i| functions[i].law == Law::Idempotent));
    let draw =
        |f: &Function, round: u64| values.args(&f.params, &mut Stream::new(&seed, &f.key, round));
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
    // The keys a register is read at, every one a function is given.
    for f in functions {
        for round in 0..ROUNDS {
            draw(f, round).iter().for_each(|v| keys_in(v, &mut s.keys));
        }
    }
    for v in probes.iter().flatten().flatten() {
        keys_in(v, &mut s.keys);
    }
    for round in 0..ROUNDS {
        for &i in &order {
            if gone.contains_key(&i) {
                continue;
            }
            let f = functions[i];
            let args = draw(f, round);
            let checked = match f.law {
                Law::ReadOnly => read_only(s, f, &args).await,
                _ => idempotent(s, functions, i, &args, &probes, &mut gone).await,
            };
            match checked {
                Ok(()) => {}
                Err(Check::Unknown(why)) => {
                    gone.insert(i, why);
                }
                Err(ended) => {
                    for (i, why) in gone {
                        report.not_checked.push((functions[i].key.clone(), why));
                    }
                    return Some(ended);
                }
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
    match compare_outcomes(&first, &second) {
        Verdict::Same => Ok(()),
        Verdict::Unknown => Err(Check::Unknown(format!(
            "its two runs on {} gave callables of different names, and the checks cannot \
             tell whether they do the same",
            show_args(args)
        ))),
        Verdict::Differ => Err(Check::Broken(format!(
            "`{}` is declared read-only, but two runs on one state gave different results\n    \
             arguments:  {}\n    first run:  {}\n    second run: {}",
            f.key,
            show_args(args),
            show_outcome(&first),
            show_outcome(&second)
        ))),
    }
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
    match compare_outcomes(&once, &twice) {
        Verdict::Same => {}
        Verdict::Unknown => {
            return Err(Check::Unknown(format!(
                "its two runs on {} gave callables of different names, and the checks cannot \
                 tell whether they do the same",
                show_args(args)
            )));
        }
        Verdict::Differ => {
            return Err(Check::Broken(format!(
                "`{}` is declared idempotent, but its second run gave another result than its \
                 first\n    arguments:  {}\n    first run:  {}\n    second run: {}",
                f.key,
                show_args(args),
                show_outcome(&once),
                show_outcome(&twice)
            )));
        }
    }
    let unknown =
        |why: String| Check::Unknown(format!("after its runs on {}, {why}", show_args(args)));
    let Some(d) = after_once
        .differs(&after_twice, functions, probes)
        .map_err(unknown)?
    else {
        return Ok(());
    };
    // A read that answers two ways on one state is at fault itself.
    let again = observe(s, functions, probes, gone).await?;
    if let Ok(Some(d)) = after_twice.differs(&again, functions, probes)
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

/// What the service shows now. A read whose answers cannot be compared
/// takes its function out of the walk.
async fn observe(
    s: &mut Scratch,
    functions: &[&Function],
    probes: &[Vec<Vec<Value>>],
    gone: &mut BTreeMap<usize, String>,
) -> Result<Seen, Check> {
    let state = s.state().await?;
    let mut reads = BTreeMap::new();
    for (i, inputs) in probes.iter().enumerate() {
        if gone.contains_key(&i) {
            continue;
        }
        for (p, args) in inputs.iter().enumerate() {
            reads.insert((i, p as u64), s.call(functions[i], args).await?);
        }
    }
    Ok(Seen { state, reads })
}
