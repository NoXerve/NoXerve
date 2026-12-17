//! A backend over directories of the node, one per space, opened with
//! cap-std.
//!
//! cap-std resolves every path beneath the directory handle it starts from,
//! one name at a time: `..` above that directory, an absolute path and a
//! symbolic link that leads out of it (absolute, or relative with too many
//! `..`) all fail, as `wasi:filesystem` requires. It is the resolution
//! wasmtime's own `wasi:filesystem` has always used. On Linux it uses
//! `openat2` with `RESOLVE_BENEATH`, elsewhere it walks the path itself.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

use cap_fs_ext::{
    DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt, OpenOptionsMaybeDirExt,
    SystemTimeSpec,
};
use cap_std::fs::{Dir, Metadata, OpenOptions};

use super::{Backend, Entry, Error, Handle, Kind, NodeId, Open, Result, SetTime, Stat};

/// Spaces in directories of the node.
pub struct Local {
    roots: Vec<Dir>,
    table: Mutex<Table>,
}

#[derive(Default)]
struct Table {
    next: u64,
    open: BTreeMap<u64, Opened>,
}

enum Opened {
    File(std::fs::File),
    Dir(Dir),
}

impl Local {
    /// Opens one directory per space. They must exist.
    pub fn new(roots: &[PathBuf]) -> std::io::Result<Self> {
        let roots = roots
            .iter()
            .map(|path| Dir::open_ambient_dir(path, cap_std::ambient_authority()))
            .collect::<std::io::Result<_>>()?;
        Ok(Self {
            roots,
            table: Mutex::new(Table::default()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Table> {
        self.table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn insert(&self, opened: Opened) -> Handle {
        let mut table = self.lock();
        table.next += 1;
        let h = table.next;
        table.open.insert(h, opened);
        Handle(h)
    }
}

impl Table {
    fn get(&self, h: Handle) -> Result<&Opened> {
        self.open.get(&h.0).ok_or(Error::BadDescriptor)
    }

    fn dir(&self, h: Handle) -> Result<&Dir> {
        match self.get(h)? {
            Opened::Dir(dir) => Ok(dir),
            Opened::File(_) => Err(Error::NotDirectory),
        }
    }

    fn file(&self, h: Handle) -> Result<&std::fs::File> {
        match self.get(h)? {
            Opened::File(file) => Ok(file),
            Opened::Dir(_) => Err(Error::IsDirectory),
        }
    }
}

fn follow(yes: bool) -> FollowSymlinks {
    if yes {
        FollowSymlinks::Yes
    } else {
        FollowSymlinks::No
    }
}

fn spec(time: SetTime) -> Option<SystemTimeSpec> {
    match time {
        SetTime::Keep => None,
        SetTime::Now => Some(SystemTimeSpec::SymbolicNow),
        SetTime::At(t) => Some(SystemTimeSpec::Absolute(
            cap_std::time::SystemTime::from_std(t),
        )),
    }
}

/// The same, for times set through a handle.
fn fd_spec(time: SetTime) -> Option<fs_set_times::SystemTimeSpec> {
    match time {
        SetTime::Keep => None,
        SetTime::Now => Some(fs_set_times::SystemTimeSpec::SymbolicNow),
        SetTime::At(t) => Some(fs_set_times::SystemTimeSpec::Absolute(t)),
    }
}

/// What metadata says, with the identity it carries. On Windows the
/// identity is only in metadata read from an open handle.
fn stat_of(meta: &Metadata) -> Stat {
    let kind = if meta.is_dir() {
        Kind::Directory
    } else if meta.is_file() {
        Kind::File
    } else if meta.is_symlink() {
        Kind::Symlink
    } else {
        Kind::Other
    };
    Stat {
        kind,
        id: NodeId(u128::from(meta.dev()) << 64 | u128::from(meta.ino())),
        size: meta.len(),
        links: meta.nlink(),
        accessed: meta.accessed().ok().map(|t| t.into_std()),
        modified: meta.modified().ok().map(|t| t.into_std()),
        changed: changed(meta),
    }
}

#[cfg(unix)]
fn changed(meta: &Metadata) -> Option<SystemTime> {
    use cap_fs_ext::OsMetadataExt;
    let secs = u64::try_from(meta.ctime()).ok()?;
    let nanos = u32::try_from(meta.ctime_nsec()).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::new(secs, nanos))
}

#[cfg(not(unix))]
fn changed(_meta: &Metadata) -> Option<SystemTime> {
    None
}

/// Opens `path` beneath `dir` only to read its metadata from the handle.
#[cfg(windows)]
fn stat_by_handle(dir: &Dir, path: &str, follows: bool) -> std::io::Result<Metadata> {
    let mut options = OpenOptions::new();
    options.read(true).follow(follow(follows)).maybe_dir(true);
    dir.open_with(path, &options)?.metadata()
}

/// Whether to open `path` so that it may be a directory. Anywhere but on
/// Windows, always. On Windows a handle that may be a directory is opened
/// without `FILE_SHARE_DELETE`, so that no one renames a directory beneath
/// a path being resolved; a file opened so could be neither removed nor
/// renamed while open, as POSIX allows. So there, only what is a directory,
/// or is asked for as one, is opened as one; should a file become a
/// directory in between, the open fails.
#[cfg(windows)]
fn maybe_dir(dir: &Dir, path: &str, follows: bool, open: Open) -> bool {
    let meta = if follows {
        dir.metadata(path)
    } else {
        dir.symlink_metadata(path)
    };
    open.directory || meta.is_ok_and(|m| m.is_dir())
}

#[cfg(not(windows))]
fn maybe_dir(_: &Dir, _: &str, _: bool, _: Open) -> bool {
    true
}

impl Backend for Local {
    fn root(&self, space: usize) -> Result<Handle> {
        let dir = self.roots.get(space).ok_or(Error::BadDescriptor)?;
        let dir = dir.try_clone()?;
        Ok(self.insert(Opened::Dir(dir)))
    }

    fn close(&self, handle: Handle) {
        self.lock().open.remove(&handle.0);
    }

    fn stat(&self, handle: Handle) -> Result<Stat> {
        let table = self.lock();
        let meta = match table.get(handle)? {
            Opened::File(file) => Metadata::from_file(file)?,
            Opened::Dir(dir) => dir.dir_metadata()?,
        };
        Ok(stat_of(&meta))
    }

    fn stat_at(&self, dir: Handle, path: &str, follows: bool) -> Result<Stat> {
        let table = self.lock();
        let dir = table.dir(dir)?;
        #[cfg(windows)]
        let meta = stat_by_handle(dir, path, follows)?;
        #[cfg(not(windows))]
        let meta = if follows {
            dir.metadata(path)?
        } else {
            dir.symlink_metadata(path)?
        };
        Ok(stat_of(&meta))
    }

    fn open_at(&self, dir: Handle, path: &str, follows: bool, open: Open) -> Result<Handle> {
        let opened = {
            let table = self.lock();
            let dir = table.dir(dir)?;
            let mut options = OpenOptions::new();
            options
                .read(open.read)
                .write(open.write)
                .truncate(open.truncate)
                .follow(follow(follows))
                .maybe_dir(maybe_dir(dir, path, follows, open));
            if open.create {
                if open.exclusive {
                    options.create_new(true);
                } else {
                    options.create(true);
                }
            }
            let file = dir.open_with(path, &options)?;
            if file.metadata()?.is_dir() {
                Opened::Dir(Dir::from_std_file(file.into_std()))
            } else if open.directory {
                return Err(Error::NotDirectory);
            } else {
                Opened::File(file.into_std())
            }
        };
        Ok(self.insert(opened))
    }

    fn read(&self, file: Handle, offset: u64, len: usize) -> Result<Vec<u8>> {
        let table = self.lock();
        let file = table.file(file)?;
        let mut buf = vec![0; len];
        let mut done = 0;
        while done < len {
            let at = offset.checked_add(done as u64).ok_or(Error::Overflow)?;
            match read_at(file, &mut buf[done..], at) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        buf.truncate(done);
        Ok(buf)
    }

    fn write(&self, file: Handle, offset: u64, data: &[u8]) -> Result<usize> {
        let table = self.lock();
        let file = table.file(file)?;
        let mut done = 0;
        while done < data.len() {
            let at = offset.checked_add(done as u64).ok_or(Error::FileTooLarge)?;
            match write_at(file, &data[done..], at) {
                Ok(0) => return Err(Error::Io),
                Ok(n) => done += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(done)
    }

    fn set_size(&self, file: Handle, size: u64) -> Result<()> {
        Ok(self.lock().file(file)?.set_len(size)?)
    }

    fn sync(&self, handle: Handle, data_only: bool) -> Result<()> {
        let table = self.lock();
        let result = match table.get(handle)? {
            Opened::File(file) if data_only => file.sync_data(),
            Opened::File(file) => file.sync_all(),
            Opened::Dir(dir) => sync_dir(dir),
        };
        match result {
            // Windows refuses to flush a file opened only for reading;
            // there is nothing to flush.
            #[cfg(windows)]
            Err(e)
                if e.raw_os_error()
                    == Some(windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED as i32) =>
            {
                Ok(())
            }
            other => Ok(other?),
        }
    }

    fn set_times(&self, handle: Handle, accessed: SetTime, modified: SetTime) -> Result<()> {
        use fs_set_times::SetTimes;
        let table = self.lock();
        match table.get(handle)? {
            Opened::File(file) => SetTimes::set_times(file, fd_spec(accessed), fd_spec(modified))?,
            Opened::Dir(dir) => SetTimes::set_times(dir, fd_spec(accessed), fd_spec(modified))?,
        }
        Ok(())
    }

    fn set_times_at(
        &self,
        dir: Handle,
        path: &str,
        follows: bool,
        accessed: SetTime,
        modified: SetTime,
    ) -> Result<()> {
        let table = self.lock();
        let dir = table.dir(dir)?;
        if follows {
            DirExt::set_times(dir, path, spec(accessed), spec(modified))?;
        } else {
            dir.set_symlink_times(path, spec(accessed), spec(modified))?;
        }
        Ok(())
    }

    fn read_dir(&self, dir: Handle) -> Result<Vec<Entry>> {
        let table = self.lock();
        let dir = table.dir(dir)?;
        let mut entries = Vec::new();
        for entry in dir.entries()? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| Error::IllegalByteSequence)?;
            let kind = entry.file_type()?;
            let kind = if kind.is_dir() {
                Kind::Directory
            } else if kind.is_file() {
                Kind::File
            } else if kind.is_symlink() {
                Kind::Symlink
            } else {
                Kind::Other
            };
            entries.push(Entry { name, kind });
        }
        // The same order on every node and in every backend.
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    fn create_dir_at(&self, dir: Handle, path: &str) -> Result<()> {
        Ok(self.lock().dir(dir)?.create_dir(path)?)
    }

    fn remove_dir_at(&self, dir: Handle, path: &str) -> Result<()> {
        Ok(self.lock().dir(dir)?.remove_dir(path)?)
    }

    fn unlink_at(&self, dir: Handle, path: &str) -> Result<()> {
        Ok(self.lock().dir(dir)?.remove_file_or_symlink(path)?)
    }

    fn rename_at(&self, old_dir: Handle, old: &str, new_dir: Handle, new: &str) -> Result<()> {
        let table = self.lock();
        let from = table.dir(old_dir)?;
        let to = table.dir(new_dir)?;
        Ok(from.rename(old, to, new)?)
    }

    fn symlink_at(&self, dir: Handle, target: &str, path: &str) -> Result<()> {
        Ok(self.lock().dir(dir)?.symlink(target, path)?)
    }

    fn readlink_at(&self, dir: Handle, path: &str) -> Result<String> {
        // `read_link` fails for an absolute target, which could name a
        // place of the node outside the space.
        let target = self.lock().dir(dir)?.read_link(path)?;
        target
            .into_os_string()
            .into_string()
            .map_err(|_| Error::IllegalByteSequence)
    }
}

#[cfg(unix)]
fn read_at(file: &std::fs::File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

#[cfg(windows)]
fn read_at(file: &std::fs::File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

#[cfg(unix)]
fn write_at(file: &std::fs::File, data: &[u8], offset: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::write_at(file, data, offset)
}

#[cfg(windows)]
fn write_at(file: &std::fs::File, data: &[u8], offset: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_write(file, data, offset)
}

#[cfg(unix)]
fn sync_dir(dir: &Dir) -> std::io::Result<()> {
    dir.open(".")?.sync_all()
}

/// Windows cannot flush a directory; its entries are written through.
#[cfg(windows)]
fn sync_dir(_dir: &Dir) -> std::io::Result<()> {
    Ok(())
}
