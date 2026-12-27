// A function that takes `&self` reads, and changes nothing, so it reads
// declared state and cannot write it.
use noxerve::Value;

#[noxerve::service]
struct Greeter;

#[noxerve::service]
impl Greeter {
    pub fn greet(&self, name: String) -> String {
        if let Ok(visitors) = self.state("visitors") {
            let _ = visitors.get(&name);
            let _ = visitors.put(&name, &Value::Int(1));
        }
        format!("Hello, {name}.")
    }
}

fn main() {}
