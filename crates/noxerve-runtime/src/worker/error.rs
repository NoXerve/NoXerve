//! Why a worker did not start.

use std::path::PathBuf;

use noxerve_placement::WorkerId;

use crate::host::HostError;
use crate::serve;
use crate::wire::RefusedReason;

/// What can go wrong while starting a worker.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    /// A file could not be read or written.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The peer key could not be loaded or created.
    #[error("{0}")]
    Key(#[from] noxerve_net::KeyError),
    /// A link failed.
    #[error("{0}")]
    Link(#[from] noxerve_net::LinkError),
    /// The WebAssembly worker could not be loaded or started.
    #[error("{0}")]
    Host(#[from] HostError),
    /// An earlier start of this worker, with the same peer key, still runs
    /// in this process: [`Worker::shutdown`](crate::Worker::shutdown) ends it.
    #[error("worker {0} still runs in this process: shut it down before it starts again")]
    Running(WorkerId),
    /// A worker that runs, in this process or another, uses this peer key
    /// file or data directory.
    #[error("a worker that still runs uses {}", .0.display())]
    Locked(PathBuf),
    /// The worker could not join.
    #[error("{0}")]
    Join(#[from] JoinError),
    /// The configuration cannot work.
    #[error("{0}")]
    Invalid(String),
}

impl From<serve::ServeError> for WorkerError {
    fn from(e: serve::ServeError) -> Self {
        match e {
            serve::ServeError::Io(e) => WorkerError::Io(e),
            serve::ServeError::Key(e) => WorkerError::Key(e),
            serve::ServeError::Link(e) => WorkerError::Link(e),
            serve::ServeError::Invalid(e) => WorkerError::Invalid(e),
        }
    }
}

/// Why a worker could not join a group.
#[derive(Debug, thiserror::Error)]
pub enum JoinError {
    /// A member answered and refused, and no other admits the worker.
    #[error("{addr} refused the join ({reason}): {message}")]
    Refused {
        /// The member's address.
        addr: String,
        /// Why.
        reason: RefusedReason,
        /// Its message.
        message: String,
    },
    /// Nobody can admit the worker: no address answered, or those that did
    /// lead to workers that are joining themselves, none of which starts a
    /// group.
    #[error("no member answered: {}", .tried.iter().map(|(a, e)| format!("{a}: {e}")).collect::<Vec<_>>().join("; "))]
    Unreachable {
        /// Each address, and why it did not admit the worker.
        tried: Vec<(String, String)>,
    },
}
