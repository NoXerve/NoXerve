//! Where a blob store keeps its items: the [`Storage`] trait, and one in
//! memory.

use std::collections::BTreeMap;

use super::manifest::Hash;

/// Where a replica keeps manifests and chunks, by hash: a manifest under
/// its blob's id, a chunk under its own hash. Everything put here has been
/// checked against its hash.
pub trait Storage {
    /// The bytes stored under `hash`.
    fn get(&self, hash: &Hash) -> Option<Vec<u8>>;
    /// Whether anything is stored under `hash`.
    fn contains(&self, hash: &Hash) -> bool;
    /// Stores `bytes` under `hash`.
    fn put(&mut self, hash: Hash, bytes: Vec<u8>);
    /// Removes what is stored under `hash`, if anything.
    fn remove(&mut self, hash: &Hash);
}

/// A [`Storage`] in memory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryStorage {
    items: BTreeMap<Hash, Vec<u8>>,
}

impl MemoryStorage {
    /// An empty storage.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of items stored.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether nothing is stored.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The hashes stored.
    pub fn hashes(&self) -> impl Iterator<Item = &Hash> {
        self.items.keys()
    }
}

impl Storage for MemoryStorage {
    fn get(&self, hash: &Hash) -> Option<Vec<u8>> {
        self.items.get(hash).cloned()
    }
    fn contains(&self, hash: &Hash) -> bool {
        self.items.contains_key(hash)
    }
    fn put(&mut self, hash: Hash, bytes: Vec<u8>) {
        self.items.insert(hash, bytes);
    }
    fn remove(&mut self, hash: &Hash) {
        self.items.remove(hash);
    }
}
