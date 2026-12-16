// A plain closure is not a combiner: it states no laws, so `reduce` takes
// none. The parts' type is the combiner.
use noxerve::Gather;
use noxerve::algebra::{Combine, Sum};

fn main() {
    let parts = Gather::unordered([Sum(1u64), Sum(2), Sum(3)]);
    let _ = parts.reduce(|a: Sum<u64>, b: Sum<u64>| a.combine(b));
}
