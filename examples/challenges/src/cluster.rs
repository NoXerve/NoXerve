//! A group of workers of one service on a [`Net`], which a test crashes,
//! restarts, partitions and heals.
//!
//! A crash cuts the worker off before it stops, so the group hears no
//! goodbye and must find out by itself, as when a process dies. A restart
//! starts the worker again with the same peer key, so the same worker id,
//! with its data directory (a process that restarts) or without one (a
//! machine that lost its disk).
//!
//! Each step and each wait says what it does on the standard error as it
//! happens ([`say`]), past the test harness's capture, so that the log of
//! a test that hangs shows what it waits for and what it saw last.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use noxerve_runtime::watch::{Change, Watch};
use noxerve_runtime::{Event, Value, Worker, WorkerBuilder, WorkerId};
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;

use crate::net::{Net, Slot};

/// How long a test waits for something before it fails. It only keeps a
/// broken test from hanging: no test checks how long anything took.
pub const PATIENCE: Duration = Duration::from_secs(180);

type Build = Arc<dyn Fn(WorkerBuilder, usize) -> WorkerBuilder + Send + Sync>;

/// The workers of one service on a test's net.
pub struct Cluster {
    /// The net they talk over.
    pub net: Net,
    service: String,
    build: Build,
    slots: Vec<Slot>,
    workers: Vec<Option<Worker>>,
    durable: bool,
}

impl Cluster {
    /// Starts `n` workers of `service`, each built by `build(builder, i)`,
    /// with data directories if `durable`, and waits until every one sees
    /// all `n`.
    pub async fn start(
        service: &str,
        n: usize,
        durable: bool,
        build: impl Fn(WorkerBuilder, usize) -> WorkerBuilder + Send + Sync + 'static,
    ) -> Cluster {
        let mut c = Cluster {
            net: Net::new(),
            service: service.to_string(),
            build: Arc::new(build),
            slots: Vec::new(),
            workers: Vec::new(),
            durable,
        };
        for _ in 0..n {
            c.add().await;
        }
        c.until_views(&(0..n).collect::<Vec<_>>()).await;
        // A worker that has not caught up yet counts as one that is down
        // in every quorum.
        eventually("every worker caught up", || {
            (0..n).all(|i| !c.worker(i).is_catching_up())
        })
        .await;
        c
    }

    /// Starts one more worker, which joins through the others, and returns
    /// its index. It does not wait for the group to see it.
    pub async fn add(&mut self) -> usize {
        let slot = self.net.add();
        let i = slot.index;
        self.slots.push(slot);
        self.workers.push(None);
        self.boot(i).await;
        i
    }

    async fn boot(&mut self, i: usize) {
        say(format_args!("worker {i} starts"));
        let w = (self.build)(self.builder(i), i)
            .start()
            .await
            .unwrap_or_else(|e| panic!("worker {i} does not start: {e}"));
        say(format_args!("worker {i} started"));
        self.workers[i] = Some(w);
    }

    fn builder(&self, i: usize) -> WorkerBuilder {
        let slot = &self.slots[i];
        let mut b = Worker::builder(self.service.clone())
            .admit_any()
            .key_file(&slot.key_file)
            .listen(self.net.listen(i))
            .advertise(slot.advertised.clone());
        if self.durable {
            b = b.data_dir(self.data_dir(i));
        }
        for (j, other) in self.slots.iter().enumerate() {
            if j != i && self.workers[j].is_some() {
                b = b.join(other.advertised.clone());
            }
        }
        b
    }

    /// Worker `i`'s data directory.
    pub fn data_dir(&self, i: usize) -> PathBuf {
        self.net.dir().join(format!("{i}.d"))
    }

    /// Worker `i`; panics if it is down.
    pub fn worker(&self, i: usize) -> &Worker {
        self.workers[i].as_ref().expect("the worker is up")
    }

    /// Worker `i`, if it is up.
    pub fn up(&self, i: usize) -> Option<&Worker> {
        self.workers[i].as_ref()
    }

    /// The indexes of the workers that are up.
    pub fn live(&self) -> Vec<usize> {
        (0..self.workers.len())
            .filter(|&i| self.workers[i].is_some())
            .collect()
    }

    /// Worker `i`'s id; the same across restarts.
    pub fn id(&self, i: usize) -> WorkerId {
        noxerve_runtime::worker_id(
            &noxerve_runtime::net::PeerKey::load(&self.slots[i].key_file)
                .expect("the key")
                .peer_id(),
        )
    }

    /// The index of the worker with id `id`.
    pub fn index_of(&self, id: WorkerId) -> Option<usize> {
        (0..self.slots.len()).find(|&i| self.id(i) == id)
    }

    /// Number of workers ever started.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether no worker was started.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Crashes worker `i`: it is cut off, then stops, so no other worker
    /// hears it go.
    pub async fn crash(&mut self, i: usize) {
        let w = self.workers[i].take().expect("the worker is up");
        let sides = self.net.sides();
        self.net.isolate(i);
        say(format_args!("worker {i} is cut off and shuts down"));
        w.shutdown().await;
        say(format_args!("worker {i} crashed"));
        // The process is gone; the net is as it was.
        self.net.set_sides(sides);
    }

    /// Stops worker `i` cleanly: it tells the group it leaves.
    pub async fn stop(&mut self, i: usize) {
        let w = self.workers[i].take().expect("the worker is up");
        say(format_args!("worker {i} shuts down"));
        w.shutdown().await;
        say(format_args!("worker {i} stopped"));
    }

    /// Starts worker `i` again, with the same key; with its data directory
    /// if `keep_data`, else with an empty one (or none, in a cluster
    /// without data directories).
    pub async fn restart(&mut self, i: usize, keep_data: bool) {
        assert!(self.workers[i].is_none(), "worker {i} is up");
        let with = if keep_data { "with" } else { "without" };
        say(format_args!("worker {i} restarts {with} its data"));
        if !keep_data {
            let _ = std::fs::remove_dir_all(self.data_dir(i));
        }
        self.boot(i).await;
    }

    /// Waits until each worker in `members` sees exactly `members` in its
    /// view: it looks at each one's view again each time it changes, and
    /// says each view it sees.
    pub async fn until_views(&self, members: &[usize]) {
        let ids: Vec<WorkerId> = {
            let mut ids: Vec<WorkerId> = members.iter().map(|&i| self.id(i)).collect();
            ids.sort_unstable();
            ids
        };
        say(format_args!("waits until {members:?} each see {members:?}"));
        for &i in members {
            let w = self.up(i).unwrap_or_else(|| panic!("worker {i} is down"));
            let mut events = w.events();
            let mut seen = w.peers();
            while seen != ids {
                say(format_args!(
                    "worker {i} sees {}, waits for {members:?}",
                    self.names(&seen)
                ));
                seen = match events.recv().await {
                    Ok(Event::ViewChanged(view) | Event::ViewComplete(view)) => {
                        view.members().to_vec()
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => w.peers(),
                    Err(RecvError::Closed) => {
                        panic!("worker {i} stopped before it saw {members:?}")
                    }
                };
            }
        }
        say(format_args!("{members:?} each see {members:?}"));
    }

    /// The indexes of the workers `ids`, for a line of progress; an id of
    /// no worker of this cluster as it is.
    fn names(&self, ids: &[WorkerId]) -> String {
        let names: Vec<String> = ids
            .iter()
            .map(|&id| match self.index_of(id) {
                Some(i) => i.to_string(),
                None => format!("{id:x}"),
            })
            .collect();
        format!("[{}]", names.join(", "))
    }

    /// Waits until worker `i` caught up after a loss of its state
    /// ([`Worker::caught_up`]). A start of it that another start passed
    /// ends ([`Event::Superseded`]), as it may when the workers it joins
    /// through know different earlier starts of it: it is started again,
    /// with its data directory, as a program does.
    pub async fn until_caught_up(&mut self, i: usize) {
        say(format_args!("waits until worker {i} caught up"));
        while !self.worker(i).caught_up().await {
            eprintln!("worker {i}: this start ended before it caught up; starting it again");
            let w = self.workers[i].take().expect("the worker is up");
            w.shutdown().await;
            self.boot(i).await;
        }
        say(format_args!("worker {i} caught up"));
    }

    /// Waits until worker `i` knows it is cut off: it hears none of the
    /// others in its view, so it is degraded and accuses nobody, while the
    /// others may declare it failed.
    pub async fn until_degraded(&self, i: usize) {
        eventually(&format!("worker {i} degraded"), || {
            self.up(i).is_some_and(|w| w.is_degraded())
        })
        .await;
    }
}

/// Writes `line` to the standard error at once, past the test harness's
/// capture, after the name of the thread, which is the test's on the
/// thread that runs it.
pub fn say(line: impl std::fmt::Display) {
    use std::io::Write;
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("-");
    let _ = writeln!(std::io::stderr().lock(), "[{name}] {line}");
}

impl Drop for Cluster {
    /// The workers that are up stop with the test's runtime, which ends
    /// once the test returns.
    fn drop(&mut self) {
        say(format_args!(
            "the cluster ends, with workers {:?} up",
            self.live()
        ));
    }
}

/// Waits until `done` holds, checking it after each short pause; panics
/// after [`PATIENCE`]. Only for a fact that no event of the runtime
/// library tells. Every other wait ends on the event that tells it
/// ([`on_news`], [`on_watch`], a view, an answer).
pub async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let give_up = tokio::time::Instant::now() + PATIENCE;
    say(format_args!("waits for {what}"));
    while !done() {
        assert!(
            tokio::time::Instant::now() < give_up,
            "gave up waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    say(format_args!("saw {what}"));
}

/// Waits until `done` holds, looking again each time `news` wakes its
/// waiters, and at no other time; panics after [`PATIENCE`], which only
/// keeps a broken test from hanging.
pub async fn on_news(what: &str, news: &Notify, mut done: impl FnMut() -> bool) {
    let give_up = tokio::time::Instant::now() + PATIENCE;
    say(format_args!("waits for {what}"));
    loop {
        let woken = news.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        if done() {
            break;
        }
        tokio::select! {
            () = woken => {}
            () = tokio::time::sleep_until(give_up) => panic!("gave up waiting for {what}"),
        }
    }
    say(format_args!("saw {what}"));
}

/// What a watch delivered so far. It holds each key the watch holds now,
/// with its value, and whether the watch was synced, so that it held
/// everything the replica that serves it held when it answered.
#[derive(Debug, Default)]
pub struct Watched {
    /// The keys it holds, and their values.
    pub entries: BTreeMap<Vec<u8>, Value>,
    /// Whether it was synced once.
    pub synced: bool,
}

/// Waits until `done` holds of what `watch` delivered, looking again after
/// each batch it delivers and at no other time, as a program that follows
/// the map does; returns what it delivered. Panics after [`PATIENCE`],
/// which only keeps a broken test from hanging, and if the worker stops.
pub async fn on_watch(
    what: &str,
    watch: &mut Watch,
    mut done: impl FnMut(&Watched) -> bool,
) -> Watched {
    let give_up = tokio::time::Instant::now() + PATIENCE;
    let mut seen = Watched::default();
    say(format_args!("waits for {what}"));
    while !done(&seen) {
        let batch = tokio::time::timeout_at(give_up, watch.next())
            .await
            .unwrap_or_else(|_| panic!("gave up waiting for {what}"))
            .unwrap_or_else(|| panic!("the worker stopped before {what}"));
        seen.synced |= batch.synced;
        for change in batch.changes {
            match change {
                Change::Put { key, value } => seen.entries.insert(key, value.value),
                Change::Removed { key } => seen.entries.remove(&key),
            };
        }
    }
    say(format_args!("saw {what}"));
    seen
}
