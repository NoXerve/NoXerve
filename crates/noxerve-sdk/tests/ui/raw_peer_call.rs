// The host's raw `peer` calls carry neither a deadline nor a law, so they
// are not part of the SDK: calls go through `Function` handles.
use noxerve::{Payload, Value};

fn main() {
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = noxerve::platform::peer::call_any("notes.get", args);
}
