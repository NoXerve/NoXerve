// A function's law is the grade of its `self`. A function that takes
// `&self` reads, and changes nothing, so it cannot call a helper that
// takes `&mut self`.
#[noxerve::service]
struct Greeter;

#[noxerve::service]
impl Greeter {
    pub fn greet(&self, name: String) -> String {
        self.remember(&name);
        format!("Hello, {name}.")
    }

    /// Writes down who was greeted.
    fn remember(&mut self, name: &str) {
        let _ = name;
    }
}

fn main() {}
