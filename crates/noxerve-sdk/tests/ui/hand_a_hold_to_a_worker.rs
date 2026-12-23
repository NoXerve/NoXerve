// Rule G1: a holder does not pick the worker it hands a hold to; the
// runtime library hands it to the next of the hold's succession order.
use noxerve::hold::{Holding, Token};

fn hand_over(hold: &Holding, token: &Token) {
    let _ = hold.handover(token, noxerve::peers()[0]);
}

fn main() {
    let _ = hand_over;
}
