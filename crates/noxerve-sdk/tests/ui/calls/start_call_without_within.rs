// `start` runs for no call, so a call it makes has no deadline to
// inherit: it states one with `.within(d)`, or it does not compile.
use noxerve::prelude::*;

#[noxerve::service]
struct Shop;

#[noxerve::service]
impl Shop {
    #[start]
    async fn start(&self) -> Result<()> {
        let _ = self.price("tea".into()).await?;
        Ok(())
    }

    pub fn price(&self, item: String) -> u64 {
        item.len() as u64
    }

    pub fn charge(&mut self, order: String) -> u64 {
        order.len() as u64
    }

    pub async fn restock(&mut self, item: String) -> Result<u64> {
        Ok(item.len() as u64)
    }
}

fn main() {}
