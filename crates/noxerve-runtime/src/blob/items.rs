//! The items of a `blob` object on one worker: in memory, or in files.

use super::*;

/// Where a worker keeps the items of one `blob` object: in memory, or in
/// files under a directory. Clones share the same items.
#[derive(Clone)]
pub(crate) struct Items(Arc<ItemsInner>);

pub(super) enum ItemsInner {
    Memory(Mutex<BTreeMap<Hash, Bytes>>),
    Disk {
        root: StoragePath,
        present: Mutex<BTreeSet<Hash>>,
    },
}

impl Items {
    pub(super) fn memory() -> Self {
        Self(Arc::new(ItemsInner::Memory(Mutex::new(BTreeMap::new()))))
    }

    /// The items stored under `root`.
    pub(super) fn open(root: StoragePath) -> std::io::Result<Self> {
        let mut present = BTreeSet::new();
        for dir in root.open()? {
            if u8::from_str_radix(&dir, 16).is_err() {
                continue;
            }
            let dir = root.join(dir);
            for name in dir.open()? {
                if let Ok(hash) = name.parse::<BlobId>() {
                    present.insert(hash.0);
                }
            }
        }
        Ok(Self(Arc::new(ItemsInner::Disk {
            root,
            present: Mutex::new(present),
        })))
    }

    pub(super) fn path(root: &StoragePath, hash: &Hash) -> StoragePath {
        root.join(format!("{:02x}", hash[0]))
            .join(BlobId(*hash).to_string())
    }

    pub(crate) fn has(&self, hash: &Hash) -> bool {
        match &*self.0 {
            ItemsInner::Memory(items) => items.lock().expect("items lock").contains_key(hash),
            ItemsInner::Disk { present, .. } => present.lock().expect("items lock").contains(hash),
        }
    }

    pub(super) fn read(&self, hash: &Hash) -> std::io::Result<Option<Bytes>> {
        match &*self.0 {
            ItemsInner::Memory(items) => Ok(items.lock().expect("items lock").get(hash).cloned()),
            ItemsInner::Disk { root, present } => {
                if !present.lock().expect("items lock").contains(hash) {
                    return Ok(None);
                }
                let bytes = Self::path(root, hash).read()?;
                if bytes.is_none() {
                    present.lock().expect("items lock").remove(hash);
                }
                Ok(bytes.map(Bytes::from))
            }
        }
    }

    /// Stores `bytes` under `hash`, unless something is stored there.
    pub(super) fn write(&self, hash: &Hash, bytes: &[u8]) -> std::io::Result<()> {
        if self.has(hash) {
            return Ok(());
        }
        match &*self.0 {
            ItemsInner::Memory(items) => {
                items
                    .lock()
                    .expect("items lock")
                    .insert(*hash, Bytes::copy_from_slice(bytes));
            }
            ItemsInner::Disk { root, present } => {
                Self::path(root, hash).write(bytes)?;
                present.lock().expect("items lock").insert(*hash);
            }
        }
        Ok(())
    }

    /// Stores `bytes` under `hash`, also over an item there that was
    /// damaged: a write is stored whole when it returns.
    pub(super) fn rewrite(&self, hash: &Hash, bytes: &[u8]) -> std::io::Result<()> {
        if self.read(hash)?.is_some_and(|stored| stored != bytes) {
            self.delete(hash);
        }
        self.write(hash, bytes)
    }

    pub(super) fn hashes(&self) -> Vec<Hash> {
        match &*self.0 {
            ItemsInner::Memory(items) => {
                items.lock().expect("items lock").keys().copied().collect()
            }
            ItemsInner::Disk { present, .. } => present
                .lock()
                .expect("items lock")
                .iter()
                .copied()
                .collect(),
        }
    }
}

impl Items {
    /// The manifest of `id`, if it is stored.
    pub(super) fn manifest(&self, id: BlobId) -> Option<Manifest> {
        let bytes = self.read(&id.0).ok().flatten()?;
        Manifest::decode(&bytes).ok().filter(|m| m.id() == id)
    }

    pub(super) fn delete(&self, hash: &Hash) {
        match &*self.0 {
            ItemsInner::Memory(items) => {
                items.lock().expect("items lock").remove(hash);
            }
            ItemsInner::Disk { root, present } => {
                present.lock().expect("items lock").remove(hash);
                let _ = Self::path(root, hash).remove();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_on_disk_survive_and_temporary_files_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = StoragePath::files(dir.path()).join("items");
        let items = Items::open(root.clone()).unwrap();
        let hash = chunk_hash(b"hello");
        items.write(&hash, b"hello").unwrap();
        assert!(items.has(&hash));
        let stray = root.join(format!("{:02x}", hash[0])).join(".x.tmp");
        std::fs::write(stray.path(), b"half").unwrap();
        let again = Items::open(root.clone()).unwrap();
        assert_eq!(again.read(&hash).unwrap().unwrap().as_ref(), b"hello");
        assert_eq!(again.hashes(), vec![hash]);
        assert!(!stray.path().exists());
        Items::path(&root, &hash).write(b"hellp").unwrap();
        again.rewrite(&hash, b"hello").unwrap();
        assert_eq!(again.read(&hash).unwrap().unwrap().as_ref(), b"hello");
        again.delete(&hash);
        assert!(!again.has(&hash));
        assert!(again.read(&hash).unwrap().is_none());
    }
}
