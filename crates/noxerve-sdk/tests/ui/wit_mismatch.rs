// An interface that services share is written in WIT, and the impl that
// implements it has its parameters and results: here `name` is a string.
struct Greeter;

#[noxerve::service(wit = "example:ui/greet@0.1.0")]
impl Greeter {
    #[read_only]
    pub fn greet(&self, name: u32) -> String {
        format!("Hello, {name}.")
    }
}

fn main() {}
