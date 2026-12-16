//! A worker process: its directory and peer key, its link, and serving
//! calls from clients over that link (see [`crate::call`]).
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

use noxerve_net::{Connection, Link, LinkAddr, LinkError, Listener, PeerId, PeerKey, QuicLink};
use noxerve_placement::WorkerId;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::call::{FUNCTIONS, Failure, FailureKind, Request, Response, decode, encode};
use crate::host::{CallableRef, HostError, Worker};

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

/// A worker's id: the first 63 bits of its peer ID, so that it fits a
/// signed 64-bit integer in every language and in NoxDataType.
pub fn worker_id(peer: &PeerId) -> WorkerId {
    let mut first = [0u8; 8];
    first.copy_from_slice(&peer.as_bytes()[..8]);
    u64::from_be_bytes(first) >> 1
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

/// What a connection asks of the worker.
enum Job {
    Call(Request, oneshot::Sender<Response>),
    /// A connection closed: the callables it was given.
    Release(Vec<CallableRef>),
}

/// Serves calls on `listener` until `shutdown` completes. The worker
/// answers one call at a time, in the order they arrive. Callables
/// returned on a connection are released when it closes.
///
/// Returns when `shutdown` completes, after closing the listener and every
/// connection. Does not call `lifecycle.stop`.
pub async fn serve(
    worker: &mut Worker,
    listener: Box<dyn Listener>,
    shutdown: impl Future<Output = ()>,
) -> Result<(), HostError> {
    let (jobs, mut incoming) = mpsc::channel::<Job>(64);
    let accept = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok(conn) => {
                        connections.spawn(connection(conn, jobs.clone()));
                    }
                    Err(LinkError::Closed) => break,
                    Err(_) => {}
                },
                // Reap finished connections as they end.
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
            }
        }
    });

    tokio::pin!(shutdown);
    let result = loop {
        let job = tokio::select! {
            biased;
            () = &mut shutdown => break Ok(()),
            job = incoming.recv() => match job {
                Some(job) => job,
                None => break Ok(()),
            },
        };
        match job {
            Job::Call(request, reply) => {
                let _ = reply.send(answer(worker, request).await);
            }
            Job::Release(callables) => {
                if let Err(e) = release_all(worker, callables).await {
                    break Err(e);
                }
            }
        }
    };
    // Dropping the task drops the listener and every connection.
    accept.abort();
    let _ = accept.await;
    result
}

async fn release_all(worker: &mut Worker, callables: Vec<CallableRef>) -> Result<(), HostError> {
    for c in callables {
        worker.release(c).await?;
    }
    Ok(())
}

/// Serves one connection: requests in, responses out.
async fn connection(conn: Box<dyn Connection>, jobs: mpsc::Sender<Job>) {
    let mut held = Vec::new();
    while let Ok(Some(frame)) = conn.recv().await {
        let response = match decode::<Request>(&frame) {
            Ok(request) => {
                let (reply, answer) = oneshot::channel();
                if jobs.send(Job::Call(request, reply)).await.is_err() {
                    break;
                }
                match answer.await {
                    Ok(response) => response,
                    Err(_) => break,
                }
            }
            Err(failure) => failed(0, failure),
        };
        held.extend(response.callables.iter().copied());
        let id = response.id;
        let sent = match encode(&response) {
            Ok(bytes) => conn.send(bytes).await,
            Err(failure) => send_failure(&*conn, id, failure).await,
        };
        let sent = match sent {
            Err(LinkError::FrameTooLarge { size, max }) => {
                let message = format!("the result takes {size} bytes; a frame holds {max}");
                send_failure(&*conn, id, Failure::new(FailureKind::Failed, message)).await
            }
            other => other,
        };
        if sent.is_err() {
            break;
        }
    }
    conn.close().await;
    if !held.is_empty() {
        let _ = jobs.send(Job::Release(held)).await;
    }
}

async fn send_failure(conn: &dyn Connection, id: u64, failure: Failure) -> Result<(), LinkError> {
    match encode(&failed(id, failure)) {
        Ok(bytes) => conn.send(bytes).await,
        Err(_) => Err(LinkError::Closed),
    }
}

fn failed(id: u64, failure: Failure) -> Response {
    Response {
        id,
        result: None,
        callables: Vec::new(),
        error: Some(failure),
    }
}

/// Runs one request on the worker.
async fn answer(worker: &mut Worker, request: Request) -> Response {
    let id = request.id;
    if request.function == FUNCTIONS {
        let names = worker
            .functions()
            .into_iter()
            .map(noxerve_datatype::Value::Text)
            .collect();
        return Response {
            id,
            result: Some(noxerve_datatype::Value::List(names)),
            callables: Vec::new(),
            error: None,
        };
    }
    if !request.function.contains('.') {
        return failed(
            id,
            Failure::new(
                FailureKind::NotFound,
                format!(
                    "no request `{}`; call `interface.function`, or `{FUNCTIONS}`",
                    request.function
                ),
            ),
        );
    }
    match worker.call_value(&request.function, &request.args).await {
        Ok(reply) => Response {
            id,
            result: Some(reply.value),
            callables: reply.callables,
            error: None,
        },
        Err(e) => {
            let kind = match e {
                HostError::NoSuchFunction(_) => FailureKind::NotFound,
                HostError::Types { .. } => FailureKind::Invalid,
                _ => FailureKind::Failed,
            };
            failed(id, Failure::new(kind, e.to_string()))
        }
    }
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
