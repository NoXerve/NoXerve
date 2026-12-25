// A keyed `once` function is called like any other, and runs through its
// effect record on the worker that NoXerve chooses.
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
        let by_key = self.charge(order.clone()).by_key(&order).await?;
        let any = self.charge(order).await?;
        Ok(by_key + any)
    }
}

fn main() {}
