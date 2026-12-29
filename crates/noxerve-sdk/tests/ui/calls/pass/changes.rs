// A function that changes something takes `&mut self`, and may call any
// function, one that reads or one that changes, by key or spread over
// items, and helpers of either kind. Its view is its own, so it calls with it
// shared, as a function that reads does.
use noxerve::prelude::*;

#[noxerve::service]
struct Shop;

#[noxerve::service]
impl Shop {
    pub fn price(&self, item: String) -> u64 {
        self.weigh(&item)
    }

    pub fn charge(&mut self, order: String) -> u64 {
        self.note(&order);
        self.weigh(&order)
    }

    pub async fn restock(&mut self, item: String) -> Result<u64> {
        let price = self.price(item.clone()).await?;
        let charged = self.charge(item.clone()).by_key(&item).await?;
        let orders: Sum<u64> = ["a", "b"]
            .map(String::from)
            .spread(|order| self.charge(order))
            .all()
            .await?;
        let (a, b) = join!(self.charge(item.clone()), self.price(item)).await?;
        self.note("restocked");
        Ok(price + charged + orders.0 + a + b)
    }

    /// A helper that reads, on every view.
    fn weigh(&self, item: &str) -> u64 {
        item.len() as u64
    }

    /// A helper that changes, on the views that may change.
    fn note(&mut self, what: &str) {
        let _ = what;
    }
}

fn main() {}
