//! A sink's fence: it takes each effect at most once, and refuses those
//! of an epoch older than the newest it saw.

use super::*;

/// Why a [`SinkFence`] refused an effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SinkRefusal {
    /// The effect's token is older than the newest seen.
    Stale {
        /// The newest token seen.
        newest: Stamp,
    },
    /// An effect with this id was already taken.
    Duplicate,
}

/// The receiving side of a holder's effects: takes each effect id at most
/// once, and refuses effects whose token is older than the newest it has
/// seen, so a former holder that kept running cannot act through it.
///
/// A new holder first [raises](Self::raise) the fence of every sink it will
/// read or write, then reads: whatever it reads then comes after every
/// effect of an older epoch that the sink will ever take.
///
/// Effect ids should come from the request an effect answers, so that a new
/// holder redoing unanswered work produces the same ids. Taken ids are kept
/// for good: an id is taken once, whatever the epoch, and a newer holder
/// that redoes it is refused [`SinkRefusal::Duplicate`], which it takes
/// as done. A sink whose effects a newer epoch must be able to redo, with
/// the newest outcome kept, needs a ledger of each id's epoch and outcome
/// instead (`docs/protocol.md`, section 7.5).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SinkFence<K> {
    newest: Option<Stamp>,
    taken: BTreeSet<K>,
}

impl<K: Ord> Default for SinkFence<K> {
    fn default() -> Self {
        Self {
            newest: None,
            taken: BTreeSet::new(),
        }
    }
}

impl<K: Ord> SinkFence<K> {
    /// A fence that has seen nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// The newest token seen.
    pub fn newest(&self) -> Option<Stamp> {
        self.newest
    }

    /// Number of effect ids taken.
    pub fn len(&self) -> usize {
        self.taken.len()
    }

    /// Whether no effect was taken.
    pub fn is_empty(&self) -> bool {
        self.taken.is_empty()
    }

    /// Raises the fence to `token` without taking an effect: from now on,
    /// effects under older tokens are refused. Refuses a token older than
    /// the newest seen; raising to the newest again changes nothing.
    pub fn raise(&mut self, token: Stamp) -> Result<(), SinkRefusal> {
        if let Some(newest) = self.newest
            && token < newest
        {
            return Err(SinkRefusal::Stale { newest });
        }
        self.newest = Some(token);
        Ok(())
    }

    /// Takes effect `id` under `token`, or refuses it. An accepted effect
    /// raises the newest token.
    pub fn accept(&mut self, token: Stamp, id: K) -> Result<(), SinkRefusal> {
        if let Some(newest) = self.newest
            && token < newest
        {
            return Err(SinkRefusal::Stale { newest });
        }
        if self.taken.contains(&id) {
            return Err(SinkRefusal::Duplicate);
        }
        self.taken.insert(id);
        self.newest = Some(token);
        Ok(())
    }
}
