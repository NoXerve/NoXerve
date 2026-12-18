//! A world for whole workers: the driver's interfaces over one thread, a
//! clock of its own, and links in memory, all from one seed.
//!
//! The bus of the state machines (`machines/sim.rs`) gives the core its
//! inputs in seeded orders. This world does the same for everything around
//! the core: the readers and writers of the links, the pacers, the writes
//! to storage and the tasks of the programs are tasks of one executor,
//! which draws at each step which of the tasks that can go on does. The
//! clock moves only when none can, to the next time one waits for. So a
//! run of a group of workers is a function of its seed: it can be repeated,
//! and compared with another run of itself.
//!
//! - [`World`] holds the tasks, the clock and the links, and runs a
//!   program's test.
//! - [`Home`] is one start of a worker's process: its tasks, listeners and
//!   links end together when it crashes ([`World::crash`]), while the
//!   files of its machine stay.
//!
//! A link keeps the order of its frames and delivers each after a drawn
//! delay. While two machines are cut off from each other
//! ([`World::cut`]), nothing passes between them; a link that stays cut for
//! [`BREAK`] breaks at both ends, as a link whose peer does not answer.
//! [`World::stall`] holds what goes one way between two machines while the
//! rest passes, and [`World::snap`] loses what is under way between them.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use noxerve_net::{
    Connection, DEFAULT_MAX_FRAME_SIZE, LinkAddr, LinkError, Listener, PeerId, PeerKey,
};
use noxerve_replication::blob::chunk_hash;
use tokio::sync::{Notify, mpsc, oneshot};

use crate::driver::{BoxFuture, Driver, Executor, Link, Platform, Task};
use crate::serve::ServeError;
use crate::starts::Starts;
use crate::storage::{Lock, Storage};
use crate::wire;

/// How long a cut link lasts before it breaks.
const BREAK: Duration = Duration::from_secs(3);

/// A seeded generator (SplitMix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// What happened, for comparing two runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Task `.1` of home `.2` went on, at this time.
    Ran(Duration, u64, u64),
    /// A frame went out on this pipe: see [`trace_of`].
    Sent(Duration, u64, [u8; 8]),
}

/// Whether what goes from the first machine to the second waits from this
/// frame on, which is about to be sent.
type Holds = Box<dyn FnMut(u64, u64, &wire::Frame) -> bool + Send>;

/// Called whenever the clock moves.
type Looks = Box<dyn FnMut() + Send>;

/// A task that is not being run.
struct Waiting {
    home: u64,
    future: BoxFuture<'static, ()>,
}

/// One direction of a link.
struct Pipe {
    /// The machines it goes between.
    ends: (u64, u64),
    /// The homes at its ends, the sender first.
    homes: (u64, u64),
    /// Frames under way, each with the time it arrives.
    frames: VecDeque<(Duration, Bytes)>,
    /// When the last frame arrives.
    last: Duration,
    /// Set once the sender closed it: it ends after its frames.
    ended: bool,
    /// Set once it broke: its frames are lost.
    broken: bool,
    /// Woken at every change.
    moved: Arc<Notify>,
}

/// A listener of the world.
struct Listening {
    home: u64,
    peer: PeerId,
    accepted: mpsc::UnboundedSender<Box<dyn Connection>>,
}

struct State {
    rng: Rng,
    /// The time of the world.
    now: Duration,
    /// The last id given to a task, a wait, a home or a pipe.
    last: u64,
    tasks: BTreeMap<u64, Waiting>,
    /// The tasks that can go on.
    ready: BTreeSet<u64>,
    /// The task being run, its home, and whether it is to end.
    running: Option<(u64, u64, bool)>,
    /// Waits for a time.
    waits: BTreeMap<(Duration, u64), Waker>,
    listeners: BTreeMap<u16, Listening>,
    pipes: BTreeMap<u64, Pipe>,
    /// The pairs of machines cut off from each other, the smaller first.
    cuts: BTreeSet<(u64, u64)>,
    /// From one machine to another: what is sent there waits on its way.
    stalls: BTreeSet<(u64, u64)>,
    /// What a scripted run stalls.
    holds: Option<Holds>,
    /// Someone who looks on, and changes nothing.
    looks: Option<Looks>,
    /// The machine each home runs on.
    machines: BTreeMap<u64, u64>,
    /// The files on each machine.
    files: BTreeMap<u64, BTreeMap<PathBuf, Vec<u8>>>,
    /// The most that work on a machine's disk takes.
    disk: Duration,
    /// The files that are locked, by machine and path.
    locks: BTreeSet<(u64, PathBuf)>,
    /// The homes whose worker was shut down.
    silent: BTreeSet<u64>,
    /// What those did since.
    noise: Vec<String>,
    /// The calls sent without their request, root or mark.
    rootless: Vec<String>,
    steps: Vec<Step>,
}

impl State {
    fn id(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn is_cut(&self, (a, b): (u64, u64)) -> bool {
        self.cuts.contains(&(a.min(b), a.max(b)))
    }

    /// Whether what goes from one machine to the other waits.
    fn is_held(&self, ends: (u64, u64)) -> bool {
        self.is_cut(ends) || self.stalls.contains(&ends)
    }

    /// Notes that `home` did `what`, if its worker was shut down before.
    fn heard(&mut self, home: u64, what: &str) {
        if self.silent.contains(&home) {
            let (now, machine) = (self.now, self.machines[&home]);
            let noise = format!("{now:?}: the worker shut down on machine {machine} {what}");
            self.noise.push(noise);
        }
    }
}

struct Shared {
    /// The instant the world's clock counts from.
    epoch: Instant,
    state: Mutex<State>,
}

/// See the module documentation. Cloning it gives another handle to the
/// same world.
#[derive(Clone)]
pub(crate) struct World(Arc<Shared>);

/// The machine, and the home, of a test's own tasks.
const TEST: u64 = 0;

impl World {
    /// The world of `seed`.
    pub(crate) fn new(seed: u64) -> Self {
        World(Arc::new(Shared {
            epoch: Instant::now(),
            state: Mutex::new(State {
                rng: Rng(seed),
                now: Duration::ZERO,
                last: 0,
                tasks: BTreeMap::new(),
                ready: BTreeSet::new(),
                running: None,
                waits: BTreeMap::new(),
                listeners: BTreeMap::new(),
                pipes: BTreeMap::new(),
                cuts: BTreeSet::new(),
                stalls: BTreeSet::new(),
                holds: None,
                looks: None,
                machines: BTreeMap::from([(TEST, TEST)]),
                files: BTreeMap::new(),
                disk: Duration::from_millis(5),
                locks: BTreeSet::new(),
                silent: BTreeSet::new(),
                noise: Vec::new(),
                rootless: Vec::new(),
                steps: Vec::new(),
            }),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().expect("world lock")
    }

    /// A number below `n`, drawn from the seed.
    pub(crate) fn draw(&self, n: u64) -> u64 {
        self.lock().rng.below(n)
    }

    /// The time of the world.
    pub(crate) fn now(&self) -> Duration {
        self.lock().now
    }

    /// Everything that happened.
    pub(crate) fn steps(&self) -> Vec<Step> {
        self.lock().steps.clone()
    }

    /// The worker of `home` was shut down, while its process goes on: from
    /// now on nothing may come from it ([`World::noise`]).
    pub(crate) fn silence(&self, home: &Home) {
        self.lock().silent.insert(home.id);
    }

    /// What workers that were shut down did since: links they opened or
    /// took, frames they sent, and files they changed.
    pub(crate) fn noise(&self) -> Vec<String> {
        self.lock().noise.clone()
    }

    /// The calls between workers that went out without their request, root
    /// or mark: every link of this world is one between two workers of a
    /// group.
    pub(crate) fn rootless(&self) -> Vec<String> {
        self.lock().rootless.clone()
    }

    /// Ends after `wait` of the world's time.
    pub(crate) fn sleep(&self, wait: Duration) -> Wait {
        self.until(self.now() + wait)
    }

    fn until(&self, at: Duration) -> Wait {
        Wait {
            world: self.clone(),
            at,
            id: None,
        }
    }

    /// Runs `task` beside the test.
    pub(crate) fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        self.add(TEST, Box::pin(task));
    }

    fn add(&self, home: u64, future: BoxFuture<'static, ()>) -> Task {
        let mut s = self.lock();
        let id = s.id();
        s.tasks.insert(id, Waiting { home, future });
        s.ready.insert(id);
        let world = Arc::downgrade(&self.0);
        Task::new(move || {
            if let Some(shared) = world.upgrade() {
                World(shared).end(|task, _| task == id);
            }
        })
    }

    /// Ends the tasks that `which` picks, by id and home.
    fn end(&self, which: impl Fn(u64, u64) -> bool) {
        let mut s = self.lock();
        let ids: Vec<u64> = (s.tasks.iter())
            .filter(|&(&id, t)| which(id, t.home))
            .map(|(&id, _)| id)
            .collect();
        let ended: Vec<Waiting> = ids.iter().filter_map(|id| s.tasks.remove(id)).collect();
        for id in &ids {
            s.ready.remove(id);
        }
        if let Some((id, home, end)) = &mut s.running {
            *end |= which(*id, *home);
        }
        // What a task holds may use the world as it goes.
        drop(s);
        drop(ended);
    }

    /// Runs `test` until it ends, with everything it starts.
    pub(crate) fn run<T: Send + 'static>(
        &self,
        test: impl Future<Output = T> + Send + 'static,
    ) -> T {
        let (done, mut result) = oneshot::channel();
        self.spawn(async move {
            let _ = done.send(test.await);
        });
        loop {
            if let Ok(result) = result.try_recv() {
                return result;
            }
            assert!(self.step(), "nothing is left to do, and the test waits");
        }
    }

    /// Lets one task go on, or, if none can, moves the clock to the next
    /// time one waits for. `false` if none waits for a time either.
    fn step(&self) -> bool {
        let mut s = self.lock();
        if s.ready.is_empty() {
            let Some((&(at, _), _)) = s.waits.first_key_value() else {
                return false;
            };
            let now = s.now.max(at);
            s.now = now;
            let later = s.waits.split_off(&(now, u64::MAX));
            let due = std::mem::replace(&mut s.waits, later);
            drop(s);
            for waker in due.into_values() {
                waker.wake();
            }
            let looks = self.lock().looks.take();
            if let Some(mut looks) = looks {
                looks();
                self.lock().looks = Some(looks);
            }
            return true;
        }
        let n = s.ready.len() as u64;
        let nth = usize::try_from(s.rng.below(n)).expect("a small number");
        let id = *s.ready.iter().nth(nth).expect("a ready task");
        s.ready.remove(&id);
        let Some(mut task) = s.tasks.remove(&id) else {
            return true;
        };
        s.running = Some((id, task.home, false));
        let ran = Step::Ran(s.now, id, task.home);
        s.steps.push(ran);
        drop(s);
        let waker = Waker::from(Arc::new(Wakes {
            id,
            world: Arc::downgrade(&self.0),
        }));
        let ended = (task.future.as_mut())
            .poll(&mut Context::from_waker(&waker))
            .is_ready();
        let mut s = self.lock();
        let (_, _, end) = s.running.take().expect("the running task");
        if ended || end {
            s.ready.remove(&id);
            drop(s);
            drop(task);
        } else {
            s.tasks.insert(id, task);
        }
        true
    }

    /// A start of a process on machine `machine`, whose worker has peer key
    /// `key`. Machines are numbered from 1.
    pub(crate) fn home(&self, machine: u64, key: &PeerKey) -> Home {
        assert_ne!(machine, TEST, "machine 0 is the test's");
        let mut s = self.lock();
        let id = s.id();
        s.machines.insert(id, machine);
        Home {
            world: self.clone(),
            id,
            machine,
            peer: key.peer_id(),
            starts: Arc::default(),
        }
    }

    /// The peer key of machine `machine`, the same in every run.
    pub(crate) fn key(machine: u64) -> PeerKey {
        // The PKCS#8 form of an Ed25519 key, up to the 32 bytes of the key.
        let mut der = vec![
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22,
            0x04, 0x20,
        ];
        let mut rng = Rng(machine);
        for _ in 0..4 {
            der.extend(rng.next().to_be_bytes());
        }
        PeerKey::from_pkcs8_der(&der).expect("a key")
    }

    /// Process `home` ends at once, as when its machine loses power: its
    /// tasks stop where they are, and its links break.
    pub(crate) fn crash(&self, home: &Home) {
        self.end(|_, h| h == home.id);
        let mut s = self.lock();
        s.listeners.retain(|_, l| l.home != home.id);
        drop(s);
        self.break_pipes(|p| p.homes.0 == home.id || p.homes.1 == home.id);
    }

    /// The files that `machine` holds.
    pub(crate) fn files(&self, machine: u64) -> BTreeMap<PathBuf, Vec<u8>> {
        self.lock().files.get(&machine).cloned().unwrap_or_default()
    }

    /// Gives `machine` other files, such as none, or a copy it had.
    pub(crate) fn set_files(&self, machine: u64, files: BTreeMap<PathBuf, Vec<u8>>) {
        self.lock().files.insert(machine, files);
    }

    /// From now on, work on a machine's disk takes up to `most`.
    pub(crate) fn slow_disks(&self, most: Duration) {
        self.lock().disk = most;
    }

    /// Cuts machines `a` and `b` off from each other, until
    /// [`World::heal`].
    pub(crate) fn cut(&self, a: u64, b: u64) {
        let pair = (a.min(b), a.max(b));
        if !self.lock().cuts.insert(pair) {
            return;
        }
        let world = self.clone();
        self.spawn(async move {
            world.sleep(BREAK).await;
            world.break_pipes(|p| (p.ends.0.min(p.ends.1), p.ends.0.max(p.ends.1)) == pair);
        });
    }

    /// Machines `a` and `b` reach each other again.
    pub(crate) fn heal(&self, a: u64, b: u64) {
        let mut s = self.lock();
        s.cuts.remove(&(a.min(b), a.max(b)));
        self.wake(s, |_| true);
    }

    /// For `wait`, what machine `from` sends to machine `to` waits on its
    /// way, and then arrives in order. The other way, and between other
    /// machines, everything passes.
    pub(crate) fn stall(&self, from: u64, to: u64, wait: Duration) {
        if !self.lock().stalls.insert((from, to)) {
            return;
        }
        let world = self.clone();
        self.spawn(async move {
            world.sleep(wait).await;
            let mut s = world.lock();
            s.stalls.remove(&(from, to));
            world.wake(s, |p| p.ends == (from, to));
        });
    }

    /// Calls `looks` whenever the clock moves. It draws nothing from the
    /// seed, so a run goes the same with it and without it.
    pub(crate) fn look(&self, looks: impl FnMut() + Send + 'static) {
        self.lock().looks = Some(Box::new(looks));
    }

    /// Asks `holds` of every frame that is sent, until the next call. If it
    /// says so, what goes the same way waits from that frame on, until
    /// [`World::pass`].
    pub(crate) fn hold(&self, holds: impl FnMut(u64, u64, &wire::Frame) -> bool + Send + 'static) {
        self.lock().holds = Some(Box::new(holds));
    }

    /// From now on, what machine `from` sends to machine `to` waits, until
    /// [`World::pass`].
    pub(crate) fn stop(&self, from: u64, to: u64) {
        self.lock().stalls.insert((from, to));
    }

    /// What waits on its way from machine `from` to machine `to` arrives.
    pub(crate) fn pass(&self, from: u64, to: u64) {
        let mut s = self.lock();
        s.stalls.remove(&(from, to));
        self.wake(s, |p| p.ends == (from, to));
    }

    /// The links between machines `a` and `b` break at once, and what is
    /// under way on them is lost. A new link opens as it did before.
    pub(crate) fn snap(&self, a: u64, b: u64) {
        self.break_pipes(|p| p.ends == (a, b) || p.ends == (b, a));
    }

    /// Breaks the links that `which` picks.
    fn break_pipes(&self, which: impl Fn(&Pipe) -> bool) {
        let mut s = self.lock();
        for p in s.pipes.values_mut().filter(|p| which(p)) {
            p.broken = true;
            p.frames.clear();
        }
        self.wake(s, which);
    }

    /// Wakes the readers of the pipes that `which` picks, once the state is
    /// free.
    fn wake(&self, s: MutexGuard<'_, State>, which: impl Fn(&Pipe) -> bool) {
        let woken: Vec<Arc<Notify>> = (s.pipes.values())
            .filter(|p| which(p))
            .map(|p| p.moved.clone())
            .collect();
        drop(s);
        for moved in woken {
            moved.notify_waiters();
        }
    }
}

/// Wakes a task of a world.
struct Wakes {
    id: u64,
    world: Weak<Shared>,
}

impl Wake for Wakes {
    fn wake(self: Arc<Self>) {
        let Some(shared) = self.world.upgrade() else {
            return;
        };
        let mut s = shared.state.lock().expect("world lock");
        let runs = s.running.is_some_and(|(id, ..)| id == self.id);
        if runs || s.tasks.contains_key(&self.id) {
            s.ready.insert(self.id);
        }
    }
}

/// Ends at a time of the world.
pub(crate) struct Wait {
    world: World,
    at: Duration,
    id: Option<u64>,
}

impl Future for Wait {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let world = self.world.clone();
        let mut s = world.lock();
        if s.now >= self.at {
            return Poll::Ready(());
        }
        let id = *self.id.get_or_insert_with(|| s.id());
        s.waits.insert((self.at, id), cx.waker().clone());
        Poll::Pending
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            let gone = self.world.lock().waits.remove(&(self.at, id));
            drop(gone);
        }
    }
}

/// One start of a worker's process. See the module documentation.
#[derive(Clone)]
pub(crate) struct Home {
    world: World,
    id: u64,
    machine: u64,
    peer: PeerId,
    /// The workers that run in this process.
    starts: Arc<Starts>,
}

impl Home {
    /// The driver of a worker that runs here.
    pub(crate) fn driver(&self) -> Arc<Driver> {
        let here = Arc::new(self.clone());
        Driver::new(here.clone(), here.clone(), here)
    }

    /// A link end over two pipes of this world.
    fn end(&self, peer: PeerId, out: u64, into: u64) -> Box<dyn Connection> {
        Box::new(End {
            world: self.world.clone(),
            peer,
            out,
            into,
        })
    }
}

impl Platform for Home {
    fn now(&self) -> Instant {
        self.world.0.epoch + self.world.now()
    }

    fn sleep_until(&self, at: Instant) -> BoxFuture<'static, ()> {
        // A process wakes a little late.
        let late = Duration::from_micros(self.world.draw(2_000));
        let at = at.saturating_duration_since(self.world.0.epoch) + late;
        Box::pin(self.world.until(at))
    }

    fn storage(&self) -> Arc<dyn Storage> {
        Arc::new(self.clone())
    }

    fn starts(&self) -> Arc<Starts> {
        self.starts.clone()
    }

    fn random(&self, bytes: &mut [u8]) -> std::io::Result<()> {
        let mut s = self.world.lock();
        for chunk in bytes.chunks_mut(8) {
            let word = s.rng.next().to_be_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
        Ok(())
    }
}

/// The files of the home's machine, which outlive its processes.
impl Storage for Home {
    fn read(&self, path: &Path) -> std::io::Result<Option<Vec<u8>>> {
        let s = self.world.lock();
        let files = s.files.get(&self.machine);
        Ok(files.and_then(|f| f.get(path)).cloned())
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let mut s = self.world.lock();
        s.heard(self.id, &format!("wrote {}", path.display()));
        let files = s.files.entry(self.machine).or_default();
        files.insert(path.to_path_buf(), bytes.to_vec());
        Ok(())
    }

    fn remove(&self, path: &Path) -> std::io::Result<()> {
        let mut s = self.world.lock();
        s.heard(self.id, &format!("removed {}", path.display()));
        s.files.entry(self.machine).or_default().remove(path);
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        let mut s = self.world.lock();
        s.heard(self.id, &format!("renamed {}", from.display()));
        let files = s.files.entry(self.machine).or_default();
        // A directory is the files below it.
        let below = |f: &PathBuf| f.starts_with(from);
        let moved: Vec<PathBuf> = files.keys().filter(|f| below(f)).cloned().collect();
        if moved.is_empty() {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        for file in moved {
            let Some(bytes) = files.remove(&file) else {
                continue;
            };
            let below = file.strip_prefix(from).expect("a file below");
            let to = match below.as_os_str().is_empty() {
                true => to.to_path_buf(),
                false => to.join(below),
            };
            files.insert(to, bytes);
        }
        Ok(())
    }

    fn list(&self, path: &Path) -> std::io::Result<Vec<String>> {
        let s = self.world.lock();
        let names: BTreeSet<String> = (s.files.get(&self.machine).into_iter().flatten())
            .filter_map(|(file, _)| {
                let below = file.strip_prefix(path).ok()?;
                let name = below.components().next()?;
                Some(name.as_os_str().to_str()?.to_string())
            })
            .collect();
        Ok(names.into_iter().collect())
    }

    fn lock(&self, path: &Path) -> std::io::Result<Option<Lock>> {
        let file = (self.machine, path.to_path_buf());
        let new = self.world.lock().locks.insert(file.clone());
        Ok(new.then(|| -> Lock {
            Box::new(Locked {
                world: self.world.clone(),
                file,
            })
        }))
    }
}

/// A locked file. The lock ends with the task that keeps it, and so when
/// its process crashes.
struct Locked {
    world: World,
    file: (u64, PathBuf),
}

impl Drop for Locked {
    fn drop(&mut self) {
        self.world.lock().locks.remove(&self.file);
    }
}

impl Executor for Home {
    fn spawn(&self, task: BoxFuture<'static, ()>) -> Task {
        self.world.add(self.id, task)
    }

    fn block(&self, work: Box<dyn FnOnce() + Send>) {
        let most = self.world.lock().disk.as_micros() as u64;
        let takes = Duration::from_micros(self.world.draw(most));
        let wait = self.world.sleep(takes);
        self.world.add(
            self.id,
            Box::pin(async move {
                wait.await;
                work();
            }),
        );
    }
}

impl Link for Home {
    fn listen<'a>(
        &'a self,
        addr: &'a LinkAddr,
    ) -> BoxFuture<'a, Result<Box<dyn Listener>, ServeError>> {
        Box::pin(async move {
            let LinkAddr::Quic { host, port } = addr else {
                return Err(ServeError::Invalid(format!("{addr}: not in this world")));
            };
            let mut s = self.world.lock();
            let port = match *port {
                0 => (1..=u16::MAX)
                    .find(|p| !s.listeners.contains_key(p))
                    .expect("a free port"),
                p => p,
            };
            let (accepted, connections) = mpsc::unbounded_channel();
            let listening = Listening {
                home: self.id,
                peer: self.peer,
                accepted,
            };
            if s.listeners.contains_key(&port) {
                return Err(ServeError::Io(std::io::ErrorKind::AddrInUse.into()));
            }
            s.listeners.insert(port, listening);
            let addr = LinkAddr::Quic {
                host: host.clone(),
                port,
            };
            Ok(Box::new(Accepting {
                world: self.world.clone(),
                home: self.id,
                port,
                addr,
                connections: tokio::sync::Mutex::new(connections),
            }) as Box<dyn Listener>)
        })
    }

    fn connect<'a>(
        &'a self,
        addr: &'a LinkAddr,
    ) -> BoxFuture<'a, Result<Box<dyn Connection>, LinkError>> {
        Box::pin(async move {
            let LinkAddr::Quic { port, .. } = addr else {
                return Err(LinkError::WrongScheme {
                    driver: "world",
                    addr: addr.clone(),
                });
            };
            // One that began before its worker was shut down may still end.
            self.world.lock().heard(self.id, "dialed");
            let takes = Duration::from_micros(1_000 + self.world.draw(20_000));
            self.world.sleep(takes).await;
            let found = {
                let mut s = self.world.lock();
                match s.listeners.get(port) {
                    None => return Err(LinkError::Handshake("nothing listens there".into())),
                    Some(l) => {
                        let (home, peer, accepted) = (l.home, l.peer, l.accepted.clone());
                        s.heard(home, "took a link");
                        let machine = s.machines[&home];
                        (!s.is_cut((self.machine, machine))).then(|| {
                            let (out, into) = (s.id(), s.id());
                            let last = s.now;
                            for (id, ends, homes) in [
                                (out, (self.machine, machine), (self.id, home)),
                                (into, (machine, self.machine), (home, self.id)),
                            ] {
                                s.pipes.insert(
                                    id,
                                    Pipe {
                                        ends,
                                        homes,
                                        frames: VecDeque::new(),
                                        last,
                                        ended: false,
                                        broken: false,
                                        moved: Arc::new(Notify::new()),
                                    },
                                );
                            }
                            (peer, accepted, out, into)
                        })
                    }
                }
            };
            let Some((peer, accepted, out, into)) = found else {
                // Nothing comes back: the driver gives up.
                return std::future::pending().await;
            };
            let there = self.end(self.peer, into, out);
            let here = self.end(peer, out, into);
            match accepted.send(there) {
                Ok(()) => Ok(here),
                Err(_) => Err(LinkError::Closed),
            }
        })
    }
}

/// A listener's connections.
struct Accepting {
    world: World,
    home: u64,
    port: u16,
    addr: LinkAddr,
    connections: tokio::sync::Mutex<mpsc::UnboundedReceiver<Box<dyn Connection>>>,
}

#[async_trait]
impl Listener for Accepting {
    fn local_addr(&self) -> LinkAddr {
        self.addr.clone()
    }

    async fn accept(&self) -> Result<Box<dyn Connection>, LinkError> {
        let next = self.connections.lock().await.recv().await;
        next.ok_or(LinkError::Closed)
    }
}

impl Drop for Accepting {
    fn drop(&mut self) {
        let mut s = self.world.lock();
        let mine = |l: &Listening| l.home == self.home;
        let gone = match s.listeners.get(&self.port) {
            Some(l) if mine(l) => s.listeners.remove(&self.port),
            _ => None,
        };
        drop(s);
        drop(gone);
    }
}

/// One end of a link.
struct End {
    world: World,
    peer: PeerId,
    out: u64,
    into: u64,
}

impl End {
    /// Closes the link: what was sent still arrives; nothing more does.
    fn shut(&self) {
        let mut s = self.world.lock();
        for id in [self.out, self.into] {
            s.pipes.get_mut(&id).expect("a pipe").ended = true;
        }
        s.pipes.get_mut(&self.into).expect("a pipe").frames.clear();
        let moved = [self.out, self.into].map(|id| s.pipes[&id].moved.clone());
        drop(s);
        for moved in moved {
            moved.notify_waiters();
        }
    }
}

/// How the frame in `bytes` begins, for a message.
fn head_of(bytes: &[u8]) -> String {
    match wire::decode(bytes) {
        Ok(frame) => format!("{frame:?}").chars().take(160).collect(),
        Err(_) => "bytes that are no frame".into(),
    }
}

/// What a run remembers of a frame: the hash of its bytes; of a relayed
/// session's bytes, which its fresh keys make different in every run, how
/// many there are.
fn trace_of(frame: &[u8]) -> [u8; 8] {
    let mut trace = [0; 8];
    match wire::decode(frame) {
        Ok(wire::Frame::RelayData(data)) => trace = (data.data.len() as u64).to_be_bytes(),
        _ => trace.copy_from_slice(&chunk_hash(frame)[..8]),
    }
    trace
}

/// What a reader finds.
enum Found {
    Frame(Bytes),
    /// The next frame arrives at this time.
    Later(Duration),
    /// Nothing is under way, or nothing passes.
    Nothing,
    Over(Result<Option<Bytes>, LinkError>),
}

#[async_trait]
impl Connection for End {
    fn peer_id(&self) -> PeerId {
        self.peer
    }

    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        if frame.len() > DEFAULT_MAX_FRAME_SIZE {
            return Err(LinkError::FrameTooLarge {
                size: frame.len(),
                max: DEFAULT_MAX_FRAME_SIZE,
            });
        }
        let moved = {
            let mut s = self.world.lock();
            let now = s.now;
            let takes = Duration::from_micros(100 + s.rng.below(10_000));
            s.steps.push(Step::Sent(now, self.out, trace_of(&frame)));
            if let Ok(wire::Frame::Call(call)) = wire::decode(&frame)
                && (call.request.is_none() || call.root.is_none() || call.mark.is_none())
            {
                let (from, to) = s.pipes[&self.out].ends;
                let what = format!("{now:?}: machine {from} calls {} on {to}", call.function);
                s.rootless.push(what);
            }
            let what = head_of(&frame);
            let pipe = &s.pipes[&self.out];
            if pipe.ended || pipe.broken {
                return Err(LinkError::Closed);
            }
            let (from, to) = pipe.ends;
            if let Some(mut holds) = s.holds.take() {
                if wire::decode(&frame).is_ok_and(|f| holds(from, to, &f)) {
                    s.stalls.insert((from, to));
                }
                s.holds = Some(holds);
            }
            let pipe = s.pipes.get_mut(&self.out).expect("a pipe");
            pipe.last = pipe.last.max(now + takes);
            pipe.frames.push_back((pipe.last, frame));
            let (home, moved) = (pipe.homes.0, pipe.moved.clone());
            s.heard(home, &format!("sent {what}"));
            moved
        };
        moved.notify_waiters();
        Ok(())
    }

    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        loop {
            let moved = self.world.lock().pipes[&self.into].moved.clone();
            let changed = moved.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let found = {
                let mut s = self.world.lock();
                let (now, held) = (s.now, s.is_held(s.pipes[&self.into].ends));
                let pipe = s.pipes.get_mut(&self.into).expect("a pipe");
                match pipe.frames.front() {
                    _ if pipe.broken => Found::Over(Err(LinkError::Closed)),
                    _ if held => Found::Nothing,
                    Some(&(at, _)) if at <= now => {
                        Found::Frame(pipe.frames.pop_front().expect("a frame").1)
                    }
                    Some(&(at, _)) => Found::Later(at),
                    None if pipe.ended => Found::Over(Ok(None)),
                    None => Found::Nothing,
                }
            };
            match found {
                Found::Frame(frame) => return Ok(Some(frame)),
                Found::Over(end) => return end,
                Found::Nothing => changed.await,
                Found::Later(at) => {
                    let arrives = self.world.until(at);
                    tokio::select! {
                        biased;
                        () = changed => {}
                        () = arrives => {}
                    }
                }
            }
        }
    }

    async fn close(&self) {
        self.shut();
    }
}

impl Drop for End {
    fn drop(&mut self) {
        self.shut();
    }
}

#[cfg(test)]
mod growths;
#[cfg(test)]
mod tests;
