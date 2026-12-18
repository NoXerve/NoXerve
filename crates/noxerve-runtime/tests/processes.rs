//! A worker in a process of its own: while it runs, no other process
//! starts it, and once the process has died one does (protocol.md,
//! section 2.5).

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use noxerve_runtime::{Worker, WorkerBuilder, WorkerError};

/// Where the test tells its other process which worker to run: the key
/// file and the data directory, either of which may be empty.
const KEY: &str = "NOXERVE_TEST_KEY";
const DATA: &str = "NOXERVE_TEST_DATA";

/// What the other process prints once its worker runs.
const RUNS: &str = "the worker runs";

fn worker(key: &Path, data: &Path) -> WorkerBuilder {
    let mut builder = Worker::builder("org.example.processes").admit_any();
    if !key.as_os_str().is_empty() {
        builder = builder.key_file(key);
    }
    if !data.as_os_str().is_empty() {
        builder = builder.data_dir(data);
    }
    builder
}

/// Not a test of its own: what the other process runs.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by the other tests, in a process of its own"]
async fn other_process() {
    let var = |name| std::env::var_os(name).unwrap_or_default();
    let _worker = worker(var(KEY).as_ref(), var(DATA).as_ref())
        .start()
        .await
        .unwrap();
    println!("\n{RUNS}");
    // Until it is killed.
    std::future::pending::<()>().await;
}

/// Another process, and its worker once that runs; killed when dropped.
struct Other(Child);

impl Other {
    fn start(key: &Path, data: &Path) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "other_process", "--ignored", "--nocapture"])
            .env(KEY, key)
            .env(DATA, data)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let other = Other(child);
        assert!(
            out.lines().any(|line| line.unwrap() == RUNS),
            "the other process ended before its worker ran"
        );
        other
    }
}

impl Drop for Other {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A worker with `key` and `data` is refused while another process runs
/// one with `other_key` and `other_data`, with an error that names
/// `locked`; it starts once that process was killed.
async fn refused_until_killed(
    (other_key, other_data): (&Path, &Path),
    (key, data): (&Path, &Path),
    locked: &Path,
) {
    let other = Other::start(other_key, other_data);
    let refused = worker(key, data).start().await;
    assert!(
        matches!(&refused, Err(WorkerError::Locked(path)) if path == locked),
        "{refused:?}"
    );
    drop(other);
    let w = worker(key, data).start().await.unwrap();
    w.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_processes_do_not_run_one_key() {
    let dir = tempfile::tempdir().unwrap();
    let (key, data) = (dir.path().join("key"), dir.path().join("data"));
    // Without a data directory, and with one the other does not use.
    let no = Path::new("");
    refused_until_killed((&key, no), (&key, no), &key).await;
    refused_until_killed((&key, no), (&key, &data), &key).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_processes_do_not_use_one_data_directory() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let (one, two) = (dir.path().join("one"), dir.path().join("two"));
    refused_until_killed((&one, &data), (&two, &data), &data).await;
}

/// The refused start changed nothing: no incarnation was taken for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_start_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (key, data) = (dir.path().join("key"), dir.path().join("data"));
    let taken = || std::fs::read_to_string(data.join("incarnation")).unwrap();
    let _other = Other::start(&key, &data);
    let (before, secret) = (taken(), std::fs::read(&key).unwrap());
    let refused = worker(&key, &data).start().await;
    assert!(
        matches!(refused, Err(WorkerError::Locked(_))),
        "{refused:?}"
    );
    assert_eq!(taken(), before);
    assert_eq!(std::fs::read(&key).unwrap(), secret);
}

/// A program that the worker's process starts does not keep the worker
/// from starting again.
#[tokio::test(flavor = "multi_thread")]
async fn a_child_process_does_not_inherit_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let (key, data) = (dir.path().join("key"), dir.path().join("data"));
    let w = worker(&key, &data).start().await.unwrap();
    // A child that outlives the worker.
    let elsewhere = dir.path().join("elsewhere");
    let _child = Other::start(&elsewhere, Path::new(""));
    w.shutdown().await;
    let w = worker(&key, &data).start().await.unwrap();
    w.shutdown().await;
}
