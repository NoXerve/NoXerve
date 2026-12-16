// Rule G1: no interface lets a service name a node. The SDK has no node
// type, address or per-node placement to name one with.
fn pin(node: noxerve::Node) {
    let _ = node;
}

fn main() {}
