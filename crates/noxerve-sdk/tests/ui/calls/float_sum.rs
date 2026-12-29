// Addition of floats is not associative: there is no `Sum` of floats.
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
        let total: Sum<f64> = [0.5f64, 0.25]
            .spread(|x| async move { Ok(x) })
            .all()
            .await?;
        Ok(total.0 as u64 + item.len() as u64)
    }
}

fn main() {}
