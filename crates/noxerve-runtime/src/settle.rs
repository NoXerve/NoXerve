//! The signal that a worker's first view is complete.
//!
//! Right after a worker joins, its view fills in as gossip arrives. A
//! program that decides from the view (where to place work, whether it is
//! alone) waits for this signal first. The view is **complete** once all of
//! these hold, checked in this order:
//!
//! 1. The worker's membership join finished: the member it joined through
//!    answered with its member list. A worker that started a group has
//!    nothing to wait for; its view is complete at once.
//! 2. Every worker named in the join answer ([`crate::Admitted::members`])
//!    is in the view, or the worker learned that it died or left.
//! 3. The view's member set then stayed the same for one protocol period
//!    of membership (1 second by default).
//!
//! The signal fires once per worker, as [`crate::Event::ViewComplete`] and
//! through [`crate::Worker::view_complete`]. Later changes of the view are
//! ordinary [`crate::Event::ViewChanged`] events.

use std::sync::{Arc, Weak};
use std::time::Duration;

use noxerve_membership::Config as MembershipConfig;
use noxerve_placement::WorkerId;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::mesh::{Events, Mesh};
use crate::worker::Event;

/// How often the conditions are checked.
const CHECK: Duration = Duration::from_millis(50);

/// Watches `mesh` until the view is complete, then reports it on `events`
/// and `done`. `listed` is the join answer's member list; `None` for a
/// worker that started a group.
pub(crate) async fn watch(
    mesh: Weak<Mesh>,
    listed: Option<Vec<WorkerId>>,
    events: Events,
    done: Arc<watch::Sender<bool>>,
) {
    let quiet = MembershipConfig::default().probe_interval;
    let mut stable: Option<(Vec<WorkerId>, Instant)> = None;
    let view = loop {
        let Some(m) = mesh.upgrade() else { return };
        let Some(listed) = &listed else {
            break m.view();
        };
        let ready = m
            .with_membership(|ms| {
                ms.is_joined()
                    && listed
                        .iter()
                        .all(|&id| id == ms.id() || ms.status(id).is_some())
            })
            .unwrap_or(false);
        let view = m.view();
        drop(m);
        if !ready {
            stable = None;
        } else if let Some((members, since)) = &stable
            && members == view.members()
        {
            if since.elapsed() >= quiet {
                break view;
            }
        } else {
            stable = Some((view.members().to_vec(), Instant::now()));
        }
        tokio::time::sleep(CHECK).await;
    };
    events.emit(Event::ViewComplete(view));
    done.send_replace(true);
}
