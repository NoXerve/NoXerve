//! A worker's hello, and when it sends it (protocol.md, sections 9.1 and
//! 9.7).
//!
//! The side that opened a link says hello first. The side that accepted
//! it says nothing until its program's admission decision has admitted
//! that hello: a peer it refuses gets only the refusal, and learns neither
//! its service, its package, its addresses, its start nor its detail. A
//! hello carries no secret: the proof of a shared secret is bound to the
//! link it is sent on ([`crate::secret`]).

use std::sync::Arc;

use noxerve_replication::Incarnation;

use super::{Link, Mesh};
use crate::secret::Side;
use crate::wire::{self, Frame, Hello};
use crate::worker::Detail;

/// Each hello a mesh sent on a link it accepted, and each link it accepted
/// through a relay, as (this worker, the peer), to test what a peer learns.
#[cfg(test)]
pub(crate) static GREETED: Seen = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) static RELAYED: Seen = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
type Seen = std::sync::Mutex<Vec<(noxerve_net::PeerId, noxerve_net::PeerId)>>;

impl Mesh {
    /// Sends this worker's hello on `link`, or closes the link if the
    /// proof for it cannot be made.
    pub(super) fn greet(&self, link: &Arc<Link>) {
        let mut hello = Self::hello_from(
            &self.service,
            &self.digest,
            "",
            self.incarnation,
            &self.credential,
            &self.detail.lock().expect("detail lock"),
        );
        // A link opened before the worker listens names no address, so
        // that it is no link between members.
        hello.listen = self.listen.get().filter(|_| link.named).cloned();
        // On a link it opened, it proves the secret set for the service it
        // opened it toward. On one it accepted, the secret the peer
        // proved, and none if the peer proved none.
        let side = Side::of(link.opened);
        let theirs = link.hello.get().map_or(&[][..], |h| &h.proof[..]);
        let toward = link.toward.as_deref().unwrap_or(&self.service);
        let secret = self.secret.as_ref().and_then(|s| match side {
            Side::Opened => s.toward(&self.service, toward),
            Side::Accepted => s.answer(&*link.conn, theirs),
        });
        if let Some(secret) = secret {
            match secret.prove(&*link.conn, side, &self.key.peer_id()) {
                Ok(proof) => hello.proof = proof,
                Err(_) => {
                    link.conn.abort();
                    return;
                }
            }
        }
        #[cfg(test)]
        if !link.opened {
            let seen = (self.key.peer_id(), link.peer);
            GREETED.lock().expect("greeted lock").push(seen);
        }
        let _ = link.post(&Frame::Hello(hello));
    }

    /// The hello of a worker, without the proof of its secret, which
    /// belongs to one link.
    pub(crate) fn hello_from(
        service: &str,
        digest: &str,
        listen: &str,
        incarnation: Incarnation,
        credential: &[u8],
        detail: &Detail,
    ) -> Hello {
        Hello {
            version: wire::VERSION,
            service: Some(service.to_string()),
            digest: Some(digest.to_string()),
            listen: Some(listen.to_string()),
            incarnation: Some(incarnation),
            credential: credential.to_vec(),
            proof: Vec::new(),
            detail: detail.clone(),
            asks: None,
        }
    }
}
