//! What ends a relayed open: a relayed open gives up on a relay, or on
//! its end, when a link it waits on closes, when membership suspects the
//! worker or drops it from the view, or when whoever asked for it gives up.
//! Never after a count of ticks.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use noxerve_membership::Status;
use noxerve_placement::WorkerId;
use tokio::sync::Notify;

use super::{Frame, Key, Link, Mesh, RelayClose};
use crate::{Failure, FailureKind};

/// Whoever asked for an open gave up on it: the opener of a stream that
/// comes in sent `relay-close`, or its link closed.
#[derive(Default)]
pub(crate) struct Given {
    up: AtomicBool,
    notify: Notify,
}

impl Given {
    /// Gives up.
    pub(crate) fn up(&self) {
        self.up.store(true, Ordering::Relaxed);
        self.notify.notify_one();
    }

    /// Whether it gave up.
    pub(crate) fn is_up(&self) -> bool {
        self.up.load(Ordering::Relaxed)
    }

    async fn wait(&self) {
        while !self.is_up() {
            self.notify.notified().await;
        }
    }
}

/// What ends a wait of an open: links that close, workers that membership
/// doubts, and whoever asked giving up.
#[derive(Default)]
pub(crate) struct Ends<'a> {
    /// At most two: the link the stream came in on, and the one it waits on.
    pub(crate) links: Vec<&'a Arc<Link>>,
    pub(crate) doubts: Vec<WorkerId>,
    pub(crate) given: Option<&'a Given>,
}

impl<'a> Ends<'a> {
    /// These, and also `link` closing and membership's doubt of `worker`.
    pub(crate) fn and(&self, link: Option<&'a Arc<Link>>, worker: WorkerId) -> Ends<'a> {
        Ends {
            links: self.links.iter().copied().chain(link).collect(),
            doubts: self.doubts.iter().copied().chain([worker]).collect(),
            given: self.given,
        }
    }
}

/// The waits for membership's doubt, by the worker they wait on: a doubt
/// wakes only the waits it concerns.
#[derive(Default)]
pub(crate) struct Doubts {
    next: AtomicU64,
    waits: Mutex<BTreeMap<WorkerId, BTreeMap<u64, Arc<Notify>>>>,
}

/// One wait on some workers, until it goes.
struct Watch<'a> {
    doubts: &'a Doubts,
    id: u64,
    workers: Vec<WorkerId>,
    notify: Arc<Notify>,
}

impl Doubts {
    fn watch(&self, workers: &[WorkerId]) -> Watch<'_> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let notify = Arc::new(Notify::new());
        let mut waits = self.waits.lock().expect("doubts lock");
        for &w in workers {
            waits.entry(w).or_default().insert(id, notify.clone());
        }
        Watch {
            doubts: self,
            id,
            workers: workers.to_vec(),
            notify,
        }
    }

    /// Membership doubts `worker` now: wakes the waits on it.
    pub(crate) fn doubted(&self, worker: WorkerId) {
        let waits = self.waits.lock().expect("doubts lock");
        for notify in waits.get(&worker).into_iter().flat_map(|w| w.values()) {
            // A permit stays if the wait is not parked yet.
            notify.notify_one();
        }
    }

    /// How many waits there are, on any worker (tests only).
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.waits.lock().expect("doubts lock").len()
    }
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        let mut waits = self.doubts.waits.lock().expect("doubts lock");
        for w in &self.workers {
            if let Some(on) = waits.get_mut(w) {
                on.remove(&self.id);
                if on.is_empty() {
                    waits.remove(w);
                }
            }
        }
    }
}

impl Mesh {
    /// Whether membership doubts `worker`: suspects it, or does not hold it
    /// in the view.
    pub(super) fn doubts(&self, worker: WorkerId) -> bool {
        self.with_membership(|m| m.member(worker).map(|m| m.status))
            .flatten()
            .is_none_or(|s| !s.in_view() || s == Status::Suspect)
    }

    /// Completes once membership doubts one of `workers`.
    pub(super) async fn doubt_of(&self, workers: &[WorkerId]) {
        let watch = self.relays.doubts.watch(workers);
        while !workers.iter().any(|&w| self.doubts(w)) {
            watch.notify.notified().await;
        }
    }

    /// Whether one of `ends` happened already.
    pub(super) fn ended(&self, ends: &Ends<'_>) -> bool {
        ends.links.iter().any(|l| l.is_closed())
            || ends.doubts.iter().any(|&w| self.doubts(w))
            || ends.given.is_some_and(Given::is_up)
    }

    /// Runs `work` until it completes; `None` if one of `ends` comes first.
    pub(super) async fn unless<T>(
        &self,
        ends: &Ends<'_>,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        debug_assert!(ends.links.len() <= 2, "{} links", ends.links.len());
        let pending = || std::future::pending::<()>();
        let closed = async {
            match ends.links[..] {
                [] => pending().await,
                [a] => a.gone().await,
                [a, b, ..] => tokio::select! {
                    () = a.gone() => {}
                    () = b.gone() => {}
                },
            }
        };
        let given = async {
            match ends.given {
                Some(given) => given.wait().await,
                None => pending().await,
            }
        };
        tokio::select! {
            biased;
            t = work => Some(t),
            () = closed => None,
            () = self.doubt_of(&ends.doubts) => None,
            () = given => None,
        }
    }
}

/// A stream that came in and waits to be passed on or refused, until then:
/// a `relay-close` for it, or its link closing, gives it up.
pub(super) struct Pending<'a> {
    pub(super) mesh: &'a Mesh,
    pub(super) key: Key,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let mut streams = self.mesh.relays.streams.lock().expect("streams lock");
        streams.pending.remove(&self.key);
    }
}

/// A stream this worker opens, until its answer: given up before it, it
/// tells the next hop with `relay-close`.
pub(super) struct Opening<'a> {
    pub(super) mesh: &'a Mesh,
    pub(super) link: &'a Arc<Link>,
    pub(super) key: Key,
    pub(super) answered: bool,
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        let mut streams = self.mesh.relays.streams.lock().expect("streams lock");
        streams.opening.remove(&self.key);
        drop(streams);
        if !self.answered {
            let _ = self.link.post(&Frame::RelayClose(RelayClose {
                stream: self.key.1,
                opener: true,
            }));
        }
    }
}

/// The failure of a relay or an end that membership doubts.
pub(super) fn doubted(worker: WorkerId) -> Failure {
    Failure::new(
        FailureKind::Unavailable,
        format!("membership doubts worker {worker}"),
    )
}

/// Why an open was given up.
pub(super) fn given_up(given: Option<&Given>) -> String {
    match given.is_some_and(Given::is_up) {
        true => "the opener gave up".into(),
        false => "a link on the path closed, or membership doubts a worker on it".into(),
    }
}
