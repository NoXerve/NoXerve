// Rule S2: declared state takes whole values. There is no read-modify-write
// `update`, which would lose concurrent writes and double on a retry.
use noxerve::{State, Value};

fn main() {
    let visitors = State::open("visitors").unwrap();
    let _ = visitors.update("ada", |seen: Option<Value>| match seen {
        Some(Value::Int(n)) => Value::Int(n + 1),
        _ => Value::Int(1),
    });
}
