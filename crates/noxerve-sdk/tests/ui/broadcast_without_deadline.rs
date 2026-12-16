// Rule S3 for a broadcast: `send` needs `within` or `by` first.
use noxerve::law::Idempotent;
use noxerve::{Function, Payload, Value};

const PUT: Function<Idempotent> = noxerve::__private::function("notes.put");

fn main() {
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = PUT.broadcast(args).send();
}
