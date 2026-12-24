//! What a worker checks the hello of a peer by, whether it joins or runs.

use noxerve_net::Connection;
use noxerve_placement::WorkerId;

use crate::credentials::Credentials;
use crate::secret::{SharedSecret, Side};
use crate::serve::worker_id;
use crate::wire::{self, Hello};
use crate::worker::{Admit, Decision, Presented, Role};

/// Why a hello whose credential is no admission credential is refused.
pub(crate) const NO_CREDENTIAL: &str = "the credential is no admission credential";
/// Why a hello that asks a question of a later version is refused.
pub(crate) const UNKNOWN_ASK: &str = "the hello asks a question that this worker does not know";

/// What a worker checks a hello by.
pub(crate) struct Gate<'a> {
    pub(crate) me: WorkerId,
    pub(crate) service: &'a str,
    pub(crate) digest: &'a str,
    pub(crate) admit: &'a Admit,
    pub(crate) credentials: Option<&'a Credentials>,
    pub(crate) secret: Option<&'a SharedSecret>,
    /// The peer's side of the link, which its proof names.
    pub(crate) peer_side: Side,
    /// Whether this worker's own hello on the link names its address: else
    /// it spoke as a client.
    pub(crate) named: bool,
}

impl Gate<'_> {
    /// Whether the peer at the other end of `conn` is a worker of this
    /// worker's group, and what the program decides about it.
    pub(crate) fn decide(&self, conn: &dyn Connection, hello: &Hello) -> (bool, Decision) {
        let (peer, local) = (conn.peer_id(), conn.local_peer());
        let worker = worker_id(&peer);
        let member = self.named
            && hello.service.as_deref() == Some(self.service)
            && hello.digest.as_deref() == Some(self.digest)
            && hello.listen.is_some()
            && worker != self.me;
        let role = match (&hello.service, &hello.listen) {
            (Some(service), Some(_)) => Role::Worker {
                service: service.clone(),
                same_group: member,
            },
            _ => Role::Client,
        };
        // The hello's credential, checked as an admission credential: for
        // the peer's service, or for a client this worker's, from the peer
        // ID the link proved.
        let admission = match self.credentials {
            Some(c) if !hello.credential.is_empty() => {
                let service = match &role {
                    Role::Worker { service, .. } => service.as_str(),
                    Role::Client => self.service,
                };
                let request = noxerve_credential::Request::admit(service).with_peer(peer.0);
                Some(c.check(&hello.credential, &request))
            }
            _ => None,
        };
        if hello.asks == Some(wire::Asks::Unknown) {
            return (member, Decision::Deny(UNKNOWN_ASK.into()));
        }
        // A hello carries an admission credential or none: other bytes,
        // such as a secret sent by mistake, are refused unread.
        let unparsed = !hello.credential.is_empty()
            && noxerve_credential::Credential::from_bytes(&hello.credential).is_err();
        if unparsed {
            return (member, Decision::Deny(NO_CREDENTIAL.into()));
        }
        let decision = (self.admit)(&Presented {
            peer,
            worker,
            role: &role,
            credential: &hello.credential,
            admission: admission.as_ref(),
            shared_secret: self
                .secret
                .map(|s| s.verify(conn, self.peer_side, &hello.proof)),
            detail: &hello.detail,
            local,
        });
        (member, decision)
    }
}

/// Why this worker cannot talk to the sender of `hello`, if it speaks
/// another version of the envelope.
pub(crate) fn other_version(hello: &Hello) -> Option<String> {
    (hello.version != wire::VERSION).then(|| {
        format!(
            "this worker speaks envelope version {}, not {}",
            wire::VERSION,
            hello.version
        )
    })
}
