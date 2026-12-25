// A service's own interface is written from its impl, and wit/ holds what
// the impl writes: here `greet` gained a parameter that wit/greet.wit lacks.
struct Greeter;

#[noxerve::service]
impl Greeter {
    #[read_only]
    pub fn greet(&self, name: String, times: u32) -> String {
        format!("Hello, {name}.").repeat(times as usize)
    }
}

fn main() {}
