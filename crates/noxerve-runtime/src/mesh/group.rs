//! The record, in the data directory, of the group this worker is in
//! (protocol.md, section 2.5): written once its start is in the group, and
//! again whenever the members of its view change, so that a later start of
//! it holds stored membership of that group and knows its members'
//! addresses ([`crate::stored`]).

use super::Mesh;
use crate::storage::StoragePath;
use crate::stored::Record;

impl Mesh {
    /// Records the group in `dir` from now on, once this start is in it.
    pub(crate) fn record_in(&self, dir: StoragePath) {
        let _ = self.record.set(dir);
    }

    /// This start is in its group: it records so, if the worker has a data
    /// directory, and does again whenever its view changes.
    pub(crate) fn record_group(&self) {
        if self.record.get().is_none() {
            return;
        }
        let mut recorded = self.recorded.lock().expect("record lock");
        if recorded.is_none() {
            *recorded = Some(String::new());
        }
        drop(recorded);
        self.rerecord_group();
    }

    /// Writes the record again if it changed: the group's seed, how recent
    /// it is, and the addresses of the other members of the view. A record
    /// that cannot be written leaves the one before; the program hears of
    /// it. A start that is over, or that a later one passed, writes none.
    pub(crate) fn rerecord_group(&self) {
        let Some(dir) = self.record.get() else {
            return;
        };
        if self.is_over() || self.is_passed() {
            return;
        }
        let mut addresses: Vec<String> = self
            .with_membership(|m| {
                (m.members())
                    .filter(|r| r.status.in_view() && r.id != self.me)
                    .map(|r| r.addr.to_string())
                    .collect()
            })
            .unwrap_or_default();
        addresses.sort_unstable();
        addresses.dedup();
        let record = Record {
            seed: self.seed.clone(),
            recency: self.starts.heard_count(self.incarnation),
            addresses,
        };
        let text = record.text();
        let mut recorded = self.recorded.lock().expect("record lock");
        match recorded.as_ref() {
            Some(last) if *last != text => {}
            _ => return,
        }
        match crate::stored::write(dir, &text) {
            Ok(()) => *recorded = Some(text),
            Err(e) => {
                drop(recorded);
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
