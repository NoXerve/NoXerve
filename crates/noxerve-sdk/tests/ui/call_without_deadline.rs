// Rule S3: every call has a deadline. `send` needs `within` or `by` first.
use noxerve::law::ReadOnly;
use noxerve::{Function, Payload, Value};

const GET: Function<ReadOnly> = noxerve::__private::function("notes.get");

fn main() {
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = GET.call_any(args).send();
}
