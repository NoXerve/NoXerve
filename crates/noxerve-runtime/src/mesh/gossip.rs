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
                let farewell = self.leaving.farewell();
                self.driver.spawn(async move {
                    let _farewell = farewell;
                    if let Ok(link) = mesh.member_link(id).await {
                        let _ = link.post(&frame);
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
                let farewell = self.leaving.farewell();
                self.driver.spawn(async move {
                    let _farewell = farewell;
                    match mesh.dial(&addr).await {
                        Ok(link) if to.is_none_or(|id| id == link.worker) => {
                            let _ = link.post(&frame);
                        }
                        Ok(_) => {}
                        // A join request that could not go out: the join
                        // tries the next address at once.
                        Err(_) if to.is_none() => {
                            mesh.hear_in_limbo(limbo::Heard::Unreachable(addr.clone()));
                            mesh.step_view(view::Input::Unreachable(addr));
                        }
                        Err(_) => {}
                    }
                });
            }
        }
    }
}
