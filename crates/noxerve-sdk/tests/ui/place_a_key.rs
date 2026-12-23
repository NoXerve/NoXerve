// Rule G1: a service does not learn which workers placement gives a key,
// so it cannot route by them: a call with the key reaches its worker.
fn main() {
    let _ = noxerve::place(b"ada", 1);
    let _ = noxerve::__private::platform::group::place(b"ada", 1);
}
