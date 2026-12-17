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
//! 3. The view's member set then stayed the same for one full round of
//!    the worker's membership loop.
//!
//! The signal fires once per worker, as [`crate::Event::ViewComplete`] and
//! through [`crate::Worker::view_complete`]. Later changes of the view are
//! ordinary [`crate::Event::ViewChanged`] events.

#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

use std::sync::{Arc, Weak};
use std::time::Duration;

use noxerve_placement::WorkerId;
use tokio::sync::watch;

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
    let mut stable: Option<(Vec<WorkerId>, u64)> = None;
    let view = loop {
        let Some(m) = mesh.upgrade() else { return };
        let Some(listed) = &listed else {
            break m.view();
        };
        let (ready, round) = m
            .with_membership(|ms| {
                let ready = ms.is_joined()
                    && listed
                        .iter()
                        .all(|&id| id == ms.id() || ms.status(id).is_some());
                (ready, ms.round())
            })
            .unwrap_or((false, 0));
        let view = m.view();
        drop(m);
        if !ready {
            stable = None;
        } else if let Some((members, since)) = &stable
            && members == view.members()
        {
            // A full round: the round it was first seen in ended, and the
            // next one too.
            if round >= since + 2 {
                break view;
            }
        } else {
            stable = Some((view.members().to_vec(), round));
        }
        tokio::time::sleep(CHECK).await;
    };
    events.emit(Event::ViewComplete(view));
    done.send_replace(true);
}
