// Deadlines come from the edge, and the host carries them: service code
// sets no deadline of its own. A call ends by the deadline of the call it
// runs for; `.within(d)` only ends it sooner.
use std::time::Duration;

use noxerve::law::ReadOnly;
use noxerve::{Function, Payload, Value};

const GET: Function<ReadOnly> = noxerve::__private::function("notes.get");

fn main() {
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = GET.call_any(args).by(noxerve::Deadline::after(Duration::from_secs(1)));
    let _ = noxerve::scope(Duration::from_millis(300), |_| {});
}
