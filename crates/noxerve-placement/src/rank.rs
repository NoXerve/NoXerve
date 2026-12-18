//! Scores, and the first few of a ranking, in one pass.

use crate::{GroupSalt, WorkerId};

/// Scores many workers for one key. The bytes hashed are the same for each
/// but for the last eight, so they are laid out once.
pub(crate) struct Scorer<'a> {
    salt: &'a GroupSalt,
    bytes: Vec<u8>,
}

impl<'a> Scorer<'a> {
    pub(crate) fn new(salt: &'a GroupSalt, domain: &[u8], key: &[u8]) -> Self {
        let mut bytes = Vec::with_capacity(domain.len() + key.len() + 3 * 8);
        bytes.extend_from_slice(&(domain.len() as u64).to_be_bytes());
        bytes.extend_from_slice(domain);
        bytes.extend_from_slice(&(key.len() as u64).to_be_bytes());
        bytes.extend_from_slice(key);
        bytes.extend_from_slice(&[0; 8]);
        Self { salt, bytes }
    }

    pub(crate) fn score(&mut self, worker: WorkerId) -> [u8; 32] {
        let at = self.bytes.len() - 8;
        self.bytes[at..].copy_from_slice(&worker.to_be_bytes());
        *blake3::keyed_hash(&self.salt.0, &self.bytes).as_bytes()
    }
}

/// Up to this many, the first few are kept in order as the items pass;
/// for more, the items are sorted.
const FEW: usize = 16;

/// The `k` largest of `items`, largest first.
pub(crate) fn first<T: Ord>(items: impl Iterator<Item = T>, k: usize) -> Vec<T> {
    if k > FEW {
        let mut all: Vec<T> = items.collect();
        all.sort_unstable_by(|a, b| b.cmp(a));
        all.truncate(k);
        return all;
    }
    let mut top: Vec<T> = Vec::with_capacity(k);
    for x in items {
        if top.len() == k {
            if top.last().is_none_or(|last| x <= *last) {
                continue;
            }
            top.pop();
        }
        let at = top.partition_point(|t| *t > x);
        top.insert(at, x);
    }
    top
}
