//! Which starts of other workers this one knows, and what it does once a
//! worker, itself or another, turns out to be behind (protocol.md, section
//! 2.5).

use super::*;

impl Mesh {
    /// Takes in which start of a member its metadata names.
    pub(super) fn hear_of(self: &Arc<Self>, event: &noxerve_membership::Event) {
        use noxerve_membership::Event as E;
        let (E::Joined(id) | E::Updated(id) | E::Recovered(id)) = *event else {
            return;
        };
        let start = self
            .with_membership(|m| m.member(id)?.meta.get(wire::META_START)?.parse().ok())
            .flatten();
        if let Some(incarnation) = start
            && id != self.me
        {
            // A worker that is behind learns it from a link's refusal.
            let _ = self.hear(id, incarnation);
        }
    }

    /// Takes in that `worker` started as `incarnation`; fails with the
    /// newest start known if that is a later one.
    pub(super) fn hear(
        self: &Arc<Self>,
        worker: WorkerId,
        incarnation: Incarnation,
    ) -> Result<(), Incarnation> {
        if self.starts.hear(worker, incarnation)? && !self.driver.stopped() {
            let (mesh, starts) = (self.clone(), self.starts.clone());
            self.driver.spawn(async move {
                let stored = mesh.driver.block(move || starts.store()).await;
                if let Err(e) = stored.flatten() {
                    mesh.fault(format!("cannot store the starts of other workers: {e}"));
                }
            });
        }
        Ok(())
    }

    /// The newest start known of the newcomer at the other end of `link`
    /// before this one; 0 if only its worker id is known, which another
    /// worker named in a set or a view.
    pub(super) fn known_before(&self, link: &Link) -> Option<Incarnation> {
        let start = link.incarnation().unwrap_or_default();
        let before = self.starts.before(link.worker, start);
        before.or_else(|| {
            let seen = self.pins(|p| p.has_seen(link.worker));
            seen.then_some(0)
        })
    }

    /// Another worker knows the start `newest` of this worker, later than
    /// this one: what this one answers may count for nothing, so it ends,
    /// and so does its line. The next start goes on without its state
    /// ([`crate::incarnation`]).
    pub(super) fn superseded(self: &Arc<Self>, newest: Incarnation) {
        if self.passed.swap(true, Ordering::Relaxed) {
            return;
        }
        let (mesh, starts) = (self.clone(), self.starts.clone());
        self.driver.spawn(async move {
            // Before the program hears of it, which may start it again.
            let stored = mesh.driver.block(move || starts.passed(newest)).await;
            if let Err(e) = stored.flatten() {
                mesh.fault(format!(
                    "cannot store that the start {newest} of this worker passed this one: {e}. \
                     Start it with an empty data directory"
                ));
            }
            mesh.halt();
            mesh.end().await;
            mesh.events.emit(Event::Superseded {
                incarnation: newest,
            });
        });
    }

    /// Refuses the hello of a start older than `newest`, which this worker
    /// knows.
    pub(super) fn refuse_older(&self, link: &Arc<Link>, newest: Incarnation) {
        let refused = Refused {
            id: 0,
            reason: RefusedReason::Superseded,
            message: format!("start {newest} of this worker is known"),
            incarnation: Some(newest),
        };
        self.refuse_with(link, refused);
    }
}

#[cfg(test)]
// The tests wait on the clock.
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::super::tests::{alone, link_from, link_of_client, until};
    use super::*;

    /// A start older than one this worker knows is refused at its hello,
    /// and told which one is known. One as new as that is a member.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_older_start_of_a_worker_is_refused() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
        let peer = PeerKey::generate().unwrap().peer_id();
        assert_eq!(mesh.hear(worker_id(&peer), 9 << 32), Ok(()));
        let (older, _tx) = link_from(&mesh, peer, 8 << 32);
        until("the link closes", || older.closed.load(Ordering::Relaxed)).await;
        assert!(older.sent.lock().unwrap().iter().any(|f| matches!(
            f,
            Frame::Refused(r) if r.reason == RefusedReason::Superseded && r.incarnation == Some(9 << 32)
        )));
        assert!(!mesh.pool.lock().unwrap().contains_key(&worker_id(&peer)));
        let (_newest, _tx) = link_from(&mesh, peer, 9 << 32);
        until("the newest start is a member", || {
            mesh.pool.lock().unwrap().contains_key(&worker_id(&peer))
        })
        .await;
        mesh.leave().await;
    }

    /// A worker of the group that knows a later start of this worker ends
    /// this one. Nobody else does, and no earlier start.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_ends_once_a_member_knows_a_later_one() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
        let refusal = |incarnation| {
            let refused = Refused {
                id: 0,
                reason: RefusedReason::Superseded,
                message: String::new(),
                incarnation: Some(incarnation),
            };
            wire::encode(&Frame::Refused(refused)).unwrap()
        };
        let peer = || PeerKey::generate().unwrap().peer_id();
        // A client is not of the group.
        let (stranger, tx) = link_of_client(&mesh);
        tx.send(refusal(5 << 32)).unwrap();
        until("the link closes", || {
            stranger.closed.load(Ordering::Relaxed)
        })
        .await;
        let (early, tx) = link_from(&mesh, peer(), 3);
        tx.send(refusal(1)).unwrap();
        until("the link closes", || early.closed.load(Ordering::Relaxed)).await;
        assert!(!mesh.driver.stopped());

        let mut events = mesh.events.channel.subscribe();
        let (_member, tx) = link_from(&mesh, peer(), 3);
        tx.send(refusal(5 << 32)).unwrap();
        let ended = async {
            loop {
                if let Event::Superseded { incarnation } = events.recv().await.unwrap() {
                    break incarnation;
                }
            }
        };
        let ended = tokio::time::timeout(Duration::from_secs(60), ended).await;
        assert_eq!(ended.unwrap(), 5 << 32);
        assert!(mesh.driver.stopped());
    }
}
