//! Whom a catch-up asks, as a start stores it for the next.

use super::*;

/// A start that has not caught up keeps whom its catch-up asks, and the
/// next start, which has not caught up either, finds all of it.
#[test]
fn a_start_that_has_not_caught_up_keeps_whom_its_catch_up_asks() {
    let temp = tempfile::tempdir().unwrap();
    let dir = StoragePath::files(temp.path());
    let first = Replicas::new(1, 1, BTreeMap::new());
    assert!(first.open_dir(&dir, false).unwrap());
    first.store_asking(&[2, 3]).unwrap();
    first.store_asking(&[3, 4]).unwrap();
    let again = Replicas::new(1, 2, BTreeMap::new());
    again.open_dir(&dir, false).unwrap();
    let restored = again.take_restored();
    assert!(restored.catching_up);
    assert_eq!(restored.asking, [2, 3, 4]);
    // Marked again, as a start whose hold lost its pin is, it keeps them.
    again.started_empty().unwrap();
    let third = Replicas::new(1, 3, BTreeMap::new());
    third.open_dir(&dir, false).unwrap();
    assert_eq!(third.take_restored().asking, [2, 3, 4]);
}

/// A mark from before the list was kept reads as a catch-up that asked
/// nobody yet.
#[test]
fn an_empty_mark_is_a_catch_up_without_a_list() {
    let temp = tempfile::tempdir().unwrap();
    let dir = StoragePath::files(temp.path());
    let first = Replicas::new(1, 1, BTreeMap::new());
    assert!(first.open_dir(&dir, false).unwrap());
    let root = dir.join("registers");
    root.join(CATCHING_UP).write(&[]).unwrap();
    let again = Replicas::new(1, 2, BTreeMap::new());
    again.open_dir(&dir, false).unwrap();
    let restored = again.take_restored();
    assert!(restored.catching_up);
    assert!(restored.asking.is_empty());
}
