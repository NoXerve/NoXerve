// The parts of a spread arrive in any order: a list, which depends on
// the order, cannot combine them.
use noxerve::prelude::*;

#[noxerve::service]
struct Shop;

#[noxerve::service]
impl Shop {
    #[read_only]
    pub fn price(&self, item: String) -> u64 {
        item.len() as u64
    }

    #[once]
    pub fn charge(&self, order: String) -> u64 {
        order.len() as u64
    }

    #[idempotent]
    pub async fn restock(&self, item: String) -> Result<u64> {
        let prices: Vec<u64> = ["a", "b"]
            .map(String::from)
            .spread(|i| self.price(i))
            .all()
            .await?;
        Ok(prices.len() as u64 + item.len() as u64)
    }
}

fn main() {}
