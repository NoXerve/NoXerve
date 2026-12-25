// No call outlives its task group: a task cannot leave the task group that made it.
use std::time::Duration;

use noxerve::law::ReadOnly;
use noxerve::{Function, Payload, Value};

const GET: Function<ReadOnly> = noxerve::__private::function("notes.get");

fn main() {
    let mut escaped = None;
    let _ = noxerve::scope(Duration::from_millis(300), |s| {
        let args = Payload::encode(&Value::List(vec![])).unwrap();
        escaped = Some(s.call(GET.call_any(args)));
    });
    let _ = escaped.unwrap().join();
}
