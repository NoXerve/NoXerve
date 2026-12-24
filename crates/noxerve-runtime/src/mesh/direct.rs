//! The direct links that holds want to their voters: the `links` machine
//! decides when to dial, and the mesh dials in a task of its own, which
//! nobody waits for (protocol section 9.8).

use std::collections::BTreeSet;
use std::sync::Arc;

use noxerve_placement::WorkerId;

use super::Mesh;
use crate::machines::links;

impl Mesh {
    /// The hold `name` wants direct links to `members` now, and to no
    /// other.
    pub(crate) fn want_direct(self: &Arc<Self>, name: &str, members: BTreeSet<WorkerId>) {
        let out = self.step_links(links::Input::Want(name.into(), members));
        self.dial_wanted(out);
    }

    /// Carries out the dials among `out`.
    pub(super) fn dial_wanted(self: &Arc<Self>, out: Vec<links::Output>) {
        for o in out {
            if let links::Output::Link(id, number) = o {
                self.dial_direct(id, number);
            }
        }
    }

    /// Dials worker `id` for a direct link that a hold wants, as the dial
    /// `number`, and tells the `links` machine how that ended. A link that
    /// opens takes the place of a relayed one in the pool.
    fn dial_direct(self: &Arc<Self>, id: WorkerId, number: u64) {
        let mesh = self.clone();
        self.driver.spawn(async move {
            let opened = match mesh.reach_member(id).await {
                Ok(_) => true,
                Err(u) => {
                    if u.unreachable {
                        mesh.step_links(links::Input::DirectFailed(id, true));
                    }
                    false
                }
            };
            #[cfg(test)]
            if opened {
                (mesh.voter_links).fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            mesh.step_links(links::Input::Dialled(id, number, opened));
        });
    }
}
