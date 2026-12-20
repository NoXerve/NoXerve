//! A replica's answers to register requests, and the answers it gives
//! again without being asked (docs/protocol.md, section 9.5, "Lost state
//! and joining"). A replica that cannot answer a request yet answers
//! `recovering`, and keeps the request: the last of each worker that
//! asked, for each key. As soon as it can answer, it serves the request
//! again and sends the reply on its own ([`Replicas::push_reply`]), so the
//! asker does not have to find that out by asking. The asker sends a
//! request again only to make up for a frame that was lost.
//!
//! It keeps any request while its worker catches up, and answers all of
//! them once the catch-up is stored; while it lost its state, it keeps
//! the requests that only ask, and answers those of a key once the key
//! is resolved, and all of them each time its worker hears a worker it
//! had not heard since the loss, which may end what it withheld.

use super::*;

impl Replicas {
    /// Serves a request from `from`, which names the replica set `set`, to
    /// this worker's replica of `k`, as [`serve`](Self::serve) does, and
    /// gives the reply. A worker that joined without state answers nothing
    /// until it has learned every key's pin; nor does one that lost its
    /// state answer for a key that those it has not heard since may know:
    /// each answers `recovering`, and keeps the request as the module says.
    pub(super) async fn answer(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        from: WorkerId,
        set: &[WorkerId],
        request: Request<Vec<u8>>,
    ) -> Option<Reply<Vec<u8>>> {
        self.learn(mesh, set);
        let asks = match &request {
            Request::Recover { .. } => true,
            Request::Freeze { ballot, .. } => *ballot == register::Tag::default(),
            _ => false,
        };
        // Kept before the state is read, so that a recovery that ends in
        // between answers it.
        if asks {
            self.keep(k, from, set, request.clone());
        }
        let (catching_up, withheld) = mesh.pins(|p| (p.is_catching_up(), p.withholds(set)));
        if catching_up || (withheld && self.is_unpinned(k)) {
            let reply = self.stateless(&request, Answer::Recovering);
            if catching_up {
                self.keep(k, from, set, request);
                // A catch-up that was stored since answers it here.
                if !mesh.pins(Pins::is_catching_up) {
                    self.answer_waiting(mesh, Some(k));
                }
            }
            return Some(reply);
        }
        let reply = self.serve(mesh, &k.0, &k.1, from, set, request).await?;
        let unknown = matches!(
            reply.answer,
            Answer::Recovering
                | Answer::Record {
                    resolved: false,
                    ..
                }
        );
        if asks && !unknown {
            let mut waiting = self.waiting.lock().expect("waiting lock");
            if let Some(of) = waiting.get_mut(k) {
                of.remove(&from);
                if of.is_empty() {
                    waiting.remove(k);
                }
            }
        }
        Some(reply)
    }

    /// Keeps `request` of `from` to the replica of `k`, in place of the one
    /// it kept before, if any.
    fn keep(&self, k: &RegisterKey, from: WorkerId, set: &[WorkerId], request: Request<Vec<u8>>) {
        let mut waiting = self.waiting.lock().expect("waiting lock");
        let of = waiting.entry(k.clone()).or_default();
        of.insert(from, (set.to_vec(), request));
    }

    /// Answers those that asked the replica of `k`, or of every key, for
    /// what it could not answer then. Called when that may have changed.
    pub(crate) fn answer_waiting(&self, mesh: &Arc<Mesh>, k: Option<&RegisterKey>) {
        let waiting: Vec<_> = {
            let mut waiting = self.waiting.lock().expect("waiting lock");
            match k {
                Some(k) => waiting.remove_entry(k).into_iter().collect(),
                None => std::mem::take(&mut *waiting).into_iter().collect(),
            }
        };
        for (k, asked) in waiting {
            for (from, (set, request)) in asked {
                let (mesh, k) = (mesh.clone(), k.clone());
                mesh.driver.clone().spawn(async move {
                    let this = &mesh.state;
                    if let Some(reply) = this.answer(&mesh, &k, from, &set, request).await {
                        this.push_reply(&mesh, from, &k, reply);
                    }
                });
            }
        }
    }

    /// Gives `reply`, of this worker's replica of `k`, to worker `to`
    /// without being asked again: over a link, or, if `to` is this worker,
    /// to the operation it answers. A frame that is lost is made up for by
    /// the asker's next request.
    pub(crate) fn push_reply(
        &self,
        mesh: &Arc<Mesh>,
        to: WorkerId,
        k: &RegisterKey,
        reply: Reply<Vec<u8>>,
    ) {
        if to != self.me {
            return mesh.send_state(to, reply_frame(k, reply));
        }
        if reply.id.incarnation != self.incarnation {
            return;
        }
        let operations = self.operations.lock().expect("operations lock");
        if let Some(tx) = operations.get(&reply.id.op) {
            let _ = tx.send((self.me, reply));
        }
    }
}

/// The frame that carries `reply` of the replica of `k`.
pub(super) fn reply_frame(k: &RegisterKey, reply: Reply<Vec<u8>>) -> StateFrame {
    StateFrame {
        name: k.0.clone(),
        message: StateMessage::RegisterReply {
            key: k.1.clone(),
            reply: reply_to_wire(reply),
        },
    }
}
