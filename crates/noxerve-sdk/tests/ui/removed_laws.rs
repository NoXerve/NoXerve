// The law attributes of earlier versions are gone, but for an effect key.
// The receiver states the law. A call of a function that changes runs at
// most once today, and exactly once by default is planned.
struct Shop;

#[noxerve::service]
impl Shop {
    #[read_only]
    pub fn price(&self, item: String) -> u64 {
        item.len() as u64
    }

    #[idempotent]
    pub fn restock(&self, item: String) -> u64 {
        item.len() as u64
    }

    #[once]
    pub fn charge(&self, order: String) -> u64 {
        order.len() as u64
    }
}

fn main() {}
