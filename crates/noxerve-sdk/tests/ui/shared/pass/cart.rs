// An impl of an interface written in WIT: its records, variants, enums,
// flags and long tuples go in typed calls.
use exports::example::shared::cart::{Change, ShopItem, Size, Tags};

#[noxerve::service]
struct Cart;

#[noxerve::service(wit = "example:shared/cart@0.1.0")]
impl Cart {
    #[once]
    pub async fn add(&self, item: ShopItem) -> u32 {
        let changed = self
            .apply(Change::Added(item.clone()), Size::Small, Tags::GIFT | Tags::RUSH)
            .on_all()
            .first()
            .await
            .map_or(0, |items| items.len() as u32);
        let total = self.total((1, 2, 3, 4, 5)).await.unwrap_or(0);
        item.count + changed + total as u32
    }

    #[read_only]
    pub fn apply(&self, change: Change, size: Size, tags: Tags) -> Vec<ShopItem> {
        let mut items = Vec::new();
        if let Change::Added(item) = change {
            if matches!(size, Size::Large) || tags.contains(Tags::GIFT) {
                items.push(item);
            }
        }
        items
    }

    #[read_only]
    pub fn total(&self, counts: (u8, u8, u8, u8, u8)) -> u64 {
        let (a, b, c, d, e) = counts;
        [a, b, c, d, e].into_iter().map(u64::from).sum()
    }
}

fn main() {}
