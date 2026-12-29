//! What a worker checks the hello of a peer by, whether it joins or runs.

use noxerve_credential::Request;
use noxerve_net::Connection;
use noxerve_placement::WorkerId;

use crate::credentials::{Credentials, Key};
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
    /// Whether this worker's own hello on the link names its address, as
    /// it does once it listens. Before, it names its service and no
    /// address, and so is no member of the peer's group.
    pub(crate) named: bool,
}

impl Gate<'_> {
    /// Whether the peer at the other end of `conn` is a worker of this
    /// worker's group, and what the program decides about it.
    pub(crate) fn decide(&self, conn: &dyn Connection, hello: &Hello) -> (bool, Decision) {
        let (member, decision, _) = self.decide_keyed(conn, hello);
        (member, decision)
    }

    /// [`Gate::decide`], and for a hello whose admission credential
    /// verified, what a later change of the trust set would touch it by,
    /// with the version of the trust set it was checked at.
    pub(crate) fn decide_keyed(
        &self,
        conn: &dyn Connection,
        hello: &Hello,
    ) -> (bool, Decision, Option<(Vec<Key>, u64)>) {
        let (peer, local) = (conn.peer_id(), conn.local_peer());
        let worker = worker_id(&peer);
        let member = self.named
            && hello.service.as_deref() == Some(self.service)
            && hello.digest.as_deref() == Some(self.digest)
            && hello.listen.is_some()
            && worker != self.me;
        // What the hello asks of this worker's service (docs/protocol.md,
        // section 14.8). A hello that names it asks to join its group, also
        // before it listens. Every other hello, a client's, which names no
        // service, or a worker's of another service, asks to connect to it.
        // The role the program sees is read from the same field.
        let joins = hello.service.as_deref() == Some(self.service);
        let role = match &hello.service {
            Some(service) => Role::Worker {
                service: service.clone(),
                same_group: member,
            },
            None => Role::Client,
        };
        // The hello's credential, checked as an admission credential from
        // the peer ID the link proved, for that one action. Neither action
        // stands in for the other.
        let (admission, keyed) = match self.credentials {
            Some(c) if !hello.credential.is_empty() => {
                let ask: fn(&str) -> Request = if joins {
                    Request::admit
                } else {
                    Request::connect
                };
                let request = ask(self.service).with_peer(peer.0);
                let checked = c.admission(&hello.credential, &request);
                let keyed = (!checked.keys.is_empty()).then_some((checked.keys, checked.version));
                (Some(checked.result), keyed)
            }
            _ => (None, None),
        };
        if hello.asks == Some(wire::Asks::Unknown) {
            return (member, Decision::Deny(UNKNOWN_ASK.into()), keyed);
        }
        // A hello carries an admission credential or none: other bytes,
        // such as a secret sent by mistake, are refused unread.
        let unparsed = !hello.credential.is_empty()
            && noxerve_credential::Credential::from_bytes(&hello.credential).is_err();
        if unparsed {
            return (member, Decision::Deny(NO_CREDENTIAL.into()), keyed);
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
        (member, decision, keyed)
    }
}

/// Why this worker cannot talk to the sender of `hello`, if it speaks
/// another version of the envelope.
pub(crate) fn other_version(hello: &Hello) -> Option<String> {
    (!wire::speaks(hello.version)).then(|| {
        format!(
            "this worker speaks envelope version {}, not {}",
            wire::VERSION,
            hello.version
        )
    })
}
