//! The frames a hold sends to other workers.

use super::*;
use crate::mesh::post::Failed;

impl HoldRt {
    pub(super) fn send(&self, mesh: &Arc<Mesh>, to: WorkerId, message: HoldMessage) {
        self.send_or(mesh, to, message, None);
    }

    /// Asks voter `to`. The candidate hears of it if no way to the voter
    /// takes the request.
    pub(super) fn ask(
        &self,
        mesh: &Arc<Mesh>,
        to: WorkerId,
        voters: Vec<WorkerId>,
        request: HoldRequest,
    ) {
        let (rt, m, round) = (self.this.clone(), mesh.clone(), request.round());
        let failed = move || {
            if let Some(rt) = rt.upgrade() {
                rt.unreachable(&m, to, round);
            }
        };
        let message = HoldMessage::Request {
            voters,
            request: request_to_wire(request),
        };
        self.send_or(mesh, to, message, Some(Box::new(failed)));
    }

    /// Sends `message`, a `back` with `claims`, to `to`. The candidate
    /// hears of it if no way takes it: the claim counts as not made.
    pub(super) fn claim(&self, mesh: &Arc<Mesh>, to: WorkerId, message: HoldMessage) {
        let (rt, m) = (self.this.clone(), mesh.clone());
        let failed = move || {
            if let Some(rt) = rt.upgrade() {
                let mut st = rt.lock();
                if st.stopped {
                    return;
                }
                if let Some(c) = st.candidate_mut() {
                    let out = c.back_lost(to);
                    rt.run(&m, &mut st, out);
                }
            }
        };
        self.send_or(mesh, to, message, Some(Box::new(failed)));
    }

    /// Sends `message`, and calls `failed`, if given, when no way to `to`
    /// takes it.
    pub(super) fn send_or(
        &self,
        mesh: &Arc<Mesh>,
        to: WorkerId,
        message: HoldMessage,
        failed: Option<Failed>,
    ) {
        let frame = HoldFrame {
            name: self.name.clone(),
            key: None,
            message,
        };
        mesh.send_hold(to, frame, failed);
    }

    /// No way to voter `to` took the request of `round`.
    fn unreachable(&self, mesh: &Arc<Mesh>, to: WorkerId, round: RoundId) {
        let mut st = self.lock();
        if st.stopped {
            return;
        }
        if let Some(c) = st.candidate_mut() {
            let out = c.unreachable(to, round);
            self.run(mesh, &mut st, out);
        }
    }
}
