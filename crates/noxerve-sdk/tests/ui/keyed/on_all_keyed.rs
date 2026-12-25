// A keyed `once` function runs only through its effect record. `on_all`
// runs this worker's own share in place, which would write no record and
// could charge twice for one order: it does not compile.
use noxerve::prelude::*;

#[noxerve::service]
struct Shop;

#[noxerve::service]
impl Shop {
    #[read_only]
    pub fn price(&self, item: String) -> u64 {
        item.len() as u64
    }

    #[once(key = order)]
    pub fn charge(&self, order: String) -> u64 {
        order.len() as u64
    }

    #[idempotent]
    pub async fn restock(&self, order: String) -> Result<u64> {
        let charged: Sum<u64> = self.charge(order).on_all().all().await?;
        Ok(charged.0)
    }
}

fn main() {}
