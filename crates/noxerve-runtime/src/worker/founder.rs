//! What a worker does when nobody can admit it, and the founding of one set
//! to found that waits: what the program is told, and how it forces it.

use std::sync::{Arc, Mutex};

use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;
use tokio::sync::Notify;

use super::{Event, OnEvent, WorkerBuilder, WorkerError};
use crate::mesh::Events;
use crate::wire::Start;

/// What a worker does when nobody can admit it: every address it joins
/// through refused, did not answer, or leads to workers that are joining
/// themselves and that nobody can admit either. See
/// [`WorkerBuilder::founding`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Founding {
    /// It fails with [`JoinError`](super::JoinError), unless a worker it
    /// waits for starts or resumes a group.
    #[default]
    Fail,
    /// It waits, and keeps asking, until a worker admits it.
    Wait,
    /// It starts a group of its own, unless it gives way to another worker
    /// set to found: then its founding waits, and [`Founder`] says on what.
    Found,
}

/// The founding of a worker set to [`Founding::Found`], from
/// [`WorkerBuilder::founder`]: what it waits on, and the step that forces
/// it.
///
/// Of several workers set to found that reach each other, at most one
/// starts a group: a worker gives way to the smallest start set to found
/// in its set, for good, and starts a group only once it gave way to
/// nobody (docs/protocol.md, section 9.7). Its founding then waits on a
/// start, and [`Event::FoundingWaits`] names it. The wait ends when that
/// start answers again, with an admission or with what it depends on, or
/// when the program calls [`Founder::force`]; nothing else ends it, and no
/// count of time does.
#[derive(Clone, Default)]
pub struct Founder(Arc<Shared>);

#[derive(Default)]
struct Shared {
    waits: Mutex<Option<Start>>,
    forced: Notify,
    /// The program's callback, while the worker has no mesh yet.
    callback: Mutex<Option<OnEvent>>,
}

impl Founder {
    /// The start the founding waits on, by worker id and incarnation:
    /// `None` while it waits on nothing.
    pub fn waits(&self) -> Option<(WorkerId, Incarnation)> {
        let waits = *self.0.waits.lock().expect("founder lock");
        waits.map(|s| (s.worker, s.incarnation))
    }

    /// Has the worker start a group now, whatever its founding waits on:
    /// once, and only while it waits on something. A worker that holds
    /// stored membership of its group resumes that group instead. Forcing it while the
    /// start it waits on founded a group that this worker cannot reach
    /// forms a second group, on purpose: the two do not merge until a
    /// merge of groups that formed apart reconciles them
    /// (docs/roadmap.md).
    pub fn force(&self) -> Result<(), WorkerError> {
        if self.0.waits.lock().expect("founder lock").take().is_none() {
            return Err(WorkerError::Invalid(
                "the founding waits on nothing: there is nothing to force".into(),
            ));
        }
        self.0.forced.notify_one();
        Ok(())
    }

    /// Returns once the program forced the founding.
    pub(crate) async fn forced(&self) {
        self.0.forced.notified().await;
    }

    /// The founding waits on `waits` now: the program hears it from
    /// `events`, or, before the worker has them, from its callback.
    pub(crate) fn tell(&self, waits: Option<Start>, events: Option<&Events>) {
        *self.0.waits.lock().expect("founder lock") = waits;
        let Some(start) = waits else {
            return;
        };
        let event = Event::FoundingWaits {
            worker: start.worker,
            incarnation: start.incarnation,
        };
        match events {
            Some(events) => events.emit(event),
            None => {
                if let Some(f) = &*self.0.callback.lock().expect("founder lock") {
                    f(&event);
                }
            }
        }
    }
}

impl WorkerBuilder {
    /// The founding of this worker, set to [`Founding::Found`]: take it
    /// before [`start`](Self::start), to see what it waits on and to force
    /// it while the start is under way.
    pub fn founder(&self) -> Founder {
        self.founder.clone()
    }

    /// Hands the program's callback to the founder, which tells it what the
    /// founding waits on until the worker runs.
    pub(super) fn tell_founder(&self) -> Founder {
        *self.founder.0.callback.lock().expect("founder lock") = self.on_event.clone();
        self.founder.clone()
    }
}
