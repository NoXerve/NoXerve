// Repetition is NoXerve's: it sends a call again only as the callee's law
// allows, so no call sets a retry.
use noxerve::law::ReadOnly;
use noxerve::{Function, Payload, Value};

const GET: Function<ReadOnly> = noxerve::__private::function("notes.get");

fn main() {
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = GET.call_any(args).retry(3);
}
