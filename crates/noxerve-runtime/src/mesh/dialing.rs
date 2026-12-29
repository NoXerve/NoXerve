//! A worker's dials: one at a time to each address, shared by every
//! caller that waits for its outcome, and stopped once none does.

use tokio::sync::watch;

use super::*;
use crate::driver::Running;

/// What a dial gave, once it ended.
type Outcome = Option<Result<Arc<Link>, Unreached>>;

/// A dial to one address under way. Each caller that waits for its
/// outcome holds it. The last one to stop waiting stops the dial, and the
/// address is free for a new dial at that moment.
pub(super) struct Dialing {
    _dial: Running<()>,
    outcome: watch::Receiver<Outcome>,
}

impl Mesh {
    /// As [`dial`](Self::dial), and says whether a failure means that the
    /// address cannot be reached. A dial to an address that is under way
    /// is shared: a caller that comes meanwhile waits for its outcome, and
    /// dials nothing. A dial lives while someone waits for its outcome. A
    /// caller for `member` stops waiting once membership declares the
    /// member dead or gone, as on its goodbye, since nobody may answer at
    /// its address any more. So the dial ends on that verdict when every
    /// caller that shares it dials for that member, and runs on for a
    /// caller with no member, or for another member, that still waits.
    pub(crate) async fn reach(
        self: &Arc<Self>,
        addr: &str,
        member: Option<WorkerId>,
    ) -> Result<Arc<Link>, Unreached> {
        let dialing = self.dialing(addr);
        let mut outcome = dialing.outcome.clone();
        let ended = async move {
            let ended = outcome.wait_for(Option::is_some).await;
            ended.map(|o| o.clone())
        };
        match self.unless_gone(addr, member, ended).await? {
            Ok(outcome) => outcome.expect("a dial that ended gave its outcome"),
            // The dial stopped before it ended, as the worker stopped.
            Err(_) => Err(Unreached::not_now(Failure::new(
                FailureKind::Unavailable,
                format!("the dial to {addr} stopped"),
            ))),
        }
    }

    /// The dial under way to `addr`, or a new one.
    fn dialing(self: &Arc<Self>, addr: &str) -> Arc<Dialing> {
        let mut dials = self.dials.lock().expect("dials lock");
        if let Some(dialing) = dials.get(addr).and_then(Weak::upgrade) {
            return dialing;
        }
        let dialing = Arc::new_cyclic(|me: &Weak<Dialing>| {
            let (tell, outcome) = watch::channel(None);
            let (mesh, at, me) = (self.clone(), addr.to_string(), me.clone());
            let dial = self.driver.run(async move {
                let reached = mesh.dial_now(&at).await;
                // A caller that comes from now on dials anew.
                let mut dials = mesh.dials.lock().expect("dials lock");
                if dials.get(&at).is_some_and(|d| d.ptr_eq(&me)) {
                    dials.remove(&at);
                }
                drop(dials);
                tell.send_replace(Some(reached));
            });
            Dialing {
                _dial: dial,
                outcome,
            }
        });
        dials.insert(addr.to_string(), Arc::downgrade(&dialing));
        dialing
    }

    /// How many dials to `addr` are under way (tests only).
    #[cfg(test)]
    pub(crate) fn dials_at(&self, addr: &str) -> usize {
        let reaching = self.reaching.lock().expect("reaching lock");
        reaching.get(addr).copied().unwrap_or(0)
    }

    /// The dial to `addr` that [`Dialing`] runs. It reports to the links
    /// machine once it ends by itself, and a dial stopped before then
    /// tells it nothing.
    async fn dial_now(self: &Arc<Self>, addr: &str) -> Result<Arc<Link>, Unreached> {
        let unavailable = |why: String| Failure::new(FailureKind::Unavailable, why);
        let not_now = Unreached::not_now;
        let unreachable = |failure| Unreached {
            failure,
            unreachable: true,
        };
        self.may_dial().map_err(not_now)?;
        if let Some(link) = self.pooled_at(addr) {
            return Ok(link);
        }
        #[cfg(test)]
        let _counted = Reaching::new(&self.reaching, addr);
        if let [links::Output::Refuse(_)] = self.step_links(links::Input::Dial(addr.into()))[..] {
            return Err(not_now(unavailable(format!(
                "{addr} did not answer just now"
            ))));
        }
        let parsed: LinkAddr = addr
            .parse()
            .map_err(|e| unreachable(unavailable(format!("{addr}: {e}"))))?;
        let conn = match self.driver.dial(&parsed).await {
            Ok(conn) if self.hangs_direct(&conn.peer_id()) => {
                // Hangs until the worker leaves, or every caller that waits
                // for it gives up.
                conn.abort();
                while self.ticks(1_000).await {}
                return Err(not_now(unavailable(format!("{addr}: no answer"))));
            }
            Ok(conn) if self.refuses_direct(&conn.peer_id()) => {
                conn.abort();
                self.step_links(links::Input::Failed(addr.into()));
                return Err(unreachable(unavailable(format!("{addr}: no direct link"))));
            }
            Ok(conn) => conn,
            Err(DialError::Link(e)) => {
                self.step_links(links::Input::Failed(addr.into()));
                return Err(unreachable(unavailable(format!("{addr}: {e}"))));
            }
            Err(DialError::Timeout) => {
                self.step_links(links::Input::Failed(addr.into()));
                return Err(unreachable(Failure::new(
                    FailureKind::Timeout,
                    format!("{addr} did not answer"),
                )));
            }
        };
        let link = self.adopt(conn);
        link.dialed.set(addr.to_string()).ok();
        // The peer answered: it can be reached, whatever it says.
        if let Err(f) = self.greeted(&link).await {
            self.step_links(links::Input::Failed(addr.into()));
            return Err(not_now(Failure::new(
                f.kind,
                format!("{addr}: {}", f.message),
            )));
        }
        self.step_links(links::Input::Opened(addr.into()));
        self.pool_dialed(&link);
        Ok(link)
    }
}
