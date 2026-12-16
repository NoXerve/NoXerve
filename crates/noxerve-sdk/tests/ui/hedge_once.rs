// Rule S2: a `once` function is never sent twice, so it is never hedged.
use std::time::Duration;

use noxerve::law::Once;
use noxerve::{Function, Payload, Value};

const CHARGE: Function<Once> = noxerve::__private::function("billing.charge");

fn main() {
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = CHARGE
        .call_any([1, 2], args)
        .hedge_after(Duration::from_millis(20))
        .within(Duration::from_secs(2))
        .send();
}
