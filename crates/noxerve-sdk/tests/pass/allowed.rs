// The allowed forms: calls that end by the deadline of the call they run
// for, or sooner, on every law; broadcasts; reductions with declared
// combiners.
use std::time::Duration;

use noxerve::algebra::{Combine, Max, SetUnion, Sum};
use noxerve::law::{Idempotent, Keyed, Once, ReadOnly};
use noxerve::{Error, Function, Gather, Payload, Value};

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
async fn calls(args: fn() -> Payload) -> Result<(), Error> {
    GET.call_key("ada", args()).await?;
    GET.call_any(args()).within(Duration::from_millis(50)).await?;
    PUT.call_key("ada", args()).await?;
    CHARGE.call_key("order-7", args()).await?;
    PAY.call_any(args()).within(Duration::from_secs(2)).await?;
    let total: Sum<u64> = PUT
        .broadcast(args())
        .within(Duration::from_millis(300))
        .await
        .at_least(1)?
        .map(|_| Sum(1))
        .reduce();
    let _ = total;
    let parts = GET.broadcast(args()).await;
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
