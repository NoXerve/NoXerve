// Unordered parts arrive in any order: reducing them needs a commutative
// combiner. Concatenation is a monoid, but not commutative.
use noxerve::Gather;
use noxerve::algebra::Combine;

#[derive(Clone, Debug, PartialEq)]
#[noxerve::laws(associative, identity = Concat(String::new()), tested_by = samples)]
struct Concat(String);

impl Combine for Concat {
    fn combine(self, other: Self) -> Self {
        Concat(self.0 + &other.0)
    }
}

fn samples() -> Vec<Concat> {
    vec![Concat(String::new()), Concat("a".into()), Concat("b".into())]
}

fn main() {
    let parts = Gather::unordered([Concat("a".into()), Concat("b".into())]);
    let _ = parts.reduce();
}
