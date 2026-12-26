// Repetition is NoXerve's: it sends a second copy only as the callee's
// law allows, so no call sets a hedge.
use std::time::Duration;

use noxerve::law::ReadOnly;
use noxerve::{Function, Payload, Value};

const GET: Function<ReadOnly> = noxerve::__private::function("notes.get");

fn main() {
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = GET.call_any(args).hedge_after(Duration::from_millis(20));
}
