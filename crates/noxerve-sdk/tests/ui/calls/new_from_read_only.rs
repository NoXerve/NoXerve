// A call is made from a view, and checked against the view's grade: a
// `read-only` function that makes the call of an `idempotent` one by hand,
// with the constructor the generated code uses, does not compile either.
use noxerve::calls::{Call, Task};
use noxerve::law::Idempotent;
use noxerve::prelude::*;

#[noxerve::service]
struct Shop;

#[noxerve::service]
impl Shop {
    #[read_only]
    pub fn price(&self, item: String) -> u64 {
        let here = Box::new(|| -> Task<'_, u64> { Box::pin(async { Ok(0) }) });
        let call: Call<'_, Idempotent, u64> = Call::__new(
            self,
            "shop.restock",
            Ok(vec![noxerve::Value::Text(item)]),
            here,
            noxerve::calls::decode_flat::<u64>,
        );
        drop(call);
        0
    }

    #[once]
    pub fn charge(&self, order: String) -> u64 {
        order.len() as u64
    }

    #[idempotent]
    pub async fn restock(&self, item: String) -> Result<u64> {
        Ok(item.len() as u64)
    }
}

fn main() {}
