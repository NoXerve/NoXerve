// The parts of a gather come in an order that no run repeats, so a closure
// that maps them may keep nothing from one part to the next.
use noxerve::Gather;
use noxerve::algebra::Sum;

fn main() {
    let mut seen = 0u64;
    let parts = Gather::unordered([Sum(1u64), Sum(2)]);
    let _ = parts.map(|p| {
        seen += 1;
        Sum(p.0 + seen)
    });
}
