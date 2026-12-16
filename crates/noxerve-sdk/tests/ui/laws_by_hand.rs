// The law traits come only from `#[noxerve::laws(...)]`, which tests them,
// or from combiners whose laws hold by construction.
use noxerve::algebra::{Associative, Combine, Commutative};

#[derive(Clone, Debug, PartialEq)]
struct Concat(String);

impl Combine for Concat {
    fn combine(self, other: Self) -> Self {
        Concat(self.0 + &other.0)
    }
}

impl Associative for Concat {}
impl Commutative for Concat {}

fn main() {}
