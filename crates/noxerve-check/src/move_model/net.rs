//! The messages in flight of the move model, in one fixed order.

use std::hash::{DefaultHasher, Hash, Hasher};

use super::Envelope;

/// The messages in flight, in one fixed order, each marked if postponed to
/// the next round.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Net(pub(super) Vec<(u64, Envelope, bool)>);

impl Net {
    fn key(e: &Envelope) -> u64 {
        let mut h = DefaultHasher::new();
        e.hash(&mut h);
        h.finish()
    }

    fn find(&self, e: &Envelope) -> Result<usize, usize> {
        let key = Self::key(e);
        self.0.binary_search_by(|(k, x, _)| {
            k.cmp(&key).then_with(|| {
                if x == e {
                    std::cmp::Ordering::Equal
                } else {
                    format!("{x:?}").cmp(&format!("{e:?}"))
                }
            })
        })
    }

    pub(super) fn insert(&mut self, e: Envelope) {
        if let Err(i) = self.find(&e) {
            self.0.insert(i, (Self::key(&e), e, false));
        }
    }

    pub(super) fn remove(&mut self, e: &Envelope) {
        if let Ok(i) = self.find(e) {
            self.0.remove(i);
        }
    }

    /// Puts `e` in flight for the next round.
    pub(super) fn insert_later(&mut self, e: Envelope) {
        if let Err(i) = self.find(&e) {
            self.0.insert(i, (Self::key(&e), e, true));
        }
    }

    pub(super) fn postpone(&mut self, e: &Envelope) {
        if let Ok(i) = self.find(e) {
            self.0[i].2 = true;
        }
    }

    pub(super) fn next(&self) -> Option<&Envelope> {
        self.0
            .iter()
            .find(|(_, _, later)| !later)
            .map(|(_, e, _)| e)
    }

    pub(super) fn new_round(&mut self) {
        for entry in &mut self.0 {
            entry.2 = false;
        }
    }
}
