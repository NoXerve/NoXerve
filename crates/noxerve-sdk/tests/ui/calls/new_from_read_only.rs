// A call is made from a view, and checked against the view's grade: a
// function that reads and makes the call of one that changes by hand,
// with the constructor the generated code uses, does not compile either.
use noxerve::calls::Call;
use noxerve::law::Changes;
use noxerve::prelude::*;

#[noxerve::service]
struct Shop;

#[noxerve::service]
impl Shop {
    pub fn price(&self, item: String) -> u64 {
        let call: Call<'_, Changes, u64> = Call::__new(
            self,
            "shop.restock",
            Ok(vec![noxerve::Value::Text(item)]),
            noxerve::calls::decode_flat::<u64>,
        );
        drop(call);
        0
    }

    pub fn charge(&mut self, order: String) -> u64 {
        order.len() as u64
    }

    pub async fn restock(&mut self, item: String) -> Result<u64> {
        Ok(item.len() as u64)
    }
}

fn main() {}
