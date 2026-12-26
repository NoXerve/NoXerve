//! The answer to a newcomer's `join` (protocol.md, section 9.7).

use super::*;

impl Mesh {
    /// Answers the `join` with this id that came on `link`.
    pub(super) fn answer(self: &Arc<Self>, link: &Arc<Link>, id: u64, holds: bool) {
        if self.asked_on_another(link, id, wire::Asks::Join) {
            return;
        }
        let (mesh, link) = (self.clone(), link.clone());
        self.driver.spawn(async move {
            match mesh.answer_join(&link, id, holds).await {
                Ok(admitted) => {
                    let _ = link.post(&Frame::Admitted(Admitted { id, ..admitted }));
                }
                // A start that a later one passed is over: as at its hello.
                Err(refused) if refused.reason == RefusedReason::Superseded => {
                    mesh.refuse_with(&link, Refused { id, ..refused });
                }
                Err(refused) => {
                    let _ = link.post(&Frame::Refused(Refused { id, ..refused }));
                }
            }
        });
    }

    /// Whether the newcomer on `link` may join, with the request `id`, and
    /// if so what it needs; the answers without their id.
    async fn answer_join(
        &self,
        link: &Arc<Link>,
        id: u64,
        holds: bool,
    ) -> Result<Admitted, Refused> {
        let refused = |reason, message: String| Refused {
            id: 0,
            reason,
            message,
            incarnation: None,
        };
        if !link.is_member() {
            let why = format!(
                "this group runs {} with package {}",
                self.service, self.digest
            );
            return Err(refused(RefusedReason::Denied, why));
        }
        // Only a worker in the group admits: one in limbo has no list to
        // give. It says that it is joining, as its join machine has it, so
        // that the newcomer waits on this link (the module `limbo`).
        let mut asked = false;
        loop {
            let woken = self.in_group.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            match self.with_membership(|m| (m.is_joined(), m.has_left())) {
                Some((true, false)) => break,
                Some((_, true)) => {
                    let why = "this worker has left its group".into();
                    return Err(refused(RefusedReason::NotAnnounced, why));
                }
                _ if !asked => {
                    asked = true;
                    self.hear_in_limbo(limbo::Heard::Asked(link.clone(), id, holds));
                }
                _ => {}
            }
            tokio::select! {
                biased;
                () = woken => {}
                () = link.gone() => {
                    self.hear_in_limbo(limbo::Heard::Gone(link.id));
                    let why = "this worker is not in a group yet".into();
                    return Err(refused(RefusedReason::NotAnnounced, why));
                }
            }
        }
        // A later start may be known since the hello: this one is over, and
        // closes none of that start's links.
        if let Some(newest) = self.passed_by(link) {
            return Err(Refused {
                incarnation: Some(newest),
                ..refused(
                    RefusedReason::Superseded,
                    format!("start {newest} of this worker is known"),
                )
            });
        }
        // A start of a worker joins once, when it starts: links from the
        // same worker id with another incarnation lead to an earlier start,
        // which is gone. They close at once; links of this start stay.
        let start = link.incarnation();
        let earlier: Vec<Arc<Link>> = self
            .links
            .lock()
            .expect("links lock")
            .values()
            .filter(|l| {
                l.id != link.id
                    && l.worker == link.worker
                    && l.is_member()
                    && !l.is_closed()
                    && l.incarnation() != start
            })
            .cloned()
            .collect();
        for other in earlier {
            other.conn.abort();
        }
        let fits = self.list_fits(link.worker);
        // Every member's answer, so the newcomer's join ends: it starts no
        // group of its own beside this one.
        fits.map_err(|why| refused(RefusedReason::Denied, why))?;
        let view = self.view();
        Ok(Admitted {
            id: 0,
            worker: link.worker,
            epoch: view.epoch(),
            members: view.members().to_vec(),
            seed: self.seed.clone(),
            earlier: self.known_before(link),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Fed, alone, alone_admitting, link_asking, until};
    use super::*;

    /// Runs the membership of `mesh`, through `seeds`: alone, a group of
    /// its own.
    fn membership(mesh: &Arc<Mesh>, seeds: Vec<String>) {
        let membership = Membership::new(
            mesh.me,
            "quic://127.0.0.1:1".to_string(),
            mesh.meta(),
            MembershipConfig::default(),
            NodeDraws::new(mesh.draw_key.clone(), mesh.me, mesh.incarnation),
        );
        let mut machine = ViewMachine::new(membership, Some(Vec::new()));
        machine.step(view::Input::Join(seeds), &mut Vec::new());
        mesh.core.lock().unwrap().view = Some(machine);
        mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
    }

    /// Puts `mesh` in limbo: admitted through its one address, before its
    /// group's list came.
    fn in_limbo(mesh: &Arc<Mesh>) {
        use crate::machines::join::{self, ATTEMPTS, Input, Output};
        let addr = "quic://127.0.0.1:7".to_string();
        membership(mesh, vec![addr.clone()]);
        assert!(mesh.with_membership(|m| !m.is_joined()).unwrap());
        let me = wire::Start {
            worker: mesh.me,
            incarnation: mesh.incarnation,
        };
        let config = join::Config {
            me,
            founding: crate::Founding::Wait,
            stored: false,
            record: Vec::new(),
            given: usize::MAX,
            seed: Vec::new(),
            bound: crate::wire::MAX_REPORTS,
            attempts: ATTEMPTS,
            rule: join::model::Rule::Closed,
        };
        let mut join = join::Join::new(config, vec![0]);
        join.step(Input::Start, &mut Vec::new());
        let mut out = Vec::new();
        join.step(Input::Admitted(0), &mut out);
        assert_eq!(out, [Output::Joined(0)]);
        let config = joining::Config {
            driver: mesh.driver.clone(),
            hello: Mesh::hello_from(
                &mesh.service,
                "",
                "quic://127.0.0.1:1",
                1,
                &[],
                &Detail::default(),
            ),
            peer: mesh.key.peer_id(),
            admit: mesh.admit.clone(),
            secret: None,
            credentials: None,
            founding: crate::Founding::Wait,
            stored: None,
            addrs: vec![addr.clone()],
            remembered: 0,
            seed: Vec::new(),
            founder: Default::default(),
            draw: 0,
            starts: mesh.starts.clone(),
        };
        mesh.enter_limbo(limbo::Limbo {
            join,
            config: Arc::new(config),
            admitter: (addr, None),
            fresh: false,
        });
    }

    /// Opens a link to `mesh` from `peer`'s start `incarnation`, to ask to
    /// join.
    fn joining(
        mesh: &Arc<Mesh>,
        peer: PeerId,
        incarnation: u64,
    ) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>) {
        link_asking(mesh, peer, incarnation, Some(wire::Asks::Join))
    }

    fn join(id: u64) -> Bytes {
        wire::encode(&Frame::Join(wire::Join { id, holds: false })).unwrap()
    }

    /// A worker in limbo admits nobody: it says that it is joining, and
    /// that anyone may still admit it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_in_limbo_admits_nobody_and_says_it_is_joining() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        in_limbo(&mesh);
        let (newcomer, tx) = joining(&mesh, PeerKey::generate().unwrap().peer_id(), 1);
        tx.send(join(3)).unwrap();
        let joining = || {
            let sent = newcomer.sent.lock().unwrap();
            sent.iter().find_map(|f| match f {
                Frame::Joining(j) => Some(j.clone()),
                _ => None,
            })
        };
        until("the newcomer hears that it is joining", || {
            joining().is_some()
        })
        .await;
        let joining = joining().unwrap();
        assert_eq!(joining.id, 3);
        let own = joining
            .reports
            .iter()
            .find(|r| r.of.worker == mesh.me)
            .unwrap();
        assert_eq!(own.on, None);
        // A while, in which it could admit it.
        mesh.driver.until(mesh.driver.after(20)).await;
        let sent = newcomer.sent.lock().unwrap().clone();
        assert!(!sent.iter().any(|f| matches!(f, Frame::Admitted(_))));
        mesh.leave().await;
    }

    /// It answers after the same checks as a member: a newcomer that the
    /// program's decision refuses is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_in_limbo_refuses_whom_a_member_would() {
        let key = Arc::new(PeerKey::generate().unwrap());
        let (mesh, _jobs) = alone_admitting(key, Arc::new(|_| crate::Decision::Deny("no".into())));
        in_limbo(&mesh);
        let (refused, tx) = joining(&mesh, PeerKey::generate().unwrap().peer_id(), 1);
        tx.send(join(3)).unwrap();
        until("the link closes", || refused.closed.load(Ordering::Relaxed)).await;
        let sent = refused.sent.lock().unwrap().clone();
        assert!(
            !sent
                .iter()
                .any(|f| matches!(f, Frame::Admitted(_) | Frame::Joining(_)))
        );
        assert!(
            sent.iter()
                .any(|f| matches!(f, Frame::Refused(r) if r.reason == RefusedReason::Denied))
        );
        mesh.leave().await;
    }

    /// A join on the link of a start that a later one passed since its
    /// hello, as gossip may tell, is refused with the later start, not
    /// admitted.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_join_of_a_start_passed_since_its_hello_is_refused() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        membership(&mesh, Vec::new());
        let peer = PeerKey::generate().unwrap().peer_id();
        let (older, tx) = joining(&mesh, peer, 8 << 32);
        until("the older start is a member", || {
            let links = mesh.links.lock().unwrap();
            links
                .values()
                .any(|l| l.worker == worker_id(&peer) && l.is_admitted())
        })
        .await;
        assert_eq!(mesh.hear(worker_id(&peer), 9 << 32), Ok(()));
        tx.send(join(4)).unwrap();
        // The older start reads the refusal and closes the link, as a refused
        // peer does: the link ends then, not before.
        let superseded =
            |f: &Frame| matches!(f, Frame::Refused(r) if r.reason == RefusedReason::Superseded);
        until("it is refused", || {
            older.sent.lock().unwrap().iter().any(superseded)
        })
        .await;
        drop(tx);
        let open = |l: &Arc<Link>| l.worker == worker_id(&peer) && l.incarnation() == Some(8 << 32);
        until("the link ends", || {
            !mesh.links.lock().unwrap().values().any(open)
        })
        .await;
        // It ended as the peer closed it: this side never did, nor later.
        assert!(!older.closed.load(Ordering::Relaxed));
        assert!(older.sent.lock().unwrap().iter().any(|f| matches!(
            f,
            Frame::Refused(r) if r.id == 4
                && r.reason == RefusedReason::Superseded
                && r.incarnation == Some(9 << 32)
        )));
        assert!(
            !older
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|f| matches!(f, Frame::Admitted(_)))
        );
        mesh.leave().await;
    }
}
