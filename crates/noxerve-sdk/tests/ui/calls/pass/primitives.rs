// The view's primitives, `state`, `invoke` and `manage`, are methods of
// every view, from the trait `noxerve::View`, which the attribute brings
// into scope where the `impl` is. A service with no function of their
// names calls them on `self`, with no import.
use noxerve::{Payload, Value};

#[noxerve::service]
struct Shop;

#[noxerve::service]
impl Shop {
    pub fn price(&self, item: String) -> u64 {
        let _ = self.manage().status();
        match self.state("stock").and_then(|stock| stock.get(&item)) {
            Ok(Some(Value::Int(n))) => n as u64,
            _ => 0,
        }
    }

    pub fn charge(&mut self, order: String) -> u64 {
        if let Ok(orders) = self.state("orders") {
            let _ = orders.put(&order, &Value::Int(1));
        }
        order.len() as u64
    }

    pub async fn restock(&mut self, item: String) -> noxerve::Result<u64> {
        let callable = noxerve::callables::new(async |args| Ok(args));
        let args = Payload::encode(&Value::Text(item))?;
        let _ = self.invoke(&callable, args).await?;
        Ok(0)
    }
}

fn main() {}
