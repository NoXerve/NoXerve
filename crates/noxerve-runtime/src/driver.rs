//! The driver: the only code of a worker that acts on the process.
//!
//! The state machines of the core (docs/architecture.md, "The
//! deterministic core") read nothing but their inputs. The driver turns
//! what happens to the process into those inputs, and acts on what they
//! give, through four interfaces, so that the same core runs on an
//! operating system and in a simulation:
//!
//! - [`Platform`]: the clock the pacer reads, the stable storage, and the
//!   randomness for keys.
//! - [`Link`]: listening on addresses, and opening links by address.
//! - [`Engine`]: running the calls of a hosted component.
//! - [`Executor`]: running tasks.
//!
//! The driver keeps the pacer, the worker's one timer: it ticks every
//! [`PACE`], and every wait of the worker is a count of its ticks. A
//! [`Deadline`] is the tick at which a wait ends, so the time a call or an
//! attempt may take is a count of ticks too; only at the wire is it a
//! duration again.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use noxerve_net::{Connection, LinkAddr, LinkError, Listener, PeerKey, QuicLink};
use tokio::sync::{oneshot, watch};

use crate::machines::pacer::{self, PACE};
use crate::serve::ServeError;
use crate::starts::Starts;
use crate::storage::{Files, Storage};

/// A future the driver's interfaces give.
pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The ticks of the pacer that opening a link may take before the attempt
/// fails (3 s at the pace).
pub(crate) const DIAL_TICKS: u64 = 300;

/// The clock the pacer reads, the stable storage, and the randomness for
/// keys.
pub(crate) trait Platform: Send + Sync + 'static {
    /// The clock: only the pacer, and the driver's measures of how long a
    /// call took, read it.
    fn now(&self) -> Instant;
    /// Ends at `at` on this clock.
    fn sleep_until(&self, at: Instant) -> BoxFuture<'static, ()>;
    /// Ends after `wait` on this clock: for the driver's own waits on the
    /// process, such as letting the last frames go out before a link
    /// closes.
    fn sleep(&self, wait: Duration) -> BoxFuture<'static, ()> {
        self.sleep_until(self.now() + wait)
    }
    /// Where the files of the worker's data directory are.
    fn storage(&self) -> Arc<dyn Storage>;
    /// The workers that run in this process.
    fn starts(&self) -> Arc<Starts>;
    /// Fills `bytes` with randomness, for keys and incarnations the core
    /// does not have yet.
    fn random(&self, bytes: &mut [u8]) -> std::io::Result<()>;
}

/// Listening on addresses, and opening links by address.
pub(crate) trait Link: Send + Sync + 'static {
    /// Listens on `addr`.
    fn listen<'a>(
        &'a self,
        addr: &'a LinkAddr,
    ) -> BoxFuture<'a, Result<Box<dyn Listener>, ServeError>>;

    /// Listens with QUIC on `socket`, a UDP socket the program bound.
    fn listen_on(&self, socket: std::net::UdpSocket) -> Result<Box<dyn Listener>, ServeError> {
        let _ = socket;
        Err(ServeError::Invalid(
            "this system cannot listen on a socket the program bound".into(),
        ))
    }

    /// Opens a link to `addr`, however long that takes: the driver bounds
    /// it by [`DIAL_TICKS`].
    fn connect<'a>(
        &'a self,
        addr: &'a LinkAddr,
    ) -> BoxFuture<'a, Result<Box<dyn Connection>, LinkError>>;
}

/// Running the calls of a hosted component.
pub(crate) trait Engine: Send + Sync + 'static {
    /// What the engine runs, compiled.
    type Component: Send + Sync;
    /// An error of the engine.
    type Error;
    /// Compiles a component for a package at API level `level`.
    fn compile(
        &self,
        wasm: &[u8],
        level: noxerve_version::ApiLevel,
    ) -> Result<Self::Component, Self::Error>;
}

/// A task the executor runs, to stop it.
pub(crate) struct Task(Box<dyn Fn() + Send + Sync>);

impl Task {
    /// A task that `stop` stops.
    pub(crate) fn new(stop: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Box::new(stop))
    }

    /// Stops the task.
    pub(crate) fn abort(&self) {
        (self.0)();
    }
}

/// Running tasks.
pub(crate) trait Executor: Send + Sync + 'static {
    /// Runs `task` until it ends or is aborted.
    fn spawn(&self, task: BoxFuture<'static, ()>) -> Task;
    /// Runs `work`, which blocks its thread (file reads and writes, long
    /// hashing), where that holds up no task.
    fn block(&self, work: Box<dyn FnOnce() + Send>);
}

/// The operating system's files, randomness and clock, through tokio's
/// clock.
pub(crate) struct OsPlatform;

impl Platform for OsPlatform {
    fn now(&self) -> Instant {
        tokio::time::Instant::now().into_std()
    }

    fn sleep_until(&self, at: Instant) -> BoxFuture<'static, ()> {
        Box::pin(tokio::time::sleep_until(at.into()))
    }

    fn storage(&self) -> Arc<dyn Storage> {
        Arc::new(Files)
    }

    fn starts(&self) -> Arc<Starts> {
        static STARTS: OnceLock<Arc<Starts>> = OnceLock::new();
        STARTS.get_or_init(Arc::default).clone()
    }

    fn random(&self, bytes: &mut [u8]) -> std::io::Result<()> {
        use ring::rand::{SecureRandom, SystemRandom};
        SystemRandom::new()
            .fill(bytes)
            .map_err(|_| std::io::Error::other("the operating system gave no random bytes"))
    }
}

/// The link drivers of `noxerve-net`: QUIC, and Unix sockets where there
/// are some.
pub(crate) struct OsLinks {
    key: Arc<PeerKey>,
    quic: OnceLock<Arc<QuicLink>>,
}

impl OsLinks {
    /// The link drivers, for a worker with peer key `key`.
    pub(crate) fn new(key: Arc<PeerKey>) -> Self {
        Self {
            key,
            quic: OnceLock::new(),
        }
    }
}

impl Link for OsLinks {
    fn listen<'a>(
        &'a self,
        addr: &'a LinkAddr,
    ) -> BoxFuture<'a, Result<Box<dyn Listener>, ServeError>> {
        Box::pin(crate::serve::listen(self.key.clone(), addr))
    }

    fn listen_on(&self, socket: std::net::UdpSocket) -> Result<Box<dyn Listener>, ServeError> {
        Ok(QuicLink::new(&self.key)?.listen_on(socket)?)
    }

    fn connect<'a>(
        &'a self,
        addr: &'a LinkAddr,
    ) -> BoxFuture<'a, Result<Box<dyn Connection>, LinkError>> {
        Box::pin(async move {
            match addr {
                LinkAddr::Quic { .. } => {
                    let quic = match self.quic.get() {
                        Some(q) => q.clone(),
                        None => {
                            let q = Arc::new(QuicLink::new(&self.key)?);
                            self.quic.get_or_init(|| q).clone()
                        }
                    };
                    noxerve_net::Link::connect(&*quic, addr, None).await
                }
                #[cfg(unix)]
                LinkAddr::Unix { .. } => {
                    noxerve_net::Link::connect(
                        &noxerve_net::UnixLink::new(self.key.clone()),
                        addr,
                        None,
                    )
                    .await
                }
                #[allow(unreachable_patterns)]
                other => Err(LinkError::WrongScheme {
                    driver: "this system",
                    addr: other.clone(),
                }),
            }
        })
    }
}

/// Tokio's executor.
pub(crate) struct Tokio;

impl Executor for Tokio {
    fn spawn(&self, task: BoxFuture<'static, ()>) -> Task {
        let handle = tokio::spawn(task).abort_handle();
        Task::new(move || handle.abort())
    }

    fn block(&self, work: Box<dyn FnOnce() + Send>) {
        tokio::task::spawn_blocking(work);
    }
}

/// A task whose result someone waits for. Dropped before it ends, it stops.
pub(crate) struct Running<T> {
    task: Task,
    result: oneshot::Receiver<T>,
}

impl<T> Running<T> {
    /// What the task gave; `None` if it panicked.
    pub(crate) async fn join(mut self) -> Option<T> {
        self.ended().await
    }

    /// [`Self::join`], for a caller that may stop waiting and come back.
    /// It ends once.
    pub(crate) async fn ended(&mut self) -> Option<T> {
        (&mut self.result).await.ok()
    }

    /// Stops the task, and returns once it runs no more: what it gave, if
    /// it ended first.
    pub(crate) async fn stop(self) -> Option<T> {
        self.task.abort();
        self.join().await
    }
}

impl<T> Drop for Running<T> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// When something began, for a measure of how long it took
/// ([`Driver::since`]), such as the load that calls give a worker.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Moment(Instant);

/// The tick of the pacer at which a wait ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Deadline(u64);

impl Deadline {
    /// The tick at which it passes, as the state machines count.
    pub(crate) fn tick(self) -> u64 {
        self.0
    }
}

/// A wait reached its deadline first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Elapsed;

/// Opening a link failed.
#[derive(Debug)]
pub(crate) enum DialError {
    /// The link driver failed.
    Link(LinkError),
    /// It did not open within [`DIAL_TICKS`].
    Timeout,
}

/// What the pacer does on each tick, once the worker starts: `false` once
/// there is nothing left to drive.
type OnTick = Box<dyn FnMut() -> bool + Send>;

/// One worker's driver. See the module documentation.
pub(crate) struct Driver {
    platform: Arc<dyn Platform>,
    links: Arc<dyn Link>,
    executor: Arc<dyn Executor>,
    /// The ticks of the pacer so far.
    paced: watch::Sender<u64>,
    /// Set once the pacer runs.
    pacing: AtomicBool,
    /// Set once the worker leaves: waits for ticks end at once.
    stopping: AtomicBool,
    /// What each tick drives, once the worker starts.
    on_tick: Mutex<Option<OnTick>>,
    /// Set while a test holds the pacer: no tick counts, and none drives
    /// anything, so that no deadline passes until the test lets go.
    #[cfg(test)]
    held: AtomicBool,
}

impl Driver {
    /// A driver over these interfaces.
    pub(crate) fn new(
        platform: Arc<dyn Platform>,
        links: Arc<dyn Link>,
        executor: Arc<dyn Executor>,
    ) -> Arc<Self> {
        Arc::new(Self {
            platform,
            links,
            executor,
            paced: watch::Sender::new(0),
            pacing: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            on_tick: Mutex::new(None),
            #[cfg(test)]
            held: AtomicBool::new(false),
        })
    }

    /// Holds the pacer while `held`: its ticks do not count, so no
    /// deadline of this worker passes meanwhile. A test holds it to order
    /// what it waits for before a deadline, and lets go to let the
    /// deadline pass.
    #[cfg(test)]
    pub(crate) fn hold(&self, held: bool) {
        self.held.store(held, Ordering::SeqCst);
    }

    /// The driver of a worker on this operating system, with peer key
    /// `key`.
    pub(crate) fn os(key: Arc<PeerKey>) -> Arc<Self> {
        Self::new(
            Arc::new(OsPlatform),
            Arc::new(OsLinks::new(key)),
            Arc::new(Tokio),
        )
    }

    /// The platform.
    pub(crate) fn platform(&self) -> &dyn Platform {
        &*self.platform
    }

    /// The platform, for what outlives the driver.
    pub(crate) fn shared_platform(&self) -> Arc<dyn Platform> {
        self.platform.clone()
    }

    /// Runs `task` on the executor.
    pub(crate) fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) -> Task {
        // A task that an operation starts continues the operation's stack
        // for the depth check.
        #[cfg(test)]
        let task = crate::depth::traced(task);
        self.executor.spawn(Box::pin(task))
    }

    /// Runs `task` on the executor, for the caller to wait for its result.
    pub(crate) fn run<T: Send + 'static>(
        &self,
        task: impl Future<Output = T> + Send + 'static,
    ) -> Running<T> {
        let (done, result) = oneshot::channel();
        let task = self.spawn(async move {
            let _ = done.send(task.await);
        });
        Running { task, result }
    }

    /// Runs `work`, which blocks its thread, and waits for its result. It
    /// begins at once, and runs to its end also if nobody waits. Fails if
    /// it panicked.
    pub(crate) fn block<T, F>(
        &self,
        work: F,
    ) -> impl Future<Output = std::io::Result<T>> + Send + use<T, F>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let (done, result) = oneshot::channel();
        self.executor.block(Box::new(move || {
            let _ = done.send(work());
        }));
        async move {
            result
                .await
                .map_err(|_| std::io::Error::other("a task on the storage panicked"))
        }
    }

    /// Hands the pacer's ticks to `on_tick` from now on, and runs the
    /// pacer if it does not run yet. Before, its ticks only count, so that
    /// the waits of a program that calls from its start end.
    pub(crate) fn drive(self: &Arc<Self>, on_tick: impl FnMut() -> bool + Send + 'static) {
        let before = (self.on_tick.lock())
            .expect("pacer lock")
            .replace(Box::new(on_tick));
        // Dropped with the lock released.
        drop(before);
        self.pace();
    }

    /// This moment.
    pub(crate) fn moment(&self) -> Moment {
        Moment(self.platform.now())
    }

    /// How long ago `moment` was.
    pub(crate) fn since(&self, moment: Moment) -> Duration {
        self.platform.now().saturating_duration_since(moment.0)
    }

    /// The worker leaves: every wait for ticks ends, and reports it.
    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        self.paced.send_modify(|_| {});
    }

    /// Whether the worker left.
    pub(crate) fn stopped(&self) -> bool {
        self.stopping.load(Ordering::Relaxed)
    }

    /// Runs the pacer, once: one tick per [`PACE`], on an anchored
    /// schedule. A wake that comes late gives the ticks that fell due
    /// meanwhile, up to [`pacer::CATCH_UP`], so that the rounds keep their
    /// pace on a coarse timer.
    fn pace(self: &Arc<Self>) {
        if self.pacing.swap(true, Ordering::Relaxed) {
            return;
        }
        let driver: Weak<Self> = Arc::downgrade(self);
        let platform = self.platform.clone();
        self.executor.spawn(Box::pin(async move {
            let mut next = platform.now();
            let mut given = 0;
            loop {
                if given == 0 {
                    platform.sleep_until(next).await;
                    let behind = platform.now().saturating_duration_since(next);
                    let fell;
                    (given, fell) = pacer::due(behind);
                    next += PACE * u32::try_from(fell).unwrap_or(u32::MAX);
                }
                given -= 1;
                // Frames that arrived before the tick go first: the link
                // tasks that are ready run before it, so that a process
                // that was paused hears the answers that waited.
                tokio::task::yield_now().await;
                let Some(d) = driver.upgrade() else { break };
                #[cfg(test)]
                if d.held.load(Ordering::SeqCst) {
                    continue;
                }
                d.paced.send_modify(|n| *n += 1);
                // Called with the lock released: a tick starts tasks, and
                // what one holds may take locks as it drops.
                let taken = d.on_tick.lock().expect("pacer lock").take();
                if let Some(mut f) = taken {
                    let goes_on = f();
                    let mut on_tick = d.on_tick.lock().expect("pacer lock");
                    // Nothing left to drive, the ticks only count again;
                    // and `drive` may have handed them to another since.
                    if goes_on && on_tick.is_none() {
                        *on_tick = Some(f);
                    } else {
                        drop(on_tick);
                        drop(f);
                    }
                }
            }
        }));
    }

    /// The count of the pacer's ticks, to wait on.
    pub(crate) fn pacer(self: &Arc<Self>) -> watch::Receiver<u64> {
        self.pace();
        self.paced.subscribe()
    }

    /// The ticks so far.
    pub(crate) fn now(&self) -> u64 {
        *self.paced.borrow()
    }

    /// Waits for `n` ticks of the pacer: `true`, or `false` as soon as the
    /// worker leaves.
    pub(crate) async fn ticks(self: &Arc<Self>, n: u64) -> bool {
        let mut pacer = self.pacer();
        let until = pacer.borrow_and_update().saturating_add(n);
        while !self.stopped() && *pacer.borrow_and_update() < until {
            if pacer.changed().await.is_err() {
                break;
            }
        }
        !self.stopped()
    }

    /// The deadline `wait` from now, rounded up to whole ticks: a wait of
    /// zero has passed already.
    pub(crate) fn deadline(&self, wait: Duration) -> Deadline {
        let ticks = wait.as_nanos().div_ceil(PACE.as_nanos());
        Deadline(
            self.now()
                .saturating_add(u64::try_from(ticks).unwrap_or(u64::MAX)),
        )
    }

    /// The deadline `ticks` ticks of the pacer from now.
    pub(crate) fn after(&self, ticks: u64) -> Deadline {
        Deadline(self.now().saturating_add(ticks))
    }

    /// Whether `deadline` passed.
    pub(crate) fn passed(&self, deadline: Deadline) -> bool {
        self.now() >= deadline.0
    }

    /// The time left before `deadline`, as the wire carries it.
    pub(crate) fn left(&self, deadline: Deadline) -> Duration {
        PACE * u32::try_from(deadline.0.saturating_sub(self.now())).unwrap_or(u32::MAX)
    }

    /// Ends when `deadline` passes.
    pub(crate) async fn until(self: &Arc<Self>, deadline: Deadline) {
        let mut pacer = self.pacer();
        while *pacer.borrow_and_update() < deadline.0 {
            if pacer.changed().await.is_err() {
                return;
            }
        }
    }

    /// Runs `f` until it ends, or until `deadline` passes.
    pub(crate) async fn within<F: Future>(
        self: &Arc<Self>,
        deadline: Deadline,
        f: F,
    ) -> Result<F::Output, Elapsed> {
        tokio::select! {
            biased;
            out = f => Ok(out),
            () = self.until(deadline) => Err(Elapsed),
        }
    }

    /// Listens on `addr` through the [`Link`] interface.
    pub(crate) async fn listen(&self, addr: &LinkAddr) -> Result<Box<dyn Listener>, ServeError> {
        self.links.listen(addr).await
    }

    /// Listens with QUIC on `socket`, a UDP socket the program bound.
    pub(crate) fn listen_on(
        &self,
        socket: std::net::UdpSocket,
    ) -> Result<Box<dyn Listener>, ServeError> {
        self.links.listen_on(socket)
    }

    /// Opens a link to `addr` through the [`Link`] interface, within
    /// [`DIAL_TICKS`] ticks of the pacer.
    pub(crate) async fn dial(
        self: &Arc<Self>,
        addr: &LinkAddr,
    ) -> Result<Box<dyn Connection>, DialError> {
        let deadline = self.after(DIAL_TICKS);
        match self.within(deadline, self.links.connect(addr)).await {
            Ok(Ok(conn)) => Ok(conn),
            Ok(Err(e)) => Err(DialError::Link(e)),
            Err(Elapsed) => Err(DialError::Timeout),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_deadline_passes_after_its_ticks() {
        let driver = Driver::os(Arc::new(PeerKey::generate().unwrap()));
        let deadline = driver.deadline(Duration::from_millis(95));
        assert_eq!(driver.left(deadline), Duration::from_millis(100));
        assert!(!driver.passed(deadline));
        assert_eq!(
            driver.within(deadline, std::future::pending::<()>()).await,
            Err(Elapsed)
        );
        assert!(driver.passed(deadline));
        assert_eq!(driver.left(deadline), Duration::ZERO);
    }

    #[tokio::test]
    async fn waits_for_ticks_end_when_the_worker_leaves() {
        let driver = Driver::os(Arc::new(PeerKey::generate().unwrap()));
        assert!(driver.ticks(3).await);
        let d = driver.clone();
        let wait = tokio::spawn(async move { d.ticks(1_000_000).await });
        driver.ticks(1).await;
        driver.stop();
        assert!(!wait.await.unwrap());
    }

    #[tokio::test]
    async fn each_tick_goes_to_what_the_driver_drives_until_it_is_done() {
        // Counting the ticks it gave, and dropping it once it is done.
        let driver = Driver::os(Arc::new(PeerKey::generate().unwrap()));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut n = 0;
        driver.drive(move || {
            n += 1;
            tx.send(n).unwrap();
            n < 3
        });
        for want in 1..=3 {
            assert_eq!(rx.recv().await, Some(want));
        }
        assert_eq!(rx.recv().await, None);
    }
}
