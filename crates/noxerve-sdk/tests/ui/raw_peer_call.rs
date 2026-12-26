// The host's raw `call` and `peer` imports carry no law, so they are not
// part of the SDK: calls go through typed calls and `Function` handles.
use noxerve::{Payload, Value};

fn main() {
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = noxerve::platform::peer::call_any("notes.get", args);
    let _ = noxerve::platform::call::call;
}
