//! # 6. Publish and subscribe, as a change feed
//!
//! **Problem.** Publishers post messages to a topic through any worker;
//! subscribers on any worker receive them. The worker that serves a
//! subscriber may crash, and a subscriber may stop and come back later.
//!
//! **Property.** A subscriber receives every message published to its
//! topic, each one once; one that resumes from where it left off receives
//! exactly the messages it had not received.
//!
//! **Solution.** A topic is a prefix of a `map`, and a subscription is a
//! watch of that prefix. Each message has a key of its own
//! (`<topic>/<publisher>/<life>/<number>`), so no message replaces
//! another: a watch reports the latest value of each key, and each key has
//! one value. The watch's cursor is where a subscriber resumes; any
//! replica of the map can serve it.

use noxerve_runtime::watch::Change;
use noxerve_runtime::{Cursor, Failure, Store, Value, Watch, Worker, WorkerBuilder};

use crate::values::text;

/// The map the topics live in.
pub const TOPICS: &str = "topics";

/// Declares the map.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.map(TOPICS)
}

/// A publisher: one start of one worker.
pub struct Publisher {
    topics: Store,
    prefix: String,
    next: u64,
}

impl Publisher {
    /// Publishes to `topic` through `worker`; `life` differs between starts
    /// of the worker.
    pub fn new(worker: &Worker, topic: &str, life: u64) -> Result<Publisher, Failure> {
        Ok(Publisher {
            topics: worker.map(TOPICS)?,
            prefix: format!("{topic}/{}/{life:016x}/", worker.id()),
            next: 0,
        })
    }

    /// Publishes `message`.
    pub async fn publish(&mut self, message: &str) -> Result<(), Failure> {
        self.next += 1;
        let key = format!("{}{:010}", self.prefix, self.next);
        self.topics
            .put(key.as_bytes(), &Value::Text(message.into()), vec![])
            .await
    }
}

/// A subscriber.
pub struct Subscriber {
    watch: Watch,
}

impl Subscriber {
    /// Subscribes to `topic` through `worker`, from the start or from
    /// `cursor`.
    pub fn new(
        worker: &Worker,
        topic: &str,
        cursor: Option<Cursor>,
    ) -> Result<Subscriber, Failure> {
        let prefix = format!("{topic}/");
        Ok(Subscriber {
            watch: worker.map(TOPICS)?.watch(prefix.as_bytes(), cursor)?,
        })
    }

    /// The next messages, in key order within the batch; `None` once the
    /// worker stopped.
    pub async fn next(&mut self) -> Option<Vec<(String, String)>> {
        let batch = self.watch.next().await?;
        Some(
            batch
                .changes
                .into_iter()
                .filter_map(|c| match c {
                    Change::Put { key, value } => Some((
                        String::from_utf8_lossy(&key).into_owned(),
                        text(&value.value).ok()?.to_string(),
                    )),
                    Change::Removed { .. } => None,
                })
                .collect(),
        )
    }

    /// Where to resume: store it, and pass it to [`Subscriber::new`].
    pub fn cursor(&self) -> Cursor {
        self.watch.cursor()
    }

    /// The worker that serves the subscription now.
    pub fn serving(&self) -> Option<noxerve_runtime::WorkerId> {
        self.watch.serving()
    }
}
