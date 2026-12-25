//! The drain of a link that can serve no more (protocol.md, section 9.2).
//!
//! A replaced link that lost its way back to the pool is not cut: requests
//! may be under way on it, in either direction, since each side picks its
//! links for itself. It drains instead. The side that ends it sends
//! `drain` and opens no request on it any more, but answers each request
//! the peer sent before it heard that `drain`; the peer stops serving
//! with it, opens no request on it either, and sends `drain` back. Each
//! side closes the link once it has heard the other's `drain`, has its
//! own requests on it answered, and has answered the peer's. Frames on a
//! link keep their order, and each side queues its requests and its
//! `drain` one at a time, so no request follows a `drain`. Events end
//! each wait: an answer, a request's deadline, the link's close, or
//! membership's verdict on the peer, which closes its links.

use std::sync::atomic::AtomicUsize;

use super::*;

/// Whether a link drains, and what it still owes.
#[derive(Default)]
pub(crate) struct Drain {
    /// This side sent `drain`.
    sent: AtomicBool,
    /// The peer sent `drain`.
    heard: AtomicBool,
    /// Requests of the peer's on the link that this side has not answered.
    owed: AtomicUsize,
    /// Held while a request is queued, and while `drain` is.
    queue: Mutex<()>,
    /// Wakes the drain on each of its events.
    step: Notify,
}

impl Drain {
    /// Whether either side drains the link: then it takes no new request.
    pub(crate) fn closing(&self) -> bool {
        self.sent.load(Ordering::SeqCst) || self.heard.load(Ordering::SeqCst)
    }

    /// Queues a request with `post`, unless either side drains the link,
    /// in one step with this side's `drain`: no request follows it.
    pub(crate) fn unless_closing<T>(
        &self,
        post: impl FnOnce() -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let _queue = self.queue.lock().expect("drain lock");
        if self.closing() {
            return Err(Failure::new(FailureKind::Unavailable, "the link drains"));
        }
        post()
    }

    /// Whether this side sent `drain`, or is about to.
    #[cfg(test)]
    pub(crate) fn sent(&self) -> bool {
        self.sent.load(Ordering::SeqCst)
    }

    /// The peer sent a request on the link.
    pub(crate) fn owe(&self) {
        self.owed.fetch_add(1, Ordering::SeqCst);
    }

    /// This side answered one of the peer's requests.
    pub(crate) fn answered(&self) {
        // Each answer follows the request it answers, counted on arrival.
        self.owed.fetch_sub(1, Ordering::SeqCst);
        self.step();
    }

    /// Something the drain waits for may have happened.
    pub(crate) fn step(&self) {
        // A permit is kept for a wait that begins after.
        self.step.notify_one();
    }
}

impl Link {
    /// Whether the drain of the link is over: the peer drained it too, and
    /// nothing is awaited on it either way.
    pub(super) fn drained(&self) -> bool {
        self.drain.heard.load(Ordering::SeqCst)
            && self.drain.owed.load(Ordering::SeqCst) == 0
            && self.pending.lock().expect("pending lock").is_empty()
    }
}

impl Mesh {
    /// `link` can serve no more: it drains, and closes once every request
    /// on it is answered, both ways, and the peer has drained it too.
    pub(in crate::mesh) fn drain(&self, link: &Arc<Link>) {
        // Marked first, so that no request is queued once it waits.
        if link.drain.sent.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let _queue = link.drain.queue.lock().expect("drain lock");
            let _ = link.post(&Frame::Drain(wire::Drain {}));
        }
        let link = link.clone();
        let rounds = self.leaving.rounds.subscribe();
        self.driver.spawn(async move {
            loop {
                if link.is_closed() {
                    return;
                }
                if link.drained() {
                    break;
                }
                link.drain.step.notified().await;
            }
            // Nothing is awaited on it any more, either way: what is left
            // are frames queued, such as the last answers.
            link.close_or_cut(rounds).await;
        });
    }

    /// The peer drains `link`: it serves no more here either, and drains.
    pub(in crate::mesh) fn drain_heard(&self, link: &Arc<Link>) {
        link.drain.heard.store(true, Ordering::SeqCst);
        let echo = self.pool.lock().expect("pool lock").draining(link);
        self.ask_echo(echo);
        self.drain(link);
        link.drain.step();
    }
}
