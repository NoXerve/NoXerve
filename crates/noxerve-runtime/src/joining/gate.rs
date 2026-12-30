//! What a worker checks the hello of a peer by, whether it joins or runs.

use noxerve_credential::Request;
use noxerve_net::Connection;
use noxerve_placement::WorkerId;

use crate::credentials::{Credentials, Key};
use crate::secret::{Secrets, Side};
use crate::serve::worker_id;
use crate::wire::{self, Hello};
use crate::worker::{Admit, Asked, Decision, Presented, Role};

/// Why a hello whose credential is no admission credential is refused.
pub(crate) const NO_CREDENTIAL: &str = "the credential is no admission credential";
/// Why an answer from a worker of another service than the one dialed is
/// refused.
pub(crate) const OTHER_SERVICE: &str = "the answer names another service than the one dialed";
/// Why a hello that asks a question of a later version is refused.
pub(crate) const UNKNOWN_ASK: &str = "the hello asks a question that this worker does not know";

/// What a worker checks a hello by.
pub(crate) struct Gate<'a> {
    pub(crate) me: WorkerId,
    pub(crate) service: &'a str,
    pub(crate) digest: &'a str,
    pub(crate) admit: &'a Admit,
    pub(crate) credentials: Option<&'a Credentials>,
    pub(crate) secret: Option<&'a Secrets>,
    /// The peer's side of the link, which its proof names.
    pub(crate) peer_side: Side,
    /// The other service a link this worker opened is toward, if it
    /// dialed a worker of one, and `None` toward its own or one it does
    /// not name.
    pub(crate) toward: Option<&'a str>,
    /// Whether this worker's own hello on the link names its address, as
    /// it does once it listens. Before, it names its service and no
    /// address, and so is no member of the peer's group.
    pub(crate) named: bool,
}

/// What a worker decided about the hello of a peer.
pub(crate) struct Decided {
    /// Whether the peer is a worker of this worker's group, which it is
    /// only as a caller.
    pub(crate) member: bool,
    /// Whether the link is admitted. On a link the peer opened, that is
    /// as a caller. On one this worker opened, as the callee it dialed.
    pub(crate) decision: Decision,
    /// Whether the peer may call this worker, which it may only if the
    /// program admits it as a caller, whichever side opened the link.
    pub(crate) calls: bool,
    /// For a hello whose admission credential verified, what a later
    /// change of the trust set would touch it by, with the version of the
    /// trust set it was checked at.
    pub(crate) keyed: Option<(Vec<Key>, u64)>,
}

impl Gate<'_> {
    /// Whether the peer at the other end of `conn` is a worker of this
    /// worker's group, and whether the link is admitted.
    pub(crate) fn decide(&self, conn: &dyn Connection, hello: &Hello) -> (bool, Decision) {
        let decided = self.decide_keyed(conn, hello);
        (decided.member, decided.decision)
    }

    /// What this worker decides about `hello`, the peer's on `conn`.
    pub(crate) fn decide_keyed(&self, conn: &dyn Connection, hello: &Hello) -> Decided {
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
        // The role the program sees is read from the same field, and so is
        // what a shared secret must grant to let the hello in.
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
        let refused = |why: &str| Decided {
            member,
            decision: Decision::Deny(why.into()),
            calls: false,
            keyed: None,
        };
        if hello.asks == Some(wire::Asks::Unknown) {
            return Decided {
                keyed,
                ..refused(UNKNOWN_ASK)
            };
        }
        // A hello carries an admission credential or none: other bytes,
        // such as a secret sent by mistake, are refused unread.
        let unparsed = !hello.credential.is_empty()
            && noxerve_credential::Credential::from_bytes(&hello.credential).is_err();
        if unparsed {
            return Decided {
                keyed,
                ..refused(NO_CREDENTIAL)
            };
        }
        let ask = |asked, shared_secret| {
            (self.admit)(&Presented {
                peer,
                worker,
                role: &role,
                asked,
                credential: &hello.credential,
                admission: admission.as_ref(),
                shared_secret,
                detail: &hello.detail,
                local,
            })
        };
        // A link opened toward a named service is answered by a worker of
        // that service, whatever it proves or presents.
        let named = self.toward.filter(|_| self.peer_side == Side::Accepted);
        if named.is_some_and(|t| hello.service.as_deref() != Some(t)) {
            return Decided {
                keyed,
                ..refused(OTHER_SERVICE)
            };
        }
        // On a link this worker opened, the peer is first the callee it
        // dialed, or the link is refused.
        if self.peer_side == Side::Accepted {
            let proved = self.secret.map(|s| self.answered(s, conn, hello));
            if let Decision::Deny(why) = ask(Asked::Callee, proved.flatten()) {
                return Decided {
                    keyed,
                    ..refused(&why)
                };
            }
        }
        // On every link, it calls only as a caller, by this worker's own
        // rule for what its hello asks. Neither action stands in for the
        // other.
        let proved =
            (self.secret).map(|secrets| secrets.allow(conn, self.peer_side, &hello.proof, joins));
        let caller = ask(Asked::Caller, proved);
        let calls = caller == Decision::Allow;
        let decision = match self.peer_side {
            Side::Opened => caller,
            Side::Accepted => Decision::Allow,
        };
        Decided {
            member: member && calls,
            decision,
            calls,
            keyed,
        }
    }

    /// Whether the answer `hello`, on a link of `conn` this worker opened,
    /// proves the secret this worker proved there and names the service
    /// it opened the link toward. `None` if it proved none there.
    fn answered(&self, secrets: &Secrets, conn: &dyn Connection, hello: &Hello) -> Option<bool> {
        let toward = self.toward.unwrap_or(self.service);
        let proved = secrets.toward(self.service, toward)?;
        Some(
            hello.service.as_deref() == Some(toward)
                && proved.verify(conn, Side::Accepted, &hello.proof),
        )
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
