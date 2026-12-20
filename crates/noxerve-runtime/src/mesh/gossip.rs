//! Sending the messages of membership.

use super::*;

impl Mesh {
    /// Sends a membership message: to member `to` over its link, to the
    /// address `addr`, or back on link `via`.
    pub(super) fn send_membership(
        self: &Arc<Self>,
        to: Option<WorkerId>,
        addr: Option<String>,
        via: Option<u64>,
        message: noxerve_membership::Message,
    ) {
        let frame = Frame::Membership(message);
        let via = via.and_then(|id| self.links.lock().expect("links lock").get(&id).cloned());
        match (addr, to, via) {
            (None, _, Some(link)) => {
                let _ = link.post(&frame);
            }
            (None, Some(id), None) => {
                let mesh = self.clone();
                let written = self.leaving.farewell();
                self.driver.spawn(async move {
                    if let Ok(link) = mesh.member_link(id).await {
                        let _ = link.post_then(&frame, written);
                    }
                });
            }
            (None, None, None) => {}
            (Some(addr), to, _) => {
                let pooled = to.and_then(|id| {
                    self.pool
                        .lock()
                        .expect("pool lock")
                        .get(&id)
                        .filter(|l| !l.is_closed())
                        .cloned()
                });
                if let Some(link) = pooled {
                    let _ = link.post(&frame);
                    return;
                }
                let mesh = self.clone();
                let written = self.leaving.farewell();
                self.driver.spawn(async move {
                    match mesh.dial(&addr).await {
                        // A join request to a worker of another group, as
                        // its hello says, would not be answered.
                        Ok(link) if to.is_none() && !link.is_member() => {
                            mesh.step_view(view::Input::Unreachable(addr));
                        }
                        Ok(link) if to.is_none_or(|id| id == link.worker) => {
                            let _ = link.post_then(&frame, written);
                        }
                        Ok(_) => {}
                        // A join request that could not go out: the join
                        // tries the next address at once.
                        Err(_) if to.is_none() => mesh.step_view(view::Input::Unreachable(addr)),
                        Err(_) => {}
                    }
                });
            }
        }
    }
}
