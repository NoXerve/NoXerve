//! A register replica's record of its key, as a recovery reads it
//! (protocol.md, section 9.5).

use noxerve_placement::WorkerId;
use noxerve_replication::register::{RegisterDurable, Seal, Tag};
use serde::{Deserialize, Serialize};

use super::{RegisterTag, is_false, is_zero_tag, opt_bytes};

/// All that a register replica holds of its key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RegisterRecord {
    /// The largest epoch it has seen.
    pub epoch: u64,
    /// The largest ballot it promised; absent means none.
    #[serde(default, skip_serializing_if = "is_zero_tag")]
    pub promised: RegisterTag,
    /// The value's tag; absent for a register never written, and beside a
    /// seal, whose value is the one that counts.
    #[serde(default, skip_serializing_if = "is_zero_tag")]
    pub tag: RegisterTag,
    /// The value.
    #[serde(default, with = "opt_bytes")]
    pub value: Option<Vec<u8>>,
    /// The value's lineage.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lineage: Vec<RegisterTag>,
    /// It took the value from others when it recovered.
    #[serde(default, skip_serializing_if = "is_false")]
    pub adopted: bool,
    /// The set it is pinned to, sorted; absent means none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub set: Vec<WorkerId>,
    /// The set that one grew from, sorted; absent for a first set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<WorkerId>,
    /// It awaits the install of its set, and holds nothing of it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub awaiting: bool,
    /// The set that a growth it promised moves the key to, sorted; absent
    /// if the promise is not a growth's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moving: Vec<WorkerId>,
    /// The growth of its set that it sealed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<RegisterSeal>,
}

/// A replica's record of a growth of its set that it sealed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RegisterSeal {
    /// The ballot.
    pub ballot: RegisterTag,
    /// The new set, sorted.
    pub to: Vec<WorkerId>,
    /// The tag of the value sealed.
    pub tag: RegisterTag,
    /// The value sealed.
    #[serde(default, with = "opt_bytes")]
    pub value: Option<Vec<u8>>,
    /// The value's lineage.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lineage: Vec<RegisterTag>,
    /// Copied from others in a recovery: no vote.
    #[serde(default, skip_serializing_if = "is_false")]
    pub adopted: bool,
}

fn ascending(set: &[WorkerId]) -> bool {
    set.windows(2).all(|w| w[0] < w[1])
}

impl RegisterRecord {
    /// Whether its sets are sorted, and the one it grew from lies in the
    /// one it is pinned to.
    pub(crate) fn is_well_formed(&self) -> bool {
        let sealed = self.sealed.as_ref().map_or(&[][..], |s| &s.to);
        let sets = [&self.set, &self.from, &self.moving];
        sets.into_iter().all(|s| ascending(s))
            && ascending(sealed)
            && (self.from.is_empty() || noxerve_replication::sets::precedes(&self.from, &self.set))
    }
}

fn tags(l: Vec<RegisterTag>) -> Vec<Tag> {
    l.into_iter().map(RegisterTag::into).collect()
}

fn wire_tags(l: &[Tag]) -> Vec<RegisterTag> {
    l.iter().copied().map(Tag::into).collect()
}

impl From<RegisterTag> for Tag {
    fn from(t: RegisterTag) -> Self {
        Tag {
            stamp: noxerve_replication::Stamp {
                epoch: t.epoch,
                sequence: t.sequence,
            },
            writer: t.writer,
            incarnation: t.incarnation,
            op: t.op,
        }
    }
}

impl From<Tag> for RegisterTag {
    fn from(t: Tag) -> Self {
        RegisterTag {
            epoch: t.stamp.epoch,
            sequence: t.stamp.sequence,
            writer: t.writer,
            incarnation: t.incarnation,
            op: t.op,
        }
    }
}

impl From<Seal<Vec<u8>>> for RegisterSeal {
    fn from(s: Seal<Vec<u8>>) -> Self {
        RegisterSeal {
            ballot: s.ballot.into(),
            to: s.to,
            tag: s.tag.into(),
            value: s.value,
            lineage: wire_tags(&s.lineage),
            adopted: s.adopted,
        }
    }
}

impl From<RegisterSeal> for Seal<Vec<u8>> {
    fn from(s: RegisterSeal) -> Self {
        Seal {
            ballot: s.ballot.into(),
            to: s.to,
            tag: s.tag.into(),
            value: s.value,
            lineage: tags(s.lineage),
            adopted: s.adopted,
        }
    }
}

/// The recoveries it recorded travel in the reply, not in the record.
impl From<RegisterDurable<Vec<u8>>> for RegisterRecord {
    fn from(d: RegisterDurable<Vec<u8>>) -> Self {
        RegisterRecord {
            epoch: d.epoch,
            promised: d.promised.into(),
            tag: d.tag.into(),
            value: d.value,
            lineage: wire_tags(&d.lineage),
            adopted: d.adopted,
            set: d.set,
            from: d.from,
            awaiting: d.awaiting,
            moving: d.moving,
            sealed: d.sealed.map(Seal::into),
        }
    }
}

impl From<RegisterRecord> for RegisterDurable<Vec<u8>> {
    fn from(r: RegisterRecord) -> Self {
        RegisterDurable {
            epoch: r.epoch,
            promised: r.promised.into(),
            tag: r.tag.into(),
            value: r.value,
            lineage: tags(r.lineage),
            adopted: r.adopted,
            set: r.set,
            recovered: Vec::new(),
            moving: r.moving,
            sealed: r.sealed.map(RegisterSeal::into),
            awaiting: r.awaiting,
            from: r.from,
        }
    }
}
