// A broadcast reaches every worker, so only a function that reads has one.
use noxerve::law::Changes;
use noxerve::{Function, Payload};

const CHARGE: Function<Changes> = noxerve::__private::function("billing.charge");

fn charge_everywhere(args: Payload) {
    let _ = CHARGE.broadcast(args);
}

fn main() {
    let _ = charge_everywhere;
}
