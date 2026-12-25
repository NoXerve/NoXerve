// A call borrows the call it runs for: it cannot be kept past it.
use std::cell::RefCell;

use noxerve::calls::Call;
use noxerve::law::ReadOnly;
use noxerve::prelude::*;

thread_local! {
    static KEPT: RefCell<Option<Call<'static, ReadOnly, u64>>> = const { RefCell::new(None) };
}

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
        KEPT.with(|k| *k.borrow_mut() = Some(self.price(item)));
        Ok(0)
    }
}

fn main() {}
