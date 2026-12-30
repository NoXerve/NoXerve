//! A worker's dials: one at a time to each address, shared by every
//! caller that waits for its outcome, and stopped once none does.

use std::future::Future;
use std::pin::Pin;

use tokio::sync::watch;

use super::*;
use crate::driver::Running;

/// The address of a dial, and the other service it is toward, if any.
pub(super) type DialKey = (String, Option<String>);

/// What a dial gave, once it ended.
type Outcome = Option<Result<Arc<Link>, Unreached>>;

/// A dial, with what it does once it ended: it frees its address and tells
/// whoever waits.
type Dial = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A dial to one address under way. Each caller that waits for its
/// outcome holds it, and the last one to stop waiting stops the dial.
pub(super) struct Dialing {
    /// The dial, once the caller that began it stopped waiting while others
    /// still wait: it runs on in a task of its own, which stops with this.
    handed: Mutex<Option<Running<()>>>,
    outcome: watch::Receiver<Outcome>,
}

/// The wait of one caller for a dial's outcome. The caller that began the
/// dial carries it, and drives it as it waits. If it stops waiting first,
/// the dial runs on for those that still wait, or stops if none does, and
/// the address is free for a new dial at that moment.
struct Waiting {
    mesh: Arc<Mesh>,
    key: DialKey,
    dialing: Arc<Dialing>,
    dial: Option<Dial>,
}

impl Waiting {
    /// Waits for the dial's outcome, driving the dial if it carries it.
    async fn outcome(&mut self) -> Result<Outcome, watch::error::RecvError> {
        if let Some(dial) = &mut self.dial {
            dial.await;
            self.dial = None;
        }
        let mut outcome = self.dialing.outcome.clone();
        let ended = outcome.wait_for(Option::is_some).await;
        ended.map(|o| o.clone())
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let Some(dial) = self.dial.take() else {
            return;
        };
        // Under the lock under which a caller joins a dial, so that none
        // joins one that stops.
        let mut dials = self.mesh.dials.lock().expect("dials lock");
        let others = Arc::strong_count(&self.dialing) > 1;
        let ours = |d: &Weak<Dialing>| std::ptr::eq(d.as_ptr(), Arc::as_ptr(&self.dialing));
        if !others && dials.get(&self.key).is_some_and(ours) {
            dials.remove(&self.key);
        }
        drop(dials);
        if others {
            let task = self.mesh.driver.run(dial);
            *self.dialing.handed.lock().expect("handed lock") = Some(task);
        }
    }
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
        self.reach_toward(addr, member, None).await
    }

    /// [`reach`](Self::reach), toward the other service `toward`, if the
    /// worker at `addr` runs one. Only dials toward the same service share
    /// one.
    pub(super) async fn reach_toward(
        self: &Arc<Self>,
        addr: &str,
        member: Option<WorkerId>,
        toward: Option<&str>,
    ) -> Result<Arc<Link>, Unreached> {
        let mut waiting = self.waiting(addr, toward);
        let waited = self.unless_gone(addr, member, waiting.outcome()).await;
        drop(waiting);
        match waited? {
            Ok(outcome) => outcome.expect("a dial that ended gave its outcome"),
            // The dial stopped before it ended, as the worker stopped.
            Err(_) => Err(Unreached::not_now(Failure::new(
                FailureKind::Unavailable,
                format!("the dial to {addr} stopped"),
            ))),
        }
    }

    /// A wait for the dial under way to `addr` toward `toward`, or for a
    /// new one.
    fn waiting(self: &Arc<Self>, addr: &str, toward: Option<&str>) -> Waiting {
        let key = (addr.to_string(), toward.map(str::to_string));
        let mut dials = self.dials.lock().expect("dials lock");
        let waiting = |dialing: Arc<Dialing>, dial: Option<Dial>| Waiting {
            mesh: self.clone(),
            key: key.clone(),
            dialing,
            dial,
        };
        if let Some(dialing) = dials.get(&key).and_then(Weak::upgrade) {
            return waiting(dialing, None);
        }
        let (tell, outcome) = watch::channel(None);
        let dialing = Arc::new(Dialing {
            handed: Mutex::new(None),
            outcome,
        });
        let me = Arc::downgrade(&dialing);
        dials.insert(key.clone(), me.clone());
        let (mesh, at) = (self.clone(), key.clone());
        let dial: Dial = Box::pin(async move {
            let reached = mesh.dial_now(&at.0, at.1.as_deref()).await;
            // A caller that comes from now on dials anew.
            let mut dials = mesh.dials.lock().expect("dials lock");
            if dials.get(&at).is_some_and(|d| d.ptr_eq(&me)) {
                dials.remove(&at);
            }
            drop(dials);
            tell.send_replace(Some(reached));
        });
        waiting(dialing, Some(dial))
    }

    /// How many dials to `addr` are under way (tests only).
    #[cfg(test)]
    pub(crate) fn dials_at(&self, addr: &str) -> usize {
        let reaching = self.reaching.lock().expect("reaching lock");
        reaching.get(addr).copied().unwrap_or(0)
    }

    /// The dial to `addr`, toward `toward`, that [`Dialing`] runs. It
    /// reports to the links machine once it ends by itself, and a dial
    /// stopped before then tells it nothing.
    async fn dial_now(
        self: &Arc<Self>,
        addr: &str,
        toward: Option<&str>,
    ) -> Result<Arc<Link>, Unreached> {
        let unavailable = |why: String| Failure::new(FailureKind::Unavailable, why);
        let not_now = Unreached::not_now;
        let unreachable = |failure| Unreached {
            failure,
            unreachable: true,
        };
        self.may_dial().map_err(not_now)?;
        if let Some(link) = self.pooled_at(addr, toward) {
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
        let link = self.adopt_toward(conn, true, None, toward.map(str::to_string));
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
