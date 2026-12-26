//! The record, in the data directory, of the group this worker is in
//! (protocol.md, section 2.5): written once its start is in the group, so
//! that a later start of it holds stored membership of that group
//! ([`crate::stored`]).

use super::Mesh;
use crate::storage::StoragePath;

impl Mesh {
    /// Records the group in `dir` from now on, whenever this start enters
    /// it.
    pub(crate) fn record_in(&self, dir: StoragePath) {
        let _ = self.record.set(dir);
    }

    /// Records, if the worker has a data directory, that this start is in
    /// its group, with the group's seed. A record that cannot be written
    /// leaves the start without one, as one that was never in the group:
    /// the program hears of it.
    pub(crate) fn record_group(&self) {
        let Some(dir) = self.record.get() else {
            return;
        };
        if let Err(e) = crate::stored::write(dir, &self.seed) {
            self.fault(format!(
                "the group this worker is in could not be recorded: {e}"
            ));
        }
    }

    /// Removes the record, as the worker leaves its group: a later start
    /// of it joins as one that never was in it.
    pub(crate) fn unrecord_group(&self) {
        let Some(dir) = self.record.get() else {
            return;
        };
        if let Err(e) = crate::stored::remove(dir) {
            self.fault(format!(
                "the group this worker left could not be unrecorded: {e}"
            ));
        }
    }
}
