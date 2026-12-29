// Only a function that reads may be asked by every worker. A worker keeps
// nothing of its own, so a change made on every worker would take effect
// once per worker, as many times as placement gives workers.
use noxerve::prelude::*;

#[noxerve::service]
struct Shop;

#[noxerve::service]
impl Shop {
    pub fn price(&self, item: String) -> u64 {
        item.len() as u64
    }

    pub fn charge(&mut self, order: String) -> u64 {
        order.len() as u64
    }

    pub async fn restock(&mut self, item: String) -> Result<u64> {
        let charged: Sum<u64> = self.charge(item).on_all().all().await?;
        Ok(charged.0)
    }
}

fn main() {}
