// Typed calls, spread, join and the combiners, as a service writes them.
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
        let one = self.price(item.clone()).by_key(&item).await?;
        let total: Sum<u64> = ["a", "b"]
            .map(String::from)
            .spread(|i| self.price(i).by_key(&item))
            .all()
            .await?;
        let top: Max<u64> = self.price(item.clone()).on_all().at_least(1).await?;
        let first = ["c"].map(String::from).spread(|i| self.price(i)).first().await?;
        let float: FloatSum = [0.5f64, 0.25]
            .spread(|x| async move { Ok(x) })
            .in_order()
            .all()
            .await?;
        let parts = [1u64, 2]
            .spread(|x| async move { Ok(x) })
            .in_order()
            .list()
            .await?;
        let (a, b) = join!(self.price(item.clone()), self.price(item)).await?;
        Ok(one + total.0 + top.0.unwrap_or(0) + first + float.0 as u64 + parts.len() as u64 + a + b)
    }
}

fn main() {}
