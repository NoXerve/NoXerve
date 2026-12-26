// Calls of one worker run at once, each as if the others ran on other
// workers: a service's struct keeps no cell, lock or atomic that one call
// could change for another.
use std::cell::Cell;

#[noxerve::service]
struct Pi {
    count: Cell<u64>,
}

fn main() {}
