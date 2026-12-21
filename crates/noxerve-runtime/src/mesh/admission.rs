//! The answer to a newcomer's `join` (protocol.md, section 9.7).

use super::*;

impl Mesh {
    /// Answers the `join` with this id that came on `link`.
    pub(super) fn answer(self: &Arc<Self>, link: &Arc<Link>, id: u64) {
        let (mesh, link) = (self.clone(), link.clone());
        self.driver.spawn(async move {
            match mesh.answer_join(&link, id).await {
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
    async fn answer_join(&self, link: &Arc<Link>, id: u64) -> Result<Admitted, Refused> {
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
        // A worker whose mesh runs admits whoever passed its hello as a
        // member does, also before it has its group's list: that may wait
        // for the member that admitted it, and that member, started again,
        // for this worker, directly or through others. Before the mesh
        // runs, it says that it is joining, and that a member may admit it.
        let mut told = false;
        let joined = loop {
            let woken = self.in_group.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            match self.with_membership(|m| (m.is_joined(), m.has_left())) {
                Some((joined, false)) => break joined,
                Some((_, true)) => {
                    let why = "this worker has left its group".into();
                    return Err(refused(RefusedReason::NotAnnounced, why));
                }
                _ if !told => {
                    told = true;
                    let _ = link.post(&Frame::Joining(wire::Joining {
                        id,
                        reports: vec![wire::Report {
                            of: wire::Start {
                                worker: self.me,
                                incarnation: self.incarnation,
                            },
                            number: u64::MAX,
                            founds: false,
                            on: None,
                        }],
                    }));
                }
                _ => {}
            }
            tokio::select! {
                biased;
                () = woken => {}
                () = link.gone() => {
                    let why = "this worker is not in a group yet".into();
                    return Err(refused(RefusedReason::NotAnnounced, why));
                }
            }
        };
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
        // Before it has the list, this worker may not know that the
        // newcomer was in the group: it says that it may have been, so that
        // one without its state recovers before it answers.
        let earlier = self.known_before(link);
        Ok(Admitted {
            id: 0,
            worker: link.worker,
            epoch: view.epoch(),
            members: self.members_named(&view, joined),
            seed: self.seed.clone(),
            earlier: if joined { earlier } else { earlier.or(Some(0)) },
        })
    }

    /// The members of `view`, and if this worker does not have its group's
    /// list yet, also those that its own admission named.
    fn members_named(&self, view: &View, joined: bool) -> Vec<WorkerId> {
        let core = self.core.lock().expect("core lock");
        let listed = core.view.as_ref().filter(|_| !joined);
        let listed = listed.and_then(|v| v.listed()).unwrap_or_default();
        let mut members: BTreeSet<WorkerId> = view.members().iter().copied().collect();
        members.extend(listed);
        members.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{alone, alone_admitting, link_from, until};
    use super::*;

    /// Puts `mesh` past its admission, before its group's list came: its
    /// admission named `listed`.
    fn not_in_the_group_yet(mesh: &Arc<Mesh>, listed: Vec<WorkerId>) {
        let membership = Membership::new(
            mesh.me,
            "quic://127.0.0.1:1".to_string(),
            mesh.meta(),
            MembershipConfig::default(),
            NodeDraws::new(mesh.draw_key.clone(), mesh.me, mesh.incarnation),
        );
        let mut machine = ViewMachine::new(membership, Some(listed));
        machine.step(
            view::Input::Join(vec!["quic://127.0.0.1:7".into()]),
            &mut Vec::new(),
        );
        assert!(!machine.membership().is_joined());
        mesh.core.lock().unwrap().view = Some(machine);
        mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
    }

    fn join(id: u64) -> Bytes {
        wire::encode(&Frame::Join(wire::Join { id })).unwrap()
    }

    /// A worker not in the group yet admits a newcomer it never heard of,
    /// as a member would, names the members its own admission named, and
    /// says that the newcomer may have been in the group.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_not_in_the_group_yet_admits_whoever_asks() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        not_in_the_group_yet(&mesh, vec![7]);
        let (newcomer, tx) = link_from(&mesh, PeerKey::generate().unwrap().peer_id(), 1);
        tx.send(join(3)).unwrap();
        let admitted = || {
            let sent = newcomer.sent.lock().unwrap();
            sent.iter().find_map(|f| match f {
                Frame::Admitted(a) => Some(a.clone()),
                _ => None,
            })
        };
        until("the newcomer is admitted", || admitted().is_some()).await;
        let admitted = admitted().unwrap();
        assert_eq!((admitted.id, admitted.earlier), (3, Some(0)));
        assert!(admitted.members.contains(&7), "{admitted:?}");
        mesh.leave().await;
    }

    /// It runs the same admission as a member first: a newcomer that the
    /// program's decision refuses, or of another service, is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_not_in_the_group_yet_refuses_whom_a_member_would() {
        let key = Arc::new(PeerKey::generate().unwrap());
        let (mesh, _jobs) = alone_admitting(key, Arc::new(|_| crate::Decision::Deny("no".into())));
        not_in_the_group_yet(&mesh, vec![7]);
        let (refused, tx) = link_from(&mesh, PeerKey::generate().unwrap().peer_id(), 1);
        tx.send(join(3)).unwrap();
        until("the link closes", || refused.closed.load(Ordering::Relaxed)).await;
        let sent = refused.sent.lock().unwrap().clone();
        assert!(!sent.iter().any(|f| matches!(f, Frame::Admitted(_))));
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
        not_in_the_group_yet(&mesh, Vec::new());
        let peer = PeerKey::generate().unwrap().peer_id();
        let (older, tx) = link_from(&mesh, peer, 8 << 32);
        until("the older start is a member", || {
            let links = mesh.links.lock().unwrap();
            links
                .values()
                .any(|l| l.worker == worker_id(&peer) && l.is_admitted())
        })
        .await;
        assert_eq!(mesh.hear(worker_id(&peer), 9 << 32), Ok(()));
        tx.send(join(4)).unwrap();
        until("the link closes", || older.closed.load(Ordering::Relaxed)).await;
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
