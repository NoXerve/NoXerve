//! The places of streams a worker passes on (docs/protocol.md, section
//! 9.8, "At a relay"). Each stream takes one of [`MAX_STREAMS`] in all and
//! one of [`MAX_STREAMS_PER_LINK`] of the connection it came in on, and
//! reserves its two windows. A connection whose places are all taken is
//! refused with `busy` for good: the stream that frees one is the
//! sender's own, and the sender hears it end. Past the total, an open that
//! its connection still has a place for waits instead, holding that place
//! and no windows, until a stream ends here. Then the waiting opens are
//! served one connection at a time, in turn, so that no connection's
//! opens keep another's waiting.
//!
//! A worker also notes the connections on which its next hop refused it
//! with `busy`. A stream it opened on one of those that ends frees a place
//! there, which is the event its refused questions wait on. So does one
//! that ended after the refused open went, as the next hop refused it before
//! it heard of that end.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use tokio::sync::oneshot;

use super::{Key, MAX_STREAMS, MAX_STREAMS_PER_LINK, Streams};

/// The opens that wait for a place, and the connections a next hop
/// refused with `busy`.
#[derive(Default)]
pub(super) struct Places {
    /// The opens that wait, by the connection they came in on, each with
    /// its number and what tells it its place.
    waiting: BTreeMap<u64, VecDeque<(u64, oneshot::Sender<()>)>>,
    /// The connection served last.
    turn: u64,
    /// The opens served that have not taken their place yet.
    served: BTreeSet<u64>,
    /// The number of the last open that waited.
    next: u64,
    /// The connections on which the next hop refused this worker's open
    /// with `busy`.
    busy: BTreeSet<u64>,
    /// Those of them on which a stream this worker opened ended since.
    freed: Vec<u64>,
    /// How many streams this worker opened ended, by connection.
    ends: BTreeMap<u64, u64>,
    /// The opens of this worker under way, each with how many of its
    /// streams had ended on its connection as it went.
    opens: BTreeMap<Key, u64>,
    /// The places of one connection, and of some connections, if a test
    /// sets fewer.
    #[cfg(test)]
    pub(super) per_link: Option<usize>,
    #[cfg(test)]
    pub(super) per_link_of: BTreeMap<u64, usize>,
}

impl Places {
    /// Whether a place is awaited on some connection (tests only).
    #[cfg(test)]
    pub(super) fn waits(&self) -> bool {
        !self.busy.is_empty()
    }
}

/// Where an open that came in stands.
pub(super) enum Place {
    /// It has its place and its windows.
    Taken,
    /// Its connection has no place left: refused for good.
    Busy(String),
    /// It holds a place of its connection, and waits for its windows: the
    /// open's number, and what tells it.
    Waits(u64, oneshot::Receiver<()>),
}

impl Streams {
    /// The places connection `incoming` has.
    fn per_link_places(&self, incoming: u64) -> usize {
        #[cfg(test)]
        if let Some(&n) = self.places.per_link_of.get(&incoming) {
            return n;
        }
        #[cfg(test)]
        if let Some(n) = self.places.per_link {
            return n;
        }
        let _ = incoming;
        MAX_STREAMS_PER_LINK
    }

    /// Whether a stream fits in all, by count and by bytes.
    fn room(&self) -> bool {
        self.bridges < MAX_STREAMS && self.reserved + self.reservation() <= self.limits.total
    }

    /// A place for an open that came in on connection `incoming`.
    pub(super) fn place(&mut self, incoming: u64) -> Place {
        if let Err(why) = self.hold_place(incoming) {
            return Place::Busy(why);
        }
        if self.room() {
            self.take();
            return Place::Taken;
        }
        self.places.next += 1;
        let number = self.places.next;
        let (tx, rx) = oneshot::channel();
        let queue = self.places.waiting.entry(incoming).or_default();
        queue.push_back((number, tx));
        Place::Waits(number, rx)
    }

    /// Takes a stream's place in all and its windows.
    fn take(&mut self) {
        self.bridges += 1;
        self.reserved += self.reservation();
        #[cfg(test)]
        {
            self.high.1 = self.high.1.max(self.reserved);
        }
    }

    /// Gives the windows that came free to the opens that wait, one
    /// connection at a time, in turn from the one after the last served.
    pub(super) fn serve(&mut self) {
        while self.room() {
            let turn = self.places.turn;
            let after = (turn.checked_add(1)).and_then(|t| self.places.waiting.range(t..).next());
            let next = (after.or_else(|| self.places.waiting.range(..=turn).next()))
                .map(|(&link, _)| link);
            let Some(link) = next else {
                return;
            };
            self.places.turn = link;
            let queue = self.places.waiting.get_mut(&link).expect("a queue");
            let (number, tx) = queue.pop_front().expect("an open that waits");
            if queue.is_empty() {
                self.places.waiting.remove(&link);
            }
            // Its place on the connection is held already. The open takes
            // the rest with [`Streams::settle`], or gives it back.
            self.bridges += 1;
            self.reserved += self.reservation();
            self.places.served.insert(number);
            let _ = tx.send(());
        }
    }

    /// Open `number`, which came in on `incoming`, waits no more: whether
    /// it was served, and has its place and windows. One that still waited
    /// gives its place back.
    pub(super) fn settle(&mut self, incoming: u64, number: u64) -> bool {
        if self.places.served.remove(&number) {
            return true;
        }
        if let Some(queue) = self.places.waiting.get_mut(&incoming) {
            queue.retain(|(n, _)| *n != number);
            if queue.is_empty() {
                self.places.waiting.remove(&incoming);
            }
        }
        self.unhold_place(incoming);
        false
    }

    /// Holds a place of connection `incoming` and no windows, for an open
    /// that waits for something else first, or says why there is none.
    pub(super) fn hold_place(&mut self, incoming: u64) -> Result<(), String> {
        let here = self.per_link.get(&incoming).copied().unwrap_or(0);
        if here >= self.per_link_places(incoming) {
            return Err("this worker relays as many streams of that link as it allows".into());
        }
        *self.per_link.entry(incoming).or_default() += 1;
        Ok(())
    }

    /// Gives back a place that [`Streams::hold_place`] held.
    pub(super) fn unhold_place(&mut self, incoming: u64) {
        if let Some(n) = self.per_link.get_mut(&incoming) {
            *n -= 1;
            if *n == 0 {
                self.per_link.remove(&incoming);
            }
        }
    }

    /// Open `key` of this worker goes to the next hop.
    pub(super) fn opens(&mut self, key: Key) {
        let ended = self.places.ends.get(&key.0).copied().unwrap_or(0);
        self.places.opens.insert(key, ended);
    }

    /// Open `key` of this worker was answered, or given up.
    pub(super) fn opened(&mut self, key: Key) -> Option<u64> {
        self.places.opens.remove(&key)
    }

    /// The next hop refused open `key` of this worker with `busy`. If a
    /// stream of this worker on that connection ended after the open went,
    /// a place there is free already.
    pub(super) fn refused_busy(&mut self, key: Key) {
        let went = self.opened(key);
        let ended = self.places.ends.get(&key.0).copied().unwrap_or(0);
        if went.is_some_and(|went| went < ended) {
            self.places.freed.push(key.0);
        } else {
            self.places.busy.insert(key.0);
        }
    }

    /// Whether this worker waits for a place on `link`, where the next hop
    /// refused an open of its own with `busy`.
    pub(super) fn awaits_place(&self, link: u64) -> bool {
        self.places.busy.contains(&link)
    }

    /// A stream or an open of this worker on `link` ended: a place there
    /// came free, if the next hop had none.
    pub(super) fn ended_on(&mut self, link: u64) {
        *self.places.ends.entry(link).or_default() += 1;
        if self.places.busy.remove(&link) {
            self.places.freed.push(link);
        }
    }

    /// Link `link` closed: no place is awaited on it any more.
    pub(super) fn forget_busy(&mut self, link: u64) {
        self.places.busy.remove(&link);
        self.places.ends.remove(&link);
        self.places.opens.retain(|key, _| key.0 != link);
    }

    /// The connections that a place came free on since this was last
    /// asked.
    pub(super) fn take_freed(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.places.freed)
    }
}
