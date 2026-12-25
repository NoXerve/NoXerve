// A service's struct has no fields in this version of the SDK: its state,
// holds and imports are declared in manifest.toml.
#[noxerve::service]
struct Pi {
    count: u64,
}

fn main() {}
