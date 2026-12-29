//! The checks of `[combiners]`, each declared law of a combiner ⊕ on
//! [`TRIPLES`] triples of values drawn from the seed.
//!
//! - (a ⊕ b) ⊕ c is a ⊕ (b ⊕ c) for one declared associative;
//! - a ⊕ b is b ⊕ a for one declared commutative;
//! - a ⊕ a is a for one declared idempotent.
//!
//! Both sides must be the same bit for bit. A combiner whose values hold
//! floats and that declares `nondeterministic` is checked on floats whose
//! arithmetic is exact, small integers, the zeros of both signs, the
//! infinities and NaN, since its results may otherwise differ in their
//! bits with the order of its parts. Any other combiner is checked on
//! floats of every class.

use std::collections::BTreeMap;

use noxerve_pkg::describe::{Ty, TypeInfo};
use noxerve_pkg::{Combiner, CombinerLaw};
use noxerve_runtime::Value;

use super::draw::{Floats, Stream, Values};
use super::same::{Answer, Outcome, Verdict, compare_outcomes, show, show_outcome};
use super::{Check, Function, Report, Scratch, unchecked_combiner};
use crate::Error;

/// The triples each combiner is checked on.
///
/// A sum of floats breaks associativity on about one triple in five that
/// [`Floats::Any`] draws, so it is missed by all of them with a
/// probability near 10⁻¹².
pub(crate) const TRIPLES: u64 = 128;

/// The function `c` combines with, once its shape is right. It takes two
/// values of one type and gives one of that type, and a combiner declared
/// `nondeterministic` has floats in its values. A wrong shape is refused
/// whatever `[unchecked]` says.
pub(crate) fn shape<'a>(
    name: &str,
    c: &Combiner,
    all: &'a BTreeMap<String, Function>,
    types: &BTreeMap<String, TypeInfo>,
) -> Result<&'a Function, Error> {
    let Some(f) = all.get(&c.combine) else {
        return Err(format!(
            "[combiners] `{name}` combines with `{}`, which is no function of an exported \
             interface with a law",
            c.combine
        )
        .into());
    };
    let ty = match (f.params.as_slice(), &f.result) {
        ([a, b], Some(r)) if a == b && a == r => a,
        _ => {
            return Err(format!(
                "[combiners] `{name}` combines with `{}`, which does not take two values of \
                 one type and give one of that type",
                f.key
            )
            .into());
        }
    };
    let values = Values {
        types,
        floats: Floats::Any,
    };
    if c.nondeterministic && !values.has_floats(ty) {
        return Err(format!(
            "[combiners] `{name}` is declared `nondeterministic`, but its values hold no \
             floats, whose results alone may differ in their bits with the order of the parts"
        )
        .into());
    }
    Ok(f)
}

/// Checks the laws `c` declares for the combiner `name`, which combines
/// with `f`, of the right [`shape`]. Returns what ended the checks early,
/// the refusal of the first law broken or the call that could not run, if
/// anything did.
pub(crate) async fn check(
    s: &mut Scratch,
    name: &str,
    c: &Combiner,
    f: &Function,
    types: &BTreeMap<String, TypeInfo>,
    report: &mut Report,
) -> Option<Check> {
    let key = unchecked_combiner(name);
    let ty = &f.params[0];
    let values = Values {
        types,
        floats: if c.nondeterministic {
            Floats::Exact
        } else {
            Floats::Any
        },
    };
    if !values.can_draw(ty) {
        report.not_checked.push((
            key,
            "its values hold a handle, a callable or a stream, none of which exists before a call"
                .into(),
        ));
        return None;
    }
    let seed = report.seed;
    for i in 0..TRIPLES {
        let mut draws = Stream::new(&seed, &key, i);
        let (a, b, z) = (
            values.value(ty, &mut draws),
            values.value(ty, &mut draws),
            values.value(ty, &mut draws),
        );
        for law in CombinerLaw::ALL.into_iter().filter(|l| c.laws.contains(l)) {
            match one(s, f, law, &a, &b, &z).await {
                Ok(None) => {}
                Ok(Some(sides)) => {
                    return Some(Check::Broken(refusal(
                        name,
                        c,
                        f,
                        law,
                        &values,
                        ty,
                        [&a, &b, &z],
                        sides,
                    )));
                }
                Err(Check::Unknown(why)) => {
                    report.not_checked.push((key, why));
                    return None;
                }
                Err(Check::Stuck(_, why)) => return Some(Check::Stuck(key, why)),
                Err(broken) => return Some(broken),
            }
        }
    }
    let laws: Vec<&str> = c.laws.iter().map(|l| l.as_str()).collect();
    report.checked.push((key, laws.join(", ")));
    None
}

/// The two sides of `law` on a, b and c, if they differ.
async fn one(
    s: &mut Scratch,
    f: &Function,
    law: CombinerLaw,
    a: &Value,
    b: &Value,
    c: &Value,
) -> Result<Option<(Outcome, Outcome)>, Check> {
    let (left, right) = match law {
        CombinerLaw::Associative => {
            let ab = s.call(f, &[a.clone(), b.clone()]).await?;
            let left = match ab {
                Outcome::Value(ab) => s.call(f, &[ab.value, c.clone()]).await?,
                failed => failed,
            };
            let bc = s.call(f, &[b.clone(), c.clone()]).await?;
            let right = match bc {
                Outcome::Value(bc) => s.call(f, &[a.clone(), bc.value]).await?,
                failed => failed,
            };
            (left, right)
        }
        CombinerLaw::Commutative => (
            s.call(f, &[a.clone(), b.clone()]).await?,
            s.call(f, &[b.clone(), a.clone()]).await?,
        ),
        CombinerLaw::Idempotent => (
            s.call(f, &[a.clone(), a.clone()]).await?,
            Outcome::Value(Answer::plain(a.clone())),
        ),
    };
    match compare_outcomes(&left, &right) {
        Verdict::Same => Ok(None),
        Verdict::Differ => Ok(Some((left, right))),
        Verdict::Unknown => Err(Check::Unknown(
            "its results hold callables, which the checks cannot compare".into(),
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn refusal(
    name: &str,
    c: &Combiner,
    f: &Function,
    law: CombinerLaw,
    values: &Values<'_>,
    ty: &Ty,
    [a, b, z]: [&Value; 3],
    (left, right): (Outcome, Outcome),
) -> String {
    let (equation, inputs, sides) = match law {
        CombinerLaw::Associative => (
            "(a ⊕ b) ⊕ c differs from a ⊕ (b ⊕ c)",
            format!("a = {}, b = {}, c = {}", show(a), show(b), show(z)),
            ["(a ⊕ b) ⊕ c", "a ⊕ (b ⊕ c)"],
        ),
        CombinerLaw::Commutative => (
            "a ⊕ b differs from b ⊕ a",
            format!("a = {}, b = {}", show(a), show(b)),
            ["a ⊕ b", "b ⊕ a"],
        ),
        CombinerLaw::Idempotent => (
            "a ⊕ a differs from a",
            format!("a = {}", show(a)),
            ["a ⊕ a", "a"],
        ),
    };
    let mut text = format!(
        "combiner `{name}` ({}) is declared {law}, but {equation}\n    {inputs}\n    \
         {} = {}\n    {} = {}",
        f.key,
        sides[0],
        show_outcome(&left),
        sides[1],
        show_outcome(&right)
    );
    if values.has_floats(ty) && !c.nondeterministic && law != CombinerLaw::Idempotent {
        text.push_str(
            "\n    Its values hold floats, whose results differ in their bits with the order \
             of the parts. Declare no order laws, so that NoXerve combines it in a fixed \
             order, by key or by worker rank, or declare it `nondeterministic`.",
        );
    }
    text
}
