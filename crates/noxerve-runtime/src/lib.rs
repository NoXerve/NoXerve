//! The NoXerve runtime library: what a program embeds to become a worker
//! of a service built on NoXerve.
//!
//! NoXerve is a protocol (docs/protocol.md, the WIT in `wit/`, the test
//! vectors in `spec/vectors`) and this library. It ships no program of its
//! own: every process that runs is a program that embeds this library,
//! such as a service manager's daemon, a shell, or any program
//! that is itself a worker. Each service is fully distributed: its workers
//! speak the protocol to each other directly.
//!
//! * [`Worker`]: a worker, embedded in a program: listening, admission,
//!   joining, events, calls, callables, declared state, placement. Its
//!   calls are answered by native Rust [`Functions`], or by a hosted
//!   WebAssembly component ([`Wasm`]) that runs in wasmtime;
//! * [`client`]: the side of a program that calls workers without being
//!   one;
//! * [`credentials`]: caller credentials on calls and admission credentials
//!   on links, checked offline against the deployment's trust set;
//! * [`host`]: the wasmtime engine that hosts components;
//! * [`spaces`]: a hosted component's storage spaces, with their sizes
//!   enforced, behind the `wasi:filesystem` the host implements;
//! * [`blob`]: declared `blob` objects, content-addressed and replicated
//!   in chunks;
//! * [`hold`]: declared holds, fenced and held by a majority of voters;
//! * [`lend`]: holds that a worker holds for the clients on its node;
//! * [`watch`]: the changes to a declared `map`, as a stream with a cursor
//!   that any replica can serve;
//! * [`packages`]: a content-addressed store of `.nox` packages, for hosts
//!   that install packages;
//! * [`wire`]: the frames on a link (version 0, provisional);
//! * [`worker_home`]: a directory and peer key per worker, for hosts that
//!   run several workers on one machine.
//!
//! A worker whose function is Rust code, admitting only the workers of
//! its group, which prove they hold the group's shared secret. The secret
//! never crosses a link, and it grants joining alone.
//!
//! ```no_run
//! use noxerve_runtime::{Event, Functions, Grants, Reply, SharedSecret, Worker};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! // At least 16 random bytes, the same in every worker of the group.
//! let secret = SharedSecret::new(std::fs::read("echo.secret")?)?;
//! let worker = Worker::builder("org.example.echo")
//!     .key_file("echo.key")
//!     .listen("quic://0.0.0.0:43100")
//!     .advertise("quic://192.168.1.11:43100") // the address the others dial
//!     .join("quic://192.168.1.10:43100") // any member; leave out to start a group
//!     .shared_secret(secret, Grants::ADMIT)
//!     .admit_shared_secret()
//!     .on_event(|event| {
//!         if let Event::Joined(peer) = event {
//!             println!("{} joined", peer.worker);
//!         }
//!     })
//!     .functions(Functions::new().add("echo.say", |req| async move {
//!         Ok(Reply::new(req.arg(0)?.clone()))
//!     }))
//!     .start()
//!     .await?;
//! # worker.shutdown().await;
//! # Ok(())
//! # }
//! ```
//!
//! See [`worker`] and [`client`] for more.

#![forbid(unsafe_code)]
// Clocks, OS randomness and tasks outside the driver's executor are denied
// (clippy.toml). The modules below that allow them act on the process
// themselves: the driver, the engine and its storage spaces, and the local
// client library, which runs in the program's process.
#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

pub mod blob;
mod budget;
mod callables;
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
pub mod client;
pub mod credentials;
#[cfg(test)]
mod depth;
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
mod driver;
mod effects;
pub mod hold;
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
pub mod host;
mod incarnation;
mod joining;
pub mod kernel;
pub mod lend;
mod machines;
pub mod manage;
mod mesh;
mod nodes;
pub mod packages;
mod pedigree;
mod replicas;
mod secret;
mod serve;
#[cfg(test)]
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
mod sim;
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
pub mod spaces;
mod starts;
mod storage;
#[cfg(test)]
mod testdata;
mod values;
pub mod watch;
pub mod wire;
pub mod worker;

pub use blob::{Blob, BlobOptions, BlobReader, Written};
pub use callables::CallableRef;
pub use credentials::{Caller, Credentials};
pub use hold::{
    Assign, Certificate, CertificateError, Fence, FenceRefusal, Hold, HoldError, HoldEvent,
    HoldOptions, LostReason, Proof, Refusal, Scope, SinkFence, SinkRefusal, Token, VoterSet,
    certificate_from_cbor, certificate_to_cbor,
};
pub use mesh::leave::Handover;
pub use mesh::relay::RelayLimits;
pub use secret::{Grants, MIN_SECRET, PROOF_LABEL, SharedSecret, ShortSecret, Side};
pub use serve::{ServeError, WorkerChoice, WorkerHome, worker_home, worker_id};
pub use watch::{Cursor, Watch};
pub use wire::{Admitted, Failure, FailureKind, RefusedReason};
pub use worker::{
    Asked, Callable, Decision, Detail, Drained, Event, Founder, Founding, Functions, Gone, Health,
    JoinError, Keys, PeerInfo, Presented, Reply, Request, Role, Store, Swap, Wasm, Worker,
    WorkerBuilder, WorkerError, admit_by_credential,
};

pub use noxerve_credential as credential;
pub use noxerve_datatype as datatype;
pub use noxerve_datatype::Value;
pub use noxerve_membership as membership;
pub use noxerve_net as net;
pub use noxerve_net::{LocalPeer, PeerId, PeerKey};
pub use noxerve_pkg as pkg;
pub use noxerve_pkg::{Law, Who};
pub use noxerve_placement as placement;
pub use noxerve_placement::{View, WorkerId};
pub use noxerve_replication as replication;
pub use noxerve_replication::blob::BlobId;

/// How long a call waits for its result by default.
pub const CALL_DEADLINE: std::time::Duration = mesh::CALL_DEADLINE;

#[cfg(test)]
mod tests {
    #[test]
    fn wit_package_is_valid() {
        let wit = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit");
        let mut resolve = wit_parser::Resolve::default();
        resolve.push_dir(&wit).expect("wit/ must parse");
        assert!(
            resolve
                .worlds
                .iter()
                .any(|(_, w)| w.name == "service-worker"),
            "world service-worker must exist"
        );
    }
}
