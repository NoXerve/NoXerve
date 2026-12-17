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
use std::time::SystemTime;

pub mod local;
pub mod memory;
#[cfg(test)]
mod suite;
pub(crate) mod wasi;

/// The charge of every entry of a space, besides a file's length: one
/// block of a typical file system.
pub const ENTRY: u64 = 4096;

/// The most bytes one read or write moves.
pub const MAX_IO: usize = 1 << 20;

/// The longest target a symbolic link may have, in bytes; its entry's
/// charge covers it.
pub const MAX_LINK: usize = ENTRY as usize;

/// Why an operation failed: the `error-code`s of `wasi:filesystem` that
/// spaces give.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Permission denied by the node.
    #[error("permission denied")]
    Access,
    /// The descriptor does not allow the operation.
    #[error("bad descriptor")]
    BadDescriptor,
    /// The entry is in use.
    #[error("busy")]
    Busy,
    /// An entry with that name exists.
    #[error("exists")]
    Exist,
    /// The file would be larger than a file may be.
    #[error("file too large")]
    FileTooLarge,
    /// A name is not valid UTF-8.
    #[error("illegal byte sequence")]
    IllegalByteSequence,
    /// An argument is not valid.
    #[error("invalid argument")]
    Invalid,
    /// The node failed to read or write.
    #[error("i/o error")]
    Io,
    /// The entry is a directory.
    #[error("is a directory")]
    IsDirectory,
    /// Too many symbolic links were followed.
    #[error("too many symbolic links")]
    Loop,
    /// A name or a link target is too long.
    #[error("name too long")]
    NameTooLong,
    /// No entry has that name.
    #[error("no such entry")]
    NoEntry,
    /// The node ran out of memory.
    #[error("insufficient memory")]
    InsufficientMemory,
    /// The space would hold more than its size.
    #[error("insufficient space")]
    InsufficientSpace,
    /// A component of the path is not a directory.
    #[error("not a directory")]
    NotDirectory,
    /// The directory is not empty.
    #[error("directory not empty")]
    NotEmpty,
    /// The operation is not supported.
    #[error("unsupported")]
    Unsupported,
    /// A value does not fit.
    #[error("overflow")]
    Overflow,
    /// Not permitted: an absolute path, a path or a link that leads out of
    /// the directory it starts from, or a hard link.
    #[error("not permitted")]
    NotPermitted,
    /// The space is read-only.
    #[error("read-only")]
    ReadOnly,
    /// The two entries are in different backends.
    #[error("cross-device link")]
    CrossDevice,
    /// Too many links.
    #[error("too many links")]
    TooManyLinks,
    /// Interrupted.
    #[error("interrupted")]
    Interrupted,
}

/// What a backend's operations return.
pub type Result<T> = std::result::Result<T, Error>;

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        from_io(&e)
    }
}

/// The error of an operation of the node's file system.
pub(crate) fn from_io(e: &std::io::Error) -> Error {
    if let Some(code) = e.raw_os_error().and_then(from_os) {
        return code;
    }
    use std::io::ErrorKind as K;
    match e.kind() {
        K::NotFound => Error::NoEntry,
        // cap-std refuses a path that leads out of its directory with
        // `PermissionDenied` and no code of the system.
        K::PermissionDenied => Error::NotPermitted,
        K::AlreadyExists => Error::Exist,
        K::InvalidInput | K::InvalidFilename => Error::Invalid,
        K::IsADirectory => Error::IsDirectory,
        K::NotADirectory => Error::NotDirectory,
        K::DirectoryNotEmpty => Error::NotEmpty,
        K::StorageFull | K::QuotaExceeded => Error::InsufficientSpace,
        K::FileTooLarge => Error::FileTooLarge,
        K::ReadOnlyFilesystem => Error::ReadOnly,
        K::CrossesDevices => Error::CrossDevice,
        K::ResourceBusy => Error::Busy,
        K::TooManyLinks => Error::TooManyLinks,
        K::OutOfMemory => Error::InsufficientMemory,
        K::Interrupted => Error::Interrupted,
        K::Unsupported => Error::Unsupported,
        K::InvalidData => Error::IllegalByteSequence,
        _ => Error::Io,
    }
}

#[cfg(unix)]
fn from_os(code: i32) -> Option<Error> {
    use rustix::io::Errno;
    Some(match Errno::from_raw_os_error(code) {
        Errno::PERM => Error::NotPermitted,
        Errno::NOENT => Error::NoEntry,
        Errno::NOMEM => Error::InsufficientMemory,
        Errno::IO => Error::Io,
        Errno::BADF => Error::BadDescriptor,
        Errno::BUSY => Error::Busy,
        Errno::ACCESS => Error::Access,
        Errno::NOTDIR => Error::NotDirectory,
        Errno::ISDIR => Error::IsDirectory,
        Errno::INVAL => Error::Invalid,
        Errno::EXIST => Error::Exist,
        Errno::FBIG => Error::FileTooLarge,
        Errno::NOSPC | Errno::DQUOT => Error::InsufficientSpace,
        Errno::MLINK => Error::TooManyLinks,
        Errno::NAMETOOLONG => Error::NameTooLong,
        Errno::NOTEMPTY => Error::NotEmpty,
        Errno::LOOP => Error::Loop,
        Errno::OVERFLOW => Error::Overflow,
        Errno::ILSEQ => Error::IllegalByteSequence,
        Errno::NOTSUP => Error::Unsupported,
        Errno::INTR => Error::Interrupted,
        Errno::ROFS => Error::ReadOnly,
        Errno::XDEV => Error::CrossDevice,
        _ => return None,
    })
}

#[cfg(windows)]
fn from_os(code: i32) -> Option<Error> {
    use windows_sys::Win32::Foundation as F;
    Some(match code as u32 {
        F::ERROR_FILE_NOT_FOUND | F::ERROR_PATH_NOT_FOUND | F::ERROR_INVALID_NAME => Error::NoEntry,
        F::ERROR_ACCESS_DENIED | F::ERROR_SHARING_VIOLATION => Error::Access,
        F::ERROR_PRIVILEGE_NOT_HELD => Error::NotPermitted,
        F::ERROR_INVALID_HANDLE => Error::BadDescriptor,
        F::ERROR_NOT_ENOUGH_MEMORY | F::ERROR_OUTOFMEMORY => Error::InsufficientMemory,
        F::ERROR_DIR_NOT_EMPTY => Error::NotEmpty,
        F::ERROR_NOT_READY | F::ERROR_BUSY => Error::Busy,
        F::ERROR_NOT_SUPPORTED => Error::Unsupported,
        F::ERROR_FILE_EXISTS | F::ERROR_ALREADY_EXISTS => Error::Exist,
        F::ERROR_BUFFER_OVERFLOW | F::ERROR_FILENAME_EXCED_RANGE => Error::NameTooLong,
        F::ERROR_NEGATIVE_SEEK | F::ERROR_NOT_A_REPARSE_POINT => Error::Invalid,
        F::ERROR_DIRECTORY => Error::NotDirectory,
        F::ERROR_STOPPED_ON_SYMLINK => Error::Loop,
        F::ERROR_DIRECTORY_NOT_SUPPORTED => Error::IsDirectory,
        F::ERROR_DISK_FULL | F::ERROR_HANDLE_DISK_FULL => Error::InsufficientSpace,
        F::ERROR_NOT_SAME_DEVICE => Error::CrossDevice,
        F::ERROR_WRITE_PROTECT => Error::ReadOnly,
        _ => return None,
    })
}

#[cfg(not(any(unix, windows)))]
fn from_os(_code: i32) -> Option<Error> {
    None
}

/// A backend's handle to an open file or directory. A backend numbers its
/// handles itself; they are valid until [`Backend::close`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Handle(pub u64);

/// The identity of a file or directory: the same for every handle and every
/// name of it, for as long as it exists or is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u128);

/// What an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link.
    Symlink,
    /// Anything else the node has (a socket, a device): never made through
    /// a space, and only read.
    Other,
}

/// What a backend says about an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    /// What it is.
    pub kind: Kind,
    /// Its identity.
    pub id: NodeId,
    /// Its length in bytes (a file's logical size, holes included).
    pub size: u64,
    /// How many names it has.
    pub links: u64,
    /// When it was last read, if the backend keeps it.
    pub accessed: Option<SystemTime>,
    /// When its contents last changed, if the backend keeps it.
    pub modified: Option<SystemTime>,
    /// When its status last changed, if the backend keeps it.
    pub changed: Option<SystemTime>,
}

impl Stat {
    /// What the entry costs its space (see the module's documentation).
    pub fn charge(&self) -> u64 {
        match self.kind {
            Kind::File => ENTRY.saturating_add(self.size),
            Kind::Directory | Kind::Symlink | Kind::Other => ENTRY,
        }
    }
}

/// One entry of a directory listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Its name.
    pub name: String,
    /// What it is.
    pub kind: Kind,
}

/// How to open an entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Open {
    /// For reading.
    pub read: bool,
    /// For writing.
    pub write: bool,
    /// Create a file if there is none.
    pub create: bool,
    /// With `create`: fail if there is one.
    pub exclusive: bool,
    /// Empty the file.
    pub truncate: bool,
    /// Fail unless it is a directory.
    pub directory: bool,
}

/// A new time for an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetTime {
    /// Leave it.
    Keep,
    /// The node's current time, which the node's file system sets; nothing
    /// here reads a clock.
    Now,
    /// This time.
    At(SystemTime),
}

/// Where files are kept: the operations a space needs, on handles that the
/// backend numbers. A backend serves one or more spaces, each a tree with
/// its own root; a rename between two of them is the backend's own, and
/// between two backends it fails with `cross-device`.
///
/// Every path is relative to the directory handle it is given with, uses
/// `/` between names, and is resolved beneath that directory: a backend
/// fails with [`Error::NotPermitted`] when a path is absolute, or when `..`
/// or a symbolic link would lead out of it. Only the last name of a path is
/// followed or not, as `follow` says; the others are always followed.
///
/// A backend counts nothing and checks no sizes or permissions: [`Spaces`]
/// does both, before it calls the backend. Every method completes or fails
/// when it is called.
pub trait Backend: Send + Sync {
    /// Opens a new handle to the root of space `space`.
    fn root(&self, space: usize) -> Result<Handle>;
    /// Closes a handle. A file removed while open is gone once its last
    /// handle closes.
    fn close(&self, handle: Handle);
    /// What the handle refers to.
    fn stat(&self, handle: Handle) -> Result<Stat>;
    /// What `path` names.
    fn stat_at(&self, dir: Handle, path: &str, follow: bool) -> Result<Stat>;
    /// Opens `path`, creating or emptying a file as `open` says.
    fn open_at(&self, dir: Handle, path: &str, follow: bool, open: Open) -> Result<Handle>;
    /// Reads at most `len` bytes from `offset`; fewer at the end.
    fn read(&self, file: Handle, offset: u64, len: usize) -> Result<Vec<u8>>;
    /// Writes all of `data` at `offset`, filling any gap before it with
    /// zeros, and returns its length.
    fn write(&self, file: Handle, offset: u64, data: &[u8]) -> Result<usize>;
    /// Cuts or extends the file to `size` bytes.
    fn set_size(&self, file: Handle, size: u64) -> Result<()>;
    /// Makes what was written durable: the data only, or the metadata too.
    fn sync(&self, handle: Handle, data_only: bool) -> Result<()>;
    /// Sets the times of what the handle refers to.
    fn set_times(&self, handle: Handle, accessed: SetTime, modified: SetTime) -> Result<()>;
    /// Sets the times of what `path` names.
    fn set_times_at(
        &self,
        dir: Handle,
        path: &str,
        follow: bool,
        accessed: SetTime,
        modified: SetTime,
    ) -> Result<()>;
    /// Lists a directory, without `.` and `..`.
    fn read_dir(&self, dir: Handle) -> Result<Vec<Entry>>;
    /// Creates a directory.
    fn create_dir_at(&self, dir: Handle, path: &str) -> Result<()>;
    /// Removes an empty directory.
    fn remove_dir_at(&self, dir: Handle, path: &str) -> Result<()>;
    /// Removes a file or a symbolic link.
    fn unlink_at(&self, dir: Handle, path: &str) -> Result<()>;
    /// Renames an entry, replacing what the new path names, if anything.
    fn rename_at(&self, old_dir: Handle, old: &str, new_dir: Handle, new: &str) -> Result<()>;
    /// Creates a symbolic link at `path` to `target`.
    fn symlink_at(&self, dir: Handle, target: &str, path: &str) -> Result<()>;
    /// Reads the target of a symbolic link; fails with
    /// [`Error::NotPermitted`] when the target is absolute.
    fn readlink_at(&self, dir: Handle, path: &str) -> Result<String>;
}

/// A shared backend serves as itself: spaces opened again over it (after
/// a restart, say) see the same files.
impl<B: Backend + ?Sized> Backend for std::sync::Arc<B> {
    fn root(&self, space: usize) -> Result<Handle> {
        (**self).root(space)
    }
    fn close(&self, handle: Handle) {
        (**self).close(handle)
    }
    fn stat(&self, handle: Handle) -> Result<Stat> {
        (**self).stat(handle)
    }
    fn stat_at(&self, dir: Handle, path: &str, follow: bool) -> Result<Stat> {
        (**self).stat_at(dir, path, follow)
    }
    fn open_at(&self, dir: Handle, path: &str, follow: bool, open: Open) -> Result<Handle> {
        (**self).open_at(dir, path, follow, open)
    }
    fn read(&self, file: Handle, offset: u64, len: usize) -> Result<Vec<u8>> {
        (**self).read(file, offset, len)
    }
    fn write(&self, file: Handle, offset: u64, data: &[u8]) -> Result<usize> {
        (**self).write(file, offset, data)
    }
    fn set_size(&self, file: Handle, size: u64) -> Result<()> {
        (**self).set_size(file, size)
    }
    fn sync(&self, handle: Handle, data_only: bool) -> Result<()> {
        (**self).sync(handle, data_only)
    }
    fn set_times(&self, handle: Handle, accessed: SetTime, modified: SetTime) -> Result<()> {
        (**self).set_times(handle, accessed, modified)
    }
    fn set_times_at(
        &self,
        dir: Handle,
        path: &str,
        follow: bool,
        accessed: SetTime,
        modified: SetTime,
    ) -> Result<()> {
        (**self).set_times_at(dir, path, follow, accessed, modified)
    }
    fn read_dir(&self, dir: Handle) -> Result<Vec<Entry>> {
        (**self).read_dir(dir)
    }
    fn create_dir_at(&self, dir: Handle, path: &str) -> Result<()> {
        (**self).create_dir_at(dir, path)
    }
    fn remove_dir_at(&self, dir: Handle, path: &str) -> Result<()> {
        (**self).remove_dir_at(dir, path)
    }
    fn unlink_at(&self, dir: Handle, path: &str) -> Result<()> {
        (**self).unlink_at(dir, path)
    }
    fn rename_at(&self, old_dir: Handle, old: &str, new_dir: Handle, new: &str) -> Result<()> {
        (**self).rename_at(old_dir, old, new_dir, new)
    }
    fn symlink_at(&self, dir: Handle, target: &str, path: &str) -> Result<()> {
        (**self).symlink_at(dir, target, path)
    }
    fn readlink_at(&self, dir: Handle, path: &str) -> Result<String> {
        (**self).readlink_at(dir, path)
    }
}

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
