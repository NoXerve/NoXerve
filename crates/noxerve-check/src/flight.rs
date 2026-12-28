//! The order in which a model offers the messages in flight, which is the
//! order in which they were sent. Every model whose net handles its
//! messages in one order keeps them here, so that the rule lives in one
//! place.
//!
//! # Why send order
//!
//! A model that hands its messages over in a fixed order searches the
//! schedules that this order allows, and those that its faults make of it.
//! A postponement moves a message past the ones after it, and a loss takes
//! it out. The order is part of what the search covers, so it must follow
//! from what the members do, and from nothing else.
//!
//! An order by a hash of each message does not. The hash changes with a
//! message's encoding. A field added, renamed or given another type moves
//! messages in the order without any change in what a member does, and so
//! changes which schedules the search reaches within its faults. A
//! counterexample may then come and go with an edit that changes no rule,
//! and a search that passed says nothing of the schedules it no longer
//! reaches.
//!
//! The order in which messages were sent depends on what the members did,
//! which is the outputs each step gave, in the order the state machine gave
//! them, and the order in which the model took its steps. Two runs that
//! send the same messages in the same order offer them in the same order,
//! whatever their encoding. So the schedules a search covers are those that
//! its faults make of the order of sending, and a change of encoding that
//! changes no member's outputs changes none of them.
//!
//! Within one link it is the order the network keeps: a peer link is FIFO,
//! a promise the runtime makes, so a message sent first on it arrives
//! first. Across senders and links there is no such promise, and one order
//! of sending for all of them is a choice of the model. A schedule in which
//! one message overtakes another counts as a fault, and spends the budget
//! that the model gives faults, also where the two messages ride different
//! links and the network could swap them. The searches state what they
//! cover in those terms.
//!
//! This order does not explore every order of the messages in flight. A
//! model that needs every order lets any message in flight, or each link's
//! next one, arrive at any moment instead. The waits model keeps a queue
//! per link, and the votes model a [`Pool`]. There an order of the messages
//! only names a state, as two states with the same messages in flight are
//! one, and no schedule depends on it.

/// Messages in flight, in the order they were sent.
///
/// The order is part of the state. Two states with the same messages sent
/// in another order are two, as they go on in another order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Flight<T>(Vec<T>);

impl<T> Default for Flight<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Flight<T> {
    /// Sends `t`, after every message in flight.
    pub fn send(&mut self, t: T) {
        self.0.push(t);
    }

    /// The place of the first message sent that `f` takes.
    pub fn position(&self, f: impl FnMut(&T) -> bool) -> Option<usize> {
        self.0.iter().position(f)
    }

    /// The first message sent that `f` takes.
    pub fn first(&self, mut f: impl FnMut(&T) -> bool) -> Option<&T> {
        self.0.iter().find(|t| f(*t))
    }

    /// Takes the message at place `i` out of flight.
    pub fn take(&mut self, i: usize) -> T {
        self.0.remove(i)
    }

    /// Keeps only the messages that `f` takes, in their order.
    pub fn retain(&mut self, f: impl FnMut(&T) -> bool) {
        self.0.retain(f);
    }

    /// The messages in flight, first sent first.
    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.0.iter()
    }

    /// The messages in flight, first sent first, to change in place.
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.0.iter_mut()
    }

    /// The message at place `i`.
    pub fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        self.0.get_mut(i)
    }

    /// How many messages are in flight.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no message is in flight.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Messages in flight as a set, for a model that lets any of them arrive
/// next. It keeps one copy of each, in an order of its hash only so that
/// the same set is always the same state. Which messages a search lets arrive
/// first does not depend on that order, as it tries each.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Pool<T>(Vec<(u64, T)>);

impl<T> Default for Pool<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: std::hash::Hash + Eq> Pool<T> {
    fn key(t: &T) -> u64 {
        use std::hash::{DefaultHasher, Hasher};
        let mut h = DefaultHasher::new();
        t.hash(&mut h);
        h.finish()
    }

    /// Puts `t` in flight, unless it is already.
    pub fn insert(&mut self, t: T) {
        let k = Self::key(&t);
        if !self.0.iter().any(|(x, y)| *x == k && *y == t) {
            let at = self.0.partition_point(|(x, _)| *x < k);
            self.0.insert(at, (k, t));
        }
    }

    /// Takes `t` out of flight.
    pub fn remove(&mut self, t: &T) {
        self.0.retain(|(_, x)| x != t);
    }

    /// Every message in flight.
    pub fn all(&self) -> impl Iterator<Item = &T> {
        self.0.iter().map(|(_, t)| t)
    }
}
