//! The answer to a newcomer's `join` (protocol.md, section 9.7).

use super::*;

impl Mesh {
    /// Whether the newcomer on `link` may join, and if so what it needs.
    pub(super) async fn answer_join(
        &self,
        link: &Arc<Link>,
        id: u64,
    ) -> Result<Admitted, (RefusedReason, String)> {
        if !link.is_member() {
            return Err((
                RefusedReason::Denied,
                format!(
                    "this group runs {} with package {}",
                    self.service, self.digest
                ),
            ));
        }
        // Between a worker's own admission and its group's list of workers,
        // it says that it is joining, and that a member may admit it, so
        // that the newcomer waits on this link. It is the last report of
        // this start. A later start of a member that its admission named is
        // admitted at once, as a member would: this worker may wait for
        // that member to give it the list, and that start for this worker.
        let mut told = false;
        loop {
            let woken = self.in_group.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            let joined = self.with_membership(|m| (m.is_joined(), m.has_left()));
            match joined {
                Some((true, false)) => break,
                Some((_, true)) => {
                    return Err((
                        RefusedReason::NotAnnounced,
                        "this worker has left its group".into(),
                    ));
                }
                Some((false, false)) if self.named(link.worker) => break,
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
                    return Err((
                        RefusedReason::NotAnnounced,
                        "this worker is not in a group yet".into(),
                    ));
                }
            }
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
        fits.map_err(|why| (RefusedReason::Denied, why))?;
        let view = self.view();
        Ok(Admitted {
            id: 0,
            worker: link.worker,
            epoch: view.epoch(),
            members: self.members_named(&view),
            seed: self.seed.clone(),
            earlier: self.known_before(link),
        })
    }

    /// Whether this worker's own admission named `worker` among the
    /// members, as one other than itself.
    fn named(&self, worker: WorkerId) -> bool {
        let core = self.core.lock().expect("core lock");
        let listed = core.view.as_ref().and_then(|v| v.listed());
        worker != self.me && listed.is_some_and(|l| l.contains(&worker))
    }

    /// The members of `view`, and before this worker has its group's list,
    /// also those that its own admission named.
    fn members_named(&self, view: &View) -> Vec<WorkerId> {
        let core = self.core.lock().expect("core lock");
        let listed = core.view.as_ref().filter(|v| !v.membership().is_joined());
        let listed = listed.and_then(|v| v.listed()).unwrap_or_default();
        let mut members: BTreeSet<WorkerId> = view.members().iter().copied().collect();
        members.extend(listed);
        members.into_iter().collect()
    }
}
