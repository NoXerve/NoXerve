//! A worker process: its directory and peer key, its link, and serving it:
//! the mesh around it ([`crate::mesh`]) and the jobs the mesh gives it.
//!
//! Each worker keeps its own directory under the node's data directory:
//!
//! ```text
//! workers/<service-id>/<worker-id>/peer.key   the worker's peer key (PEM, PKCS#8)
//! workers/<service-id>/<worker-id>/data/      /data, if the manifest declares it
//! workers/<service-id>/<worker-id>/cache/     /cache, if the manifest declares it
//! ```

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noxerve_datatype::Value;
use noxerve_net::{Connection, Link, LinkAddr, LinkError, Listener, PeerId, PeerKey, QuicLink};
use noxerve_placement::WorkerId;
use tokio::sync::oneshot;

use crate::callables::Handle;
use crate::host::{HostError, Worker};
use crate::mesh::Answer;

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
    /// The worker failed.
    #[error("{0}")]
    Host(#[from] HostError),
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

/// Which worker of a service to run on this node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkerChoice {
    /// The worker this node already has (the lowest id, if it has several),
    /// or a new one.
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
            create_private_dir(&dir)?;
            key.save(dir.join(PEER_KEY))?;
            Ok(WorkerHome { id, dir, key })
        }
    }
}

/// Where a worker listens unless told otherwise: on Unix, the socket
/// `run/<worker-id>.sock` under the data directory; elsewhere, QUIC on a
/// free port of the loopback address.
pub fn default_listen(data_dir: &Path, id: WorkerId) -> Result<LinkAddr, ServeError> {
    if cfg!(unix) {
        let dir = std::path::absolute(data_dir)?;
        Ok(LinkAddr::unix(dir.join("run").join(format!("{id}.sock"))))
    } else {
        let _ = (data_dir, id);
        Ok("quic://127.0.0.1:0".parse()?)
    }
}

/// Starts listening on `addr` as the worker with peer key `key`.
///
/// A Unix socket's directory is created, private to this account, and a
/// socket file that no process listens on any more is removed first.
pub async fn listen(key: Arc<PeerKey>, addr: &LinkAddr) -> Result<Box<dyn Listener>, ServeError> {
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
                     use a shorter data directory or --listen",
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

/// What the mesh asks of the worker. The worker runs one job at a time,
/// in order.
#[derive(Debug)]
pub enum Job {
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
        /// Where the answer goes.
        reply: oneshot::Sender<Answer>,
    },
    /// The runtime took (`+1`) or gave back (`-1`) a reference to the
    /// worker's callable with this local id.
    Count(u64, i32),
    /// A client connection closed: its sessions end.
    Closed(u64),
}

/// Serves the worker on `listener` until `shutdown` completes: runs the
/// mesh (membership, joining through `join`; calls; replication) and the
/// jobs it gives the worker, one at a time.
///
/// On shutdown the worker leaves the group and closes its links. Does not
/// call `lifecycle.stop`.
pub async fn serve(
    worker: &mut Worker,
    listener: Box<dyn Listener>,
    join: Vec<String>,
    shutdown: impl Future<Output = ()>,
) -> Result<(), HostError> {
    let mesh = worker.mesh().clone();
    mesh.set_functions(worker.functions());
    mesh.start(listener, join);
    tokio::pin!(shutdown);
    loop {
        let job = tokio::select! {
            biased;
            () = &mut shutdown => break,
            job = worker.next_job() => match job {
                Some(job) => job,
                None => break,
            },
        };
        if let Err(e) = worker.run(job).await {
            eprintln!("noxerve: the worker failed: {e}");
        }
    }
    mesh.leave().await;
    Ok(())
}

/// Creates `dir` and its parents; on Unix, `dir` itself is readable by
/// this account only.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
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
