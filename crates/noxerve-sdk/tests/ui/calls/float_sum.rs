// Addition of floats is not associative: there is no `Sum` of floats.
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
        let total: Sum<f64> = [0.5f64, 0.25]
            .spread(|x| async move { Ok(x) })
            .all()
            .await?;
        Ok(total.0 as u64 + item.len() as u64)
    }
}

fn main() {}
