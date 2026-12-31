//! A worker's dials: one at a time to each address, shared by every
//! caller that waits for its outcome, and stopped once none does
//! ([`super::shared`]).

use super::*;

/// The address of a dial, and the other service it is toward, if any.
pub(super) type DialKey = (String, Option<String>);

/// What a dial gave.
pub(super) type Outcome = Result<Arc<Link>, Unreached>;

/// The dials under way.
fn dials(mesh: &Mesh) -> &shared::Under<DialKey, Outcome> {
    &mesh.dials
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
        let key = (addr.to_string(), toward.map(str::to_string));
        let (mesh, at) = (self.clone(), key.clone());
        let mut waiting = self.waiting(dials, key, move || async move {
            mesh.dial_now(&at.0, at.1.as_deref()).await
        });
        let waited = self.unless_gone(addr, member, waiting.outcome()).await;
        drop(waiting);
        match waited? {
            Some(outcome) => outcome,
            // The dial stopped before it ended, as the worker stopped.
            None => Err(Unreached::not_now(Failure::new(
                FailureKind::Unavailable,
                format!("the dial to {addr} stopped"),
            ))),
        }
    }

    /// How many dials to `addr` are under way (tests only).
    #[cfg(test)]
    pub(crate) fn dials_at(&self, addr: &str) -> usize {
        let reaching = self.reaching.lock().expect("reaching lock");
        reaching.get(addr).copied().unwrap_or(0)
    }

    /// The dial to `addr`, toward `toward`, that callers share. It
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
