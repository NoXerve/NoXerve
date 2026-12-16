// The host's raw `peer.call` carries neither a deadline nor a law, so it is
// not part of the SDK: calls go through `Function` handles.
use noxerve::{Payload, Value};

fn main() {
    let args = Payload::encode(&Value::List(vec![])).unwrap();
    let _ = noxerve::platform::peer::call(1, "notes.get", args);
}
