//! Why an operation on files failed, and the same from the operating
//! system's error codes.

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
