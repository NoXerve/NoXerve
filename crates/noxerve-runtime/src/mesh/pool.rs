//! The links that serve the other workers of the group, one per worker
//! (protocol.md, section 9.2).
//!
//! The newest link of a worker serves it. A link of the same start that
//! it replaced stays open, and may serve again once the newer one closes,
//! but only on proof that it carries frames both ways: an echo asked on it
//! after the close, and answered. Once it can no longer serve again, it
//! drains, and closes once every request on it is answered ([`drain`]). A
//! link opened to ask one question, to join or to watch a start, never
//! serves. The serving links, the links
//! they replaced and the echoes asked change together, under one lock, and
//! the pool alone says which link may carry frames for a worker
//! ([`Pool::may_serve`]).

use std::ops::Deref;
use std::sync::{MutexGuard, Weak};

use super::*;
use crate::wire::{Asks, Echo};

mod drain;
pub(super) use drain::Drain;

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
    /// The open links that a newer one replaced, by link id, of any start
    /// and whether or not asked to echo: none carries frames for its worker
    /// until it serves again.
    displaced: BTreeSet<u64>,
    /// Replaced links that can serve no more, until they are closed.
    ended: Vec<Arc<Link>>,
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
    /// Forgets every link, once a start that has ended shut them all. The
    /// echo ids go on counting, so no answer to an earlier echo matches a
    /// later one.
    pub(super) fn clear(&mut self) {
        let echoes = self.echoes;
        *self = Self {
            echoes,
            ..Self::default()
        };
    }

    /// `link` serves its worker now, unless it has closed or drains; returns the link
    /// it replaced. That one, if open and of the same start, may serve
    /// again. A link that could serve again before, the one replaced
    /// earlier or the one asked to echo, never can now: it is to drain
    /// ([`Pool::take_ended`]). A link is shut before its close reaches the
    /// pool, so one that is open here is taken out of the pool by its
    /// close.
    pub(super) fn serve(&mut self, link: &Arc<Link>) -> Option<Arc<Link>> {
        let worker = link.worker;
        let serving = self.serving.get(&worker);
        let draining = link.is_closed() || link.drain.closing();
        if draining || serving.is_some_and(|l| Arc::ptr_eq(l, link)) {
            return None;
        }
        // A direct link of the start with its echo out keeps its way back
        // when a relayed link replaces a relayed one: the relayed link
        // replaced drains instead.
        let echoing = self.echoing.get(&worker).and_then(|(e, _)| e.upgrade());
        let keeps = link.relayed
            && echoing.is_some_and(|e| {
                !e.relayed && !e.is_closed() && e.incarnation() == link.incarnation()
            });
        let mut lost: Vec<Weak<Link>> = Vec::new();
        if !keeps {
            lost.extend(self.echoing.remove(&worker).map(|(e, _)| e));
        }
        self.displaced.remove(&link.id);
        let old = self.serving.insert(worker, link.clone());
        if let Some(old) = old.as_ref().filter(|o| !o.is_closed()) {
            self.displaced.insert(old.id);
        }
        let same = old.as_ref().filter(|o| {
            !Arc::ptr_eq(o, link) && !o.is_closed() && o.incarnation() == link.incarnation()
        });
        if keeps {
            lost.extend(same.map(Arc::downgrade));
        }
        lost.extend(match same.filter(|_| !keeps) {
            Some(old) => self.replaced.insert(worker, Arc::downgrade(old)),
            None => self.replaced.remove(&worker),
        });
        let ended = (lost.iter().filter_map(Weak::upgrade))
            .filter(|l| !l.is_closed() && !Arc::ptr_eq(l, link));
        self.ended.extend(ended);
        old
    }

    /// The links that can serve no more, to drain: each was replaced, and
    /// lost its way back.
    pub(super) fn take_ended(&mut self) -> Vec<Arc<Link>> {
        std::mem::take(&mut self.ended)
    }

    /// The link that the serving one of `worker` replaced is asked to echo
    /// now, if it is open: that link and the echo's id.
    pub(super) fn echo_replaced(&mut self, worker: WorkerId) -> Option<(Arc<Link>, u64)> {
        let old = self.replaced.remove(&worker)?.upgrade()?;
        if old.is_closed() {
            return None;
        }
        self.echoes += 1;
        self.echoing
            .insert(worker, (Arc::downgrade(&old), self.echoes));
        Some((old, self.echoes))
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
        self.displaced.remove(&link.id);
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
        self.echo_replaced(worker)
    }

    /// The peer drains `link`: as if it had closed, it serves no more, and
    /// it may never serve again.
    pub(super) fn draining(&mut self, link: &Arc<Link>) -> Option<(Arc<Link>, u64)> {
        let echo = self.closed(link);
        if !link.is_closed() {
            self.displaced.insert(link.id);
        }
        echo
    }

    /// The echo `id` came back on `link`: it serves its worker again if it
    /// is the one asked, it is still open and does not drain, and no other
    /// link serves, or a relayed one of its start does while `link` is
    /// direct. Then the echo has shown that the direct link carries frames
    /// both ways, and it takes the place back.
    pub(super) fn echoed(&mut self, link: &Arc<Link>, id: u64) {
        let worker = link.worker;
        let asked = self.echoing.get(&worker);
        if !asked.is_some_and(|(e, i)| *i == id && is(e, link)) {
            return;
        }
        self.echoing.remove(&worker);
        if link.is_closed() || link.drain.closing() {
            return;
        }
        match self.serving.get(&worker) {
            None => {
                self.displaced.remove(&link.id);
                self.serving.insert(worker, link.clone());
            }
            Some(s) if s.relayed && !link.relayed && s.incarnation() == link.incarnation() => {
                self.serve(link);
            }
            Some(_) => {}
        }
    }

    /// Forgets every link of `worker` that `of` holds, serving or not.
    pub(super) fn forget(&mut self, worker: WorkerId, of: impl Fn(&Link) -> bool) {
        if self.serving.get(&worker).is_some_and(|l| of(l))
            && let Some(link) = self.serving.remove(&worker)
            && !link.is_closed()
        {
            // Until its close, as one replaced.
            self.displaced.insert(link.id);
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

    /// Whether `link`, open or not, may carry frames for its worker: the
    /// one that serves it, or one that no link replaced and that was not
    /// opened to ask a question. Whoever picks a link for a worker from
    /// all the links asks here.
    pub(super) fn may_serve(&self, link: &Arc<Link>) -> bool {
        let serving = self.serving.get(&link.worker);
        serving.is_some_and(|l| Arc::ptr_eq(l, link))
            || (link.is_member() && link.asks().is_none() && !self.displaced.contains(&link.id))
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

    /// Drains the replaced links that `pool` says can serve no more: a
    /// link that serves nothing is not held, but what is under way on it
    /// is answered first.
    pub(super) fn end_unserving(&self, mut pool: MutexGuard<'_, Pool>) {
        let ended = pool.take_ended();
        drop(pool);
        for link in ended {
            self.drain(&link);
        }
    }

    /// Pools `link`, which this worker dialed, unless another serves its
    /// worker or it spoke as a client to a worker that listens now.
    pub(super) fn pool_dialed(&self, link: &Arc<Link>) {
        let mut pool = self.pool.lock().expect("pool lock");
        if link.named || self.listen.get().is_none() {
            pool.serve_if_none(link);
        }
        self.end_unserving(pool);
    }

    /// `link` has closed, and is shut: it serves its worker no more. The
    /// link it replaced, if open, is asked to echo, and serves again once
    /// it answers.
    pub(super) fn unpool(&self, link: &Arc<Link>) {
        let echo = self.pool.lock().expect("pool lock").closed(link);
        self.ask_echo(echo);
        link.drain.step();
    }

    /// Asks the link the pool names to echo, if any.
    pub(super) fn ask_echo(&self, echo: Option<(Arc<Link>, u64)>) {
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
                Asks::Unknown => "this link was not opened to ask it",
            }
            .into(),
            incarnation: None,
        };
        let _ = link.post(&Frame::Refused(refused));
        true
    }

    /// The members this worker holds an open direct link to that may serve
    /// them, pooled or not ([`Pool::may_serve`]).
    pub(super) fn direct_links(&self) -> BTreeSet<WorkerId> {
        let open = |l: &&Arc<Link>| !l.relayed && !l.is_closed();
        let links: Vec<Arc<Link>> = {
            let links = self.links.lock().expect("links lock");
            links.values().filter(open).cloned().collect()
        };
        let pool = self.pool.lock().expect("pool lock");
        let pooled = pool.values().filter(|l| open(l) && l.is_member());
        let held = links.iter().filter(|l| pool.may_serve(l));
        pooled.chain(held).map(|l| l.worker).collect()
    }

    /// An open direct link to worker `id` that may serve it, the pooled one
    /// first: never a relayed one, one opened to ask a question or one that
    /// a newer link replaced, and no dial.
    pub(super) fn held_link(&self, id: WorkerId) -> Option<Arc<Link>> {
        let open = |l: &Arc<Link>| l.worker == id && !l.relayed && !l.is_closed();
        if let Some(link) = self.pool.lock().expect("pool lock").open(id)
            && open(&link)
        {
            return Some(link);
        }
        let links: Vec<Arc<Link>> = {
            let links = self.links.lock().expect("links lock");
            links.values().filter(|l| open(l)).cloned().collect()
        };
        let pool = self.pool.lock().expect("pool lock");
        links.into_iter().find(|l| pool.may_serve(l))
    }

    /// Completes with an open link to member `id` that may serve it, the
    /// pooled one first, once there is one. It looks again each time a
    /// link of a member is greeted, whichever end or path opened it.
    pub(crate) async fn usable_link(&self, id: WorkerId) -> Arc<Link> {
        loop {
            let woken = self.linked.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            let pooled = self.pool.lock().expect("pool lock").open(id);
            if let Some(link) = pooled.or_else(|| self.serving_link(id)) {
                return link;
            }
            woken.await;
        }
    }

    /// An open link to member `id` that may serve it, direct or relayed,
    /// whichever end opened it, and no dial.
    pub(crate) fn serving_link(&self, id: WorkerId) -> Option<Arc<Link>> {
        let open = |l: &&Arc<Link>| l.worker == id && !l.is_closed();
        let links: Vec<Arc<Link>> = {
            let links = self.links.lock().expect("links lock");
            links.values().filter(open).cloned().collect()
        };
        let pool = self.pool.lock().expect("pool lock");
        links.into_iter().find(|l| pool.may_serve(l))
    }

    /// The peer answered echo `id` on `link`.
    pub(super) fn echoed(&self, link: &Arc<Link>, id: u64) {
        let mut pool = self.pool.lock().expect("pool lock");
        pool.echoed(link, id);
        self.end_unserving(pool);
    }
}

#[cfg(test)]
pub(in crate::mesh) mod tests;
