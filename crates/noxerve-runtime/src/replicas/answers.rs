//! A replica's answers to register requests, and the answers it gives
//! again without being asked (docs/protocol.md, section 9.5, "Lost state
//! and joining"). A replica that cannot answer a request yet answers
//! `recovering`, and keeps the request: for each key, the last of each
//! worker that asked, of each [kind](Kept). As soon as it can answer, it
//! serves the request again and sends the reply on its own
//! ([`Replicas::push_reply`]), so the asker does not have to find that out
//! by asking. The asker sends a request again only to make up for a frame
//! that was lost.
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
        // A notice is kept in memory, by a replica that holds the key, and
        // not answered.
        if matches!(request, Request::Finished { .. }) {
            let turn = self.turn(k);
            let _turn = turn.lock().await;
            let mut registers = self.registers.lock().expect("registers lock");
            let replica = registers.get_mut(k)?;
            return replica.register.handle(from, set, request);
        }
        let (kind, id) = (Kept::of(&request), request.id());
        let asks = kind != Kept::Other;
        // Kept before the state is read, so that a recovery that ends in
        // between answers it.
        if asks {
            self.keep(k, from, set, request.clone());
        }
        let object = pins::Object::Register(k.0.clone());
        let withholds = |p: &Pins| p.withholds(set, &object);
        let (catching_up, withheld) = mesh.pins(|p| (p.is_catching_up(), withholds(p)));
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
            self.answered(k, (from, kind), id);
        }
        Some(reply)
    }

    /// Keeps `request` of `from` to the replica of `k`, in place of the one
    /// of its kind it kept before, if any.
    fn keep(&self, k: &RegisterKey, from: WorkerId, set: &[WorkerId], request: Request<Vec<u8>>) {
        let mut waiting = self.waiting.lock().expect("waiting lock");
        let of = waiting.entry(k.clone()).or_default();
        of.insert((from, Kept::of(&request)), (set.to_vec(), request));
    }

    /// Forgets the request `id` that the worker of `slot` sent to the
    /// replica of `k`, which was answered with what the replica knows, if
    /// it is the one kept: a newer one of its kind may have taken its place
    /// meanwhile.
    fn answered(&self, k: &RegisterKey, slot: (WorkerId, Kept), id: register::RequestId) {
        let mut waiting = self.waiting.lock().expect("waiting lock");
        let Some(of) = waiting.get_mut(k) else {
            return;
        };
        if of.get(&slot).is_some_and(|(_, kept)| kept.id() == id) {
            of.remove(&slot);
        }
        if of.is_empty() {
            waiting.remove(k);
        }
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
            for ((from, _), (set, request)) in asked {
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

/// Which of a worker's requests to a replica a kept one is. Each kind is
/// kept apart, so that a growth's look and a recovery of the same worker
/// do not take each other's place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kept {
    /// A `recover`.
    Recover,
    /// A look: a `freeze` with the zero ballot.
    Look,
    /// Any other, kept only while the worker catches up.
    Other,
}

impl Kept {
    fn of(request: &Request<Vec<u8>>) -> Self {
        match request {
            Request::Recover { .. } => Kept::Recover,
            Request::Freeze { ballot, .. } if *ballot == register::Tag::default() => Kept::Look,
            _ => Kept::Other,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> RegisterKey {
        ("r".to_string(), b"k".to_vec())
    }

    fn id(op: u64) -> register::RequestId {
        register::RequestId {
            incarnation: 1,
            op,
            attempt: 0,
        }
    }

    fn look(op: u64) -> Request<Vec<u8>> {
        Request::Freeze {
            id: id(op),
            epoch: 0,
            ballot: register::Tag::default(),
            to: vec![1, 2, 3],
        }
    }

    fn kept(replicas: &Replicas) -> Vec<(WorkerId, Kept, u64)> {
        let waiting = replicas.waiting.lock().unwrap();
        let of = waiting.get(&key()).into_iter().flatten();
        of.map(|((w, kind), (_, r))| (*w, *kind, r.id().op))
            .collect()
    }

    /// A growth's look and a recovery of the same worker are both kept, and
    /// an answer to an older request of a kind forgets neither a newer one
    /// of that kind nor one of another kind.
    #[test]
    fn a_look_and_a_recovery_of_one_worker_are_kept_apart() {
        let kinds = BTreeMap::from([("r".to_string(), StateKind::Register)]);
        let replicas = Replicas::new(1, 1, kinds);
        let (k, set) = (key(), [1, 2]);
        replicas.keep(&k, 2, &set, look(1));
        replicas.keep(&k, 2, &set, Request::Recover { id: id(2) });
        assert_eq!(kept(&replicas), [(2, Kept::Recover, 2), (2, Kept::Look, 1)]);
        replicas.keep(&k, 2, &set, Request::Recover { id: id(3) });
        replicas.answered(&k, (2, Kept::Recover), id(2));
        assert_eq!(kept(&replicas), [(2, Kept::Recover, 3), (2, Kept::Look, 1)]);
        replicas.answered(&k, (2, Kept::Look), id(1));
        replicas.answered(&k, (2, Kept::Recover), id(3));
        assert!(replicas.waiting.lock().unwrap().is_empty());
    }
}
