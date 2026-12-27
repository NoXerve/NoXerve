// A call borrows the call it runs for: it cannot be kept past it.
use std::cell::RefCell;

use noxerve::calls::Call;
use noxerve::law::Reads;
use noxerve::prelude::*;

thread_local! {
    static KEPT: RefCell<Option<Call<'static, Reads, u64>>> = const { RefCell::new(None) };
}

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
        KEPT.with(|k| *k.borrow_mut() = Some(self.price(item)));
        Ok(0)
    }
}

fn main() {}
