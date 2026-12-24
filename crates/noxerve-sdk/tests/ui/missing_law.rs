// Every exported function states its law: what the runtime library may do
// with a call to it.
struct Pi;

#[noxerve::service]
impl Pi {
    pub fn hello(&self) -> String {
        "Hello, world.".into()
    }
}

fn main() {
    let _ = Pi.hello();
}
