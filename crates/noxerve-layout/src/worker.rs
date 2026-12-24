//! One worker's folders: everything of worker `<worker-id>` of service
//! `<service-id>` sits under `services/<service-id>/<worker-id>/` in each
//! class, named by ids that come from the package and the worker's key,
//! never by a path the service chooses.
//!
//! ```text
//! state/services/<service-id>/<worker-id>/key/peer          its peer key
//! state/services/<service-id>/<worker-id>/replicated/       NoXerve's: never seen by the service
//! state/services/<service-id>/<worker-id>/replicated/ORIGIN written once, at its first start
//! state/services/<service-id>/<worker-id>/replicated/FORMAT the level of its stored formats
//! state/services/<service-id>/<worker-id>/spaces/data/      its /data
//! state/services/<service-id>/<worker-id>/spaces/<name>/    its /spaces/<name>
//! cache/services/<service-id>/<worker-id>/cache/            its /cache
//! cache/services/<service-id>/<worker-id>/tmp/              its /tmp
//! logs/services/<service-id>/<worker-id>.log                its log
//! logs/crash/<service-id>/<worker-id>/<incarnation>.txt     its crash reports
//! run/services/<service-id>/<worker-id>/                    lock, pid, stop
//! run/control/<hash>                                        its control socket
//! ```
//!
//! A Unix socket's path holds at most [`SOCKET_MAX`] bytes, which a
//! worker's folder may pass, so its control socket sits directly under the
//! run root, named by 24 hexadecimal digits of a BLAKE3 hash of the
//! service and worker ids.
//!
//! `replicated/ORIGIN` is how a worker tells a new folder from a lost one:
//! it is written with the peer key, so a key without it means the
//! replicated state was lost, and the worker recovers before it votes.

use std::path::{Path, PathBuf};

use crate::guest::View;
use crate::{Error, Roots, Store, join, space_name};

/// The most bytes a Unix socket's path may have on every system: macOS
/// holds 104 with the closing NUL, Linux 108.
pub const SOCKET_MAX: usize = 103;

/// What the hash that names a control socket is derived for.
const SOCKET_CONTEXT: &str = "noxerve-layout 1 control socket";

/// One worker's folders, in every class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worker {
    state: PathBuf,
    cache: PathBuf,
    log: PathBuf,
    crash: PathBuf,
    run: PathBuf,
    control: PathBuf,
}

impl Worker {
    pub(crate) fn new(roots: &Roots, service_id: &str, worker_id: &str) -> Result<Self, Error> {
        let under = |root: &Path| join(root, &["services", service_id, worker_id]);
        Ok(Self {
            state: under(&roots.state),
            cache: under(&roots.cache),
            log: join(
                &roots.logs,
                &["services", service_id, format!("{worker_id}.log").as_str()],
            ),
            crash: join(&roots.logs, &["crash", service_id, worker_id]),
            run: under(&roots.run),
            control: join(
                &roots.run,
                &["control", &socket_name(service_id, worker_id)],
            ),
        })
    }

    /// `state/services/<service-id>/<worker-id>/`: what must outlive the
    /// worker's processes.
    pub fn dir(&self) -> &Path {
        &self.state
    }

    /// `key/peer`: the worker's peer key, which its id comes from.
    pub fn key(&self) -> PathBuf {
        join(&self.state, &["key", "peer"])
    }

    /// `replicated/`: the worker's part of its group's replicated state:
    /// maps, registers, blobs, logs, holds and effect records. NoXerve's
    /// alone; the service reaches it only through the platform's state
    /// interfaces.
    pub fn replicated(&self) -> PathBuf {
        self.state.join("replicated")
    }

    /// `replicated/ORIGIN`: written once, with the peer key, at the
    /// worker's first start.
    pub fn origin(&self) -> PathBuf {
        self.replicated().join("ORIGIN")
    }

    /// `replicated/FORMAT`: the level of the formats the worker's
    /// replicated state is stored in.
    pub fn format(&self) -> PathBuf {
        self.replicated().join("FORMAT")
    }

    /// `spaces/`: the folders the service sees as `/data` and
    /// `/spaces/<name>`.
    pub fn spaces(&self) -> PathBuf {
        self.state.join("spaces")
    }

    /// `cache/services/<service-id>/<worker-id>/cache/`: its `/cache`.
    pub fn cache(&self) -> PathBuf {
        self.cache.join("cache")
    }

    /// `cache/services/<service-id>/<worker-id>/tmp/`: its `/tmp`.
    pub fn tmp(&self) -> PathBuf {
        self.cache.join("tmp")
    }

    /// `logs/services/<service-id>/<worker-id>.log`: what the worker logs.
    pub fn log(&self) -> &Path {
        &self.log
    }

    /// `logs/crash/<service-id>/<worker-id>/<incarnation>.txt`: why its
    /// start numbered `incarnation` ended in a trap or a crash.
    pub fn crash(&self, incarnation: u64) -> PathBuf {
        self.crash.join(format!("{incarnation}.txt"))
    }

    /// `run/services/<service-id>/<worker-id>/`: the files of its running
    /// process, the host's.
    pub fn run(&self) -> &Path {
        &self.run
    }

    /// `run/…/lock`: held while a process runs the worker.
    pub fn lock(&self) -> PathBuf {
        self.run.join("lock")
    }

    /// `run/…/pid`: the id of the process that runs it.
    pub fn pid(&self) -> PathBuf {
        self.run.join("pid")
    }

    /// `run/control/<hash>`: the socket that controls it, if its path is
    /// short enough for a Unix socket. `<hash>` is 24 hexadecimal digits
    /// of the BLAKE3 hash, derived for its own context, of
    /// `<service-id>/<worker-id>`.
    pub fn control(&self) -> Result<&Path, Error> {
        let len = self.control.as_os_str().len();
        if len <= SOCKET_MAX {
            Ok(&self.control)
        } else {
            Err(Error::Socket(len))
        }
    }

    /// `run/…/stop`: there when the worker was asked to stop.
    pub fn stop(&self) -> PathBuf {
        self.run.join("stop")
    }

    /// The folder on the node that backs `view`, a folder the service
    /// sees, for a worker of the package with `digest` in `store`.
    pub fn backing(&self, view: View<'_>, store: &Store, digest: &str) -> Result<PathBuf, Error> {
        Ok(match view {
            View::Data => self.spaces().join("data"),
            View::Cache => self.cache(),
            View::Tmp => self.tmp(),
            View::Assets => store.assets(digest)?,
            View::Space(name) => self.spaces().join(space_name(name)?),
        })
    }
}

/// The name of the control socket of worker `worker_id` of service
/// `service_id`: 24 hexadecimal digits, whatever the ids' lengths.
fn socket_name(service_id: &str, worker_id: &str) -> String {
    let mut hasher = blake3::Hasher::new_derive_key(SOCKET_CONTEXT);
    // Neither id holds `/`, so the pair reads back one way only.
    hasher.update(service_id.as_bytes());
    hasher.update(b"/");
    hasher.update(worker_id.as_bytes());
    let hash = hasher.finalize();
    hash.as_bytes()[..12]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
