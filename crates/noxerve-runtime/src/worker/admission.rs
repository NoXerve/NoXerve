//! The admission decision: what a peer presented on a link, and the
//! program's answer (protocol.md, section 9.7).

use std::sync::Arc;

use noxerve_credential::{Allowed, Refusal};
use noxerve_net::{LocalPeer, PeerId};
use noxerve_placement::WorkerId;

use super::Detail;
use crate::secret::Redacted;

/// A program's admission decision about a peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The peer may talk to this worker.
    Allow,
    /// The peer may not; the reason goes back to it.
    Deny(String),
}

/// What a peer presented on a link, for the admission decision. `Debug`
/// shows the credential by its length only.
#[derive(Clone, Copy)]
pub struct Presented<'a> {
    /// Its peer ID, which the link proved.
    pub peer: PeerId,
    /// Its worker id, derived from the peer ID.
    pub worker: WorkerId,
    /// What it says it is.
    pub role: &'a Role,
    /// The admission credential it presented; empty if none.
    pub credential: &'a [u8],
    /// The credential, checked as an admission credential against the
    /// worker's [`Credentials`](crate::Credentials), for the peer ID the
    /// link proved and the one action of this worker's service that its
    /// [`Role`] says (docs/protocol.md, section 14.8). `None` when the
    /// worker has no credentials, or the peer presented none. When a change
    /// of the trust set touches the credential, or the policy changes, the
    /// worker checks it again and asks for the decision again, and refuses
    /// the link if the answer is now no (section 14.10).
    pub admission: Option<&'a Result<Allowed, Refusal>>,
    /// Whether the peer proved, on this link, that it holds the worker's
    /// shared secret ([`WorkerBuilder::admit_shared_secret`](crate::WorkerBuilder::admit_shared_secret)).
    /// `None` when the worker has none.
    pub shared_secret: Option<bool>,
    /// The detail it presented.
    pub detail: &'a Detail,
    /// Who its process is, according to the kernel, when it is on this
    /// node and connected over a Unix socket (on Linux, macOS and the
    /// BSDs); `None` on every other link. The peer cannot forge it: unlike
    /// the credential and the detail, it is not something the peer sent.
    pub local: Option<LocalPeer>,
}

impl std::fmt::Debug for Presented<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Presented")
            .field("peer", &self.peer)
            .field("worker", &self.worker)
            .field("role", &self.role)
            .field("credential", &Redacted(self.credential))
            .field("admission", &self.admission)
            .field("shared_secret", &self.shared_secret)
            .field("detail", &self.detail)
            .field("local", &self.local)
            .finish()
    }
}

/// What a peer says it is, read from the service its hello names, and so
/// what its admission credential was checked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    /// A worker, of this service or of another one, listening or not. Its
    /// credential was checked for `admit` of this worker's service when
    /// `service` is that service, and for `connect` of it otherwise.
    Worker {
        /// The service it runs.
        service: String,
        /// Whether it runs this service, with the same package digest, at
        /// an address it listens on, and this worker listens too, so that
        /// it is a member of this worker's group. Before either listens,
        /// it is false, and the credential was still checked for `admit`.
        same_group: bool,
    },
    /// A client, a program that calls workers but is not one, whose hello
    /// names no service. Its credential was checked for `connect` of this
    /// worker's service.
    Client,
}

/// The admission decision a program gives a worker.
pub(crate) type Admit = Arc<dyn Fn(&Presented<'_>) -> Decision + Send + Sync>;

/// Admits a peer that presented a valid admission credential, one the
/// trust set vouches for, bound to the peer's ID, for the action its
/// [`Role`] says, and that the deployment's policy allows. Refuses every
/// other peer. A credential that lets a peer connect never lets it join
/// the group, and one to join a group never lets it talk to another. It
/// is the decision of
/// [`WorkerBuilder::admit_credentials`](crate::WorkerBuilder::admit_credentials),
/// and a part a program can combine with its own.
pub fn admit_by_credential(peer: &Presented<'_>) -> Decision {
    match peer.admission {
        Some(Ok(_)) => Decision::Allow,
        Some(Err(refusal)) => Decision::Deny(format!("the admission credential: {refusal}")),
        None => Decision::Deny("this worker admits holders of an admission credential only".into()),
    }
}

/// Admits a peer that proved, on this link, that it holds the worker's
/// shared secret. Refuses every other peer, and tells it no more than
/// that. It is the decision of
/// [`WorkerBuilder::admit_shared_secret`](crate::WorkerBuilder::admit_shared_secret),
/// and a part a program can combine with its own.
pub fn admit_by_shared_secret(peer: &Presented<'_>) -> Decision {
    match peer.shared_secret {
        Some(true) => Decision::Allow,
        _ => Decision::Deny("not admitted".into()),
    }
}
