// A function that takes `&self` reads, and changes nothing, so it reads
// declared state and cannot write it, calls no callable, whose law is not
// known, and reads the deployment without changing it.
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
        let callable = noxerve::callables::new(async |args| Ok(args));
        if let Ok(args) = noxerve::Payload::encode(&Value::Null) {
            let _ = self.invoke(&callable, args);
        }
        let _ = self.manage().status();
        let _ = self.manage().stop("org.example.notes");
        format!("Hello, {name}.")
    }
}

fn main() {}
