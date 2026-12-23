// Rule G1: no call names the worker that runs it. A service calls by key,
// any worker by load, or every worker; the runtime library places each
// call, and the platform has no call to a named worker either.
use std::time::Duration;

use noxerve::law::ReadOnly;
use noxerve::{Function, Payload, Value};

const GET: Function<ReadOnly> = noxerve::__private::function("notes.get");

fn main() {
    let worker = noxerve::peers()[0];
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = GET.call(worker, args).within(Duration::from_secs(1)).send();
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = noxerve::__private::platform::peer::call(worker, "notes.get", args);
}
