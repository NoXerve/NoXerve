// The receiver states the law only when it is written `&self` or
// `&mut self`, so `self: &mut Self`, `self: &Self` and `self` by value do
// not compile.
struct Shop;

#[noxerve::service]
impl Shop {
    pub fn charge(self: &mut Self, order: String) -> u64 {
        order.len() as u64
    }

    pub fn price(self, item: String) -> u64 {
        item.len() as u64
    }

    pub fn left(self: &Self, item: String) -> u64 {
        item.len() as u64
    }
}

fn main() {}
