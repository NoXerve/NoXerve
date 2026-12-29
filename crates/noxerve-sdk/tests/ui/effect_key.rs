// `#[once(key = <parameter>)]` names the effect key of an exported function
// that changes something, and each value of the key runs once while its record
// is kept. It names a parameter, and goes on no function that reads and on
// no helper.
struct Shop;

#[noxerve::service]
impl Shop {
    #[once(key = order)]
    pub fn price(&self, order: String) -> u64 {
        order.len() as u64
    }

    #[once(key = id)]
    pub fn charge(&mut self, order: String) -> u64 {
        order.len() as u64
    }

    #[once(key = what)]
    fn note(&mut self, what: &str) {
        let _ = what;
    }
}

fn main() {}
