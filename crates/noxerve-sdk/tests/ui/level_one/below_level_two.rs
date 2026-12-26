// The SDK builds components of platform level 2 only: a service whose
// manifest declares no `min-level` of 2 or more does not compile.
#[noxerve::service]
struct Greeter;

#[noxerve::service]
impl Greeter {
    #[read_only]
    pub fn greet(&self, name: String) -> String {
        format!("Hello, {name}.")
    }
}

fn main() {}
