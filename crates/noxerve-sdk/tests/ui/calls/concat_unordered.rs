// Parts that arrive in any order need a commutative combiner.
// Concatenation is a monoid, but not commutative.
use noxerve::algebra::Combine;
use noxerve::prelude::*;

#[derive(Clone, Debug, PartialEq)]
#[noxerve::laws(associative, identity = Concat(String::new()), tested_by = samples)]
struct Concat(String);

impl Combine for Concat {
    fn combine(self, other: Self) -> Self {
        Concat(self.0 + &other.0)
    }
}

impl From<String> for Concat {
    fn from(word: String) -> Self {
        Concat(word)
    }
}

fn samples() -> Vec<Concat> {
    vec![Concat(String::new()), Concat("a".into()), Concat("b".into())]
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
        let words: Concat = ["a", "b"]
            .map(String::from)
            .spread(|w| async move { Ok(w) })
            .all()
            .await?;
        Ok(words.0.len() as u64 + item.len() as u64)
    }
}

fn main() {}
