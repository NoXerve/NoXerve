//! The member list as a content of reconciliation: what one member's record
//! is as an [`Item`], so that two lists are compared by digests of ranges
//! of worker ids, and only the records that differ are sent.
//!
//! # The object
//!
//! Names are worker ids. An [`Entry`] is an element of a chain. The entry
//! of the start that comes after wins, by the [`START_KEY`] its metadata
//! names, whatever the incarnations, as in the view (protocol.md, section
//! 9.2), and an entry that names none counts as start 0; of one start, the
//! larger incarnation wins; of one incarnation, left wins over dead, and
//! dead over alive; of one state, a tombstone (below) wins over the entry
//! it was; and of two entries that differ in address or metadata alone,
//! the one whose strings have the larger fingerprint (61 bits of their
//! hash), and of equal fingerprints the one that is larger as a pair of
//! strings and pairs. A member makes no two entries of one start and
//! incarnation, as its entries are signed by it (planned); the last rules
//! make the order total for any input. Its rank ([`Item::rank`]) is the
//! start, the incarnation up to 2³² - 1, the state, whether it is a
//! tombstone, and the first 29 bits of the fingerprint. Two entries that
//! differ and share a rank, by their strings or both at an incarnation of
//! 2³² - 1 or more, are sent whole, as their digests still differ.
//!
//! - **Digests count members that are alive.** Dead and left entries still
//!   travel with a range that differs.
//! - **A verdict is forgotten, its order kept.** A copy forgets a member that
//!   is dead or left by keeping a **tombstone**: the entry without its
//!   address and metadata but for its start, a few bytes, so that the
//!   verdict still names the start it is on. It wins over the entry it was, so
//!   forgetting spreads by itself, and over every entry of the member of an
//!   earlier start, or of its start with an older incarnation, so no list,
//!   however old, brings the member back alive. Only a later start does, or
//!   a new incarnation, which the member takes as it refutes. Tombstones go
//!   when the worker id is removed for good by agreement (planned).
//! - **A suspicion is not in the list.** A suspected member is alive there;
//!   gossip carries the suspicion, and its verdict enters the list.
//!
//! The list is what members said, and not the view. One that the view holds
//! alive and a list calls dead is suspected, as the verdict may come from
//! the other side of a cut; the member refutes it with a larger incarnation
//! of its start, which wins in the list too, or a verdict follows.

mod machine;

use std::sync::Arc;

use noxerve_placement::WorkerId;
use noxerve_replication::reconcile::{Encoded, Item};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};

pub use machine::{Input, List, Output};

use crate::start_of;
use crate::wire::{Meta, START_KEY, Status, Update};

/// The form of an entry in a frame: an update without an accuser. Its keys
/// are declared, and its metadata written, in the order of the
/// deterministic encoding (RFC 8949, section 4.2.1): shorter keys first,
/// then by their bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    id: WorkerId,
    addr: String,
    #[serde(serialize_with = "in_order")]
    meta: Meta,
    status: Status,
    incarnation: u64,
}

/// Writes `meta` with its keys in the order of their encodings.
fn in_order<S: Serializer>(meta: &Meta, s: S) -> Result<S::Ok, S::Error> {
    let mut pairs: Vec<(&String, &String)> = meta.iter().collect();
    pairs.sort_by(|a, b| (a.0.len(), a.0.as_bytes()).cmp(&(b.0.len(), b.0.as_bytes())));
    let mut map = s.serialize_map(Some(pairs.len()))?;
    for (k, v) in pairs {
        map.serialize_entry(k, v)?;
    }
    map.end()
}

/// What the list says of a member's state, from the least to the greatest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum State {
    /// It belongs to the group, suspected or not.
    Alive,
    /// It was declared failed.
    Dead,
    /// It left on purpose.
    Left,
}

/// The record of one member in the list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    incarnation: u64,
    state: State,
    about: Arc<(String, Meta)>,
}

impl Entry {
    /// The entry that `update` gives its member. Who accuses whom stays out.
    pub fn new(update: &Update) -> Self {
        Self {
            incarnation: update.incarnation,
            state: match update.status {
                Status::Alive | Status::Suspect => State::Alive,
                Status::Dead => State::Dead,
                Status::Left => State::Left,
            },
            about: Arc::new((update.addr.clone(), update.meta.clone())),
        }
    }

    /// The update that tells of it, about member `id`.
    pub fn update(&self, id: WorkerId) -> Update {
        Update {
            id,
            incarnation: self.incarnation,
            status: match self.state {
                State::Alive => Status::Alive,
                State::Dead => Status::Dead,
                State::Left => Status::Left,
            },
            addr: self.about.0.clone(),
            meta: self.about.1.clone(),
            accuser: None,
        }
    }

    /// The start its metadata names ([`START_KEY`]), and 0 if it names
    /// none. The list orders entries by it first.
    pub fn start(&self) -> u64 {
        start_of(&self.about.1).unwrap_or(0)
    }

    /// The member's incarnation.
    pub fn incarnation(&self) -> u64 {
        self.incarnation
    }

    /// What the list says of its state.
    pub fn state(&self) -> State {
        self.state
    }

    /// The tombstone that it leaves once a copy forgets it, if it is dead or
    /// left: the same entry without its address and metadata, but for the
    /// start its metadata names ([`START_KEY`]). The verdict is on that
    /// start, and a voter that hears of it by the tombstone alone takes it
    /// on that start: one without would end no lifetime.
    pub fn forgotten(&self) -> Option<Self> {
        let start = self.about.1.get_key_value(START_KEY);
        let meta: Meta = start
            .map(|(k, v)| (k.clone(), v.clone()))
            .into_iter()
            .collect();
        (self.state != State::Alive).then(|| Self {
            about: Arc::new((String::new(), meta)),
            ..self.clone()
        })
    }

    /// Whether it is a tombstone: dead or left, without strings but for its
    /// start.
    pub fn is_forgotten(&self) -> bool {
        let (addr, meta) = &*self.about;
        self.state != State::Alive && addr.is_empty() && meta.keys().all(|k| k == START_KEY)
    }

    /// 61 bits of the hash of its strings.
    fn fingerprint(&self) -> u64 {
        let mut h = blake3::Hasher::new_derive_key("noxerve 2026 member list strings");
        for s in self.strings() {
            h.update(&(s.len() as u64).to_be_bytes());
            h.update(s.as_bytes());
        }
        let hash = *h.finalize().as_bytes();
        u64::from_be_bytes(hash[..8].try_into().expect("8 of 32 bytes")) >> 3
    }

    /// Its strings: the address, then each key and value.
    fn strings(&self) -> impl Iterator<Item = &String> {
        let (addr, meta) = &*self.about;
        std::iter::once(addr).chain(meta.iter().flat_map(|(k, v)| [k, v]))
    }
}

impl Ord for Entry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let strings = || {
            if self.about == other.about {
                return std::cmp::Ordering::Equal;
            }
            let fingerprints = self.fingerprint().cmp(&other.fingerprint());
            fingerprints.then_with(|| self.about.cmp(&other.about))
        };
        // Starts in the order of `noxerve_replication::starts_after`.
        let key = |e: &Self| (e.start(), e.incarnation, e.state, e.is_forgotten());
        key(self).cmp(&key(other)).then_with(strings)
    }
}

impl PartialOrd for Entry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Item<WorkerId> for Entry {
    fn join(&mut self, other: &Self) -> bool {
        let larger = other > self;
        if larger {
            self.clone_from(other);
        }
        larger
    }

    /// The hash of the id, the incarnation, the state, and each string after
    /// its length, so that no two entries give the same bytes.
    fn hash128(&self, id: &WorkerId) -> u128 {
        let mut h = blake3::Hasher::new_derive_key("noxerve 2026 member list entry");
        h.update(&id.to_be_bytes());
        h.update(&self.incarnation.to_be_bytes());
        h.update(&[self.state as u8]);
        for s in self.strings() {
            h.update(&(s.len() as u64).to_be_bytes());
            h.update(s.as_bytes());
        }
        let hash = *h.finalize().as_bytes();
        u128::from_be_bytes(hash[..16].try_into().expect("16 of 32 bytes"))
    }

    /// About its size in CBOR: field names, two numbers and the strings.
    fn weight(&self, _: &WorkerId) -> u64 {
        const FIXED: u64 = 64;
        // A string's length takes 1 byte below 24, and 2 below 256.
        let string = |s: &String| match s.len() as u64 {
            n @ 0..24 => n + 1,
            n @ 24..256 => n + 2,
            n => n + 5,
        };
        FIXED + self.strings().map(string).sum::<u64>()
    }

    fn counts(&self) -> bool {
        self.state == State::Alive
    }

    const RANKED: bool = true;

    /// The start, then the low 64 bits, which hold the incarnation in 32,
    /// the state in 2, whether it is a tombstone, and the fingerprint's
    /// first 29 bits. Of
    /// an incarnation of 2³² - 1 or more, the low bits are those of
    /// 2³² - 1 and nothing else, so that a larger rank is always a larger
    /// entry.
    fn rank(&self) -> Option<u128> {
        const MOST: u64 = u32::MAX as u64;
        let low = if self.incarnation >= MOST {
            MOST << 32
        } else {
            let state = u64::from(self.state as u8) << 30;
            let forgotten = u64::from(self.is_forgotten()) << 29;
            self.incarnation << 32 | state | forgotten | self.fingerprint() >> 32
        };
        Some(u128::from(self.start()) << 64 | u128::from(low))
    }
}

/// In a frame, an entry is the update that tells of it. A list says nothing
/// of suspicions, so an update that carries one is none.
impl Encoded<WorkerId> for Entry {
    type Name = WorkerId;
    type Entry = Record;

    fn name(id: &WorkerId) -> WorkerId {
        *id
    }

    fn entry(&self, id: &WorkerId) -> Record {
        let u = self.update(*id);
        Record {
            id: u.id,
            addr: u.addr,
            meta: u.meta,
            status: u.status,
            incarnation: u.incarnation,
        }
    }

    fn read_name(id: WorkerId) -> Option<WorkerId> {
        Some(id)
    }

    fn read_entry(r: Record) -> Option<(WorkerId, Self)> {
        let update = Update {
            id: r.id,
            incarnation: r.incarnation,
            status: r.status,
            addr: r.addr,
            meta: r.meta,
            accuser: None,
        };
        (update.status != Status::Suspect).then(|| (update.id, Self::new(&update)))
    }
}

#[cfg(test)]
mod tests;
