//! What keeps the files of the spaces: the [`Backend`] trait, and the
//! handles, kinds and stats it speaks of.

use std::time::SystemTime;

use super::ENTRY;
use super::error::Result;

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
/// fails with [`Error::NotPermitted`](super::Error::NotPermitted) when a path is absolute, or when `..`
/// or a symbolic link would lead out of it. Only the last name of a path is
/// followed or not, as `follow` says; the others are always followed.
///
/// A backend counts nothing and checks no sizes or permissions: [`Spaces`](super::Spaces)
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
    /// [`Error::NotPermitted`](super::Error::NotPermitted) when the target is absolute.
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
