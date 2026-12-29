//! States of a hold's voter that tests leave in a data directory before a
//! worker starts.

use noxerve_placement::WorkerId;

use super::desk::Stored;
use super::{voted_marker, voter_file};
use crate::storage::StoragePath;
use crate::wire;

/// Leaves in `data_dir` the state of a voter of hold `name` on worker `me`
/// that is pinned to `voters` and granted epoch `epoch`.
pub(crate) fn store_voter(
    data_dir: &StoragePath,
    name: &str,
    me: WorkerId,
    voters: &[WorkerId],
    epoch: u64,
) {
    store(
        data_dir,
        me,
        name,
        Some(voters.to_vec()),
        (Vec::new(), Vec::new()),
        epoch,
    );
}

/// Leaves in `data_dir` the state of a voter of hold `name` on worker `me`
/// that dropped its first pin `dropped` at epoch `epoch`, and stopped before
/// its worker heard anyone again (docs/protocol.md, voter set, rule 7).
pub(crate) fn store_dropped_voter(
    data_dir: &StoragePath,
    name: &str,
    me: WorkerId,
    dropped: &[WorkerId],
    epoch: u64,
) {
    let dropped = vec![dropped.to_vec()];
    store(data_dir, me, name, None, (dropped.clone(), dropped), epoch);
}

fn store(
    data_dir: &StoragePath,
    me: WorkerId,
    name: &str,
    voters: Option<Vec<WorkerId>>,
    (refused, dropped): (Vec<Vec<WorkerId>>, Vec<Vec<WorkerId>>),
    epoch: u64,
) {
    let stored = Stored {
        worker: me,
        voters,
        awaits: None,
        highest: (epoch, 0),
        holder: None,
        holder_incarnation: None,
        released: None,
        open: Vec::new(),
        version: 0,
        moving: None,
        lost: false,
        recovered: Vec::new(),
        named: Vec::new(),
        refused,
        dropped,
    };
    let file = voter_file(data_dir, name).unwrap();
    voted_marker(&file).write(&[]).unwrap();
    file.write(&wire::to_cbor(&stored)).unwrap();
}
