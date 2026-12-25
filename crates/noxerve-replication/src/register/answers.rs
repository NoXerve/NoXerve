//! What the replicas answered an operation of the register in its
//! current phase.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use super::{Reply, Tag};
use crate::Incarnation;

/// What one replica reported in the current phase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Seen<V> {
    pub(super) incarnation: Incarnation,
    pub(super) tag: Tag,
    pub(super) value: Option<V>,
    pub(super) lineage: Vec<Tag>,
    pub(super) adopted: bool,
    pub(super) promised: Tag,
    pub(super) finished: Tag,
    /// A seal record: its ballot and new set.
    pub(super) sealed: Option<(Tag, Vec<WorkerId>)>,
    /// The set that the operation's grew from, if a growth installed the
    /// replica in it; empty otherwise.
    pub(super) from: Vec<WorkerId>,
}

impl<V> Seen<V> {
    pub(super) fn stored(incarnation: Incarnation) -> Self {
        Self {
            incarnation,
            tag: Tag::default(),
            value: None,
            lineage: Vec::new(),
            adopted: false,
            promised: Tag::default(),
            finished: Tag::default(),
            sealed: None,
            from: Vec::new(),
        }
    }
}

/// The recoveries an operation has learned of, and the answers of the
/// current phase that still stand.
#[derive(Clone, Debug)]
pub(super) struct Answers<V> {
    pub(super) recovered: BTreeMap<WorkerId, Incarnation>,
    pub(super) current: BTreeMap<WorkerId, Seen<V>>,
    /// For a growth, in any phase: the ballot each replica of the old set
    /// last sealed under, with the incarnation that said so.
    pub(super) seals: BTreeMap<WorkerId, (Incarnation, Tag)>,
}

impl<V: Clone> Answers<V> {
    /// Takes in the recoveries a reply names, and drops the answers they
    /// make void. Returns whether the reply itself still stands.
    pub(super) fn learn(&mut self, from: WorkerId, reply: &Reply<V>) -> bool {
        for &(w, inc) in &reply.recovered {
            let known = self.recovered.entry(w).or_default();
            *known = (*known).max(inc);
        }
        let recovered = &self.recovered;
        self.current
            .retain(|w, s| recovered.get(w).is_none_or(|r| s.incarnation >= *r));
        self.seals
            .retain(|w, (inc, _)| recovered.get(w).is_none_or(|r| *inc >= *r));
        recovered.get(&from).is_none_or(|&r| reply.incarnation >= r)
    }

    /// The tag, value and lineage reported with the largest tag.
    pub(super) fn found(&self) -> (Tag, Option<V>, Vec<Tag>) {
        self.current
            .values()
            .max_by_key(|s| s.tag)
            .map(|s| (s.tag, s.value.clone(), s.lineage.clone()))
            .unwrap_or_default()
    }

    /// How many answers report `tag` as stored by the replica itself.
    pub(super) fn held(&self, tag: Tag) -> usize {
        self.current
            .values()
            .filter(|s| s.tag == tag && !s.adopted)
            .count()
    }

    /// The largest ballot reported over.
    pub(super) fn finished(&self) -> Tag {
        self.current
            .values()
            .map(|s| s.finished)
            .max()
            .unwrap_or_default()
    }

    /// The largest promise reported.
    pub(super) fn promised(&self) -> Tag {
        self.current
            .values()
            .map(|s| s.promised)
            .max()
            .unwrap_or_default()
    }
}
