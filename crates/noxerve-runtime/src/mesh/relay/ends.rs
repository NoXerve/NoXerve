//! What ends a relayed open: a relayed open gives up on a relay, or on
//! its end, when a link it waits on closes, when membership suspects the
//! worker or drops it from the view, or when whoever asked for it gives up.
//! Never after a count of ticks.
//!
//! A stream that comes in shows that its opener, and the hop that sent it,
//! are alive: of them, only what membership says once it came counts.
//! Membership suspects, from time to time, a worker that some members
//! cannot probe directly, which a relayed path joins by its nature, until
//! the worker refutes it; a suspicion that stood before the stream came is
//! older than the stream.

use std::collections::{BTreeMap, BTreeSet};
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
/// doubts, and whoever asked giving up. It hears membership from the moment
/// its [`Watch`] began.
pub(crate) struct Ends<'a> {
    /// At most two: the link the stream came in on, and the one it waits on.
    pub(crate) links: Vec<&'a Arc<Link>>,
    /// Workers whose doubt ends the wait, whenever membership came to it.
    pub(crate) doubts: Vec<WorkerId>,
    /// Workers that the stream showed alive as it came: only a doubt that
    /// membership comes to afterwards ends the wait.
    pub(crate) shown: Vec<WorkerId>,
    pub(crate) given: Option<&'a Given>,
    watch: Watch,
}

impl<'a> Ends<'a> {
    /// What ends a wait: `links` closing, membership's doubt of `doubts`,
    /// its doubt of `shown` since `watch` began, which watches both, and
    /// `given`.
    pub(crate) fn new(
        watch: Watch,
        links: Vec<&'a Arc<Link>>,
        doubts: Vec<WorkerId>,
        shown: Vec<WorkerId>,
        given: Option<&'a Given>,
    ) -> Self {
        debug_assert!(
            doubts
                .iter()
                .chain(&shown)
                .all(|w| watch.workers.contains(w)),
            "a worker of the ends is not watched"
        );
        Ends {
            links,
            doubts,
            shown,
            given,
            watch,
        }
    }

    /// These, and also `link` closing and membership's doubt of `worker`.
    pub(crate) fn and(&self, link: Option<&'a Arc<Link>>, worker: WorkerId) -> Ends<'a> {
        let doubts: Vec<WorkerId> = self.doubts.iter().copied().chain([worker]).collect();
        let watched: Vec<WorkerId> = doubts.iter().chain(&self.shown).copied().collect();
        // Watching first, then taking what the wait before heard, so that
        // no doubt in between goes unheard.
        let watch = self.watch.registry.watch(&watched);
        let before = self.watch.wait.heard.lock().expect("heard lock").clone();
        watch.wait.heard.lock().expect("heard lock").extend(before);
        Ends {
            links: self.links.iter().copied().chain(link).collect(),
            watch,
            doubts,
            shown: self.shown.clone(),
            given: self.given,
        }
    }

    /// The watch these began with, for the waits that come after.
    pub(crate) fn into_watch(self) -> Watch {
        self.watch
    }

    /// Whether membership said something of `worker` since this wait began.
    fn heard(&self, worker: WorkerId) -> bool {
        let heard = self.watch.wait.heard.lock().expect("heard lock");
        heard.contains(&worker)
    }
}

/// The waits for membership's doubt, by the worker they wait on: a doubt
/// wakes only the waits it concerns.
#[derive(Default)]
pub(crate) struct Doubts {
    registry: Arc<Registry>,
}

#[derive(Default)]
struct Registry {
    next: AtomicU64,
    waits: Mutex<BTreeMap<WorkerId, BTreeMap<u64, Arc<Wait>>>>,
}

/// What one wait heard: the workers membership doubted since it began.
#[derive(Default)]
struct Wait {
    heard: Mutex<BTreeSet<WorkerId>>,
    notify: Notify,
}

/// One wait on some workers, from its start until it goes: it hears every
/// doubt of them that membership comes to meanwhile.
pub(crate) struct Watch {
    registry: Arc<Registry>,
    id: u64,
    workers: Vec<WorkerId>,
    wait: Arc<Wait>,
}

impl Registry {
    fn watch(self: &Arc<Self>, workers: &[WorkerId]) -> Watch {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let wait = Arc::new(Wait::default());
        let mut waits = self.waits.lock().expect("doubts lock");
        for &w in workers {
            waits.entry(w).or_default().insert(id, wait.clone());
        }
        Watch {
            registry: self.clone(),
            id,
            workers: workers.to_vec(),
            wait,
        }
    }
}

impl Doubts {
    /// A wait on `workers`, from now on.
    pub(crate) fn watch(&self, workers: &[WorkerId]) -> Watch {
        self.registry.watch(workers)
    }

    /// Membership doubts `worker` now: the waits on it hear it, and wake.
    pub(crate) fn doubted(&self, worker: WorkerId) {
        let waits = self.registry.waits.lock().expect("doubts lock");
        for wait in waits.get(&worker).into_iter().flat_map(|w| w.values()) {
            wait.heard.lock().expect("heard lock").insert(worker);
            // A permit stays if the wait is not parked yet.
            wait.notify.notify_one();
        }
    }

    /// How many waits there are, on any worker (tests only).
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.registry.waits.lock().expect("doubts lock").len()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let mut waits = self.registry.waits.lock().expect("doubts lock");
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

    /// Whether membership doubts one of the workers of `ends`: of those
    /// the stream showed alive, for what it said since; a worker out of the
    /// view is gone whenever it went.
    fn doubted_in(&self, ends: &Ends<'_>) -> bool {
        let held = |w| {
            self.with_membership(|m| m.member(w).map(|m| m.status.in_view()))
                .flatten()
                .unwrap_or(false)
        };
        ends.doubts.iter().any(|&w| self.doubts(w))
            || (ends.shown.iter()).any(|&w| self.doubts(w) && (ends.heard(w) || !held(w)))
    }

    /// Completes once membership doubts one of the workers of `ends`.
    async fn doubt_of(&self, ends: &Ends<'_>) {
        while !self.doubted_in(ends) {
            ends.watch.wait.notify.notified().await;
        }
    }

    /// Whether one of `ends` happened already.
    pub(super) fn ended(&self, ends: &Ends<'_>) -> bool {
        ends.links.iter().any(|l| l.is_closed())
            || self.doubted_in(ends)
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
            () = self.doubt_of(ends) => None,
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
        streams.held.remove(&self.key);
        streams.opened(self.key);
        if !self.answered {
            streams.ended_on(self.key.0);
            // An answer that came as it was given up is taken by nobody.
            streams.answered.remove(&self.key);
        }
        drop(streams);
        if !self.answered {
            let _ = self.link.post(&Frame::RelayClose(RelayClose {
                stream: self.key.1,
                opener: true,
            }));
        }
        self.mesh.feed_freed();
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
