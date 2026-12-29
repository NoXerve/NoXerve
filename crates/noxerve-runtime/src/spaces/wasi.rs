//! The host's `wasi:filesystem`: descriptors, streams and directory
//! listings over [`Spaces`]. It translates and checks descriptors only;
//! every operation, and every byte counted, is [`Spaces`]'.
//!
//! [`add_to_linker`] links all of WASI 0.2: this filesystem, and
//! wasmtime-wasi for the other interfaces (I/O, clocks, random, the
//! command line, sockets). wasmtime-wasi's own filesystem is never linked.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use wasmtime::component::{HasData, Linker, Resource, ResourceTable, ResourceTableError};
use wasmtime_wasi::WasiView;
use wasmtime_wasi_io::bytes::Bytes;
use wasmtime_wasi_io::poll::Pollable;
use wasmtime_wasi_io::streams::{
    DynInputStream, DynOutputStream, InputStream, OutputStream, StreamError, StreamResult,
};

use super::{Entry, Error, Handle, Kind, MAX_IO, Open, SetTime, Spaces, Stat};

mod bindings {
    wasmtime::component::bindgen!({
        path: "wit/spaces",
        world: "noxerve:host/spaces",
        imports: { default: trappable },
        require_store_data_send: true,
        trappable_error_type: {
            "wasi:filesystem/types.error-code" => super::FsError,
        },
        with: {
            "wasi:io/error": wasmtime_wasi_io::bindings::wasi::io::error,
            "wasi:io/poll": wasmtime_wasi_io::bindings::wasi::io::poll,
            "wasi:io/streams": wasmtime_wasi_io::bindings::wasi::io::streams,
            "wasi:clocks/wall-clock": wasmtime_wasi::p2::bindings::clocks::wall_clock,
            "wasi:filesystem/types.descriptor": super::Descriptor,
            "wasi:filesystem/types.directory-entry-stream": super::Listing,
        },
    });
}

use bindings::wasi::filesystem::{preopens, types};
use types::{
    DescriptorFlags, DescriptorStat, DescriptorType, DirectoryEntry, ErrorCode, Filesize,
    MetadataHashValue, NewTimestamp, OpenFlags, PathFlags,
};
use wasmtime_wasi::p2::bindings::clocks::wall_clock::Datetime;

/// What a worker's filesystem serves: its spaces, and the path at which the
/// root of each is preopened.
pub(crate) struct SpacesCtx {
    spaces: Arc<Spaces>,
    preopens: Vec<(usize, String)>,
}

impl SpacesCtx {
    /// Serves `spaces`, space `i` at path `paths[i]`.
    pub(crate) fn new(spaces: Arc<Spaces>, paths: &[&str]) -> Self {
        Self {
            preopens: paths
                .iter()
                .enumerate()
                .map(|(space, path)| (space, (*path).to_owned()))
                .collect(),
            spaces,
        }
    }
}

/// The filesystem and the resources of one store.
pub(crate) struct SpacesView<'a> {
    /// The filesystem.
    pub ctx: &'a SpacesCtx,
    /// The store's resources.
    pub table: &'a mut ResourceTable,
    /// Whether what the component runs now reads, so that every change to
    /// a space is refused with `read-only`. A write stream keeps it, and
    /// asks it at each write, whichever call it was opened in.
    pub reading: Arc<dyn Reading>,
}

/// Says whether what the component runs at this moment reads. It is asked
/// at the moment of each change, never cached, so a stream kept from one
/// call and written in another sees the law of the call that writes.
pub(crate) trait Reading: Send + Sync {
    /// Whether what runs now reads.
    fn reads(&self) -> bool;
}

/// A law the test sets by hand.
#[cfg(test)]
impl Reading for std::sync::atomic::AtomicBool {
    fn reads(&self) -> bool {
        self.load(std::sync::atomic::Ordering::Relaxed)
    }
}

struct HasSpaces;

impl HasData for HasSpaces {
    type Data<'a> = SpacesView<'a>;
}

struct HasIo;

impl HasData for HasIo {
    type Data<'a> = &'a mut ResourceTable;
}

/// Links WASI 0.2 into `linker`: the host's filesystem, which `view` finds
/// in a store's data, and wasmtime-wasi for everything else.
pub(crate) fn add_to_linker<T: WasiView + 'static>(
    l: &mut Linker<T>,
    view: fn(&mut T) -> SpacesView<'_>,
) -> wasmtime::Result<()> {
    use wasmtime_wasi::cli::{WasiCli, WasiCliView};
    use wasmtime_wasi::clocks::{WasiClocks, WasiClocksView};
    use wasmtime_wasi::p2::bindings::{LinkOptions, cli, clocks, random, sockets};
    use wasmtime_wasi::random::WasiRandom;
    use wasmtime_wasi::sockets::{WasiSockets, WasiSocketsView};
    use wasmtime_wasi_io::bindings::wasi::io;

    io::error::add_to_linker::<T, HasIo>(l, |t| t.ctx().table)?;
    io::poll::add_to_linker::<T, HasIo>(l, |t| t.ctx().table)?;
    io::streams::add_to_linker::<T, HasIo>(l, |t| t.ctx().table)?;
    clocks::wall_clock::add_to_linker::<T, WasiClocks>(l, T::clocks)?;
    clocks::monotonic_clock::add_to_linker::<T, WasiClocks>(l, T::clocks)?;
    random::random::add_to_linker::<T, WasiRandom>(l, |t| t.ctx().ctx.random())?;
    random::insecure::add_to_linker::<T, WasiRandom>(l, |t| t.ctx().ctx.random())?;
    random::insecure_seed::add_to_linker::<T, WasiRandom>(l, |t| t.ctx().ctx.random())?;
    cli::exit::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::environment::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::stdin::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::stdout::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::stderr::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_input::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_output::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_stdin::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_stdout::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_stderr::add_to_linker::<T, WasiCli>(l, T::cli)?;
    let options = LinkOptions::default();
    sockets::tcp_create_socket::add_to_linker::<T, WasiSockets>(l, T::sockets)?;
    sockets::instance_network::add_to_linker::<T, WasiSockets>(l, T::sockets)?;
    sockets::network::add_to_linker::<T, WasiSockets>(l, &(&options).into(), T::sockets)?;
    sockets::tcp::add_to_linker::<T, WasiSockets>(l, T::sockets)?;
    sockets::udp::add_to_linker::<T, WasiSockets>(l, T::sockets)?;
    sockets::udp_create_socket::add_to_linker::<T, WasiSockets>(l, T::sockets)?;
    sockets::ip_name_lookup::add_to_linker::<T, WasiSockets>(l, T::sockets)?;
    types::add_to_linker::<T, HasSpaces>(l, view)?;
    preopens::add_to_linker::<T, HasSpaces>(l, view)?;
    Ok(())
}

/// An open handle of [`Spaces`], shared by a descriptor and the streams it
/// opened; closed when the last of them is dropped.
struct Opened {
    spaces: Arc<Spaces>,
    handle: Handle,
}

impl Drop for Opened {
    fn drop(&mut self) {
        self.spaces.close(self.handle);
    }
}

/// `wasi:filesystem/types.descriptor`.
pub struct Descriptor(Arc<Opened>);

impl Descriptor {
    fn spaces(&self) -> &Spaces {
        &self.0.spaces
    }

    fn handle(&self) -> Handle {
        self.0.handle
    }
}

/// `wasi:filesystem/types.directory-entry-stream`.
pub struct Listing(std::vec::IntoIter<Entry>);

/// What a `wasi:filesystem` function fails with: an error code for the
/// guest, or a trap.
pub enum FsError {
    /// An error code for the guest.
    Code(ErrorCode),
    /// A trap: the guest misused a resource.
    Trap(wasmtime::Error),
}

impl From<Error> for FsError {
    fn from(e: Error) -> Self {
        Self::Code(code(e))
    }
}

impl From<ErrorCode> for FsError {
    fn from(e: ErrorCode) -> Self {
        Self::Code(e)
    }
}

impl From<ResourceTableError> for FsError {
    fn from(e: ResourceTableError) -> Self {
        Self::Trap(e.into())
    }
}

impl From<wasmtime::Error> for FsError {
    fn from(e: wasmtime::Error) -> Self {
        Self::Trap(e)
    }
}

type FsResult<T> = Result<T, FsError>;

/// The `error-code` of an error.
fn code(e: Error) -> ErrorCode {
    match e {
        Error::Access => ErrorCode::Access,
        Error::BadDescriptor => ErrorCode::BadDescriptor,
        Error::Busy => ErrorCode::Busy,
        Error::Exist => ErrorCode::Exist,
        Error::FileTooLarge => ErrorCode::FileTooLarge,
        Error::IllegalByteSequence => ErrorCode::IllegalByteSequence,
        Error::Invalid => ErrorCode::Invalid,
        Error::Io => ErrorCode::Io,
        Error::IsDirectory => ErrorCode::IsDirectory,
        Error::Loop => ErrorCode::Loop,
        Error::NameTooLong => ErrorCode::NameTooLong,
        Error::NoEntry => ErrorCode::NoEntry,
        Error::InsufficientMemory => ErrorCode::InsufficientMemory,
        Error::InsufficientSpace => ErrorCode::InsufficientSpace,
        Error::NotDirectory => ErrorCode::NotDirectory,
        Error::NotEmpty => ErrorCode::NotEmpty,
        Error::Unsupported => ErrorCode::Unsupported,
        Error::Overflow => ErrorCode::Overflow,
        Error::NotPermitted => ErrorCode::NotPermitted,
        Error::ReadOnly => ErrorCode::ReadOnly,
        Error::CrossDevice => ErrorCode::CrossDevice,
        Error::TooManyLinks => ErrorCode::TooManyLinks,
        Error::Interrupted => ErrorCode::Interrupted,
    }
}

fn descriptor_type(kind: Kind) -> DescriptorType {
    match kind {
        Kind::File => DescriptorType::RegularFile,
        Kind::Directory => DescriptorType::Directory,
        Kind::Symlink => DescriptorType::SymbolicLink,
        Kind::Other => DescriptorType::Unknown,
    }
}

/// A file's time as a guest learns it, in steps of the guest's clock, so
/// that writing a byte and reading the file's time back, or a hash of it,
/// is no finer a clock than the one the guest has.
fn coarse_time(t: Option<SystemTime>) -> Option<Duration> {
    Some(crate::host::coarse(
        t?.duration_since(SystemTime::UNIX_EPOCH).ok()?,
    ))
}

/// A file's time as a guest reads it, through [`coarse_time`].
fn datetime(t: Option<SystemTime>) -> Option<Datetime> {
    let d = coarse_time(t)?;
    Some(Datetime {
        seconds: d.as_secs(),
        nanoseconds: d.subsec_nanos(),
    })
}

fn descriptor_stat(s: &Stat) -> DescriptorStat {
    DescriptorStat {
        type_: descriptor_type(s.kind),
        link_count: s.links,
        size: s.size,
        data_access_timestamp: datetime(s.accessed),
        data_modification_timestamp: datetime(s.modified),
        status_change_timestamp: datetime(s.changed),
    }
}

fn set_time(t: NewTimestamp) -> FsResult<SetTime> {
    Ok(match t {
        NewTimestamp::NoChange => SetTime::Keep,
        NewTimestamp::Now => SetTime::Now,
        NewTimestamp::Timestamp(d) => {
            if d.nanoseconds >= 1_000_000_000 {
                return Err(ErrorCode::Invalid.into());
            }
            let since = Duration::new(d.seconds, d.nanoseconds);
            SetTime::At(
                SystemTime::UNIX_EPOCH
                    .checked_add(since)
                    .ok_or(ErrorCode::Overflow)?,
            )
        }
    })
}

/// A hash of an entry's identity, length and modification time, the same
/// on every run, since the hasher has fixed keys. The time goes in through
/// [`coarse_time`], as a guest could otherwise search the hash for it.
fn metadata_hash(s: &Stat) -> MetadataHashValue {
    let half = |salt: u8| {
        let mut h = DefaultHasher::new();
        (salt, s.id, s.size, coarse_time(s.modified)).hash(&mut h);
        h.finish()
    };
    MetadataHashValue {
        lower: half(0),
        upper: half(1),
    }
}

fn follows(flags: PathFlags) -> bool {
    flags.contains(PathFlags::SYMLINK_FOLLOW)
}

impl SpacesView<'_> {
    /// Refuses a change in a call whose law is `read-only`, which changes
    /// nothing, whatever space it names.
    fn changes(&self) -> FsResult<()> {
        if self.reading.reads() {
            return Err(ErrorCode::ReadOnly.into());
        }
        Ok(())
    }

    fn get(&self, fd: &Resource<Descriptor>) -> FsResult<&Descriptor> {
        Ok(self.table.get(fd)?)
    }

    fn push(&mut self, spaces: Arc<Spaces>, handle: Handle) -> FsResult<Resource<Descriptor>> {
        let descriptor = Descriptor(Arc::new(Opened { spaces, handle }));
        Ok(self.table.push(descriptor)?)
    }

    /// The descriptors of two directories of the same spaces, or
    /// `cross-device`.
    fn pair(
        &self,
        a: &Resource<Descriptor>,
        b: &Resource<Descriptor>,
    ) -> FsResult<(Arc<Spaces>, Handle, Handle)> {
        let (a, b) = (self.get(a)?, self.get(b)?);
        if !Arc::ptr_eq(&a.0.spaces, &b.0.spaces) {
            return Err(ErrorCode::CrossDevice.into());
        }
        Ok((a.0.spaces.clone(), a.handle(), b.handle()))
    }
}

impl types::Host for SpacesView<'_> {
    fn convert_error_code(&mut self, err: FsError) -> wasmtime::Result<ErrorCode> {
        match err {
            FsError::Code(code) => Ok(code),
            FsError::Trap(e) => Err(e),
        }
    }

    fn filesystem_error_code(
        &mut self,
        err: Resource<wasmtime_wasi_io::streams::Error>,
    ) -> wasmtime::Result<Option<ErrorCode>> {
        let err = self.table.get(&err)?;
        if let Some(e) = err.downcast_ref::<Error>() {
            return Ok(Some(code(*e)));
        }
        if let Some(e) = err.downcast_ref::<std::io::Error>() {
            return Ok(Some(code(super::from_io(e))));
        }
        Ok(None)
    }
}

impl types::HostDescriptor for SpacesView<'_> {
    fn read_via_stream(
        &mut self,
        fd: Resource<Descriptor>,
        offset: Filesize,
    ) -> FsResult<Resource<DynInputStream>> {
        let d = self.get(&fd)?;
        if d.spaces().access(d.handle())?.kind == Kind::Directory {
            return Err(ErrorCode::IsDirectory.into());
        }
        let reader: DynInputStream = Box::new(Reader {
            opened: d.0.clone(),
            position: offset,
        });
        Ok(self.table.push(reader)?)
    }

    fn write_via_stream(
        &mut self,
        fd: Resource<Descriptor>,
        offset: Filesize,
    ) -> FsResult<Resource<DynOutputStream>> {
        self.changes()?;
        let d = self.get(&fd)?;
        writable_file(d)?;
        let writer: DynOutputStream = Box::new(Writer {
            opened: d.0.clone(),
            position: Some(offset),
            reading: self.reading.clone(),
        });
        Ok(self.table.push(writer)?)
    }

    fn append_via_stream(
        &mut self,
        fd: Resource<Descriptor>,
    ) -> FsResult<Resource<DynOutputStream>> {
        self.changes()?;
        let d = self.get(&fd)?;
        writable_file(d)?;
        let writer: DynOutputStream = Box::new(Writer {
            opened: d.0.clone(),
            position: None,
            reading: self.reading.clone(),
        });
        Ok(self.table.push(writer)?)
    }

    fn advise(
        &mut self,
        fd: Resource<Descriptor>,
        _offset: Filesize,
        _length: Filesize,
        _advice: types::Advice,
    ) -> FsResult<()> {
        // Advice is only advice: spaces take none.
        let d = self.get(&fd)?;
        if d.spaces().access(d.handle())?.kind == Kind::Directory {
            return Err(ErrorCode::BadDescriptor.into());
        }
        Ok(())
    }

    fn sync_data(&mut self, fd: Resource<Descriptor>) -> FsResult<()> {
        let d = self.get(&fd)?;
        Ok(d.spaces().sync(d.handle(), true)?)
    }

    fn get_flags(&mut self, fd: Resource<Descriptor>) -> FsResult<DescriptorFlags> {
        let d = self.get(&fd)?;
        let access = d.spaces().access(d.handle())?;
        let mut flags = DescriptorFlags::empty();
        if access.read {
            flags |= DescriptorFlags::READ;
        }
        if access.write {
            flags |= DescriptorFlags::WRITE;
        }
        if access.mutate {
            flags |= DescriptorFlags::MUTATE_DIRECTORY;
        }
        Ok(flags)
    }

    fn get_type(&mut self, fd: Resource<Descriptor>) -> FsResult<DescriptorType> {
        let d = self.get(&fd)?;
        Ok(descriptor_type(d.spaces().access(d.handle())?.kind))
    }

    fn set_size(&mut self, fd: Resource<Descriptor>, size: Filesize) -> FsResult<()> {
        self.changes()?;
        let d = self.get(&fd)?;
        Ok(d.spaces().set_size(d.handle(), size)?)
    }

    fn set_times(
        &mut self,
        fd: Resource<Descriptor>,
        accessed: NewTimestamp,
        modified: NewTimestamp,
    ) -> FsResult<()> {
        self.changes()?;
        let d = self.get(&fd)?;
        let (a, m) = (set_time(accessed)?, set_time(modified)?);
        Ok(d.spaces().set_times(d.handle(), a, m)?)
    }

    fn read(
        &mut self,
        fd: Resource<Descriptor>,
        length: Filesize,
        offset: Filesize,
    ) -> FsResult<(Vec<u8>, bool)> {
        let d = self.get(&fd)?;
        let data = d.spaces().read(d.handle(), offset, length)?;
        let end = data.is_empty();
        Ok((data, end))
    }

    fn write(
        &mut self,
        fd: Resource<Descriptor>,
        buffer: Vec<u8>,
        offset: Filesize,
    ) -> FsResult<Filesize> {
        self.changes()?;
        let d = self.get(&fd)?;
        let written = d.spaces().write(d.handle(), offset, &buffer)?;
        Ok(written as Filesize)
    }

    fn read_directory(&mut self, fd: Resource<Descriptor>) -> FsResult<Resource<Listing>> {
        let d = self.get(&fd)?;
        let entries = d.spaces().read_dir(d.handle())?;
        Ok(self.table.push(Listing(entries.into_iter()))?)
    }

    fn sync(&mut self, fd: Resource<Descriptor>) -> FsResult<()> {
        let d = self.get(&fd)?;
        Ok(d.spaces().sync(d.handle(), false)?)
    }

    fn create_directory_at(&mut self, fd: Resource<Descriptor>, path: String) -> FsResult<()> {
        self.changes()?;
        let d = self.get(&fd)?;
        Ok(d.spaces().create_dir_at(d.handle(), &path)?)
    }

    fn stat(&mut self, fd: Resource<Descriptor>) -> FsResult<DescriptorStat> {
        let d = self.get(&fd)?;
        Ok(descriptor_stat(&d.spaces().stat(d.handle())?))
    }

    fn stat_at(
        &mut self,
        fd: Resource<Descriptor>,
        flags: PathFlags,
        path: String,
    ) -> FsResult<DescriptorStat> {
        let d = self.get(&fd)?;
        let stat = d.spaces().stat_at(d.handle(), &path, follows(flags))?;
        Ok(descriptor_stat(&stat))
    }

    fn set_times_at(
        &mut self,
        fd: Resource<Descriptor>,
        flags: PathFlags,
        path: String,
        accessed: NewTimestamp,
        modified: NewTimestamp,
    ) -> FsResult<()> {
        self.changes()?;
        let d = self.get(&fd)?;
        let (a, m) = (set_time(accessed)?, set_time(modified)?);
        Ok(d.spaces()
            .set_times_at(d.handle(), &path, follows(flags), a, m)?)
    }

    fn link_at(
        &mut self,
        fd: Resource<Descriptor>,
        _old_flags: PathFlags,
        _old_path: String,
        new_fd: Resource<Descriptor>,
        _new_path: String,
    ) -> FsResult<()> {
        self.changes()?;
        let (spaces, old, new) = self.pair(&fd, &new_fd)?;
        Ok(spaces.link_at(old, new)?)
    }

    fn open_at(
        &mut self,
        fd: Resource<Descriptor>,
        path_flags: PathFlags,
        path: String,
        open_flags: OpenFlags,
        flags: DescriptorFlags,
    ) -> FsResult<Resource<Descriptor>> {
        // Synchronized writes are not offered: `sync` and `sync-data` make
        // what was written durable.
        if flags.intersects(
            DescriptorFlags::FILE_INTEGRITY_SYNC
                | DescriptorFlags::DATA_INTEGRITY_SYNC
                | DescriptorFlags::REQUESTED_WRITE_SYNC,
        ) {
            return Err(ErrorCode::Unsupported.into());
        }
        if flags.contains(DescriptorFlags::WRITE)
            || open_flags.intersects(OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::EXCLUSIVE)
        {
            self.changes()?;
        }
        let d = self.get(&fd)?;
        let spaces = d.0.spaces.clone();
        let open = Open {
            read: flags.contains(DescriptorFlags::READ),
            write: flags.contains(DescriptorFlags::WRITE),
            create: open_flags.contains(OpenFlags::CREATE),
            exclusive: open_flags.contains(OpenFlags::EXCLUSIVE),
            truncate: open_flags.contains(OpenFlags::TRUNCATE),
            directory: open_flags.contains(OpenFlags::DIRECTORY),
        };
        let handle = spaces.open_at(d.handle(), &path, follows(path_flags), open)?;
        self.push(spaces, handle)
    }

    fn readlink_at(&mut self, fd: Resource<Descriptor>, path: String) -> FsResult<String> {
        let d = self.get(&fd)?;
        Ok(d.spaces().readlink_at(d.handle(), &path)?)
    }

    fn remove_directory_at(&mut self, fd: Resource<Descriptor>, path: String) -> FsResult<()> {
        self.changes()?;
        let d = self.get(&fd)?;
        Ok(d.spaces().remove_dir_at(d.handle(), &path)?)
    }

    fn rename_at(
        &mut self,
        fd: Resource<Descriptor>,
        old_path: String,
        new_fd: Resource<Descriptor>,
        new_path: String,
    ) -> FsResult<()> {
        self.changes()?;
        let (spaces, old, new) = self.pair(&fd, &new_fd)?;
        Ok(spaces.rename_at(old, &old_path, new, &new_path)?)
    }

    fn symlink_at(
        &mut self,
        fd: Resource<Descriptor>,
        old_path: String,
        new_path: String,
    ) -> FsResult<()> {
        self.changes()?;
        let d = self.get(&fd)?;
        Ok(d.spaces().symlink_at(d.handle(), &old_path, &new_path)?)
    }

    fn unlink_file_at(&mut self, fd: Resource<Descriptor>, path: String) -> FsResult<()> {
        self.changes()?;
        let d = self.get(&fd)?;
        Ok(d.spaces().unlink_at(d.handle(), &path)?)
    }

    fn is_same_object(
        &mut self,
        fd: Resource<Descriptor>,
        other: Resource<Descriptor>,
    ) -> wasmtime::Result<bool> {
        let (a, b) = (self.table.get(&fd)?, self.table.get(&other)?);
        if !Arc::ptr_eq(&a.0.spaces, &b.0.spaces) {
            return Ok(false);
        }
        let ids = (a.spaces().stat(a.handle()), b.spaces().stat(b.handle()));
        Ok(matches!(ids, (Ok(x), Ok(y)) if x.id == y.id))
    }

    fn metadata_hash(&mut self, fd: Resource<Descriptor>) -> FsResult<MetadataHashValue> {
        let d = self.get(&fd)?;
        Ok(metadata_hash(&d.spaces().stat(d.handle())?))
    }

    fn metadata_hash_at(
        &mut self,
        fd: Resource<Descriptor>,
        flags: PathFlags,
        path: String,
    ) -> FsResult<MetadataHashValue> {
        let d = self.get(&fd)?;
        let stat = d.spaces().stat_at(d.handle(), &path, follows(flags))?;
        Ok(metadata_hash(&stat))
    }

    fn drop(&mut self, fd: Resource<Descriptor>) -> wasmtime::Result<()> {
        self.table.delete(fd)?;
        Ok(())
    }
}

impl types::HostDirectoryEntryStream for SpacesView<'_> {
    fn read_directory_entry(
        &mut self,
        listing: Resource<Listing>,
    ) -> FsResult<Option<DirectoryEntry>> {
        let listing = self.table.get_mut(&listing)?;
        Ok(listing.0.next().map(|e| DirectoryEntry {
            type_: descriptor_type(e.kind),
            name: e.name,
        }))
    }

    fn drop(&mut self, listing: Resource<Listing>) -> wasmtime::Result<()> {
        self.table.delete(listing)?;
        Ok(())
    }
}

impl preopens::Host for SpacesView<'_> {
    fn get_directories(&mut self) -> wasmtime::Result<Vec<(Resource<Descriptor>, String)>> {
        let spaces = self.ctx.spaces.clone();
        let mut opened = Vec::with_capacity(self.ctx.preopens.len());
        let mut paths = Vec::with_capacity(self.ctx.preopens.len());
        for (space, path) in self.ctx.preopens.clone() {
            let handle = spaces
                .root(space)
                .map_err(|e| wasmtime::Error::msg(format!("opening {path}: {e}")))?;
            opened.push(Descriptor(Arc::new(Opened {
                spaces: spaces.clone(),
                handle,
            })));
            paths.push(path);
        }
        // All of them go into the guest's resource table, or none.
        let fds = crate::host::push_all(&mut *self.table, opened)?;
        Ok(fds.into_iter().zip(paths).collect())
    }
}

/// A descriptor that may write to its file, or the error.
fn writable_file(d: &Descriptor) -> FsResult<()> {
    let access = d.spaces().access(d.handle())?;
    if access.kind == Kind::Directory {
        return Err(ErrorCode::IsDirectory.into());
    }
    if !access.write {
        return Err(ErrorCode::BadDescriptor.into());
    }
    Ok(())
}

fn failed(e: Error) -> StreamError {
    StreamError::LastOperationFailed(wasmtime::Error::new(e))
}

/// `read-via-stream`: reads from a position onwards.
struct Reader {
    opened: Arc<Opened>,
    position: u64,
}

#[wasmtime_wasi_io::async_trait]
impl Pollable for Reader {
    // Every read completes when it is called.
    async fn ready(&mut self) {}
}

#[wasmtime_wasi_io::async_trait]
impl InputStream for Reader {
    fn read(&mut self, size: usize) -> StreamResult<Bytes> {
        if size == 0 {
            return Ok(Bytes::new());
        }
        let len = size.min(MAX_IO) as u64;
        let data = self
            .opened
            .spaces
            .read(self.opened.handle, self.position, len)
            .map_err(failed)?;
        if data.is_empty() {
            return Err(StreamError::Closed);
        }
        self.position += data.len() as u64;
        Ok(Bytes::from(data))
    }
}

/// `write-via-stream` from a position onwards, or `append-via-stream`.
struct Writer {
    opened: Arc<Opened>,
    /// Where the next write goes; none to append.
    position: Option<u64>,
    /// Whether what the component runs now reads. A stream kept from a
    /// call that changed something writes nothing in a call that reads.
    reading: Arc<dyn Reading>,
}

#[wasmtime_wasi_io::async_trait]
impl Pollable for Writer {
    // Every write completes when it is called.
    async fn ready(&mut self) {}
}

#[wasmtime_wasi_io::async_trait]
impl OutputStream for Writer {
    // Each write runs inside the import that the component calls, while
    // the call that calls it is the one the host runs, so asking `reading`
    // here asks the law of the call that writes.
    fn write(&mut self, bytes: Bytes) -> StreamResult<()> {
        if self.reading.reads() {
            return Err(failed(Error::ReadOnly));
        }
        let spaces = &self.opened.spaces;
        let handle = self.opened.handle;
        match &mut self.position {
            Some(position) => {
                let written = spaces.write(handle, *position, &bytes).map_err(failed)?;
                *position += written as u64;
            }
            None => {
                spaces.append(handle, &bytes).map_err(failed)?;
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> StreamResult<()> {
        Ok(())
    }

    fn check_write(&mut self) -> StreamResult<usize> {
        Ok(MAX_IO)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::super::memory::Memory;
    use super::super::{ENTRY, Mode};
    use super::*;

    /// A write stream outlives the call that opened it, and checks at each
    /// write whether what runs now reads, so one kept from a call that
    /// changed something writes nothing in a call that reads.
    #[test]
    fn a_stream_kept_from_a_change_writes_nothing_in_a_call_that_reads() {
        let memory = Arc::new(Memory::new(1));
        let spaces = Arc::new(Spaces::new(Box::new(memory), &[Mode::Sized(64 * ENTRY)]).unwrap());
        let root = spaces.root(0).unwrap();
        let open = Open {
            read: true,
            write: true,
            create: true,
            ..Open::default()
        };
        let handle = spaces.open_at(root, "kept", false, open).unwrap();
        let reading = Arc::new(AtomicBool::new(false));
        let mut writer = Writer {
            opened: Arc::new(Opened {
                spaces: spaces.clone(),
                handle,
            }),
            position: Some(0),
            reading: reading.clone() as Arc<dyn Reading>,
        };
        assert!(writer.write(Bytes::from_static(b"ab")).is_ok());
        reading.store(true, Ordering::Relaxed);
        assert!(writer.write(Bytes::from_static(b"cd")).is_err());
        reading.store(false, Ordering::Relaxed);
        assert!(writer.write(Bytes::from_static(b"ef")).is_ok());
        let mut read = Reader {
            opened: writer.opened.clone(),
            position: 0,
        };
        assert_eq!(&read.read(16).unwrap()[..], b"abef");
    }

    /// A file's times reach a guest in steps of its clock, never finer,
    /// whether it reads them or a hash of them.
    #[test]
    fn a_file_time_is_read_in_steps() {
        let at = |nanos| {
            let t = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, nanos);
            Stat {
                kind: Kind::File,
                id: super::super::NodeId(1),
                size: 1,
                links: 1,
                accessed: Some(t),
                modified: Some(t),
                changed: Some(t),
            }
        };
        let fine = at(123_456_789);
        let hash = |s: &Stat| {
            let h = metadata_hash(s);
            (h.lower, h.upper)
        };
        // Two times within one step hash alike, and two steps apart do not.
        assert_eq!(hash(&fine), hash(&at(123_000_001)));
        assert_ne!(hash(&fine), hash(&at(125_000_000)));
        let stat = descriptor_stat(&fine);
        let step = u32::try_from(crate::host::CLOCK_STEP.as_nanos()).unwrap();
        for time in [
            stat.data_access_timestamp,
            stat.data_modification_timestamp,
            stat.status_change_timestamp,
        ] {
            let time = time.unwrap();
            assert_eq!(time.seconds, 1_700_000_000);
            assert_eq!(time.nanoseconds % step, 0, "{}", time.nanoseconds);
            assert!(123_456_789 - time.nanoseconds < step);
        }
    }
}
