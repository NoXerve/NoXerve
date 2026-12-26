//! The record, in the data directory, of the group this worker is in
//! (protocol.md, section 2.5): written once its start is in the group, and
//! changed whenever the members of its view change, so that a later start
//! of it holds stored membership of that group and knows its members'
//! addresses ([`crate::stored`]).

use std::collections::BTreeMap;

use super::Mesh;
use crate::storage::StoragePath;
use crate::stored::{Record, changes};

/// What the record holds, as this start wrote it.
#[derive(Default)]
pub(super) struct Recorded {
    /// The other members it holds, with their addresses.
    addresses: BTreeMap<u64, String>,
    /// How many bytes the file holds; none before it is written whole.
    size: usize,
    /// How many of them the record took when it was last written whole.
    whole: usize,
}

impl Mesh {
    /// Records the group in `dir` from now on, once this start is in it.
    pub(crate) fn record_in(&self, dir: StoragePath) {
        let _ = self.record.set(dir);
    }

    /// This start is in its group: it records so, if the worker has a data
    /// directory, and records each change of its view's members.
    pub(crate) fn record_group(&self) {
        if self.record.get().is_none() {
            return;
        }
        let mut recorded = self.recorded.lock().expect("record lock");
        if recorded.is_none() {
            *recorded = Some(Recorded::default());
        }
        drop(recorded);
        self.rerecord_group();
    }

    /// Records the change of the members, if they changed: those that came
    /// or moved, and those that left on purpose or that the members' list
    /// no longer holds, appended. A member that the group convicted stays,
    /// so that a partition or a false verdict does not take it out. Once
    /// more was appended than the whole record takes, it writes
    /// the whole record again instead. A record that cannot be written
    /// leaves the one before, and the program hears of it. A start that is
    /// over, or that a later one passed, writes none.
    pub(crate) fn rerecord_group(&self) {
        let Some(dir) = self.record.get() else {
            return;
        };
        if self.is_over() || self.is_passed() {
            return;
        }
        let addresses: BTreeMap<u64, String> = self
            .with_membership(|m| {
                (m.members())
                    .filter(|r| r.status != noxerve_membership::Status::Left && r.id != self.me)
                    .map(|r| (r.id, r.addr.to_owned()))
                    .collect()
            })
            .unwrap_or_default();
        let mut guard = self.recorded.lock().expect("record lock");
        let Some(recorded) = guard.as_mut() else {
            return;
        };
        if recorded.size > 0 && recorded.addresses == addresses {
            return;
        }
        let change = changes(&recorded.addresses, &addresses);
        let written = if recorded.size > 0 && recorded.size + change.len() <= 2 * recorded.whole {
            crate::stored::append(dir, &change).map(|()| recorded.size + change.len())
        } else {
            let record = Record {
                seed: self.seed.clone(),
                addresses: addresses.clone(),
            };
            let text = record.text();
            crate::stored::write(dir, &text).map(|()| {
                recorded.whole = text.len();
                text.len()
            })
        };
        match written {
            Ok(size) => (recorded.size, recorded.addresses) = (size, addresses),
            // What a failed append left is no line: the next change writes
            // the whole record.
            Err(e) => {
                recorded.size = 0;
                drop(guard);
                self.fault(format!(
                    "the group this worker is in could not be recorded: {e}"
                ));
            }
        }
    }

    /// Removes the record, as the worker leaves its group: a later start
    /// of it joins as one that never was in it.
    pub(crate) fn unrecord_group(&self) {
        let Some(dir) = self.record.get() else {
            return;
        };
        *self.recorded.lock().expect("record lock") = None;
        if let Err(e) = crate::stored::remove(dir) {
            self.fault(format!(
                "the group this worker left could not be unrecorded: {e}"
            ));
        }
    }
}
