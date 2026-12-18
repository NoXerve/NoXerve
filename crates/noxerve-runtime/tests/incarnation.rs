//! The starts of one worker: each takes a later incarnation than those
//! before it, also one that lost its state, and an earlier one that still
//! runs ends.

// The tests act as programs do: they start tasks and wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::path::Path;
use std::time::Duration;

use noxerve_runtime::{Event, Worker, WorkerBuilder};

/// A worker with the key in the file `key`, made there by its first start.
fn worker(key: &Path, dir: &Path) -> WorkerBuilder {
    Worker::builder("org.example.incarnation")
        .admit_any()
        .key_file(key)
        .data_dir(dir)
}

/// The incarnation that the last start with this data directory took.
fn incarnation(dir: &Path) -> u64 {
    let text = std::fs::read_to_string(dir.join("incarnation")).unwrap();
    let number = text.split_whitespace().next();
    number.unwrap().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_lost_its_directory_starts_later_than_before() {
    let dirs: Vec<_> = (0..6).map(|_| tempfile::tempdir().unwrap()).collect();
    let founder = worker(&dirs[0].path().join("key"), dirs[0].path());
    let founder = founder.start().await.unwrap();
    let at = founder.addrs()[0].clone();
    let key = dirs[0].path().join("other");
    let mut last = 0;
    // Each start finds an empty directory. One in two would draw a smaller
    // incarnation than the one before it if nobody told it.
    for dir in &dirs[1..] {
        let w = worker(&key, dir.path()).join(at.clone());
        let w = w.start().await.unwrap();
        w.view_complete().await;
        let now = incarnation(dir.path());
        assert!(now > last, "{now} after {last}");
        last = now;
        w.shutdown().await;
    }
    founder.shutdown().await;
}

/// Run by [`an_earlier_start_that_still_runs_ends`] in a process of its own,
/// which it kills: the worker with the key and directory it is told.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run as a child process by the test of an earlier start"]
async fn later_start() {
    let [key, dir, at] = ["KEY", "DIR", "JOIN"].map(|v| std::env::var(format!("NOXERVE_TEST_{v}")));
    let (Ok(key), Ok(dir), Ok(at)) = (key, dir, at) else {
        return;
    };
    let builder = worker(Path::new(&key), Path::new(&dir)).join(at);
    let _worker = builder.start().await.unwrap();
    tokio::time::sleep(Duration::from_secs(600)).await;
}

/// A child process that is killed with the test, however that ends.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Two processes run one worker, each with a directory of its own and a
/// copy of the key file. The
/// earlier one ends, says so, and starts later than the other when it is
/// started again.
#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_start_that_still_runs_ends() {
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let founder = worker(&dirs[0].path().join("key"), dirs[0].path());
    let founder = founder.start().await.unwrap();
    let at = founder.addrs()[0].clone();
    let key = dirs[0].path().join("other");
    let (one, two) = (dirs[1].path(), dirs[2].path());
    let start = || worker(&key, one).join(at.clone()).start();
    let first = start().await.unwrap();
    first.view_complete().await;
    let earlier = incarnation(one);
    let mut events = first.events();
    // The lock on the key file stops another process; a copy has its own.
    let copy = dirs[0].path().join("copy");
    std::fs::copy(&key, &copy).unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["later_start", "--exact", "--ignored", "--nocapture"])
        .env("NOXERVE_TEST_KEY", &copy)
        .env("NOXERVE_TEST_DIR", two)
        .env("NOXERVE_TEST_JOIN", &at)
        .stdout(std::process::Stdio::null())
        .spawn();
    let _second = Child(child.unwrap());

    let ended = async {
        loop {
            if let Ok(Event::Superseded { incarnation }) = events.recv().await {
                return incarnation;
            }
        }
    };
    let ended = tokio::time::timeout(Duration::from_secs(60), ended).await;
    let later = ended.expect("the first start ends");
    assert!(later > earlier);
    assert_eq!(later, incarnation(two));
    first.shutdown().await;

    // What the first start stored is of a line that the second passed.
    assert!(one.join("registers").exists());
    let first = start().await.unwrap();
    assert!(incarnation(one) > later);
    let aside = one.join("passed").join(later.to_string());
    assert!(aside.join("registers").exists());
    for w in [first, founder] {
        w.shutdown().await;
    }
}

/// A directory that is an old copy is set aside: what its worker promised
/// since is not in it.
#[tokio::test(flavor = "multi_thread")]
async fn an_old_copy_of_a_directory_is_set_aside() {
    let dirs: Vec<_> = (0..2).map(|_| tempfile::tempdir().unwrap()).collect();
    let founder = worker(&dirs[0].path().join("key"), dirs[0].path());
    let founder = founder.start().await.unwrap();
    let at = founder.addrs()[0].clone();
    let key = dirs[0].path().join("other");
    let dir = dirs[1].path();
    let start = || worker(&key, dir).join(at.clone()).start();
    start().await.unwrap().shutdown().await;
    let copy = std::fs::read(dir.join("incarnation")).unwrap();
    // The copy counts as many starts as the last one did.
    start().await.unwrap().shutdown().await;
    let last = incarnation(dir);
    assert!(!dir.join("passed").exists());
    std::fs::write(dir.join("incarnation"), copy).unwrap();
    let again = start().await.unwrap();
    assert!(incarnation(dir) > last);
    let aside = dir.join("passed").join(last.to_string());
    assert!(aside.join("registers").exists());
    again.shutdown().await;
    founder.shutdown().await;
}
