//! Which starts of other workers this one knows, and what it does once a
//! worker, itself or another, turns out to be behind (protocol.md, section
//! 2.5).

use super::*;

impl Mesh {
    /// Takes in which start of a member its metadata names.
    pub(super) fn hear_of(self: &Arc<Self>, event: &noxerve_membership::Event) {
        use noxerve_membership::Event as E;
        let (E::Joined(id, _) | E::Updated(id) | E::Recovered(id, _)) = *event else {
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
    pub(crate) fn hear(
        self: &Arc<Self>,
        worker: WorkerId,
        incarnation: Incarnation,
    ) -> Result<(), Incarnation> {
        hear(&self.driver, &self.starts, worker, incarnation)?;
        self.hear_in_limbo(super::limbo::Heard::Started(worker, incarnation));
        self.check_watches(Some(worker));
        Ok(())
    }

    /// Takes in these starts as [`hear`](Self::hear) does, those a start
    /// known passes left out, and stores what the joining worker heard and
    /// could not store. From here on the program hears of each store that
    /// failed, and first of those that failed while it joined.
    pub(crate) fn hear_all(
        self: &Arc<Self>,
        starts: impl IntoIterator<Item = (WorkerId, Incarnation)>,
    ) {
        let mesh = Arc::downgrade(self);
        self.starts.report_to(move |e| {
            if let Some(mesh) = mesh.upgrade() {
                mesh.fault(e);
            }
        });
        for (worker, incarnation) in starts {
            let _ = self.hear(worker, incarnation);
        }
        if self.starts.unstored() {
            store(&self.driver, &self.starts);
        }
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

    /// The starts known of `worker` other than `start`: the newest one
    /// before it, and a newer one.
    #[cfg(test)]
    pub(crate) fn other_starts(
        &self,
        worker: WorkerId,
        start: Incarnation,
    ) -> (Option<Incarnation>, Option<Incarnation>) {
        let before = self.starts.before(worker, start);
        (before, self.starts.passing(worker, start))
    }

    /// The newest start known of the worker at the other end of `link`, if
    /// it passed the one the link leads to.
    pub(super) fn passed_by(&self, link: &Link) -> Option<Incarnation> {
        self.starts.passing(link.worker, link.incarnation()?)
    }

    /// Another worker knows the start `newest` of this worker, later than
    /// this one: what this one answers may count for nothing, so it ends,
    /// and so does its line. The next start goes on without its state
    /// ([`crate::incarnation`]).
    ///
    /// For its maps it is like a crash: from here on it takes no write, and
    /// it hands none of their entries over. A leave under way ends.
    pub(super) fn superseded(self: &Arc<Self>, newest: Incarnation) {
        let marking = {
            // A start that is over has closed its data directory, or does
            // so once the mark is written.
            let _links = self.links.lock().expect("links lock");
            if self.is_over() || self.passed.swap(true, Ordering::SeqCst) {
                return;
            }
            let marking = self.marking.clone().try_lock_owned();
            marking.expect("a start is marked once")
        };
        self.state.freeze(self);
        self.step_leave(machines::leave::Input::Passed);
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
            drop(marking);
            mesh.halt();
            mesh.end().await;
            mesh.events.emit(Event::Superseded {
                incarnation: newest,
            });
        });
    }

    /// Worker `id` is gone, and so is the start membership knew and every
    /// earlier one: no link of one outlives the verdict, pooled or not,
    /// such as one refused as passed. A later start, which may be joining
    /// already, keeps its links.
    pub(super) fn end_links_of(&self, id: WorkerId) {
        let gone: Option<Incarnation> = self
            .with_membership(|m| m.member(id)?.meta.get(wire::META_START)?.parse().ok())
            .flatten();
        let of = |l: &Link| {
            l.worker == id
                && !l
                    .incarnation()
                    .zip(gone)
                    .is_some_and(|(start, gone)| crate::incarnation::succeeds(start, gone))
        };
        self.pool.lock().expect("pool lock").forget(id, of);
        let links = self.links.lock().expect("links lock");
        let of = links.values().filter(|l| of(l)).cloned();
        let of: Vec<Arc<Link>> = of.collect();
        drop(links);
        for link in of {
            link.conn.abort();
        }
    }

    /// Whether a later start of this worker is known.
    pub(crate) fn is_passed(&self) -> bool {
        self.passed.load(Ordering::SeqCst)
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

/// Takes in that `worker` started as `incarnation`, and stores what is
/// known in the background if that is news: the mesh does so, and a
/// joining worker of the members it asks. A store that fails is reported
/// as [`KnownStarts::report_to`] says; the next news tries it again. Fails
/// with the newest start known if that passes this one.
pub(crate) fn hear(
    driver: &Arc<Driver>,
    starts: &Arc<KnownStarts>,
    worker: WorkerId,
    incarnation: Incarnation,
) -> Result<(), Incarnation> {
    if starts.hear(worker, incarnation)? {
        store(driver, starts);
    }
    Ok(())
}

/// Stores the starts known in the background, as [`hear`] asked. A driver
/// that stopped runs nothing: the store is left to the next start.
fn store(driver: &Arc<Driver>, starts: &Arc<KnownStarts>) {
    if driver.stopped() {
        return starts.unclaim();
    }
    // The write runs whether or not the task that waits for it does.
    let stored = driver.block({
        let starts = starts.clone();
        move || starts.store()
    });
    let starts = starts.clone();
    driver.spawn(async move {
        if let Err(e) = stored.await.flatten() {
            starts.failed(format!("cannot store the starts of other workers: {e}"));
        }
    });
}

#[cfg(test)]
// The tests wait on the clock.
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::super::tests::{alone, alone_storing, alone_with, link_from, link_of_client, until};
    use super::*;

    /// The starts that replicas here recorded the recoveries of are stored
    /// as any heard, and so is news after them.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_starts_of_recoveries_are_stored_and_so_is_later_news() {
        let dir = tempfile::tempdir().unwrap();
        let files = || crate::storage::StoragePath::files(dir.path());
        let starts = Arc::new(KnownStarts::open(Some(&files())).unwrap());
        let key = Arc::new(PeerKey::generate().unwrap());
        let (mesh, _jobs) = alone_storing(key, BTreeMap::new(), starts);
        mesh.hear_all([(5, 7 << 32)]);
        assert_eq!(mesh.hear(6, 3 << 32), Ok(()));
        until("both are stored", || {
            KnownStarts::open(Some(&files())).unwrap().workers() == [5, 6]
        })
        .await;
        mesh.leave().await;
    }

    /// A store that a stopped driver leaves undone is asked for again by
    /// the next news.
    #[tokio::test]
    async fn a_store_a_stopped_driver_left_is_asked_for_by_the_next_news() {
        let dir = tempfile::tempdir().unwrap();
        let files = crate::storage::StoragePath::files(dir.path());
        let starts = Arc::new(KnownStarts::open(Some(&files)).unwrap());
        let driver = Driver::os(Arc::new(PeerKey::generate().unwrap()));
        driver.stop();
        assert_eq!(hear(&driver, &starts, 5, 7 << 32), Ok(()));
        assert_eq!(starts.hear(6, 3 << 32), Ok(true));
    }

    /// A store that failed while the worker joined is reported once the
    /// mesh runs, also while another write is under way.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_store_that_failed_while_joining_is_reported_once_the_mesh_runs() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let files = crate::storage::StoragePath::files(data.clone());
        let starts = Arc::new(KnownStarts::open(Some(&files)).unwrap());
        // A file where the directory was: every write fails.
        std::fs::remove_dir(&data).unwrap();
        std::fs::write(&data, b"").unwrap();
        let key = Arc::new(PeerKey::generate().unwrap());
        let joining = Driver::os(key.clone());
        assert_eq!(hear(&joining, &starts, 5, 7 << 32), Ok(()));
        // Once it failed, another write is under way as the mesh starts.
        until("the store failed", || starts.unstored()).await;

        let (mesh, _jobs) = alone_storing(key, BTreeMap::new(), starts);
        let mut events = mesh.events.channel.subscribe();
        mesh.hear_all([]);
        let fault = async {
            loop {
                if let Event::Fault(message) = events.recv().await.unwrap() {
                    break message;
                }
            }
        };
        let fault = tokio::time::timeout(Duration::from_secs(60), fault).await;
        assert!(fault.unwrap().contains("cannot store the starts"));
        mesh.leave().await;
    }

    /// A start older than one this worker knows is refused at its hello,
    /// and told which one is known. One as new as that is a member.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_older_start_of_a_worker_is_refused() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
        let peer = PeerKey::generate().unwrap().peer_id();
        assert_eq!(mesh.hear(worker_id(&peer), 9 << 32), Ok(()));
        let (older, tx) = link_from(&mesh, peer, 8 << 32);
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

    /// A passed start that never reads its refusal keeps the link open, as
    /// nothing on this side ends it, until its worker is gone: the verdict
    /// ends every link of the worker, also this one, which is not pooled.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_start_that_never_reads_is_cut_when_its_worker_is_gone() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        let listen = "quic://127.0.0.1:1".to_string();
        mesh.start(vec![], listen, (vec![], None), None, Default::default());
        let peer = PeerKey::generate().unwrap().peer_id();
        assert_eq!(mesh.hear(worker_id(&peer), 9 << 32), Ok(()));
        let (older, _tx) = link_from(&mesh, peer, 8 << 32);
        let superseded =
            |f: &Frame| matches!(f, Frame::Refused(r) if r.reason == RefusedReason::Superseded);
        until("it is refused", || {
            older.sent.lock().unwrap().iter().any(superseded)
        })
        .await;
        // A cut would come after a whole round in which the link wrote
        // nothing: none comes in three.
        let mut rounds = mesh.leaving.rounds.subscribe();
        for _ in 0..3 {
            rounds.changed().await.unwrap();
        }
        assert!(
            !older.closed.load(Ordering::Relaxed),
            "the refusing side waits"
        );
        // Membership declares the worker dead.
        let tell = |status| {
            use noxerve_membership::{Message, Update};
            let id = worker_id(&peer);
            let (addr, meta) = ("quic://127.0.0.1:9".into(), Default::default());
            let news = Update {
                id,
                incarnation: 3,
                status,
                addr,
                meta,
                accuser: None,
            };
            let gossip = vec![news];
            let message = Message::Gossip {
                heartbeat: 0,
                gossip,
            };
            mesh.step_view(view::Input::Receive {
                from: id,
                link: 0,
                message,
            });
        };
        tell(noxerve_membership::Status::Alive);
        tell(noxerve_membership::Status::Dead);
        until("the link is cut", || older.closed.load(Ordering::Relaxed)).await;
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

    /// A start that lost its state and ends before it caught up no longer
    /// counts as catching up, and says that it did not catch up.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_that_ends_while_it_catches_up_no_longer_catches_up() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
        // Lost its state: whatever its catch-up waits for, the start ending
        // ends it.
        mesh.state.lost_state();
        mesh.state.started_empty().unwrap();
        assert!(!mesh.state.catch_up_ended());

        let refused = Refused {
            id: 0,
            reason: RefusedReason::Superseded,
            message: String::new(),
            incarnation: Some(5 << 32),
        };
        let (_member, tx) = link_from(&mesh, PeerKey::generate().unwrap().peer_id(), 3);
        tx.send(wire::encode(&Frame::Refused(refused)).unwrap())
            .unwrap();
        until("the start ends", || mesh.driver.stopped()).await;
        assert!(mesh.state.catch_up_ended());
        assert!(!mesh.state.caught_up().await);
    }

    /// Two starts of one worker while a worker leaves: what the older one
    /// says it holds counts for nothing, and one that knows it was passed
    /// does not say that its worker leaves, which its later start may not.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_that_was_passed_neither_takes_maps_nor_says_it_leaves() {
        use crate::wire::{StateFrame, StateMessage};
        use noxerve_pkg::StateKind;
        let state = |message| {
            let name = "notes".to_string();
            wire::encode(&Frame::State(StateFrame { name, message })).unwrap()
        };
        let key = Arc::new(PeerKey::generate().unwrap());
        let notes = BTreeMap::from([("notes".to_string(), StateKind::Map)]);
        let (mesh, _jobs) = alone_with(key, notes);
        mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
        let peer = PeerKey::generate().unwrap().peer_id();
        let (older, tx) = link_from(&mesh, peer, 8 << 32);
        let leaving = |id| {
            let sent = older.sent.lock().unwrap();
            sent.iter().any(|f| {
                matches!(f, Frame::State(s) if matches!(s.message, StateMessage::MapLeaving { id: i } if i == id))
            })
        };
        mesh.leaving.begin();
        tx.send(state(StateMessage::MapHandOver { id: 1 })).unwrap();
        until("it is told so", || leaving(1)).await;
        mesh.passed.store(true, Ordering::SeqCst);
        tx.send(state(StateMessage::MapHandOver { id: 2 })).unwrap();

        assert_eq!(mesh.hear(worker_id(&peer), 9 << 32), Ok(()));
        let digest = Vec::new();
        tx.send(state(StateMessage::MapHeld { id: 3, digest }))
            .unwrap();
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
        assert!(!leaving(2));
        let refused = |f: &Frame| matches!(f, Frame::Refused(r) if r.incarnation == Some(9 << 32));
        assert!(older.sent.lock().unwrap().iter().any(refused));
        mesh.leave().await;
    }
}
