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
        // A link opened before the worker listens speaks as a client's.
        hello.listen = self.listen.get().filter(|_| link.named).cloned();
        if let Some(secret) = &self.secret {
            let side = Side::of(link.opened);
            match secret.prove(&*link.conn, side, &self.key.peer_id()) {
                Ok(proof) => hello.proof = proof,
                Err(_) => {
                    link.conn.abort();
                    return;
                }
            }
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
        }
    }
}
