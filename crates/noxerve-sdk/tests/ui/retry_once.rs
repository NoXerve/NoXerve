// Rule S2: a `once` function is never sent twice, so it has no `retry`.
use std::time::Duration;

use noxerve::law::Once;
use noxerve::{Function, Payload, Value};

const CHARGE: Function<Once> = noxerve::__private::function("billing.charge");

fn main() {
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = CHARGE
        .call_any(args)
        .within(Duration::from_secs(2))
        .retry(3)
        .send();
}
