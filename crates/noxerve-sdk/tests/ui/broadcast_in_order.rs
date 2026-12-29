// The replies of a broadcast arrive in any order, and no order of them is
// the same in every run, so a gather of them cannot be put in one.
use noxerve::law::Reads;
use noxerve::{Function, Payload};

const GET: Function<Reads> = noxerve::__private::function("notes.get");

async fn in_arrival_order(args: Payload) {
    let parts = GET.broadcast(args).await;
    let _ = parts.ordered();
}

fn main() {
    let _ = in_arrival_order;
}
