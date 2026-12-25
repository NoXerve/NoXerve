// A function's law is the grade of its `self`. A `read-only` function
// changes nothing: it cannot call a helper that writes.
#[noxerve::service]
struct Greeter;

#[noxerve::service]
impl Greeter {
    #[read_only]
    pub fn greet(&self, name: String) -> String {
        self.remember(&name);
        format!("Hello, {name}.")
    }

    /// Writes down who was greeted.
    #[idempotent]
    fn remember(&self, name: &str) {
        let _ = name;
    }
}

fn main() {}
