// `start` states how long each of its calls may take; a call made for
// another call inherits that call's deadline, and may only shorten it.
use std::time::Duration;

use noxerve::prelude::*;

#[noxerve::service]
struct Shop;

#[noxerve::service]
impl Shop {
    #[start]
    async fn start(&self) -> Result<()> {
        let bound = Duration::from_secs(10);
        let _ = self.price("tea".into()).within(bound).await?;
        let _: Sum<u64> = ["a", "b"]
            .map(String::from)
            .spread(|i| self.price(i).by_key("tea").within(bound))
            .all()
            .await?;
        let _: Max<u64> = self.price("tea".into()).within(bound).on_all().all().await?;
        Ok(())
    }

    #[stop]
    fn stop(&self) {}
    pub fn price(&self, item: String) -> u64 {
        item.len() as u64
    }

    pub fn charge(&mut self, order: String) -> u64 {
        order.len() as u64
    }

    pub async fn restock(&mut self, item: String) -> Result<u64> {
        let sooner = self.price(item.clone()).within(Duration::from_millis(5)).await?;
        Ok(sooner + self.price(item).await?)
    }
}

fn main() {}
