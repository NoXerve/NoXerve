// A function that reads cannot call a function that changes something,
// since a call that reads may be run again, or twice at once, and would
// charge again.
use noxerve::prelude::*;

#[noxerve::service]
struct Shop;

#[noxerve::service]
impl Shop {
    pub fn price(&self, item: String) -> u64 {
        let _ = self.charge(item);
        0
    }

    pub fn charge(&mut self, order: String) -> u64 {
        order.len() as u64
    }

    pub async fn restock(&mut self, item: String) -> Result<u64> {
        Ok(item.len() as u64)
    }
}

fn main() {}
