//! Worker directories and peer keys, opening links, and the jobs the mesh
//! gives a worker.
//!
//! A host that runs several workers on one machine (such as a service
//! manager's daemon) can keep each worker's files in its own directory
//! under a data directory of its choice:
//!
//! ```text
//! workers/<service-id>/<worker-id>/peer.key   the worker's peer key (PEM, PKCS#8)
//! workers/<service-id>/<worker-id>/data/      /data, if the manifest declares it
//! workers/<service-id>/<worker-id>/cache/     /cache, if the manifest declares it
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;

use noxerve_datatype::Value;
use noxerve_net::{
    Connection, Link, LinkAddr, LinkError, Listener, PeerId, PeerKey, QuicLink, create_private_dir,
};
use noxerve_placement::WorkerId;
use tokio::sync::oneshot;

use crate::callables::Handle;
use crate::mesh::Answer;
use crate::pedigree::Pedigree;

/// The peer key file in a worker's directory.
pub const PEER_KEY: &str = "peer.key";

/// What can go wrong while preparing or running a worker process.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// A file or directory could not be read or written.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The peer key could not be loaded or created.
    #[error("{0}")]
    Key(#[from] noxerve_net::KeyError),
    /// The link failed.
    #[error("{0}")]
    Link(#[from] LinkError),
    /// The request cannot be met.
    #[error("{0}")]
    Invalid(String),
}

/// A worker's id: the first 8 bytes of its peer ID, read as a big-endian
/// unsigned integer, with the top bit cleared, so that it fits a signed
/// 64-bit integer in every language and in NoxDataType. Membership,
/// placement and the WIT `worker-id` use it (docs/protocol.md, section 2.4).
pub fn worker_id(peer: &PeerId) -> WorkerId {
    let mut first = [0u8; 8];
    first.copy_from_slice(&peer.as_bytes()[..8]);
    u64::from_be_bytes(first) & !(1 << 63)
}

/// Which worker of a service to open in a data directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkerChoice {
    /// The worker the data directory already has (the lowest id, if it
    /// has several), or a new one.
    #[default]
    Any,
    /// A new worker, with a new peer key.
    New,
    /// The worker with this id, which must exist.
    Id(WorkerId),
}

/// A worker's directory and its peer key.
#[derive(Debug)]
pub struct WorkerHome {
    /// The worker's id.
    pub id: WorkerId,
    /// Its directory.
    pub dir: PathBuf,
    /// Its peer key.
    pub key: PeerKey,
}

/// Opens (or creates) the directory of a worker of `service_id`, with its
/// peer key.
pub fn worker_home(
    data_dir: &Path,
    service_id: &str,
    choice: WorkerChoice,
) -> Result<WorkerHome, ServeError> {
    let service_dir = data_dir.join("workers").join(service_id);
    let open = |id: WorkerId| -> Result<WorkerHome, ServeError> {
        let dir = service_dir.join(id.to_string());
        let key = PeerKey::load(dir.join(PEER_KEY))?;
        if worker_id(&key.peer_id()) != id {
            return Err(ServeError::Invalid(format!(
                "{} holds the key of another worker",
                dir.display()
            )));
        }
        Ok(WorkerHome { id, dir, key })
    };
    let existing = || -> Result<Vec<WorkerId>, ServeError> {
        let mut ids = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&service_dir) {
            for entry in entries {
                let entry = entry?;
                if let Ok(id) = entry.file_name().to_string_lossy().parse::<WorkerId>()
                    && entry.path().join(PEER_KEY).is_file()
                {
                    ids.push(id);
                }
            }
        }
        ids.sort_unstable();
        Ok(ids)
    };
    match choice {
        WorkerChoice::Id(id) => open(id),
        WorkerChoice::Any if !existing()?.is_empty() => open(existing()?[0]),
        WorkerChoice::Any | WorkerChoice::New => {
            let key = PeerKey::generate()?;
            let id = worker_id(&key.peer_id());
            let dir = service_dir.join(id.to_string());
            // Private to this account before the key is written into it: on
            // Unix mode 0700, on Windows an access list for this account
            // alone, which the key and the worker's spaces inherit.
            create_private_dir(&dir)?;
            key.save(dir.join(PEER_KEY))?;
            Ok(WorkerHome { id, dir, key })
        }
    }
}

/// Starts listening on `addr` with peer key `key`.
///
/// A Unix socket's directory is created, private to this account, and a
/// socket file that no process listens on any more is removed first.
pub(crate) async fn listen(
    key: Arc<PeerKey>,
    addr: &LinkAddr,
) -> Result<Box<dyn Listener>, ServeError> {
    match addr {
        LinkAddr::Quic { .. } => Ok(QuicLink::new(&key)?.listen(addr).await?),
        #[cfg(unix)]
        LinkAddr::Unix { path } => {
            // The path and a terminating zero must fit `sun_path`: 108
            // bytes on Linux, 104 on macOS and the BSDs.
            let max = if cfg!(target_os = "linux") { 107 } else { 103 };
            if path.as_os_str().len() > max {
                return Err(ServeError::Invalid(format!(
                    "the socket path {} is too long for a Unix socket; \
                     use a shorter path",
                    path.display()
                )));
            }
            if let Some(dir) = path.parent() {
                create_private_dir(dir)?;
            }
            if path.exists() && std::os::unix::net::UnixStream::connect(path).is_err() {
                std::fs::remove_file(path)?;
            }
            Ok(noxerve_net::UnixLink::new(key).listen(addr).await?)
        }
        other => Err(ServeError::Invalid(format!(
            "this system cannot listen on {other}"
        ))),
    }
}

/// Connects to the worker at `addr`, as `key`. With `expected`, the
/// connection fails unless the worker proves it holds that peer ID.
pub async fn connect(
    key: Arc<PeerKey>,
    addr: &LinkAddr,
    expected: Option<PeerId>,
) -> Result<Box<dyn Connection>, ServeError> {
    match addr {
        LinkAddr::Quic { .. } => Ok(QuicLink::new(&key)?.connect(addr, expected).await?),
        #[cfg(unix)]
        LinkAddr::Unix { .. } => Ok(noxerve_net::UnixLink::new(key)
            .connect(addr, expected)
            .await?),
        other => Err(ServeError::Invalid(format!(
            "this system cannot connect to {other}"
        ))),
    }
}

/// What the mesh asks of the worker.
#[derive(Debug)]
pub(crate) enum Job {
    /// Run `function`.
    Call {
        /// `interface.function`.
        function: String,
        /// The arguments, one per parameter.
        args: Vec<Value>,
        /// The callables the arguments refer to.
        handles: Vec<Handle>,
        /// The client connection whose sessions the call may use and
        /// return, if it came from a client connected to this worker.
        sessions: Option<u64>,
        /// What the kernel says about the caller's process, if it is a
        /// client connected to this worker over a Unix socket.
        local: Option<noxerve_net::LocalPeer>,
        /// Who made the call, as its credential says.
        caller: Option<std::sync::Arc<crate::credentials::Caller>>,
        /// The peer its link proved, for a call that came on a link.
        peer: Option<noxerve_net::PeerId>,
        /// Its request id, root and mark: the calls it makes are its
        /// children.
        pedigree: Option<crate::pedigree::Pedigree>,
        /// When its caller stops waiting: the calls it makes end by it.
        deadline: crate::driver::Deadline,
        /// The functions of the chain of calls in place that made it, on
        /// this worker, the first one called first; empty for a call from
        /// elsewhere.
        path: Vec<String>,
        /// How the worker and the caller tell each other when the call is
        /// admitted and whether it starts, for a call that waits to be told,
        /// as one with an effect key does. `None` for a call that starts
        /// once it is admitted.
        told: Option<Told>,
        /// Where the answer goes.
        reply: oneshot::Sender<Answer>,
    },
    /// Invoke one of the worker's callables.
    Invoke {
        /// Its local id.
        local_id: u64,
        /// The argument.
        args: Value,
        /// The callables the argument refers to.
        handles: Vec<Handle>,
        /// The peer that sent the invocation on its link, for one that
        /// came on a link.
        peer: Option<noxerve_net::PeerId>,
        /// Its request id, root and mark: the calls the callable makes are
        /// its children.
        pedigree: Pedigree,
        /// When its caller stops waiting: the calls it makes end by it.
        deadline: crate::driver::Deadline,
        /// Whether the call that invokes it reads, so that it may invoke
        /// only a callable minted in a call that reads.
        reads: bool,
        /// The functions and callables of the chain of calls and
        /// invocations in place that made it, on this worker; empty for an
        /// invocation from elsewhere.
        path: Vec<String>,
        /// Where the answer goes.
        reply: oneshot::Sender<Answer>,
    },
    /// The runtime library took (`+1`) or gave back (`-1`) a reference to the
    /// worker's callable with this local id.
    Count(u64, i32),
    /// A client connection closed: its sessions end.
    Closed(u64),
}

/// How a call that waits to be told to start and its caller tell each
/// other. The worker says when the call is admitted, past every limit
/// that could refuse it and right before it runs. The caller then says
/// whether it runs, or drops it, and the call ends unstarted.
#[derive(Debug)]
pub(crate) struct Told {
    /// Told once the call is admitted.
    pub(crate) admitted: oneshot::Sender<()>,
    /// Whether the call runs. It does once this is told, and never if it
    /// is dropped.
    pub(crate) go: oneshot::Receiver<()>,
}

impl Told {
    /// Says that the call is admitted, and waits to hear whether it runs.
    pub(crate) async fn admit(self) -> bool {
        let _ = self.admitted.send(());
        self.go.await.is_ok()
    }
}

/// A number no earlier call in this process gave: with the process id,
/// it names a temporary file apart from every other.
pub(crate) fn next_temp() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_ids_fit_a_signed_integer() {
        let id = worker_id(&PeerId([0xff; 32]));
        assert_eq!(id, i64::MAX as u64);
        assert_eq!(worker_id(&PeerId([0; 32])), 0);
        // The first 8 bytes, big-endian, top bit cleared; the rest is
        // ignored.
        let mut bytes = [0xee; 32];
        bytes[..8].copy_from_slice(&[0x81, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(worker_id(&PeerId(bytes)), 0x0102_0304_0506_0708);
        // The peer ID of RFC 8032's test 1 key (docs/protocol.md, 2.3).
        let peer: PeerId = "6c31041268f471609c79f5f2dbcc38e4a4ab2f4d416109a4e09fcf50fd0f0062"
            .parse()
            .unwrap();
        assert_eq!(worker_id(&peer), 0x6c31_0412_68f4_7160);
    }

    #[test]
    fn worker_homes_keep_their_key() {
        let data = tempfile::tempdir().unwrap();
        let first = worker_home(data.path(), "org.example.a", WorkerChoice::Any).unwrap();
        assert_eq!(first.id, worker_id(&first.key.peer_id()));
        let again = worker_home(data.path(), "org.example.a", WorkerChoice::Any).unwrap();
        assert_eq!(again.key.peer_id(), first.key.peer_id());
        let by_id = worker_home(data.path(), "org.example.a", WorkerChoice::Id(first.id)).unwrap();
        assert_eq!(by_id.dir, first.dir);
        let other = worker_home(data.path(), "org.example.a", WorkerChoice::New).unwrap();
        assert_ne!(other.id, first.id);
        assert!(worker_home(data.path(), "org.example.a", WorkerChoice::Id(1)).is_err());
    }
}
