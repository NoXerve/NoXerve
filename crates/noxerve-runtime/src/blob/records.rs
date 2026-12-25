//! The pins of a blob as a data directory keeps them.

use super::*;

/// A blob's pins on disk.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct PinRecord {
    /// The other workers' holders that pin it on this worker. In a record
    /// without them, their workers pin it here again as the view changes.
    #[serde(default)]
    pinners: Vec<PinnerRecord>,
    sources: Vec<WorkerId>,
    /// This worker's own pins.
    #[serde(default)]
    mine: Vec<MineRecord>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct PinnerRecord {
    worker: WorkerId,
    #[serde(with = "crate::wire::plain_bytes")]
    holder: Vec<u8>,
    number: wire::PinNumber,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct MineRecord {
    #[serde(with = "crate::wire::plain_bytes")]
    holder: Vec<u8>,
    #[serde(default)]
    number: wire::PinNumber,
    unpinning: bool,
    #[serde(default)]
    pinned_on: Vec<(WorkerId, wire::PinNumber)>,
}

impl From<PinRecord> for Pins {
    fn from(record: PinRecord) -> Self {
        let pinner = |p: PinnerRecord| Pinner {
            worker: p.worker,
            holder: p.holder,
            number: p.number.into(),
        };
        let mine = |m: MineRecord| MyPin {
            holder: m.holder,
            number: m.number.into(),
            unpinning: m.unpinning,
            sent: (m.pinned_on.into_iter())
                .map(|(w, n)| (w, n.into()))
                .collect(),
        };
        Self {
            pinners: record.pinners.into_iter().map(pinner).collect(),
            sources: record.sources,
            mine: record.mine.into_iter().map(mine).collect(),
        }
    }
}

impl From<Pins> for PinRecord {
    fn from(pins: Pins) -> Self {
        let pinner = |p: Pinner| PinnerRecord {
            worker: p.worker,
            holder: p.holder,
            number: p.number.into(),
        };
        let mine = |m: MyPin| MineRecord {
            holder: m.holder,
            number: m.number.into(),
            unpinning: m.unpinning,
            pinned_on: (m.sent.into_iter()).map(|(w, n)| (w, n.into())).collect(),
        };
        Self {
            pinners: pins.pinners.into_iter().map(pinner).collect(),
            sources: pins.sources,
            mine: pins.mine.into_iter().map(mine).collect(),
        }
    }
}
