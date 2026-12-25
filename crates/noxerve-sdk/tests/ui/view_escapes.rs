// The `self` a function runs with borrows its call: it cannot be kept
// past the call, here in a thread-local.
use std::cell::Cell;

#[noxerve::service]
struct Greeter;

thread_local! {
    static KEPT: Cell<Option<Greeter<'static>>> = const { Cell::new(None) };
}

#[noxerve::service]
impl Greeter {
    #[read_only]
    pub fn greet(&self, name: String) -> String {
        KEPT.set(Some(*self));
        format!("Hello, {name}.")
    }
}

fn main() {}
