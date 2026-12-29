// Rule S2: declared state takes whole values. There is no read-modify-write
// `update`, which would lose concurrent writes and double on a retry.
use noxerve::Value;

#[noxerve::service]
struct Greeter;

#[noxerve::service]
impl Greeter {
    pub fn greet(&self, name: String) -> String {
        if let Ok(visitors) = self.state("visitors") {
            let _ = visitors.update(&name, |seen: Option<Value>| match seen {
                Some(Value::Int(n)) => Value::Int(n + 1),
                _ => Value::Int(1),
            });
        }
        format!("Hello, {name}.")
    }
}

fn main() {}
