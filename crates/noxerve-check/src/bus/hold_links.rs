//! The links between the bus's clients and voters, as a machine of their
//! own: which link carries a hold message, when one opens, when it closes,
//! and when no way takes a request. It keeps the runtime's rules for the
//! links of its mesh:
//!
//! - A link opens when a message is sent and a way to the other end opens:
//!   both are up, and nothing cuts them off in either direction. Each link
//!   that opens gets an id of its own.
//! - A message with no way opens nothing and arrives nowhere. A request
//!   with no way is answered `unreachable` by the sender's links.
//! - A message goes on the open link. If that link is lost with it, the
//!   link closes, once: both ends hear of the close with the link's id. A
//!   message on a link that closed since it was sent arrives nowhere, and
//!   closes nothing more.
//! - A crash closes every link of the member, and a partition every link
//!   that it cuts.
//!
//! Two laws hold of every run: a link closes at most once per id, and a
//! request with no way is answered `unreachable` and never delivered.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

/// The links between clients and voters.
#[derive(Clone, Debug, Default)]
pub(crate) struct HoldLinks {
    /// The id the next link that opens gets.
    next: u64,
    /// The open link between each client and voter.
    open: BTreeMap<(WorkerId, WorkerId), u64>,
    /// The links that closed.
    closed: BTreeSet<u64>,
    /// The first law a run broke, if any.
    pub(crate) broken: Option<String>,
}

/// What becomes of a hold message between a client and a voter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Carry {
    /// It goes on the link with this id, which may have opened for it.
    On(u64),
    /// No way takes it: it arrives nowhere.
    NoWay,
}

impl HoldLinks {
    /// A hold message between `client` and `voter` is sent, while a way
    /// between them opens (`way`) or not.
    pub(crate) fn send(&mut self, client: WorkerId, voter: WorkerId, way: bool) -> Carry {
        if let Some(&id) = self.open.get(&(client, voter)) {
            return Carry::On(id);
        }
        if !way {
            return Carry::NoWay;
        }
        self.next += 1;
        self.open.insert((client, voter), self.next);
        Carry::On(self.next)
    }

    /// Whether the link `id` is open.
    pub(crate) fn is_open(&self, id: u64) -> bool {
        !self.closed.contains(&id) && id <= self.next && id > 0
    }

    /// The link between `client` and `voter` closes, if one is open: its
    /// id, which both ends hear of.
    pub(crate) fn close(&mut self, client: WorkerId, voter: WorkerId) -> Option<u64> {
        let id = self.open.remove(&(client, voter))?;
        if !self.closed.insert(id) && self.broken.is_none() {
            self.broken = Some(format!("link {id} closed twice"));
        }
        Some(id)
    }

    /// The message on link `id` is lost with it: the link closes, if it is
    /// still open, and its id is returned with its ends.
    pub(crate) fn lose(&mut self, id: u64) -> Option<(WorkerId, WorkerId, u64)> {
        let (&(client, voter), _) = self.open.iter().find(|&(_, &l)| l == id)?;
        self.close(client, voter).map(|id| (client, voter, id))
    }

    /// The ends of every open link of `member`.
    pub(crate) fn of(&self, member: WorkerId) -> Vec<(WorkerId, WorkerId)> {
        (self.open.keys())
            .filter(|&&(c, v)| c == member || v == member)
            .copied()
            .collect()
    }

    /// A request is delivered on `carry`: one with no way never is.
    pub(crate) fn delivered(&mut self, carry: Carry) {
        if carry == Carry::NoWay && self.broken.is_none() {
            self.broken = Some("a request with no way was delivered".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_opens_once_closes_once_and_a_request_with_no_way_goes_nowhere() {
        let mut l = HoldLinks::default();
        assert_eq!(l.send(101, 1, false), Carry::NoWay);
        assert_eq!(l.close(101, 1), None, "no link opened, none closes");
        let Carry::On(id) = l.send(101, 1, true) else {
            panic!("a way opens a link");
        };
        assert_eq!(l.send(101, 1, false), Carry::On(id), "it stays open");
        assert_eq!(l.lose(id), Some((101, 1, id)));
        assert_eq!(l.lose(id), None, "a second loss closes nothing more");
        assert!(!l.is_open(id));
        assert_eq!(l.send(101, 1, true), Carry::On(id + 1), "a new link");
        assert_eq!(l.broken, None);
    }
}
