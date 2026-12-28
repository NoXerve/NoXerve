//! # 12. Configuration distribution
//!
//! **Problem.** An operator changes a service's configuration through any
//! worker; every worker must apply it. Workers are cut off and restart
//! without their disks.
//!
//! **Property.** Every worker eventually applies the newest configuration,
//! and the versions each worker applies only grow. A writer reads its own
//! write at once, and so does every worker that reads after the write
//! returned (read-your-writes, and more: linearizable reads). Two
//! operators that change it at the same time do not lose a change.
//!
//! **Solution.** The configuration is a versioned value in a `register`:
//! a change is a compare-and-set from the version read to the next, so a
//! concurrent change is never overwritten blindly. After the change, the
//! writer also puts the new version into a `map` that every worker
//! watches: the register holds the fact, the watch wakes the workers, and
//! each worker applies only versions newer than its own.
//!
//! Each version is news under a key of its own. The map orders the writes
//! of one key by what each writer had merged of the map, not by the
//! register: a writer that read the newest version from the register, but
//! had not yet merged the news of the versions before it, writes news that
//! the map takes for older, and drops. A key that no one wrote before is
//! always news. The map grows by one small entry per version. A map write
//! that names the register value's tag as its premise is ordered by the
//! register instead (docs/replication.md, `map`), and would keep one key;
//! the runtime library does not name premises yet.

use std::sync::{Arc, Mutex};

use noxerve_runtime::watch::Change;
use noxerve_runtime::{Failure, FailureKind, Swap, Value, Worker, WorkerBuilder};
use tokio::sync::Notify;

use crate::values::{field, int, record, text};

/// The register that holds the configuration.
pub const CONFIG: &str = "config";

/// The map whose watch tells workers to look.
pub const NEWS: &str = "config-news";

/// Declares both.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.register(CONFIG).map(NEWS)
}

/// A version of the configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Its version, one more at each change.
    pub version: i64,
    /// The configuration.
    pub text: String,
}

fn value(c: &Config) -> Value {
    record([
        ("version", Value::Int(c.version)),
        ("text", Value::Text(c.text.clone())),
    ])
}

fn config(v: &Value) -> Result<Config, Failure> {
    Ok(Config {
        version: int(field(v, "version")?)?,
        text: text(field(v, "text")?)?.to_string(),
    })
}

/// The newest configuration, as a majority holds it.
pub async fn read(worker: &Worker) -> Result<Option<Config>, Failure> {
    worker
        .register(CONFIG)?
        .get(b"current")
        .await?
        .map(|r| config(&r.value))
        .transpose()
}

/// Changes the configuration with `change`, applied to the newest version,
/// and returns the version written.
pub async fn change(
    worker: &Worker,
    change: impl Fn(Option<&Config>) -> String,
) -> Result<Config, Failure> {
    let register = worker.register(CONFIG)?;
    let mut current = read(worker).await?;
    let next = loop {
        let next = Config {
            version: current.as_ref().map_or(1, |c| c.version + 1),
            text: change(current.as_ref()),
        };
        let expected = current.as_ref().map(value);
        match register
            .compare_and_set(b"current", expected.as_ref(), Some(&value(&next)), vec![])
            .await
        {
            Ok(Swap::Done) => break next,
            Ok(Swap::Found(found)) => current = found.map(|r| config(&r.value)).transpose()?,
            // Another change came at the same time, and this one may or may
            // not have taken effect: read which.
            Err(f) if f.kind == FailureKind::Failed => {
                current = read(worker).await?;
                if current.as_ref() == Some(&next) {
                    break next;
                }
            }
            Err(f) => return Err(f),
        }
    };
    worker
        .map(NEWS)?
        .put(&news_key(next.version), &Value::Int(next.version), vec![])
        .await?;
    Ok(next)
}

/// The key of the news of `version`: no two changes write the same one.
fn news_key(version: i64) -> Vec<u8> {
    format!("version/{version}").into_bytes()
}

/// A worker that applies every newer configuration as the news arrives.
pub struct Follower {
    /// Each version applied, in order.
    pub applied: Arc<Mutex<Vec<Config>>>,
    /// Wakes whoever waits on a version applied.
    pub news: Arc<Notify>,
    _task: tokio::task::JoinHandle<()>,
}

impl Follower {
    /// The newest version applied, 0 before any.
    pub fn newest(&self) -> i64 {
        let applied = self.applied.lock().expect("applied lock");
        applied.last().map_or(0, |c| c.version)
    }
}

/// Applies every newer configuration on `worker` as the news arrives.
pub fn follow(worker: Worker) -> Result<Follower, Failure> {
    let mut watch = worker.map(NEWS)?.watch(b"", None)?;
    let applied: Arc<Mutex<Vec<Config>>> = Arc::default();
    let news = Arc::new(Notify::new());
    let (into, wake) = (applied.clone(), news.clone());
    let task = tokio::spawn(async move {
        while let Some(batch) = watch.next().await {
            if !batch
                .changes
                .iter()
                .any(|c| matches!(c, Change::Put { .. }))
            {
                continue;
            }
            // The register holds the fact; while no majority answers, this
            // worker asks again, at its own pace.
            let newest = loop {
                match read(&worker).await {
                    Ok(newest) => break newest,
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
                }
            };
            let Some(newest) = newest else { continue };
            {
                let mut applied = into.lock().expect("applied lock");
                if applied.last().is_some_and(|c| c.version >= newest.version) {
                    continue;
                }
                applied.push(newest);
            }
            wake.notify_waiters();
        }
    });
    Ok(Follower {
        applied,
        news,
        _task: task,
    })
}
