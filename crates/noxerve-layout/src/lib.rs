//! The file tree of a NoXerve node, as paths only: what each file is called
//! and where it sits. Nothing here reads or writes a file.
//!
//! A node has one tree, in five classes ([`Class`]). The host maps each
//! class to the operating system's place for it ([`Roots::of`]), or puts
//! all five under one folder ([`Roots::under`]); below the five roots the
//! tree is the same everywhere:
//!
//! ```text
//! state/FORMAT                                   the layout's own version
//! state/node/id                                  the node's id
//! state/node/keys/                               keys of the node's own workers
//! state/store/blake3/<digest>/package            a package, NoXerve's own included
//! state/store/blake3/<digest>/package.sig        its signature
//! state/store/blake3/<digest>/files/             its contents, unpacked, read-only
//! state/store/revocations/<epoch>                revocation lists
//! state/store/roots/                             why the store keeps what it keeps
//! state/platform/generations/<n>                 a release of NoXerve, by digest
//! state/platform/current, previous               the generation to load, and the one before
//! state/services/<service-id>/<worker-id>/       one worker: its key, replicated state, spaces
//! cache/compiled/<engine-hash>/<digest>.cwasm    compiled code
//! cache/fetch/<digest>.part                      a package on its way
//! cache/services/<service-id>/<worker-id>/       the worker's /cache and /tmp
//! logs/node.log                                  the node's log
//! logs/services/<service-id>/<worker-id>.log     a worker's log
//! logs/crash/<service-id>/<worker-id>/<n>.txt    a worker's crash reports
//! run/services/<service-id>/<worker-id>/         its lock, process id, stop request
//! run/control/<hash>                             its control socket, by a hash of its ids
//! ```
//!
//! [`Store`] and [`Generations`] lay out the store and NoXerve's releases,
//! [`Worker`] one worker's folders in every class. A service sees none of
//! this: only the fixed folders of [`guest`], which the host backs with
//! the worker's folders ([`Worker::backing`]).
//!
//! Every name from outside (a service id, a worker id, a digest, a space's
//! name) must be one plain path segment, so no path leaves its folder.
//!
//! Without the default feature `node`, the crate is [`guest`] alone: what
//! a service sees, which the SDK re-exports.

#![forbid(unsafe_code)]
// The overview above links the node's side, which is not built without
// `node`.
#![cfg_attr(not(feature = "node"), allow(rustdoc::broken_intra_doc_links))]

use std::fmt;
#[cfg(feature = "node")]
use std::path::{Path, PathBuf};

pub mod guest;
#[cfg(feature = "node")]
mod roots;
#[cfg(feature = "node")]
mod store;
#[cfg(feature = "node")]
mod worker;

#[cfg(feature = "node")]
pub use roots::{Mode, Os, Roots};
#[cfg(feature = "node")]
pub use store::{Generations, HASH, Store};
#[cfg(feature = "node")]
pub use worker::Worker;

/// The version of this layout, which a node keeps in `state/FORMAT`.
pub const FORMAT: u32 = 1;

/// The most bytes a Unix socket's path may have on every system: macOS
/// holds 104 with the closing NUL, Linux 108.
pub const SOCKET_MAX: usize = 103;

/// The most bytes a worker id may have, so that its log's name,
/// `<worker-id>.log`, is still one path segment of at most 255.
pub const WORKER_ID_MAX: usize = 251;

/// The five classes of a node's files, by what may happen to them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// Written by people: the program's node file, the trust set, admission
    /// secrets and credentials. NoXerve and the host only read it.
    Config,
    /// What must outlive everything: the store, NoXerve's generations, the
    /// node's id, every worker's keys, replicated state and spaces. Never
    /// deleted in part.
    State,
    /// What can be computed or fetched again: compiled code, each worker's
    /// `/cache` and `/tmp`, partial fetches. May be deleted at any time.
    Cache,
    /// The node's and each worker's logs, and crash reports. May be deleted
    /// at any time.
    Logs,
    /// Locks, process ids, control sockets and stop requests. Emptied when
    /// no worker runs.
    Run,
}

impl Class {
    /// Every class, in order.
    pub const ALL: [Class; 5] = [
        Class::Config,
        Class::State,
        Class::Cache,
        Class::Logs,
        Class::Run,
    ];

    /// The class's name, which is also its folder under `Roots::under`.
    pub fn name(self) -> &'static str {
        match self {
            Class::Config => "config",
            Class::State => "state",
            Class::Cache => "cache",
            Class::Logs => "logs",
            Class::Run => "run",
        }
    }
}

/// A path could not be laid out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// A name that is not one plain path segment: lowercase letters,
    /// digits, `.`, `-` and `_`, not ending in `.`, and not `..` or a
    /// Windows device name such as `nul` or `com1.txt`; a worker id also
    /// has at most [`WORKER_ID_MAX`] bytes.
    Name {
        /// What the name names, such as "service id".
        what: &'static str,
        /// The name.
        name: String,
    },
    /// A space named `data`, which is the name of `/data`'s folder.
    Reserved(String),
    /// An environment variable that the roots need is not set, or holds
    /// no absolute path.
    Missing(&'static str),
    /// The operating system has no convention for the roots, as inside
    /// WebAssembly: give them with `Roots::under`.
    NoSystem,
    /// A control socket's path, this many bytes long, is longer than a
    /// Unix socket's may be ([`SOCKET_MAX`]): give the run class a shorter
    /// root.
    Socket(usize),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Name { what, name } => write!(
                f,
                "`{name}` is no {what}: a name is one path segment of lowercase letters, \
                 digits, `.`, `-` and `_`, not ending in `.` and not a Windows device name"
            ),
            Error::Reserved(name) => write!(
                f,
                "`{name}` is the folder of /data: a named space takes another name"
            ),
            Error::Missing(var) => write!(f, "{var} is not set to an absolute path"),
            Error::NoSystem => f.write_str(
                "this system has no places for a node's files: give one root folder instead",
            ),
            Error::Socket(len) => write!(
                f,
                "a control socket's path would be {len} bytes, and a Unix socket's holds \
                 at most {SOCKET_MAX}: give the run folder a shorter root"
            ),
        }
    }
}

impl std::error::Error for Error {}

/// The names Windows gives its devices: a file named one of them, with or
/// without an extension and in any case, opens the device instead.
const DEVICES: [&str; 24] = [
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// `name`, if it is one plain path segment that means the same file on
/// every system: lowercase letters, digits, `.`, `-` and `_`, so that no
/// two names are one folder where case does not count (APFS, NTFS); not
/// `.` or `..`; not ending in `.` or a space, which Windows drops; and not
/// a Windows device name, whatever follows its first `.`.
fn segment<'a>(what: &'static str, name: &'a str) -> Result<&'a str, Error> {
    let stem = name.split('.').next().unwrap_or(name);
    let plain = !name.is_empty()
        && name.len() <= 255
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        && !name.ends_with(['.', ' '])
        && !DEVICES.iter().any(|d| stem.eq_ignore_ascii_case(d));
    if plain {
        Ok(name)
    } else {
        Err(Error::Name {
            what,
            name: name.into(),
        })
    }
}

/// Whether `name`, which names `what` (such as "service id"), may be part
/// of a path in the node's tree: one plain path segment that means the
/// same file on every system. A manifest checks its service id with it,
/// so that a node never installs a package it cannot lay out.
pub fn check_name(what: &'static str, name: &str) -> Result<(), Error> {
    segment(what, name).map(|_| ())
}

/// `name`, if a named space may have it: one plain path segment, and not
/// `data` in any case, whose folder backs `/data`.
fn space_name(name: &str) -> Result<&str, Error> {
    let name = segment("space name", name)?;
    if name.eq_ignore_ascii_case("data") {
        Err(Error::Reserved(name.into()))
    } else {
        Ok(name)
    }
}

#[cfg(feature = "node")]
/// `digest`, if it is a BLAKE3 digest in 64 lowercase hexadecimal digits.
fn hex_digest(digest: &str) -> Result<&str, Error> {
    let hex = digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if hex {
        Ok(digest)
    } else {
        Err(Error::Name {
            what: "digest",
            name: digest.into(),
        })
    }
}

#[cfg(feature = "node")]
impl Roots {
    /// `state/FORMAT`: the version of the layout, [`FORMAT`]. A node that
    /// finds none moves an older layout into this one, then writes it.
    pub fn format(&self) -> PathBuf {
        self.state.join("FORMAT")
    }

    /// `state/node/id`: the node's id, chosen once.
    pub fn node_id(&self) -> PathBuf {
        self.state.join("node").join("id")
    }

    /// `state/node/keys/`: the keys of the node's own workers.
    pub fn node_keys(&self) -> PathBuf {
        self.state.join("node").join("keys")
    }

    /// `state/store/`: every package, NoXerve's own included.
    pub fn store(&self) -> Store {
        Store::new(self.state.join("store"))
    }

    /// `state/platform/`: NoXerve's releases, as numbered generations.
    pub fn platform(&self) -> Generations {
        Generations::new(self.state.join("platform"))
    }

    /// The folders of worker `worker_id` of service `service_id`, in
    /// every class. A worker id has at most [`WORKER_ID_MAX`] bytes.
    pub fn worker(&self, service_id: &str, worker_id: &str) -> Result<Worker, Error> {
        let worker_id = segment("worker id", worker_id)?;
        if worker_id.len() > WORKER_ID_MAX {
            return Err(Error::Name {
                what: "worker id",
                name: worker_id.into(),
            });
        }
        Worker::new(self, segment("service id", service_id)?, worker_id)
    }

    /// `cache/compiled/<engine-hash>/<digest>.cwasm`: the component with
    /// `digest`, compiled by an engine whose compatibility hash, in hex, is
    /// `engine_hash`. Compiled code is valid exactly for engines with that
    /// hash, so an upgrade leaves old folders unused rather than wrong.
    pub fn compiled(&self, engine_hash: &str, digest: &str) -> Result<PathBuf, Error> {
        Ok(self
            .cache
            .join("compiled")
            .join(segment("engine hash", engine_hash)?)
            .join(format!("{}.cwasm", hex_digest(digest)?)))
    }

    /// `cache/fetch/<digest>.part`: the package with `digest`, uploaded or
    /// fetched in part, checked once it is whole.
    pub fn fetch(&self, digest: &str) -> Result<PathBuf, Error> {
        Ok(self
            .cache
            .join("fetch")
            .join(format!("{}.part", hex_digest(digest)?)))
    }

    /// `logs/node.log`: the log of the node's host and of NoXerve outside
    /// any worker.
    pub fn node_log(&self) -> PathBuf {
        self.logs.join("node.log")
    }
}

/// `path` joined with each of `parts`.
#[cfg(feature = "node")]
fn join(path: &Path, parts: &[&str]) -> PathBuf {
    parts
        .iter()
        .fold(path.to_path_buf(), |p, part| p.join(part))
}

#[cfg(all(test, feature = "node"))]
mod tests;
