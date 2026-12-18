//! Storage spaces: the files a hosted worker may keep, and the host's own
//! `wasi:filesystem`.
//!
//! A worker's manifest declares its spaces (`[storage]`): `/data` and
//! `/cache`, each with a size, and the package's read-only `/assets`. The
//! host serves them to the component through its own implementation of
//! `wasi:filesystem` (the `wasi` module), over a [`Backend`] of this module's own:
//!
//! * [`local::Local`]: directories on the node, opened with cap-std, which
//!   resolves every path beneath the directory it starts from, so neither
//!   `..` nor a symbolic link leads out of a space;
//! * [`memory::Memory`]: a tree in memory, for tests and deterministic runs.
//!
//! [`Spaces`] stands between the two, and is the only place that counts
//! bytes: every call that can make a space hold more passes through it,
//! whichever backend holds the files. A backend stores and resolves; it
//! never decides whether a write fits.
//!
//! # What a space holds
//!
//! A space's usage is the sum of the charges of the entries in it, its root
//! excepted:
//!
//! * every entry (file, directory, symbolic link) costs [`ENTRY`] bytes, the
//!   block a file system spends on it at least, so a space cannot be filled
//!   with empty names for free;
//! * a file costs, besides, its length: the logical size, holes included.
//!   A sparse file is counted as if it were written in full, so filling its
//!   holes later never takes the space past its size;
//! * hard links are refused (`link-at` fails with `not-permitted`), so every
//!   file has one name, and removing it frees exactly what it cost;
//! * a file removed while a descriptor still has it open keeps its charge
//!   until the last descriptor closes, since the node keeps its bytes until
//!   then; writes to it are still counted.
//!
//! A write, an append, a change of size, a new entry, or a rename that
//! moves entries into another space, which would take a space past its
//! size, fails with `insufficient-space` and changes nothing. A copy is a
//! read and a write, so it is counted like any write. Usage is rebuilt from
//! the files when the spaces are opened, so it holds across restarts; a
//! space found larger than its size (its manifest shrank it) refuses to
//! grow, and lets entries be removed.
//!
//! Nothing here reads a clock or waits: every operation completes or fails
//! when it is called.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};

mod backend;
mod error;
pub mod local;
pub mod memory;
#[cfg(test)]
mod suite;
pub(crate) mod wasi;

pub use backend::{Backend, Entry, Handle, Kind, NodeId, Open, SetTime, Stat};
pub(crate) use error::from_io;
pub use error::{Error, Result};

/// The charge of every entry of a space, besides a file's length: one
/// block of a typical file system.
pub const ENTRY: u64 = 4096;

/// The most bytes one read or write moves.
pub const MAX_IO: usize = 1 << 20;

/// The longest target a symbolic link may have, in bytes; its entry's
/// charge covers it.
pub const MAX_LINK: usize = ENTRY as usize;

/// What a space is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Read only, never counted (`/assets`).
    ReadOnly,
    /// Writable, holding at most this many bytes.
    Sized(u64),
}

/// The accounts of the spaces of a backend: the only owner of their sizes.
/// Every operation of a hosted worker on its files goes through here; one
/// runs at a time.
pub struct Spaces {
    backend: Box<dyn Backend>,
    ledger: Mutex<Ledger>,
}

impl std::fmt::Debug for Spaces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spaces").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Ledger {
    /// Per space: what it is and how many bytes it holds.
    spaces: Vec<Account>,
    /// Every open handle.
    handles: BTreeMap<Handle, Opened>,
    /// Every open file or directory: which space it is in now, how many
    /// handles have it, and whether it has lost its name.
    nodes: BTreeMap<NodeId, Node>,
}

struct Account {
    mode: Mode,
    used: u64,
}

#[derive(Clone, Copy)]
struct Opened {
    node: NodeId,
    kind: Kind,
    read: bool,
    write: bool,
}

struct Node {
    space: usize,
    handles: u32,
    /// Removed while open: its charge is still counted, until its last
    /// handle closes.
    orphan: bool,
}

impl Ledger {
    fn opened(&self, h: Handle) -> Result<Opened> {
        self.handles.get(&h).copied().ok_or(Error::BadDescriptor)
    }

    fn space(&self, h: Handle) -> Result<usize> {
        let node = self.opened(h)?.node;
        Ok(self.nodes[&node].space)
    }

    fn writable(&self, space: usize) -> Result<u64> {
        match self.spaces[space].mode {
            Mode::ReadOnly => Err(Error::ReadOnly),
            Mode::Sized(size) => Ok(size),
        }
    }

    /// Fails unless `space` can take `more` bytes besides what it holds.
    fn fits(&self, space: usize, more: u64) -> Result<()> {
        let size = self.writable(space)?;
        let used = self.spaces[space].used;
        if more > 0 && used.checked_add(more).is_none_or(|total| total > size) {
            return Err(Error::InsufficientSpace);
        }
        Ok(())
    }

    fn add(&mut self, space: usize, bytes: u64) {
        let used = &mut self.spaces[space].used;
        *used = used.saturating_add(bytes);
    }

    fn sub(&mut self, space: usize, bytes: u64) {
        let used = &mut self.spaces[space].used;
        *used = used.saturating_sub(bytes);
    }

    /// Frees what a removed entry cost, or, for a file that is still open,
    /// keeps it until its last handle closes.
    fn removed(&mut self, space: usize, stat: &Stat) {
        if stat.kind == Kind::File
            && let Some(node) = self.nodes.get_mut(&stat.id)
        {
            node.orphan = true;
            return;
        }
        self.sub(space, stat.charge());
    }

    fn register(&mut self, h: Handle, stat: &Stat, space: usize, read: bool, write: bool) {
        let id = stat.id;
        let node = self.nodes.entry(id).or_insert(Node {
            space,
            handles: 0,
            orphan: false,
        });
        node.handles += 1;
        self.handles.insert(
            h,
            Opened {
                node: id,
                kind: stat.kind,
                read,
                write,
            },
        );
    }
}

/// What a handle may do, as [`Spaces::access`] says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    /// What it refers to.
    pub kind: Kind,
    /// Its file may be read.
    pub read: bool,
    /// Its file may be written.
    pub write: bool,
    /// It is in a writable space: a directory's entries may change.
    pub mutate: bool,
}

impl Spaces {
    /// Opens the spaces of `backend`, one per entry of `modes`, and counts
    /// what each holds by walking its files.
    pub fn new(backend: Box<dyn Backend>, modes: &[Mode]) -> Result<Self> {
        let spaces = Self {
            backend,
            ledger: Mutex::new(Ledger::default()),
        };
        let mut accounts = Vec::with_capacity(modes.len());
        for (space, mode) in modes.iter().enumerate() {
            let used = match mode {
                Mode::ReadOnly => 0,
                Mode::Sized(_) => {
                    let root = spaces.backend.root(space)?;
                    let walked = walk(&*spaces.backend, root, ".");
                    spaces.backend.close(root);
                    // The root itself costs nothing.
                    walked?.charge - ENTRY
                }
            };
            accounts.push(Account { mode: *mode, used });
        }
        spaces.lock().spaces = accounts;
        Ok(spaces)
    }

    fn lock(&self) -> MutexGuard<'_, Ledger> {
        // A panic while the ledger was held leaves it as consistent as the
        // operation left it; the accounts stay usable.
        self.ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How many spaces there are.
    pub fn len(&self) -> usize {
        self.lock().spaces.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many bytes `space` holds, as counted.
    pub fn used(&self, space: usize) -> u64 {
        self.lock().spaces[space].used
    }

    /// What `space` is.
    pub fn mode(&self, space: usize) -> Mode {
        self.lock().spaces[space].mode
    }

    /// Opens a handle to the root of `space`.
    pub fn root(&self, space: usize) -> Result<Handle> {
        let mut ledger = self.lock();
        if space >= ledger.spaces.len() {
            return Err(Error::BadDescriptor);
        }
        let h = self.backend.root(space)?;
        let stat = match self.backend.stat(h) {
            Ok(stat) => stat,
            Err(e) => {
                self.backend.close(h);
                return Err(e);
            }
        };
        ledger.register(h, &stat, space, true, false);
        Ok(h)
    }

    /// Closes a handle. A file removed while open frees its charge when its
    /// last handle closes.
    pub fn close(&self, h: Handle) {
        let mut ledger = self.lock();
        let Some(opened) = ledger.handles.remove(&h) else {
            return;
        };
        let node = ledger
            .nodes
            .get_mut(&opened.node)
            .expect("an open handle's node is known");
        node.handles -= 1;
        if node.handles == 0 {
            let node = ledger.nodes.remove(&opened.node).expect("known");
            if node.orphan {
                let size = self.backend.stat(h).map_or(0, |s| s.size);
                ledger.sub(node.space, ENTRY.saturating_add(size));
            }
        }
        self.backend.close(h);
    }

    /// What a handle may do.
    pub fn access(&self, h: Handle) -> Result<Access> {
        let ledger = self.lock();
        let opened = ledger.opened(h)?;
        let space = ledger.space(h)?;
        Ok(Access {
            kind: opened.kind,
            read: opened.read,
            write: opened.write,
            mutate: opened.kind == Kind::Directory && ledger.spaces[space].mode != Mode::ReadOnly,
        })
    }

    /// The space a handle's file or directory is in now.
    pub fn space_of(&self, h: Handle) -> Result<usize> {
        self.lock().space(h)
    }

    /// What the handle refers to.
    pub fn stat(&self, h: Handle) -> Result<Stat> {
        let ledger = self.lock();
        ledger.opened(h)?;
        self.backend.stat(h)
    }

    /// What `path` names.
    pub fn stat_at(&self, dir: Handle, path: &str, follow: bool) -> Result<Stat> {
        let ledger = self.lock();
        directory(&ledger, dir)?;
        self.backend.stat_at(dir, path, follow)
    }

    /// Opens `path` beneath `dir`. Creating a file costs [`ENTRY`] bytes;
    /// emptying one frees its length.
    pub fn open_at(&self, dir: Handle, path: &str, follow: bool, open: Open) -> Result<Handle> {
        let mut ledger = self.lock();
        directory(&ledger, dir)?;
        if open.directory && (open.create || open.exclusive || open.truncate) {
            return Err(Error::Invalid);
        }
        let space = ledger.space(dir)?;
        // Creating and emptying write, so they need a writable space too.
        let write = open.write || open.create || open.truncate;
        if write {
            ledger.writable(space)?;
        }
        let before = match self.backend.stat_at(dir, path, follow) {
            Ok(stat) => Some(stat),
            Err(Error::NoEntry) if open.create => None,
            Err(e) => return Err(e),
        };
        match &before {
            None => ledger.fits(space, ENTRY)?,
            Some(_) if open.create && open.exclusive => return Err(Error::Exist),
            Some(s) if s.kind == Kind::Directory && write => return Err(Error::IsDirectory),
            Some(s) if open.directory && s.kind != Kind::Directory => {
                return Err(Error::NotDirectory);
            }
            Some(_) => {}
        }
        let read = open.read || !write;
        let open = Open {
            read,
            write,
            ..open
        };
        let h = self.backend.open_at(dir, path, follow, open)?;
        let stat = match self.backend.stat(h) {
            Ok(stat) => stat,
            Err(e) => {
                self.backend.close(h);
                return Err(e);
            }
        };
        // A node open through another handle is where that handle says.
        let space = ledger.nodes.get(&stat.id).map_or(space, |n| n.space);
        match before {
            None => ledger.add(space, ENTRY),
            Some(before) if open.truncate && before.kind == Kind::File => {
                ledger.sub(space, before.size);
            }
            Some(_) => {}
        }
        ledger.register(h, &stat, space, read, write);
        Ok(h)
    }

    /// Reads at most `len` bytes (and at most [`MAX_IO`]) from `offset`.
    pub fn read(&self, h: Handle, offset: u64, len: u64) -> Result<Vec<u8>> {
        let ledger = self.lock();
        let opened = file(&ledger, h)?;
        if !opened.read {
            return Err(Error::BadDescriptor);
        }
        let len = usize::try_from(len).unwrap_or(usize::MAX).min(MAX_IO);
        self.backend.read(h, offset, len)
    }

    /// Writes `data` at `offset`. It fails with
    /// [`Error::InsufficientSpace`], writing nothing, if the file's new end
    /// would take its space past its size; a gap before `offset` counts as
    /// written.
    pub fn write(&self, h: Handle, offset: u64, data: &[u8]) -> Result<usize> {
        let mut ledger = self.lock();
        self.write_locked(&mut ledger, h, Some(offset), data)
    }

    /// Writes `data` at the file's end.
    pub fn append(&self, h: Handle, data: &[u8]) -> Result<usize> {
        let mut ledger = self.lock();
        self.write_locked(&mut ledger, h, None, data)
    }

    fn write_locked(
        &self,
        ledger: &mut Ledger,
        h: Handle,
        offset: Option<u64>,
        data: &[u8],
    ) -> Result<usize> {
        let opened = file(ledger, h)?;
        if !opened.write {
            return Err(Error::BadDescriptor);
        }
        let space = ledger.space(h)?;
        ledger.writable(space)?;
        if data.len() > MAX_IO {
            return Err(Error::Invalid);
        }
        let size = self.backend.stat(h)?.size;
        let offset = offset.unwrap_or(size);
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(Error::FileTooLarge)?;
        ledger.fits(space, end.saturating_sub(size))?;
        let written = self.backend.write(h, offset, data)?;
        // Count what the file grew by, even if the backend wrote less.
        let grown = self.backend.stat(h).map_or(end, |s| s.size);
        ledger.add(space, grown.saturating_sub(size));
        Ok(written)
    }

    /// Cuts or extends a file to `size` bytes; growing counts like a write.
    pub fn set_size(&self, h: Handle, size: u64) -> Result<()> {
        let mut ledger = self.lock();
        let opened = file(&ledger, h)?;
        if !opened.write {
            return Err(Error::BadDescriptor);
        }
        let space = ledger.space(h)?;
        ledger.writable(space)?;
        let before = self.backend.stat(h)?.size;
        ledger.fits(space, size.saturating_sub(before))?;
        self.backend.set_size(h, size)?;
        if size > before {
            ledger.add(space, size - before);
        } else {
            ledger.sub(space, before - size);
        }
        Ok(())
    }

    /// Makes what was written durable.
    pub fn sync(&self, h: Handle, data_only: bool) -> Result<()> {
        let ledger = self.lock();
        ledger.opened(h)?;
        self.backend.sync(h, data_only)
    }

    /// Sets the times of what the handle refers to.
    pub fn set_times(&self, h: Handle, accessed: SetTime, modified: SetTime) -> Result<()> {
        let ledger = self.lock();
        let space = ledger.space(h)?;
        ledger.writable(space)?;
        self.backend.set_times(h, accessed, modified)
    }

    /// Sets the times of what `path` names.
    pub fn set_times_at(
        &self,
        dir: Handle,
        path: &str,
        follow: bool,
        accessed: SetTime,
        modified: SetTime,
    ) -> Result<()> {
        let ledger = self.lock();
        mutable(&ledger, dir)?;
        self.backend
            .set_times_at(dir, path, follow, accessed, modified)
    }

    /// Lists a directory.
    pub fn read_dir(&self, dir: Handle) -> Result<Vec<Entry>> {
        let ledger = self.lock();
        directory(&ledger, dir)?;
        self.backend.read_dir(dir)
    }

    /// Creates a directory, for [`ENTRY`] bytes.
    pub fn create_dir_at(&self, dir: Handle, path: &str) -> Result<()> {
        let mut ledger = self.lock();
        let space = mutable(&ledger, dir)?;
        ledger.fits(space, ENTRY)?;
        self.backend.create_dir_at(dir, path)?;
        ledger.add(space, ENTRY);
        Ok(())
    }

    /// Creates a symbolic link, for [`ENTRY`] bytes. Its target must be
    /// relative and at most [`MAX_LINK`] bytes long.
    pub fn symlink_at(&self, dir: Handle, target: &str, path: &str) -> Result<()> {
        let mut ledger = self.lock();
        let space = mutable(&ledger, dir)?;
        if target.starts_with('/') {
            return Err(Error::NotPermitted);
        }
        if target.is_empty() {
            return Err(Error::NoEntry);
        }
        if target.len() > MAX_LINK {
            return Err(Error::NameTooLong);
        }
        ledger.fits(space, ENTRY)?;
        self.backend.symlink_at(dir, target, path)?;
        ledger.add(space, ENTRY);
        Ok(())
    }

    /// Reads the target of a symbolic link.
    pub fn readlink_at(&self, dir: Handle, path: &str) -> Result<String> {
        let ledger = self.lock();
        directory(&ledger, dir)?;
        self.backend.readlink_at(dir, path)
    }

    /// Removes a file or a symbolic link, freeing its charge (a file still
    /// open, when its last handle closes).
    pub fn unlink_at(&self, dir: Handle, path: &str) -> Result<()> {
        let mut ledger = self.lock();
        let space = mutable(&ledger, dir)?;
        let stat = self.backend.stat_at(dir, path, false)?;
        if stat.kind == Kind::Directory {
            return Err(Error::IsDirectory);
        }
        self.backend.unlink_at(dir, path)?;
        ledger.removed(space, &stat);
        Ok(())
    }

    /// Removes an empty directory, freeing its [`ENTRY`] bytes.
    pub fn remove_dir_at(&self, dir: Handle, path: &str) -> Result<()> {
        let mut ledger = self.lock();
        let space = mutable(&ledger, dir)?;
        let stat = self.backend.stat_at(dir, path, false)?;
        if stat.kind != Kind::Directory {
            return Err(Error::NotDirectory);
        }
        self.backend.remove_dir_at(dir, path)?;
        // A removed directory takes no new entries, so it never grows.
        ledger.sub(space, ENTRY);
        Ok(())
    }

    /// Refuses a hard link: every file has one name (see the module's
    /// documentation).
    pub fn link_at(&self, old_dir: Handle, new_dir: Handle) -> Result<()> {
        let ledger = self.lock();
        mutable(&ledger, old_dir)?;
        mutable(&ledger, new_dir)?;
        Err(Error::NotPermitted)
    }

    /// Renames an entry, replacing what `new` names. Within a space the
    /// space never grows; into another space, the entry's whole charge
    /// (a directory's with everything in it) moves, and must fit there.
    pub fn rename_at(&self, old_dir: Handle, old: &str, new_dir: Handle, new: &str) -> Result<()> {
        let mut ledger = self.lock();
        let from = mutable(&ledger, old_dir)?;
        let to = mutable(&ledger, new_dir)?;
        let source = self.backend.stat_at(old_dir, old, false)?;
        let target = match self.backend.stat_at(new_dir, new, false) {
            Ok(stat) => Some(stat),
            Err(Error::NoEntry) => None,
            Err(e) => return Err(e),
        };
        // Renaming an entry onto itself changes nothing.
        if target.as_ref().is_some_and(|t| t.id == source.id) {
            return self.backend.rename_at(old_dir, old, new_dir, new);
        }
        // What may replace what, the same on every backend and system: a
        // directory only an empty directory, anything else anything but a
        // directory.
        if let Some(t) = &target {
            match (source.kind == Kind::Directory, t.kind == Kind::Directory) {
                (true, false) => return Err(Error::NotDirectory),
                (false, true) => return Err(Error::IsDirectory),
                (true, true) if !self.empty_dir(new_dir, new)? => return Err(Error::NotEmpty),
                _ => {}
            }
        }
        if from == to {
            self.backend.rename_at(old_dir, old, new_dir, new)?;
            if let Some(t) = &target {
                ledger.removed(to, t);
            }
            return Ok(());
        }
        // What the replaced entry frees at once: nothing for a file that is
        // still open.
        let freed = match &target {
            Some(t) if t.kind == Kind::File && ledger.nodes.contains_key(&t.id) => 0,
            Some(t) => t.charge(),
            None => 0,
        };
        let moved = walk(&*self.backend, old_dir, old)?;
        ledger.fits(to, moved.charge.saturating_sub(freed))?;
        self.backend.rename_at(old_dir, old, new_dir, new)?;
        ledger.sub(from, moved.charge);
        ledger.add(to, moved.charge);
        for id in &moved.ids {
            if let Some(node) = ledger.nodes.get_mut(id) {
                node.space = to;
            }
        }
        if let Some(t) = &target {
            ledger.removed(to, t);
        }
        Ok(())
    }
}

impl Spaces {
    /// Whether the directory `path` names has no entries.
    fn empty_dir(&self, dir: Handle, path: &str) -> Result<bool> {
        let open = Open {
            read: true,
            directory: true,
            ..Open::default()
        };
        let h = self.backend.open_at(dir, path, false, open)?;
        let entries = self.backend.read_dir(h);
        self.backend.close(h);
        Ok(entries?.is_empty())
    }
}

/// What a walk of a tree found: its whole charge, and the identity of
/// every file and directory in it.
struct Walked {
    charge: u64,
    ids: BTreeSet<NodeId>,
}

/// Counts the entry `path` names beneath `dir` and, for a directory,
/// everything in it, without following symbolic links.
fn walk(backend: &dyn Backend, dir: Handle, path: &str) -> Result<Walked> {
    let mut walked = Walked {
        charge: 0,
        ids: BTreeSet::new(),
    };
    let top = backend.stat_at(dir, path, false)?;
    walked.charge = top.charge();
    walked.ids.insert(top.id);
    if top.kind != Kind::Directory {
        return Ok(walked);
    }
    let open = Open {
        read: true,
        directory: true,
        ..Open::default()
    };
    // Directories still to list, each open. An explicit stack, so a deep
    // tree cannot exhaust the host's own stack.
    let mut pending = vec![backend.open_at(dir, path, false, open)?];
    let mut result = Ok(());
    while let Some(h) = pending.pop() {
        if result.is_ok() {
            result = (|| -> Result<()> {
                for entry in backend.read_dir(h)? {
                    let stat = backend.stat_at(h, &entry.name, false)?;
                    walked.charge = walked.charge.saturating_add(stat.charge());
                    walked.ids.insert(stat.id);
                    if stat.kind == Kind::Directory {
                        pending.push(backend.open_at(h, &entry.name, false, open)?);
                    }
                }
                Ok(())
            })();
        }
        backend.close(h);
    }
    result.map(|()| walked)
}

/// The handle's directory, or the error for anything else.
fn directory(ledger: &Ledger, h: Handle) -> Result<Opened> {
    let opened = ledger.opened(h)?;
    if opened.kind != Kind::Directory {
        return Err(Error::NotDirectory);
    }
    Ok(opened)
}

/// The handle's file, or the error for anything else.
fn file(ledger: &Ledger, h: Handle) -> Result<Opened> {
    let opened = ledger.opened(h)?;
    if opened.kind == Kind::Directory {
        return Err(Error::BadDescriptor);
    }
    Ok(opened)
}

/// The space of a directory whose entries may change.
fn mutable(ledger: &Ledger, dir: Handle) -> Result<usize> {
    directory(ledger, dir)?;
    let space = ledger.space(dir)?;
    ledger.writable(space)?;
    Ok(space)
}
