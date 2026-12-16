// A combiner's laws are declared together with their test.
use noxerve::algebra::Combine;

#[derive(Clone, Debug, PartialEq)]
#[noxerve::laws(associative, commutative, identity = Total(0))]
struct Total(u64);

impl Combine for Total {
    fn combine(self, other: Self) -> Self {
        Total(self.0 + other.0)
    }
}

fn main() {}
