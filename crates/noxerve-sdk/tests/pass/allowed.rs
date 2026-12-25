// The allowed forms: deadlines on every call, retries and hedges on
// repeatable functions and on `once` functions with an effect key,
// reductions with declared combiners.
use std::time::Duration;

use noxerve::algebra::{Combine, Max, SetUnion, Sum};
use noxerve::law::{Idempotent, Keyed, Once, ReadOnly};
use noxerve::{Deadline, Error, Function, Gather, Payload, Value};

const GET: Function<ReadOnly> = noxerve::__private::function("notes.get");
const PUT: Function<Idempotent> = noxerve::__private::function("notes.put");
const CHARGE: Function<Once> = noxerve::__private::function("billing.charge");
const PAY: Function<Keyed> = noxerve::__private::function("billing.pay");

#[derive(Clone, Debug, Default, PartialEq)]
#[noxerve::laws(associative, commutative, identity = Mean::default(), tested_by = means)]
struct Mean {
    sum: i64,
    count: u64,
}

impl Combine for Mean {
    fn combine(self, other: Self) -> Self {
        Mean {
            sum: self.sum + other.sum,
            count: self.count + other.count,
        }
    }
}

fn means() -> Vec<Mean> {
    vec![Mean::default(), Mean { sum: 3, count: 1 }]
}

#[allow(dead_code)]
fn calls(args: fn() -> Payload) -> Result<(), Error> {
    GET.call_key("ada", args())
        .within(Duration::from_millis(50))
        .hedge_after(Duration::from_millis(20))
        .send()?;
    GET.call_any(args())
        .within(Duration::from_millis(50))
        .retry(1)
        .send()?;
    PUT.call_key("ada", args())
        .by(Deadline::after(Duration::from_millis(200)))
        .retry(3)
        .send()?;
    CHARGE.call_key("order-7", args()).within(Duration::from_secs(2)).send()?;
    PAY.call_any(args())
        .within(Duration::from_secs(2))
        .retry(3)
        .hedge_after(Duration::from_millis(200))
        .send()?;
    let total: Sum<u64> = PUT
        .broadcast(args())
        .within(Duration::from_millis(300))
        .send()
        .at_least(1)?
        .map(|_| Sum(1))
        .reduce();
    let _ = total;
    let parts = noxerve::scope(Duration::from_millis(300), |s| {
        let first = s.call(GET.call_key("ada", args()));
        s.call(CHARGE.call_any(args()).within(Duration::from_secs(1)));
        let _ = first.join();
    });
    let _ = parts.all()?.ordered().into_vec();
    Ok(())
}

fn main() {
    let _ = calls;
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    assert!(args.callables.is_empty());

    let top = Gather::unordered([Max::of(3), Max::of(9)]).reduce();
    assert_eq!(top, Max::of(9));
    let seen = Gather::unordered([SetUnion::of("a"), SetUnion::of("b"), SetUnion::of("a")]);
    assert_eq!(seen.reduce().0.len(), 2);
    let mean = Gather::unordered(means()).reduce();
    assert_eq!(mean, Mean { sum: 3, count: 1 });
    let pairs = Gather::unordered([(Sum(1u8), Max::of('x')), (Sum(2), Max::of('y'))]);
    assert_eq!(pairs.reduce(), (Sum(3), Max::of('y')));
}
