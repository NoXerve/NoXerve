//! The links that serve the other workers of the group, one per worker
//! (protocol.md, section 9.2).
//!
//! The newest link of a worker serves it. A link of the same start that
//! it replaced stays open, and may serve again once the newer one closes,
//! but only on proof that it carries frames both ways: an echo asked on it
//! after the close, and answered. A link opened to ask one question, to
//! join or to watch a start, never serves. The serving links, the link
//! each replaced and the echoes asked change together, under one lock.

use std::ops::Deref;
use std::sync::Weak;

use super::*;
use crate::wire::{Asks, Echo};

/// The serving link of each worker, and what may take its place.
#[derive(Default)]
pub(crate) struct Pool {
    serving: BTreeMap<WorkerId, Arc<Link>>,
    /// The open link of the same start that the serving one replaced.
    replaced: BTreeMap<WorkerId, Weak<Link>>,
    /// The replaced link asked to echo once the serving one closed, and
    /// the echo's id.
    echoing: BTreeMap<WorkerId, (Weak<Link>, u64)>,
    echoes: u64,
}

/// The serving links, to read.
impl Deref for Pool {
    type Target = BTreeMap<WorkerId, Arc<Link>>;

    fn deref(&self) -> &Self::Target {
        &self.serving
    }
}

fn is(weak: &Weak<Link>, link: &Arc<Link>) -> bool {
    weak.as_ptr() == Arc::as_ptr(link)
}

impl Pool {
    /// `link` serves its worker now, unless it has closed; returns the link
    /// it replaced. That one, if open and of the same start, may serve
    /// again. A link is shut before its close reaches the pool, so one
    /// that is open here is taken out of the pool by its close.
    pub(super) fn serve(&mut self, link: &Arc<Link>) -> Option<Arc<Link>> {
        let worker = link.worker;
        let serving = self.serving.get(&worker);
        if link.is_closed() || serving.is_some_and(|l| Arc::ptr_eq(l, link)) {
            return None;
        }
        self.echoing.remove(&worker);
        let old = self.serving.insert(worker, link.clone());
        let same = old.as_ref().filter(|o| {
            !Arc::ptr_eq(o, link) && !o.is_closed() && o.incarnation() == link.incarnation()
        });
        match same {
            Some(old) => self.replaced.insert(worker, Arc::downgrade(old)),
            None => self.replaced.remove(&worker),
        };
        old
    }

    /// `link` serves its worker unless another one does.
    pub(super) fn serve_if_none(&mut self, link: &Arc<Link>) {
        if !self.serving.contains_key(&link.worker) {
            self.serve(link);
        }
    }

    /// `link` has closed: it serves no more, and takes no place back. If
    /// it served, the link it replaced, if still open, is asked to echo:
    /// that link and the echo's id.
    pub(super) fn closed(&mut self, link: &Arc<Link>) -> Option<(Arc<Link>, u64)> {
        let worker = link.worker;
        if self.replaced.get(&worker).is_some_and(|r| is(r, link)) {
            self.replaced.remove(&worker);
        }
        if self.echoing.get(&worker).is_some_and(|(e, _)| is(e, link)) {
            self.echoing.remove(&worker);
        }
        if !self
            .serving
            .get(&worker)
            .is_some_and(|l| Arc::ptr_eq(l, link))
        {
            return None;
        }
        self.serving.remove(&worker);
        let old = self.replaced.remove(&worker)?.upgrade()?;
        if old.is_closed() {
            return None;
        }
        self.echoes += 1;
        self.echoing
            .insert(worker, (Arc::downgrade(&old), self.echoes));
        Some((old, self.echoes))
    }

    /// The echo `id` came back on `link`: it serves its worker again if it
    /// is the one asked, it is still open, and no other link serves.
    pub(super) fn echoed(&mut self, link: &Arc<Link>, id: u64) -> bool {
        let worker = link.worker;
        let asked = self.echoing.get(&worker);
        if !asked.is_some_and(|(e, i)| *i == id && is(e, link)) {
            return false;
        }
        self.echoing.remove(&worker);
        if link.is_closed() || self.serving.contains_key(&worker) {
            return false;
        }
        self.serving.insert(worker, link.clone());
        true
    }

    /// Forgets every link of `worker` that `of` holds, serving or not.
    pub(super) fn forget(&mut self, worker: WorkerId, of: impl Fn(&Link) -> bool) {
        if self.serving.get(&worker).is_some_and(|l| of(l)) {
            self.serving.remove(&worker);
        }
        if self
            .replaced
            .get(&worker)
            .and_then(Weak::upgrade)
            .is_none_or(|l| of(&l))
        {
            self.replaced.remove(&worker);
        }
        let echoing = self.echoing.get(&worker).map(|(e, _)| e.upgrade());
        if echoing.is_some_and(|e| e.is_none_or(|l| of(&l))) {
            self.echoing.remove(&worker);
        }
    }

    /// Keeps only the serving links that `keep` holds, and forgets the rest.
    pub(super) fn retain(&mut self, keep: impl Fn(&Link) -> bool) {
        let dropped: Vec<WorkerId> = (self.serving.iter())
            .filter(|(_, l)| !keep(l))
            .map(|(&w, _)| w)
            .collect();
        for worker in dropped {
            self.forget(worker, |_| true);
        }
    }

    /// The serving link of `worker`, if it is open.
    pub(crate) fn open(&self, worker: WorkerId) -> Option<Arc<Link>> {
        self.serving
            .get(&worker)
            .filter(|l| !l.is_closed())
            .cloned()
    }
}

impl Link {
    /// What the peer opened the link to ask, if anything: then it carries
    /// only that question and its answers.
    pub(super) fn asks(&self) -> Option<Asks> {
        self.hello.get().and_then(|h| h.asks)
    }
}

impl Mesh {
    /// Pools `link`, a member's that has just said hello, unless the peer
    /// opened it to ask one question. The newest link of a start serves
    /// its worker at once, as one that the worker opened again while the
    /// old one is half open must.
    pub(super) fn pool_greeted(&self, link: &Arc<Link>) {
        if link.asks().is_none() {
            self.pool_member(link);
        }
    }

    /// `link` has closed, and is shut: it serves its worker no more. The
    /// link it replaced, if open, is asked to echo, and serves again once
    /// it answers.
    pub(super) fn unpool(&self, link: &Arc<Link>) {
        let echo = self.pool.lock().expect("pool lock").closed(link);
        if let Some((old, id)) = echo {
            // A link that cannot take it is closing: its own close forgets
            // the echo.
            let _ = old.post(&Frame::Echo(Echo { id }));
        }
    }

    /// Refuses request `id`, which asks `asks`, if `link` was not opened to
    /// ask it: whoever opened a link to ask reads only the answers there,
    /// and a link that serves keeps serving. Says whether it refused.
    pub(super) fn asked_on_another(&self, link: &Arc<Link>, id: u64, asks: Asks) -> bool {
        if link.asks() == Some(asks) {
            return false;
        }
        let refused = wire::Refused {
            id,
            reason: RefusedReason::Denied,
            message: match asks {
                Asks::Join => "this link was not opened to ask to join",
                Asks::Watch => "this link was not opened to watch a start",
            }
            .into(),
            incarnation: None,
        };
        let _ = link.post(&Frame::Refused(refused));
        true
    }

    /// The peer answered echo `id` on `link`.
    pub(super) fn echoed(&self, link: &Arc<Link>, id: u64) {
        self.pool.lock().expect("pool lock").echoed(link, id);
    }
}

#[cfg(test)]
mod tests;
