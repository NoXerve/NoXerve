// A function states its law by its receiver. `&self` reads, and
// `&mut self` changes something. An exported function without either has
// no law, and does not compile.
struct Pi;

#[noxerve::service]
impl Pi {
    pub fn hello() -> String {
        "Hello, world.".into()
    }
}

fn main() {}
