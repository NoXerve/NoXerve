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
    /// What the decision is asked about the peer, which the side that
    /// opened the link sets.
    pub asked: Asked,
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
    /// Whether the peer's hello proves a shared secret, by the rule for
    /// what the decision is [`asked`](Self::asked) (docs/protocol.md,
    /// section 9.7). Asked whether the peer is a
    /// [`Caller`](Asked::Caller), it is whether the hello proves a secret
    /// this worker admits by
    /// ([`WorkerBuilder::shared_secret`](crate::WorkerBuilder::shared_secret))
    /// that grants the one action of this worker's service that its
    /// [`Role`] says, as [`admission`](Self::admission) is checked for,
    /// which is `admit` when the hello names this worker's service and
    /// `connect` otherwise. A secret that grants only the other action
    /// proves nothing. Asked whether it is the [`Callee`](Asked::Callee),
    /// it is whether the answer proves the secret this worker proved on
    /// the link and names the service it opened the link toward, and
    /// `None` if this worker proved none there. `None` also when the
    /// worker has no secret.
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
            .field("asked", &self.asked)
            .field("credential", &Redacted(self.credential))
            .field("admission", &self.admission)
            .field("shared_secret", &self.shared_secret)
            .field("detail", &self.detail)
            .field("local", &self.local)
            .finish()
    }
}

/// What the admission decision is asked about a peer. A peer may call a
/// worker only if the worker admits it as a caller, whichever side opened
/// the link. On a link a worker opened, it first asks whether the peer is
/// the callee it dialed, which lets the peer answer the worker's calls,
/// and then whether it is also a caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Asked {
    /// Whether the peer may call this worker, and join its group if its
    /// hello names this worker's service. Asked on every link. On a link
    /// the peer opened, a peer refused as a caller is refused the link.
    Caller,
    /// Whether the peer, on a link this worker opened, is the worker it
    /// dialed. A callee that is no caller sends replies to this worker's
    /// calls, and invokes the callables this worker lent it on the link,
    /// and nothing else is served on the link. A callee refused is refused
    /// the link.
    Callee,
}

/// What a peer says it is, read from the service its hello names, and so
/// what its admission credential was checked for, and its shared secret
/// when the decision is asked whether it is a caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    /// A worker, of this service or of another one, listening or not. Its
    /// credential, and its secret when it is asked about as a caller, were
    /// checked for `admit` of this worker's service when `service` is that
    /// service, and for `connect` of it otherwise.
    Worker {
        /// The service it runs.
        service: String,
        /// Whether it runs this service, with the same package digest, at
        /// an address it listens on, and this worker listens too, so that
        /// it is a member of this worker's group. Before either listens,
        /// it is false, and the credential and the secret were still
        /// checked for `admit`.
        same_group: bool,
    },
    /// A client, a program that calls workers but is not one, whose hello
    /// names no service. Its credential and its secret were checked for
    /// `connect` of this worker's service.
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

/// Admits a peer whose hello proves a shared secret, as
/// [`Presented::shared_secret`] says for what the decision is
/// [`asked`](Presented::asked). Asked about a [`Caller`](Asked::Caller),
/// on either side of a link, that is a secret of the worker's that grants
/// the action its [`Role`] says, `admit` to join the group and `connect`
/// for every other hello. Asked about the [`Callee`](Asked::Callee) of a
/// link the worker opened, it is the secret the worker proved there, and a
/// callee that is no caller only answers. Refuses every other peer, and
/// tells it no more than that. A secret
/// that lets a peer connect never lets it join the group. It is the
/// decision of
/// [`WorkerBuilder::admit_shared_secret`](crate::WorkerBuilder::admit_shared_secret),
/// and a part a program can combine with its own.
pub fn admit_by_shared_secret(peer: &Presented<'_>) -> Decision {
    match peer.shared_secret {
        Some(true) => Decision::Allow,
        _ => Decision::Deny("not admitted".into()),
    }
}
