//! Blobs between workers in one process: a write read on the other
//! workers and after its writer stops, reads right after writes in a
//! larger group, a replica that joins later, a damaged chunk, pins and
//! garbage collection, and a restart with a data directory.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use noxerve_runtime::replication::blob::chunk_hash;
use noxerve_runtime::{BlobId, BlobOptions, Worker, Written};
use tokio::io::AsyncReadExt;

const SERVICE: &str = "org.example.blob";

const FILES: &str = "files";

/// Bytes that differ from chunk to chunk.
fn data(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

/// Starts worker `i` under `dir`, with its own key and data directory.
async fn worker(dir: &Path, i: usize, join: Option<&str>, opts: &BlobOptions) -> Worker {
    let mut b = Worker::builder(SERVICE)
        .admit_any()
        .key_file(dir.join(format!("{i}.key")))
        .data_dir(dir.join(format!("{i}")))
        .blob_with(FILES, opts.clone());
    if let Some(at) = join {
        b = b.join(at);
    }
    b.start().await.unwrap()
}

async fn group(dir: &Path, n: usize, opts: &BlobOptions) -> Vec<Worker> {
    let first = worker(dir, 0, None, opts).await;
    let at = first.addrs()[0].clone();
    let mut workers = vec![first];
    for i in 1..n {
        workers.push(worker(dir, i, Some(&at), opts).await);
    }
    all_see(&workers).await;
    workers
}

async fn all_see(workers: &[Worker]) {
    let n = workers.len();
    until("every worker sees every other", || {
        workers.iter().all(|w| w.peers().len() == n)
    })
    .await;
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..600 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting until {what}");
}

async fn read(w: &Worker, id: BlobId) -> Vec<u8> {
    w.blob(FILES)
        .unwrap()
        .get(id)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap()
}

fn holds(w: &Worker, id: BlobId) -> bool {
    w.blob(FILES).unwrap().has(id)
}

fn keeps(w: &Worker, id: BlobId) -> bool {
    w.blob(FILES).unwrap().ids().contains(&id)
}

/// Where worker `i` stores the item `hash`.
fn item_path(dir: &Path, i: usize, hash: &[u8; 32]) -> PathBuf {
    let name: String = FILES.bytes().map(|b| format!("{b:02x}")).collect();
    dir.join(format!("{i}"))
        .join("blobs")
        .join(name)
        .join("items")
        .join(format!("{:02x}", hash[0]))
        .join(BlobId(*hash).to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blob_written_on_one_worker_is_read_on_the_others_and_outlives_its_writer() {
    let dir = tempfile::tempdir().unwrap();
    let opts = BlobOptions::new().replicas(2);
    let mut workers = group(dir.path(), 3, &opts).await;
    let d = data((5 << 20) + 123, 1);
    let a = workers.remove(0);
    let (b, c) = (workers.remove(0), workers.remove(0));

    let files = a.blob(FILES).unwrap();
    let written = files.put(&d).await.unwrap();
    assert!(matches!(written, Written::Replicated(_)), "{written:?}");
    let id = written.id();
    assert!(holds(&a, id), "the writer holds what it wrote");
    assert_eq!(files.manifest(id).unwrap().chunks().len(), 6);

    // Read on C, chunk by chunk, as an AsyncRead.
    let mut reader = c.blob(FILES).unwrap().get(id).await.unwrap();
    assert_eq!(reader.size(), d.len() as u64);
    let mut got = Vec::new();
    reader.read_to_end(&mut got).await.unwrap();
    assert!(got == d, "C read other bytes than A wrote");

    // The replica set pulls it in the background.
    let set = files.replicas(id);
    assert_eq!(set.len(), 2);
    let all = [&a, &b, &c];
    until("the replica set holds the blob", || {
        set.iter()
            .all(|r| all.iter().any(|w| w.id() == *r && holds(w, id)))
    })
    .await;

    a.shutdown().await;
    assert!(read(&b, id).await == d, "B read other bytes than A wrote");
    assert!(read(&c, id).await == d);
    assert_eq!(b.blob(FILES).unwrap().corrupt(), 0);

    // An id nobody holds is not found: a worker alone has nobody to ask.
    let lone = Worker::builder("org.example.lone")
        .admit_any()
        .blob(FILES)
        .start()
        .await
        .unwrap();
    let err = lone
        .blob(FILES)
        .unwrap()
        .get(BlobId([7; 32]))
        .await
        .unwrap_err();
    assert_eq!(err.kind, noxerve_runtime::FailureKind::NotFound);
    // What it writes is on itself only, and says so.
    let written = lone.blob(FILES).unwrap().put(b"alone").await.unwrap();
    assert!(matches!(written, Written::WriterOnly(_)), "{written:?}");
    for w in [lone, b, c] {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_right_after_a_write_finds_the_blob_in_a_group_of_five() {
    // One replica and two spares are three of the five workers: the
    // writer is outside them for some of the blobs, which a read then
    // finds through what the replica names.
    let dir = tempfile::tempdir().unwrap();
    let opts = BlobOptions::new().replicas(1).chunk_size(64 << 10);
    let workers = group(dir.path(), 5, &opts).await;
    for i in 0..8u64 {
        let (writer, reader) = (&workers[i as usize % 5], &workers[(i as usize + 2) % 5]);
        let d = data((200 << 10) + i as usize, 20 + i);
        let id = writer.blob(FILES).unwrap().put(&d).await.unwrap().id();
        assert!(read(reader, id).await == d, "blob {i}");
    }
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_that_joins_later_is_repaired() {
    let dir = tempfile::tempdir().unwrap();
    let opts = BlobOptions::new().replicas(3);
    let mut workers = group(dir.path(), 2, &opts).await;
    let d = data(3 << 20, 2);
    let id = workers[0].blob(FILES).unwrap().put(&d).await.unwrap().id();
    until("the second worker holds the blob", || {
        holds(&workers[1], id)
    })
    .await;

    // A third worker joins: it is in every replica set of three, and the
    // writer pins the blob on it without anyone reading it there.
    let at = workers[0].addrs()[0].clone();
    workers.push(worker(dir.path(), 2, Some(&at), &opts).await);
    all_see(&workers).await;
    until("the newcomer holds the blob", || holds(&workers[2], id)).await;
    assert!(keeps(&workers[2], id));
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_chunk_is_found_by_its_hash_and_fetched_again() {
    let dir = tempfile::tempdir().unwrap();
    let opts = BlobOptions::new().replicas(2).chunk_size(64 << 10);
    let workers = group(dir.path(), 2, &opts).await;
    let d = data(300 << 10, 3);
    let id = workers[0].blob(FILES).unwrap().put(&d).await.unwrap().id();
    until("the replica holds the blob", || holds(&workers[1], id)).await;

    // Damage the second chunk on the replica's disk.
    let manifest = workers[1].blob(FILES).unwrap().manifest(id).unwrap();
    let hash = manifest.chunks()[1];
    let path = item_path(dir.path(), 1, &hash);
    let good = std::fs::read(&path).unwrap();
    assert_eq!(chunk_hash(&good), hash);
    let mut bad = good.clone();
    bad[100] ^= 0xff;
    std::fs::write(&path, &bad).unwrap();

    // The read notices, drops the chunk and fetches it from the writer.
    assert!(read(&workers[1], id).await == d);
    assert!(workers[1].blob(FILES).unwrap().corrupt() >= 1);
    until("the replica stores the chunk again", || {
        std::fs::read(&path).is_ok_and(|b| b == good)
    })
    .await;
    assert!(holds(&workers[1], id));
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pinned_blobs_stay_and_unpinned_ones_go_after_the_grace_period() {
    let dir = tempfile::tempdir().unwrap();
    let opts = BlobOptions::new()
        .replicas(2)
        .chunk_size(1024)
        .grace(Duration::from_millis(400));
    let workers = group(dir.path(), 2, &opts).await;
    let (a, b) = (&workers[0], &workers[1]);
    // Two blobs that share their first chunk.
    let shared = data(1024, 4);
    let x = [shared.clone(), data(1024, 5)].concat();
    let y = [shared, data(1000, 6)].concat();
    let files = a.blob(FILES).unwrap();
    let xid = files.put(&x).await.unwrap().id();
    let yid = files.put(&y).await.unwrap().id();
    until("both workers hold both blobs", || {
        [a, b].iter().all(|w| holds(w, xid) && holds(w, yid))
    })
    .await;

    // B pins x for a record of its own; A drops both.
    b.blob(FILES).unwrap().pin_as(xid, b"record 7").unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    files.unpin(xid).unwrap();
    files.unpin(yid).unwrap();
    until("y is collected everywhere", || {
        [a, b].iter().all(|w| !keeps(w, yid) && !holds(w, yid))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    for w in [a, b] {
        assert!(holds(w, xid), "x, still pinned, was collected");
        assert!(read(w, xid).await == x);
    }

    // The record lets go: x goes too, after the grace period.
    b.blob(FILES).unwrap().unpin_as(xid, b"record 7").unwrap();
    until("x is collected everywhere", || {
        [a, b]
            .iter()
            .all(|w| w.blob(FILES).unwrap().ids().is_empty())
    })
    .await;
    // Nothing stays on disk either: the files go after the entries.
    until("no file is left", || {
        (0..2).all(|i| {
            [xid.0, yid.0]
                .iter()
                .all(|hash| !item_path(dir.path(), i, hash).exists())
        })
    })
    .await;
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn blobs_and_pins_survive_a_restart_with_the_data_directory() {
    let dir = tempfile::tempdir().unwrap();
    let opts = BlobOptions::new().grace(Duration::from_secs(2));
    let d = data((2 << 20) + 5, 7);
    let e = data(1000, 8);
    let w = worker(dir.path(), 0, None, &opts).await;
    let files = w.blob(FILES).unwrap();
    let kept = files.put(&d).await.unwrap().id();
    let dropped = files.put(&e).await.unwrap().id();
    files.unpin(dropped).unwrap();
    w.shutdown().await;

    let w = worker(dir.path(), 0, None, &opts).await;
    assert!(holds(&w, kept), "the pinned blob is gone after a restart");
    assert!(read(&w, kept).await == d);
    // The unpinned one gets its grace period again, then goes.
    assert!(keeps(&w, dropped));
    until("the unpinned blob is collected", || !keeps(&w, dropped)).await;
    assert!(holds(&w, kept));
    w.shutdown().await;

    // Without a data directory nothing survives.
    let w = Worker::builder(SERVICE)
        .admit_any()
        .key_file(dir.path().join("0.key"))
        .blob_with(FILES, opts.clone())
        .start()
        .await
        .unwrap();
    assert!(!holds(&w, kept));
    w.shutdown().await;
}
