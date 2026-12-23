//! The catch-up of a worker that lost its state.

use super::*;

impl Replicas {
    /// Catches up after a loss of state: asks every other worker of the
    /// universe, for each register object, which keys it keeps with this
    /// worker in their replica set, until each has answered. Each key
    /// listed gets a recovering replica, stored; then the worker no longer
    /// counts as one that lost its state, and keys it first sees from then
    /// on start empty. A key it answered for before its loss is held by
    /// another replica of a quorum that counted it, so it is listed.
    ///
    /// It waits for every worker asked, also one that membership declared
    /// dead: a worker declared dead may come back with its state, and hold
    /// a key that no other worker lists. A worker that answers that it lost
    /// its state too, and has not caught up, is waited for no more, but the
    /// keys it lists count: it may hold a replica it recovered since, which
    /// a later quorum counted. A key that only a worker in that state could
    /// have listed, and does not, was written on a quorum whose every other
    /// replica lost its state after the write.
    /// `members` are the workers the join answer listed: the universe
    /// takes them in first.
    pub(crate) fn catch_up(mesh: &Arc<Mesh>, members: &[WorkerId]) {
        mesh.state
            .universe
            .lock()
            .expect("universe lock")
            .extend(members.iter().copied());
        let mesh = mesh.clone();
        mesh.driver.clone().spawn(async move {
            let this = &mesh.state;
            let names: Vec<String> = this
                .kinds
                .iter()
                .filter(|(_, k)| **k == StateKind::Register)
                .map(|(n, _)| n.clone())
                .collect();
            let others: Vec<WorkerId> = this
                .universe
                .lock()
                .expect("universe lock")
                .iter()
                .copied()
                .filter(|&w| w != this.me)
                .collect();
            let mut pending: BTreeSet<(String, WorkerId)> = names
                .iter()
                .flat_map(|n| others.iter().map(move |&w| (n.clone(), w)))
                .collect();
            let mut listed: BTreeSet<(String, Vec<u8>)> = BTreeSet::new();
            let id = this.next.fetch_add(1, Ordering::Relaxed);
            let (tx, mut rx) = mpsc::unbounded_channel();
            this.catch_ups
                .lock()
                .expect("catch-ups lock")
                .insert(id, tx);
            while !pending.is_empty() {
                for (name, to) in &pending {
                    mesh.send_state(
                        *to,
                        StateFrame {
                            name: name.clone(),
                            message: StateMessage::RegisterKeys { id },
                        },
                    );
                }
                let tick = mesh.ticks(RESEND_TICKS);
                tokio::pin!(tick);
                loop {
                    tokio::select! {
                        biased;
                        on = &mut tick => if on { break } else {
                            this.finish(false);
                            return;
                        },
                        answer = rx.recv() => {
                            // Complete or not, an answer ends the wait for
                            // its worker, and every key it lists counts.
                            let Some((from, name, keys, _complete)) = answer else {
                                this.finish(false);
                                return;
                            };
                            if pending.remove(&(name.clone(), from)) {
                                listed.extend(keys.into_iter().map(|k| (name.clone(), k)));
                            }
                        }
                    }
                }
            }
            this.catch_ups.lock().expect("catch-ups lock").remove(&id);
            for k in &listed {
                let turn = this.turn(k);
                let _turn = turn.lock().await;
                if this
                    .registers
                    .lock()
                    .expect("registers lock")
                    .contains_key(k)
                {
                    continue;
                }
                let next = KeyReplicas {
                    register: RegisterReplica::recovering(this.incarnation),
                    counter: EpochReplica::recovering(this.incarnation),
                };
                if !this.commit(&mesh, k, next).await {
                    // Stays a worker that lost its state; a later start
                    // catches up again.
                    this.finish(false);
                    return;
                }
            }
            if !this.finish(true) {
                // This start ended meanwhile.
                return;
            }
            // A key no complete list holds was not kept here before the
            // loss: its replica, made recovering since, has answered
            // nothing, and starts empty instead.
            let unlisted: Vec<(String, Vec<u8>)> = this
                .registers
                .lock()
                .expect("registers lock")
                .iter()
                .filter(|(k, r)| {
                    !listed.contains(*k)
                        && (r.register.is_recovering() || r.counter.is_recovering())
                })
                .map(|(k, _)| k.clone())
                .collect();
            for k in unlisted {
                let turn = this.turn(&k);
                let _turn = turn.lock().await;
                let next = {
                    let registers = this.registers.lock().expect("registers lock");
                    let Some(r) = registers.get(&k) else { continue };
                    KeyReplicas {
                        register: if r.register.is_recovering() {
                            RegisterReplica::new(this.incarnation)
                        } else {
                            r.register.clone()
                        },
                        counter: if r.counter.is_recovering() {
                            EpochReplica::new(this.incarnation)
                        } else {
                            r.counter.clone()
                        },
                    }
                };
                if !this.commit(&mesh, &k, next).await {
                    return;
                }
            }
            if let Some(root) = this.dir.get() {
                let _ = root.join(LOST).remove();
            }
        });
    }
}

#[cfg(test)]
impl Replicas {
    /// Gives every catch-up under way the answer of `from` for each
    /// register object: `keys`, and whether its list is complete.
    pub(crate) fn answer_catch_ups(&self, from: WorkerId, keys: &[&[u8]], complete: bool) {
        let names = (self.kinds.iter()).filter(|(_, k)| **k == StateKind::Register);
        let catch_ups = self.catch_ups.lock().expect("catch-ups lock");
        for (name, _) in names {
            let keys: Vec<Vec<u8>> = keys.iter().map(|k| k.to_vec()).collect();
            for tx in catch_ups.values() {
                let _ = tx.send((from, name.clone(), keys.clone(), complete));
            }
        }
    }

    /// Whether there are register objects, and each keeps a recovering
    /// replica of `key`.
    pub(crate) fn recovers(&self, key: &[u8]) -> bool {
        let names = (self.kinds.iter()).filter(|(_, k)| **k == StateKind::Register);
        let names: Vec<&String> = names.map(|(n, _)| n).collect();
        let registers = self.registers.lock().expect("registers lock");
        let recovering = |n: &&String| {
            let r = registers.get(&((*n).clone(), key.to_vec()));
            r.is_some_and(|r| r.register.is_recovering())
        };
        !names.is_empty() && names.iter().all(recovering)
    }
}
