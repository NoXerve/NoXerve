//! Watches of a declared map, as a program sees them: puts and removals
//! made on other workers arrive, a watch moves to another replica when the
//! one serving it stops, and a cursor resumes a watch without loss.

#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::collections::BTreeMap;
use std::time::Duration;

use noxerve_runtime::watch::{Batch, Change};
use noxerve_runtime::{Cursor, FailureKind, Value, Watch, Worker};

async fn group(n: usize) -> Vec<Worker> {
    let build = || {
        Worker::builder("org.example.watch")
            .admit_any()
            .map("rooms")
            .register("one")
            .replicas(2)
    };
    let first = build().start().await.unwrap();
    let mut workers = vec![first];
    for _ in 1..n {
        let w = build()
            .join(workers[0].addrs()[0].clone())
            .start()
            .await
            .unwrap();
        workers.push(w);
    }
    for _ in 0..400 {
        if workers.iter().all(|w| w.peers().len() == n) {
            return workers;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the group did not form");
}

/// What a watch's batches add up to: key to integer value.
#[derive(Default)]
struct Seen {
    values: BTreeMap<String, i64>,
    removed: Vec<String>,
    synced: bool,
}

impl Seen {
    fn take(&mut self, batch: Batch) {
        self.synced |= batch.synced;
        for c in batch.changes {
            match c {
                Change::Put { key, value } => {
                    let Value::Int(i) = value.value else {
                        panic!("{:?}", value.value)
                    };
                    self.values.insert(String::from_utf8(key).unwrap(), i);
                }
                Change::Removed { key } => {
                    let key = String::from_utf8(key).unwrap();
                    assert!(self.values.remove(&key).is_some(), "{key} removed unseen");
                    self.removed.push(key);
                }
            }
        }
    }

    /// Takes batches until the values are `want`, for up to 30 s.
    async fn until(&mut self, watch: &mut Watch, want: &[(&str, i64)]) {
        let want: BTreeMap<String, i64> = want.iter().map(|&(k, v)| (k.to_string(), v)).collect();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while self.values != want {
            match tokio::time::timeout_at(deadline, watch.next()).await {
                Ok(Some(batch)) => self.take(batch),
                Ok(None) => panic!("the watch ended"),
                Err(_) => panic!("seen {:?}, want {want:?}", self.values),
            }
        }
    }
}

async fn put(w: &Worker, key: &str, value: i64) {
    w.map("rooms")
        .unwrap()
        .put(key.as_bytes(), &Value::Int(value), vec![])
        .await
        .unwrap();
}

async fn remove(w: &Worker, key: &str) {
    w.map("rooms")
        .unwrap()
        .remove(key.as_bytes())
        .await
        .unwrap();
}

/// A watch on one worker, served by another, sees the puts and removals
/// made on the others; when the serving worker stops, it moves to the
/// remaining replica and misses nothing; its cursor resumes it on another
/// worker after the last change it reported.
#[tokio::test(flavor = "multi_thread")]
async fn a_watch_follows_changes_across_a_stopped_replica() {
    let mut workers = group(3).await;

    // A prefix whose replica set leaves out worker 0, so that another
    // worker serves worker 0's watch.
    let mut found = None;
    for i in 0..64 {
        let prefix = format!("room{i}/");
        let watch = workers[0]
            .map("rooms")
            .unwrap()
            .watch(prefix.as_bytes(), None)
            .unwrap();
        let mut serving = None;
        for _ in 0..100 {
            serving = watch.serving();
            if serving.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let serving = serving.expect("a serving replica");
        if serving != workers[0].id() {
            found = Some((prefix, watch, serving));
            break;
        }
    }
    let (prefix, mut watch, serving) = found.expect("a prefix served elsewhere");
    let s = workers.iter().position(|w| w.id() == serving).unwrap();
    let t = 3 - s;
    let key = |k: &str| format!("{prefix}{k}");
    let (k1, k2, k3, k4, k5) = (key("1"), key("2"), key("3"), key("4"), key("5"));

    // Writes on the two other workers, and one outside the prefix.
    put(&workers[s], &k1, 1).await;
    put(&workers[t], &k2, 2).await;
    put(&workers[t], &k3, 3).await;
    put(&workers[s], "elsewhere", 9).await;
    let mut seen = Seen::default();
    seen.until(&mut watch, &[(&k1, 1), (&k2, 2), (&k3, 3)])
        .await;

    put(&workers[t], &k1, 10).await;
    remove(&workers[s], &k2).await;
    put(&workers[s], &k4, 4).await;
    seen.until(&mut watch, &[(&k1, 10), (&k3, 3), (&k4, 4)])
        .await;
    assert!(seen.removed.contains(&k2), "a removal arrives as an event");
    assert_eq!(watch.serving(), Some(serving));

    // The serving worker stops; the writes go on on the other one.
    let stopped = workers.remove(s);
    stopped.shutdown().await;
    let t = workers
        .iter()
        .position(|w| w.id() != workers[0].id())
        .unwrap();
    put(&workers[t], &k5, 5).await;
    remove(&workers[t], &k3).await;
    put(&workers[t], &k1, 11).await;
    seen.until(&mut watch, &[(&k1, 11), (&k4, 4), (&k5, 5)])
        .await;
    assert!(seen.removed.contains(&k3));
    let now = watch.serving().expect("served");
    assert_ne!(now, serving, "moved off the stopped worker");

    // The cursor resumes the watch on another worker: only what came
    // after it is reported.
    let cursor = Cursor::from_bytes(&watch.cursor().to_bytes()).unwrap();
    assert_eq!(cursor, watch.cursor());
    drop(watch);
    put(&workers[t], &key("6"), 6).await;
    let mut resumed = workers[t]
        .map("rooms")
        .unwrap()
        .watch(prefix.as_bytes(), Some(cursor.clone()))
        .unwrap();
    let mut changes = Vec::new();
    while !changes
        .iter()
        .any(|c| matches!(c, Change::Put { key: k, .. } if *k == key("6").into_bytes()))
    {
        let batch = tokio::time::timeout(Duration::from_secs(30), resumed.next())
            .await
            .expect("a batch")
            .expect("a watch");
        changes.extend(batch.changes);
    }
    assert_eq!(changes.len(), 1, "only the new key: {changes:?}");

    // A cursor is for its own map and prefix; a register is not watched.
    let other = workers[0]
        .map("rooms")
        .unwrap()
        .watch(b"other/", Some(cursor))
        .unwrap_err();
    assert_eq!(other.kind, FailureKind::Invalid);
    let register = workers[0]
        .register("one")
        .unwrap()
        .watch(b"", None)
        .unwrap_err();
    assert_eq!(register.kind, FailureKind::Invalid);

    for w in workers {
        w.shutdown().await;
    }
}

/// A watch from the start reports every key present, then is synced; a
/// watch on the worker that holds the keys serves itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_watch_starts_with_every_key() {
    let workers = group(1).await;
    let w = &workers[0];
    put(w, "a/1", 1).await;
    put(w, "a/2", 2).await;
    remove(w, "a/2").await;
    put(w, "b/1", 3).await;
    let mut watch = w.map("rooms").unwrap().watch(b"a/", None).unwrap();
    let batch = tokio::time::timeout(Duration::from_secs(10), watch.next())
        .await
        .unwrap()
        .unwrap();
    assert!(batch.synced);
    assert_eq!(watch.serving(), Some(w.id()));
    let mut seen = Seen::default();
    seen.take(batch);
    assert_eq!(seen.values, BTreeMap::from([("a/1".to_string(), 1)]));
    assert!(
        seen.removed.is_empty(),
        "a key removed before is not reported"
    );
    put(w, "a/3", 3).await;
    seen.until(&mut watch, &[("a/1", 1), ("a/3", 3)]).await;
    for w in workers {
        w.shutdown().await;
    }
}
