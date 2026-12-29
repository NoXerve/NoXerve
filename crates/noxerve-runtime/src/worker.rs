//! Embedding a worker: the API a program uses to become a worker of a
//! service.
//!
//! A program builds a [`Worker`] with [`Worker::builder`]: its peer key, its
//! service, where it listens, which members it joins through, what it
//! presents for admission, how it decides admission of others, and what
//! answers calls. The calls are answered either by native Rust functions
//! ([`Functions`]) or by a hosted WebAssembly component ([`Wasm`]).
//!
//! ```no_run
//! use noxerve_runtime::{Event, Functions, SharedSecret, Worker, Reply, Value};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let functions = Functions::new().add("greet.echo", |req| async move {
//!     Ok(Reply::new(req.arg(0)?.clone()))
//! });
//! // 32 random bytes that every worker of the group, and each client it
//! // admits, has in this file.
//! let secret = SharedSecret::new(std::fs::read("greeter.secret")?)?;
//! let worker = Worker::builder("org.example.greeter")
//!     .key_file("greeter.key")
//!     .listen("quic://0.0.0.0:43100")
//!     .advertise("quic://192.168.1.11:43100")
//!     .join("quic://192.168.1.10:43100")
//!     .admit_shared_secret(secret)
//!     .detail("name", "office")
//!     .map("visitors")
//!     .on_event(|e| {
//!         if let Event::Joined(peer) = e {
//!             println!("{} joined", peer.worker);
//!         }
//!     })
//!     .functions(functions)
//!     .start()
//!     .await?;
//! for peer in worker.peers() {
//!     if peer != worker.id() {
//!         let reply = worker
//!             .call(peer, "greet.echo", vec![Value::Text("hi".into())], vec![])
//!             .await?;
//!         println!("{peer}: {:?}", reply.value);
//!     }
//! }
//! worker.shutdown().await;
//! # Ok(())
//! # }
//! ```
//!
//! Joining follows these steps. The worker listens first, and answers those
//! that ask it from then on. It asks several of its join addresses at once,
//! in random order, so that newcomers spread over the members, and the first
//! admission wins. The member that answers runs its program's admission
//! decision on the newcomer's credential and detail, and either admits it,
//! with what it needs to start ([`Admitted`]: its worker id, the member's
//! view and the group's placement seed), or refuses it with a reason
//! ([`JoinError::Refused`]). A worker that is joining itself says so, and
//! the newcomer waits for its answer; when nobody can admit any of them,
//! each does what its [`Founding`] says. An admitted newcomer then joins the
//! group's gossip membership through that member, and the others learn about
//! it from gossip. Every member runs its own
//! admission decision again on every link a peer opens to it, so the
//! decision is local to each member and needs no agreement.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use noxerve_datatype::{CallableIndex, Value};
use noxerve_net::{LinkAddr, LocalPeer, PeerKey};
use noxerve_pkg::{Law, Manifest, StateKind, Who};
use noxerve_placement::balance::LoadConfig;
use noxerve_placement::{View, WorkerId};
use tokio::sync::{OnceCell, broadcast, mpsc, oneshot, watch};
use wasmtime::component::Component;

use crate::blob::{Blob, BlobOptions, BlobRt};
use crate::callables::{CallableRef, Handle};
use crate::credentials::{Access, Caller, Credentials};
use crate::effects::EffectKey;
use crate::hold::{Hold, HoldOptions, HoldRt};
use crate::host::{Host, Hosted, HostedConfig};
use crate::incarnation::KnownStarts;
use crate::joining::{self, Door, Joined};
use crate::lend::Lending;
use crate::mesh::leave::Handover;
use crate::mesh::relay::RelayLimits;
use crate::mesh::{Answer, CALL_DEADLINE, Events, Mesh, MeshConfig, Origin};
use crate::packages::Installed;
use crate::secret::SharedSecret;
use crate::serve::{self, Job};
use crate::starts::{self, Claim, Kept};
use crate::storage::{OfStart, StoragePath};
use crate::watch::{Cursor, Watch};
use crate::wire::{self, Admitted, Failure, FailureKind, Stored};

mod admission;
mod callable;
mod error;
mod founder;
mod stop;

pub(crate) use admission::Admit;
pub use admission::{Decision, Presented, Role, admit_by_credential, admit_by_shared_secret};
pub use callable::Callable;
pub use error::{JoinError, WorkerError};
pub use founder::{Founder, Founding};
pub use stop::Drained;

/// Facts about a worker for people and programs, such as its name. The
/// group gossips them; every member sees them in [`PeerInfo::detail`].
pub type Detail = BTreeMap<String, String>;

/// The event callback a program gives a worker.
pub(crate) type OnEvent = Arc<dyn Fn(&Event) + Send + Sync>;

/// What the group knows about a worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerInfo {
    /// Its worker id.
    pub worker: WorkerId,
    /// Where it can be reached; the first address is its member address.
    pub addrs: Vec<String>,
    /// Its detail.
    pub detail: Detail,
    /// The node it runs on, as its host names it; `None` if the host did
    /// not say.
    pub node: Option<String>,
    /// How it is doing.
    pub health: Health,
}

/// How a worker is doing, as it announces to its group. Keyed work goes to
/// serving workers first, then to degraded ones, then to draining ones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Health {
    /// It takes work as usual.
    #[default]
    Serving,
    /// It runs, but something is wrong, so it gets keyed work only when no
    /// serving worker is left.
    Degraded,
    /// It is about to leave: it finishes the calls it runs and gets new
    /// keyed work only when no other worker is left.
    Draining,
}

/// How a worker left the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gone {
    /// It said it was leaving.
    Left,
    /// It stopped answering, and the group declared it failed.
    Failed,
}

/// Something that changed in the group, as this worker sees it.
///
/// More events may come: a match on it needs an arm for the others.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// A worker entered the view.
    Joined(PeerInfo),
    /// A worker announced new addresses or a new detail.
    Updated(PeerInfo),
    /// A worker left the view.
    Left {
        /// Its worker id.
        worker: WorkerId,
        /// How.
        how: Gone,
    },
    /// The view changed: who is in the group now.
    ViewChanged(View),
    /// The worker's first view is complete: it holds every member the
    /// join answer named that is still alive, and gossip has settled. It
    /// comes once per worker, before or after the [`Event::ViewChanged`]
    /// events of joining. See [`Worker::view_complete`].
    ViewComplete(View),
    /// This worker is restored: it knows all that it has to know of keyed
    /// state with `linearizable` consistency and of holds, also after it
    /// lost its state. It comes once per worker. See [`Worker::restored`].
    Restored,
    /// The worker could not do something, and goes on: run a call that
    /// trapped, store a value, or send a message too large for a frame.
    Fault(String),
    /// Another worker knows a later start of this worker id. This start has
    /// stopped: shut it down, and start the worker again. Its state is of a
    /// line of starts that was passed, such as one restored from a backup.
    /// The next start moves it to `passed/` in the data directory, takes a
    /// later incarnation, and recovers as a worker that lost its state.
    Superseded {
        /// The incarnation of the later start.
        incarnation: noxerve_replication::Incarnation,
    },
    /// The start that admitted this worker went away before the worker had
    /// its group's list, which only a worker in the group gives, and the
    /// worker could not join again: no member admits it, and its
    /// [`Founding`] says to fail, or a member refused it. This start has
    /// stopped: shut it down, and start the worker again.
    JoinFailed {
        /// Why, as [`JoinError`] says it.
        reason: String,
    },
    /// This worker, set to found, waits to start a group on this start: see
    /// [`Founder`]. It comes again when what it waits on changes, before
    /// the worker runs through [`WorkerBuilder::on_event`] alone.
    FoundingWaits {
        /// Its worker id.
        worker: WorkerId,
        /// Its incarnation.
        incarnation: noxerve_replication::Incarnation,
    },
}

/// A call or an invocation that a native function answers.
pub struct Request {
    /// The worker that runs it, to call others or open state.
    pub worker: Worker,
    /// The arguments, one per parameter; an invocation of a callable has
    /// one.
    pub args: Vec<Value>,
    /// The callables the arguments refer to: [`Value::Callable`] `i` is
    /// `callables[i]`.
    pub callables: Vec<Callable>,
    /// Who the caller's process is, according to the kernel, for a call
    /// from a client connected directly to this worker over a Unix socket;
    /// `None` for every other call, including calls forwarded by another
    /// worker.
    pub local: Option<LocalPeer>,
    caller: Option<Arc<Caller>>,
}

impl Request {
    /// Who made the call, as the caller's credential says, once the runtime
    /// library checked it against the worker's [`Credentials`]; `None` for
    /// a caller that presented none, for a worker without credentials,
    /// and for an invocation of a callable, which needs none.
    pub fn caller(&self) -> Option<&Caller> {
        self.caller.as_deref()
    }

    /// Argument `i`.
    pub fn arg(&self, i: usize) -> Result<&Value, Failure> {
        self.args.get(i).ok_or_else(|| {
            Failure::new(
                FailureKind::Invalid,
                format!("expected at least {} argument(s)", i + 1),
            )
        })
    }

    /// Argument `i`, which must be text.
    pub fn text(&self, i: usize) -> Result<&str, Failure> {
        match self.arg(i)? {
            Value::Text(t) => Ok(t),
            other => Err(Failure::new(
                FailureKind::Invalid,
                format!("argument {i} must be text, not {other:?}"),
            )),
        }
    }

    /// Argument `i`, which must be an integer.
    pub fn int(&self, i: usize) -> Result<i64, Failure> {
        match self.arg(i)? {
            Value::Int(n) => Ok(*n),
            other => Err(Failure::new(
                FailureKind::Invalid,
                format!("argument {i} must be an integer, not {other:?}"),
            )),
        }
    }

    /// The callable argument `i` refers to.
    pub fn callable(&self, i: usize) -> Result<Callable, Failure> {
        match self.arg(i)? {
            Value::Callable(CallableIndex(c)) => self
                .callables
                .get(*c as usize)
                .cloned()
                .ok_or_else(|| Failure::new(FailureKind::Invalid, format!("no callable {c}"))),
            other => Err(Failure::new(
                FailureKind::Invalid,
                format!("argument {i} must be a callable, not {other:?}"),
            )),
        }
    }
}

/// A result: a value and the callables it refers to.
#[derive(Clone, Debug)]
pub struct Reply {
    /// The value; [`Value::Callable`] `i` is `callables[i]`.
    pub value: Value,
    /// The callables the value holds.
    pub callables: Vec<Callable>,
}

impl Reply {
    /// A value without callables.
    pub fn new(value: Value) -> Self {
        Reply {
            value,
            callables: Vec::new(),
        }
    }

    /// A value that is one callable.
    pub fn callable(callable: Callable) -> Self {
        Reply {
            value: Value::Callable(CallableIndex(0)),
            callables: vec![callable],
        }
    }

    /// The single callable this result is.
    pub fn into_callable(self) -> Result<Callable, Failure> {
        match (self.value, self.callables.len()) {
            (Value::Callable(CallableIndex(0)), 1) => {
                Ok(self.callables.into_iter().next().expect("one callable"))
            }
            (other, _) => Err(Failure::new(
                FailureKind::Invalid,
                format!("not a callable: {other:?}"),
            )),
        }
    }

    fn from_answer((value, handles): (Value, Vec<Handle>)) -> Self {
        Reply {
            value,
            callables: handles.into_iter().map(Callable).collect(),
        }
    }

    fn into_answer(self) -> (Value, Vec<Handle>) {
        (
            self.value,
            self.callables.into_iter().map(|c| c.0).collect(),
        )
    }
}

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// A native function or callable.
type Function = Arc<dyn Fn(Request) -> BoxFuture<Result<Reply, Failure>> + Send + Sync>;

fn function<F, Fut>(f: F) -> Function
where
    F: Fn(Request) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Reply, Failure>> + Send + 'static,
{
    Arc::new(move |req| Box::pin(f(req)))
}

/// The functions a native worker answers, by name (`interface.function`
/// by convention), each with its [`Law`]. Each call runs in its own task,
/// so calls run concurrently.
///
/// The law decides whether the runtime library may send a call to the
/// function again, on this worker or another, after a failure: only a
/// `read-only` or `idempotent` function is retried, whatever the caller
/// asks. A function added without a law is `once`, and never retried.
///
/// ```
/// use noxerve_runtime::{Functions, Law, Reply, Value};
///
/// let functions = Functions::new()
///     .add_with("notes.get", Law::ReadOnly, |req| async move {
///         Ok(Reply::new(req.arg(0)?.clone()))
///     })
///     // No law: `once`.
///     .add("billing.charge", |_req| async move { Ok(Reply::new(Value::Null)) });
/// assert_eq!(functions.law("notes.get"), Some(Law::ReadOnly));
/// assert_eq!(functions.law("billing.charge"), Some(Law::Once));
/// ```
#[derive(Clone, Default)]
pub struct Functions {
    map: BTreeMap<String, (Law, Option<usize>, Function)>,
    access: BTreeMap<String, Vec<Who>>,
}

impl Functions {
    /// No functions.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `name`, answered by `f`, with the law `once`: a call to it is
    /// never sent twice. Use [`Functions::add_with`] for a function that
    /// may run twice.
    pub fn add<F, Fut>(self, name: impl Into<String>, f: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Reply, Failure>> + Send + 'static,
    {
        self.add_with(name, Law::Once, f)
    }

    /// Adds `name`, answered by `f`, with its law.
    pub fn add_with<F, Fut>(mut self, name: impl Into<String>, law: Law, f: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Reply, Failure>> + Send + 'static,
    {
        self.map.insert(name.into(), (law, None, function(f)));
        self
    }

    /// Adds `name`, answered by `f`, with the law `once` and its
    /// parameter `param` as its **effect key**: the value that names the
    /// call's effect, such as an order id. The runtime library takes each
    /// key once across the service's workers: the first attempt that
    /// claims it runs `f`, and every other copy of a call with that key
    /// (a retry, a second copy, a call repeated by its caller) answers
    /// with that attempt's outcome. So a call to it may be retried. A call
    /// with the same key and other arguments fails with `invalid`.
    ///
    /// ```
    /// use noxerve_runtime::{Functions, Reply, Value};
    ///
    /// // `pay.charge(order, amount)`: each order is charged once.
    /// let functions = Functions::new().add_keyed("pay.charge", 0, |req| async move {
    ///     let amount = req.int(1)?;
    ///     Ok(Reply::new(Value::Int(amount)))
    /// });
    /// ```
    pub fn add_keyed<F, Fut>(mut self, name: impl Into<String>, param: usize, f: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Reply, Failure>> + Send + 'static,
    {
        self.map
            .insert(name.into(), (Law::Once, Some(param), function(f)));
        self
    }

    /// The law of `name`, if it was added.
    pub fn law(&self, name: &str) -> Option<Law> {
        self.map.get(name).map(|(law, _, _)| *law)
    }

    /// The position of `name`'s effect key among its parameters, if it was
    /// added with one.
    pub fn effect_key(&self, name: &str) -> Option<usize> {
        self.map.get(name).and_then(|(_, key, _)| *key)
    }

    /// Who may call `name`, as a manifest's `[access]` says it: `name` is
    /// a function's name, or `*` for every function without a list of its
    /// own. A function without either is open to every admitted caller.
    /// A call that no entry lets in, and that the deployment's policy does
    /// not allow either, fails with `denied` before the function runs.
    ///
    /// ```
    /// use noxerve_runtime::{Functions, Law, Reply, Value, Who};
    ///
    /// let functions = Functions::new()
    ///     .add_with("notes.get", Law::ReadOnly, |req| async move {
    ///         Ok(Reply::new(Value::Text(req.caller().map_or("nobody", |c| &c.subject).into())))
    ///     })
    ///     .access("*", [Who::Authenticated])
    ///     .access("notes.get", [Who::Anyone]);
    /// ```
    pub fn access(mut self, name: impl Into<String>, who: impl IntoIterator<Item = Who>) -> Self {
        self.access.insert(name.into(), who.into_iter().collect());
        self
    }

    /// Who may call each function.
    fn access_lists(&self) -> Access {
        let default = self
            .access
            .get(noxerve_pkg::ACCESS_DEFAULT)
            .cloned()
            .unwrap_or_else(|| vec![Who::Anyone]);
        Access::new(
            self.map.keys().map(|name| {
                let who = self.access.get(name).unwrap_or(&default).clone();
                (name.clone(), name.clone(), who)
            }),
            default.clone(),
        )
    }
}

/// A WebAssembly component for a worker to host, with its manifest. The
/// manifest sets the service id, the declared state and the number of
/// replicas.
pub struct Wasm {
    host: Arc<Host>,
    component: Component,
    manifest: Manifest,
    digest: String,
    root: PathBuf,
    assets: Option<PathBuf>,
    description: noxerve_pkg::Description,
    kernel: Option<crate::kernel::Kernel>,
}

impl Wasm {
    /// The component `wasm`, described by `manifest`, from a package with
    /// `digest`. `root` is the worker's own directory: its `data/` and
    /// `cache/` are created there if the manifest declares them.
    pub fn new(
        host: Arc<Host>,
        wasm: &[u8],
        manifest: Manifest,
        digest: impl Into<String>,
        root: impl Into<PathBuf>,
    ) -> Result<Self, WorkerError> {
        let digest = digest.into();
        let description = noxerve_pkg::Description::of_component(wasm, &manifest, &digest)
            .map_err(|e| WorkerError::Invalid(format!("the component: {e}")))?;
        host.claim(&manifest.service.id)?;
        Ok(Wasm {
            component: crate::driver::Engine::compile(&*host, wasm, manifest.service.min_level)?,
            host,
            manifest,
            digest,
            root: root.into(),
            assets: None,
            description,
            kernel: None,
        })
    }

    /// The component of an installed package (see [`crate::packages`]).
    pub fn installed(
        host: Arc<Host>,
        installed: &Installed,
        root: impl Into<PathBuf>,
    ) -> Result<Self, WorkerError> {
        let wasm = std::fs::read(installed.component())?;
        let mut w = Wasm::new(
            host,
            &wasm,
            installed.manifest.clone(),
            installed.digest.clone(),
            root,
        )?;
        w.assets = installed.assets();
        Ok(w)
    }

    /// The manifest.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Grants the component kernel mode: the runtime library links the
    /// kernel world, `noxerve:platform/kernel-worker`, into it, with
    /// `kernel` saying where the deployment's services are (see
    /// [`crate::kernel`]). The host program decides, for example because
    /// root granted the service kernel mode in the deployment; a package
    /// only asks, with `[service] mode = "kernel"`. A component whose
    /// manifest does not declare kernel mode does not start with the
    /// grant, and one that declares it does not start without it.
    pub fn kernel(mut self, kernel: crate::kernel::Kernel) -> Self {
        self.kernel = Some(kernel);
        self
    }

    /// What the component exports, with its types and laws.
    pub fn description(&self) -> &noxerve_pkg::Description {
        &self.description
    }
}

enum Handler {
    Native(Functions),
    Wasm(Box<Wasm>),
}

/// Builds a [`Worker`]. See the [module documentation](self).
pub struct WorkerBuilder {
    service: String,
    key: Option<PeerKey>,
    key_file: Option<PathBuf>,
    digest: String,
    seed: Option<Vec<u8>>,
    listen: Vec<joining::Listen>,
    advertise: Option<String>,
    node: Option<String>,
    join: Vec<String>,
    founding: Founding,
    founder: Founder,
    credential: Vec<u8>,
    secret: Option<SharedSecret>,
    detail: Detail,
    replicas: usize,
    loads: LoadConfig,
    state: BTreeMap<String, StateKind>,
    holds: BTreeMap<String, HoldOptions>,
    blobs: BTreeMap<String, BlobOptions>,
    lend: Vec<String>,
    data_dir: Option<PathBuf>,
    admit: Option<Admit>,
    admit_credentials: bool,
    credentials: Option<Credentials>,
    relay_limits: RelayLimits,
    on_event: Option<OnEvent>,
    handler: Option<Handler>,
    /// The driver to run on, if not this system's: for simulated ones.
    driver: Option<Arc<crate::driver::Driver>>,
}

impl WorkerBuilder {
    /// Uses `key` as the worker's peer key.
    pub fn key(mut self, key: PeerKey) -> Self {
        self.key = Some(key);
        self
    }

    /// Loads the peer key from `path`, or creates it there if there is no
    /// file or an empty one. Without a key or key file, the worker gets a
    /// new key, and so a new worker id, each time it starts.
    ///
    /// While the worker runs, no other starts with this file, in this
    /// process or another ([`WorkerError::Locked`]); the same holds for the
    /// [data directory](Self::data_dir). Both must be on a file system that
    /// has locks.
    pub fn key_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.key_file = Some(path.into());
        self
    }

    /// The package digest, or any identity of the build. Workers form a
    /// group only with workers of the same service and digest. Empty by
    /// default; a hosted component sets its package's digest.
    pub fn digest(mut self, digest: impl Into<String>) -> Self {
        self.digest = digest.into();
        self
    }

    /// The group's placement seed, for a worker that starts a group. A
    /// worker
    /// that joins takes the group's seed instead. By default, the service
    /// id.
    pub fn seed(mut self, seed: impl Into<Vec<u8>>) -> Self {
        self.seed = Some(seed.into());
        self
    }

    /// Listens on `addr`, such as `quic://0.0.0.0:43100` (port 0 picks a
    /// free port) or `unix:///run/greeter.sock`. Repeat for several; the
    /// first is the member address. By default, `quic://127.0.0.1:0`.
    pub fn listen(mut self, addr: impl Into<String>) -> Self {
        self.listen.push(joining::Listen::Addr(addr.into()));
        self
    }

    /// Listens with QUIC on `socket`, a UDP socket the program bound
    /// itself, in turn with the addresses of [`listen`](Self::listen). A
    /// program that binds port 0 and passes the address on before the
    /// worker starts, so that other workers can join through it, keeps the
    /// port from the bind on: another socket can take an address that was
    /// free a moment ago. Only on the operating system's driver.
    pub fn listen_socket(mut self, socket: std::net::UdpSocket) -> Self {
        self.listen.push(joining::Listen::Socket(socket));
        self
    }

    /// Advertises `addr` as the member address: the address other workers
    /// dial to reach this one, gossiped to the group and sent in every
    /// hello. Use it when the first listener is bound to an address that
    /// others cannot dial, such as `quic://0.0.0.0:43100`, or when they
    /// reach the worker through another address (a NAT, a published port).
    /// A port of 0 stands for the port the first listener got. It must use
    /// the first listener's link. By default, the member address is the
    /// first listener's own address, which then must not be unspecified
    /// (`0.0.0.0` or `[::]`).
    pub fn advertise(mut self, addr: impl Into<String>) -> Self {
        self.advertise = Some(addr.into());
        self
    }

    /// Names the node the worker runs on, as the host that starts it names
    /// its nodes; the group sees it in [`PeerInfo::node`]. Only the host
    /// sets it: service code never names a node. A hosted per-node
    /// service (`[workers] placement = "per-node"`) requires it.
    pub fn node(mut self, node: impl Into<String>) -> Self {
        self.node = Some(node.into());
        self
    }

    /// Joins the group through the member at `addr`. Repeat for several, up
    /// to [`MAX_JOIN_ADDRESSES`](wire::MAX_JOIN_ADDRESSES); any member will
    /// do. Without any, the worker starts a group of its own.
    pub fn join(mut self, addr: impl Into<String>) -> Self {
        self.join.push(addr.into());
        self
    }

    /// What the worker does when nobody can admit it: fail (the default),
    /// wait, or start a group.
    ///
    /// Workers that start together with each other's addresses tell each
    /// other what they wait for, and a worker takes none of these steps
    /// while a member of a group may still admit one of those it waits
    /// for. Of several set to [`Founding::Found`] that reach each other,
    /// one starts the group, and one that gives way may wait: see
    /// [`Founder`]. If none reaches another, each starts its own.
    pub fn founding(mut self, founding: Founding) -> Self {
        self.founding = founding;
        self
    }

    /// The admission credential the worker presents to every peer
    /// (docs/protocol.md, section 14.8): bound to its peer ID, so that a
    /// copy is refused from any other peer. The workers of its own
    /// service check it for the action `admit`, and those of any other
    /// service it calls for `connect`. A peer reads its claims before
    /// it is admitted. A secret the group shares goes to
    /// [`admit_shared_secret`](Self::admit_shared_secret) instead: the
    /// worker does not start with bytes that are no credential here.
    pub fn credential(mut self, credential: impl Into<Vec<u8>>) -> Self {
        self.credential = credential.into();
        self
    }

    /// Adds `key = value` to the worker's detail, which peers see.
    pub fn detail(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.detail.insert(key.into(), value.into());
        self
    }

    /// How many workers hold each key of declared state, at most (3 by
    /// default, and no more than [`noxerve_pkg::MAX_REPLICAS`]). A hosted
    /// component's manifest sets it. With 1, a key is gone if its worker
    /// loses its data, and can then read as one never written.
    pub fn replicas(mut self, replicas: usize) -> Self {
        self.replicas = replicas;
        self
    }

    /// How this worker weighs load when it chooses where a call runs: c of
    /// bounded loads for calls with a key (1.25 by default), and the time
    /// constant and failure penalty of the latency estimate for calls
    /// without one. See [`noxerve_placement::balance`].
    pub fn loads(mut self, loads: LoadConfig) -> Self {
        self.loads = loads;
        self
    }

    /// Declares the state object `name` as a `map`.
    pub fn map(mut self, name: impl Into<String>) -> Self {
        self.state.insert(name.into(), StateKind::Map);
        self
    }

    /// Declares the state object `name` as a `register`.
    pub fn register(mut self, name: impl Into<String>) -> Self {
        self.state.insert(name.into(), StateKind::Register);
        self
    }

    /// Declares the hold `name`, with the default [`HoldOptions`]. See
    /// [`crate::hold`].
    pub fn hold(self, name: impl Into<String>) -> Self {
        self.hold_with(name, HoldOptions::default())
    }

    /// Declares the hold `name`. Every worker of the service must declare
    /// it; the options count this worker's own rounds, and may differ from
    /// worker to worker.
    pub fn hold_with(mut self, name: impl Into<String>, options: HoldOptions) -> Self {
        self.holds.insert(name.into(), options);
        self
    }

    /// Declares the state object `name` as a `blob`, with the default
    /// [`BlobOptions`]. See [`crate::blob`].
    pub fn blob(self, name: impl Into<String>) -> Self {
        self.blob_with(name, BlobOptions::default())
    }

    /// Declares the state object `name` as a `blob`. Every worker of the
    /// service must declare it with the same options.
    pub fn blob_with(mut self, name: impl Into<String>, options: BlobOptions) -> Self {
        self.blobs.insert(name.into(), options);
        self
    }

    /// Lets the clients on this worker's node hold the declared machine
    /// hold `name` ([`Scope::Machine`](crate::Scope::Machine)) through this
    /// worker, over a Unix socket it listens on (see [`crate::lend`]). The
    /// worker contends for the hold on behalf of one
    /// client at a time, and releases it when that client says so, closes
    /// its connection, dies, or stops asking whether it has the hold.
    /// The program should not contend for a hold it lends.
    ///
    /// Local clients are identified by the kernel, which only Unix sockets
    /// offer here: on other systems, such as Windows, [`start`](Self::start)
    /// fails.
    pub fn lend(mut self, name: impl Into<String>) -> Self {
        self.lend.push(name.into());
        self
    }

    /// Keeps the worker's durable state under `path`, created if needed:
    /// each hold voter's state, and the state of each register replica it
    /// holds, written before every reply that follows from a change, so
    /// that both survive a restart, and the chunks and pins of its blobs.
    /// Without it, the worker does not vote on holds (see
    /// [`crate::hold`]), and its register replicas and blobs live in
    /// memory only. Give each worker a directory of its own, and keep it
    /// with the worker's peer key: it belongs to the worker id.
    pub fn data_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(path.into());
        self
    }

    /// Decides which peers may talk to this worker, from what they present.
    /// It runs on every link, for workers and clients alike, when the
    /// peer's hello arrives, after the link has proved the peer's ID.
    ///
    /// A worker needs an admission decision: [`start`](Self::start) fails
    /// without this or [`admit_any`](Self::admit_any).
    ///
    /// Every member decides for itself, so the members of a group should
    /// decide alike: a member that refuses a peer that others admit cannot
    /// reach it, and its failure detector will report the peer as failed.
    pub fn admit(mut self, f: impl Fn(&Presented<'_>) -> Decision + Send + Sync + 'static) -> Self {
        self.admit = Some(Arc::new(f));
        self.admit_credentials = false;
        self
    }

    /// Checks credentials against `credentials`: the trust set of the
    /// service that issues them and the deployment's policy, which the
    /// program replaces as they change (see [`crate::credentials`]).
    ///
    /// A call presents its caller's credential; the worker checks it before
    /// the function runs, for that function, then who may call the
    /// function ([`Functions::access`], a manifest's `[access]`), or the
    /// policy. The function sees the caller in [`Request::caller`] (a
    /// hosted component, in `peer.caller`). A hello's credential is checked
    /// as an admission credential for [`Presented::admission`].
    ///
    /// Without credentials, a worker checks none: calls count as made by
    /// no one, and only functions open to `anyone` run.
    pub fn credentials(mut self, credentials: Credentials) -> Self {
        self.credentials = Some(credentials);
        self
    }

    /// Admits the peers that present a valid admission credential, and no
    /// others, by [`admit_by_credential`]. A hello that names this
    /// worker's service is checked for the action `admit` of it, and every
    /// other hello, a client's or a worker's of another service, for
    /// `connect`, so the policy grants joining and connecting apart, with
    /// rules such as `group workers admit org.x.kv`,
    /// `group users connect org.x.kv` and, for workers that call other
    /// services, `group workers connect *`. It needs
    /// [`credentials`](Self::credentials).
    pub fn admit_credentials(self) -> Self {
        let mut b = self.admit(admit_by_credential);
        b.admit_credentials = true;
        b
    }

    /// Admits the peers that prove they hold `secret`, the secret the
    /// group and its clients share, and no others: see
    /// [`admit_by_shared_secret`]. The worker proves it to its peers in
    /// turn. Only proofs cross the links, each good for one connection
    /// (docs/protocol.md, section 9.7). A decision given later with
    /// [`admit`](Self::admit) replaces this one and still sees
    /// [`Presented::shared_secret`].
    pub fn admit_shared_secret(self, secret: SharedSecret) -> Self {
        let mut b = self.admit(admit_by_shared_secret);
        b.secret = Some(secret);
        b
    }

    /// Admits every peer that proves a peer key, whatever it presents:
    /// any process that can reach a listen address can join the group and
    /// call its functions. Only for tests, examples, and closed networks
    /// where reaching the worker is the permission. Anywhere else, decide
    /// with [`admit`](Self::admit).
    pub fn admit_any(self) -> Self {
        self.admit(|_| Decision::Allow)
    }

    /// What the worker buffers for relayed streams: a window per direction
    /// of each stream it passes on, and a total. See [`RelayLimits`].
    pub fn relay_limits(mut self, limits: RelayLimits) -> Self {
        self.relay_limits = limits;
        self
    }

    /// Calls `f` for each [`Event`], as it happens. It must not block.
    /// [`Worker::events`] gives a stream of them instead.
    pub fn on_event(mut self, f: impl Fn(&Event) + Send + Sync + 'static) -> Self {
        self.on_event = Some(Arc::new(f));
        self
    }

    /// Answers calls with native functions.
    pub fn functions(mut self, functions: Functions) -> Self {
        self.handler = Some(Handler::Native(functions));
        self
    }

    /// Answers calls with a hosted WebAssembly component. Its manifest
    /// sets the service id, the digest, the declared state and the
    /// replicas.
    pub fn wasm(mut self, wasm: Wasm) -> Self {
        self.handler = Some(Handler::Wasm(Box::new(wasm)));
        self
    }

    /// Runs the worker on `driver`, whose links prove its peer key.
    #[cfg(test)]
    pub(crate) fn driver(mut self, driver: Arc<crate::driver::Driver>) -> Self {
        self.driver = Some(driver);
        self
    }

    /// Starts the worker: listens, joins (or starts a group), and serves
    /// calls until [`Worker::shutdown`].
    pub async fn start(mut self) -> Result<Worker, WorkerError> {
        let handler = self
            .handler
            .take()
            .unwrap_or_else(|| Handler::Native(Functions::new()));
        if let Handler::Wasm(w) = &handler {
            let m = &w.manifest;
            if !self.service.is_empty() && self.service != m.service.id {
                return Err(WorkerError::Invalid(format!(
                    "the worker runs {}, but the component is {}",
                    self.service, m.service.id
                )));
            }
            self.service = m.service.id.clone();
            self.digest = w.digest.clone();
            self.replicas = m.workers.replicas as usize;
            self.state = m
                .state
                .iter()
                .filter(|(_, s)| s.kind != StateKind::Blob)
                .map(|(n, s)| (n.clone(), s.kind))
                .collect();
            for (name, s) in &m.state {
                if s.kind == StateKind::Blob {
                    let mut options = BlobOptions::default();
                    if let Some(r) = s.replicas {
                        options = options.replicas(r as usize);
                    }
                    self.blobs.insert(name.clone(), options);
                }
            }
            // The manifest declares the holds; options the builder gave a
            // hold of the same name keep their pace and rounds.
            for (name, h) in &m.holds {
                let mut options = self.holds.remove(name).unwrap_or_default();
                options = options
                    .scope(match h.scope {
                        noxerve_pkg::HoldScope::Group => crate::Scope::Group,
                        noxerve_pkg::HoldScope::Machine => crate::Scope::Machine,
                    })
                    .assign(match h.assign {
                        noxerve_pkg::Assign::Contend => crate::Assign::Contend,
                        noxerve_pkg::Assign::Runtime => crate::Assign::Runtime,
                    });
                if let Some(v) = h.voters {
                    options = options.voters(v as usize);
                }
                self.holds.insert(name.clone(), options);
                if h.lend && !self.lend.contains(name) {
                    self.lend.push(name.clone());
                }
            }
            if m.workers.placement == noxerve_pkg::Placement::PerNode && self.node.is_none() {
                return Err(WorkerError::Invalid(format!(
                    "{} runs one worker per node; name the node with WorkerBuilder::node",
                    m.service.id
                )));
            }
        }
        if self.service.is_empty() {
            return Err(WorkerError::Invalid("a worker needs a service id".into()));
        }
        if self.replicas > noxerve_pkg::MAX_REPLICAS as usize {
            return Err(WorkerError::Invalid(format!(
                "a service declares at most {} replicas, not {}",
                noxerve_pkg::MAX_REPLICAS,
                self.replicas
            )));
        }
        self.relay_limits.check().map_err(WorkerError::Invalid)?;
        if self.join.len() > wire::MAX_JOIN_ADDRESSES {
            return Err(WorkerError::Invalid(format!(
                "a worker joins through at most {} addresses, not {}",
                wire::MAX_JOIN_ADDRESSES,
                self.join.len()
            )));
        }
        let Some(admit) = self.admit.take() else {
            return Err(WorkerError::Invalid(
                "a worker needs an admission decision: give WorkerBuilder::admit, \
                 or WorkerBuilder::admit_any for tests and closed networks"
                    .into(),
            ));
        };
        if !self.credential.is_empty()
            && noxerve_credential::Credential::from_bytes(&self.credential).is_err()
        {
            return Err(WorkerError::Invalid(
                "the credential is no admission credential: a shared secret goes to \
                 WorkerBuilder::admit_shared_secret, and never in a hello"
                    .into(),
            ));
        }
        if self.admit_credentials && self.credentials.is_none() {
            return Err(WorkerError::Invalid(
                "admitting by admission credential needs WorkerBuilder::credentials".into(),
            ));
        }
        for name in &self.lend {
            let Some(options) = self.holds.get(name) else {
                return Err(WorkerError::Invalid(format!(
                    "the worker lends the hold {name}, which it does not declare"
                )));
            };
            if options.scope_of() != crate::Scope::Machine {
                return Err(WorkerError::Invalid(format!(
                    "the worker lends the hold {name}, which is not a machine hold: \
                     declare it with HoldOptions::scope(Scope::Machine)"
                )));
            }
            if options.assign_of() == crate::Assign::Runtime {
                return Err(WorkerError::Invalid(format!(
                    "the worker lends the hold {name}, which the runtime library assigns"
                )));
            }
            if cfg!(not(unix)) {
                return Err(WorkerError::Invalid(format!(
                    "lending the hold {name} to local clients needs Unix sockets, \
                     which this system does not offer to the runtime library"
                )));
            }
        }
        for (name, options) in &self.holds {
            if self.state.contains_key(name) {
                return Err(WorkerError::Invalid(format!(
                    "{name} is declared as both a hold and a state object"
                )));
            }
            options
                .check()
                .map_err(|e| WorkerError::Invalid(format!("hold {name}: {e}")))?;
        }
        for (name, options) in &self.blobs {
            if self.state.contains_key(name) || self.holds.contains_key(name) {
                return Err(WorkerError::Invalid(format!(
                    "{name} is declared as a blob and as another object"
                )));
            }
            options
                .check()
                .map_err(|e| WorkerError::Invalid(format!("blob {name}: {e}")))?;
        }
        let platform = match &self.driver {
            Some(driver) => driver.shared_platform(),
            None => Arc::new(crate::driver::OsPlatform),
        };
        let (key, key_lock) = match (self.key.take(), &self.key_file) {
            (Some(key), _) => (key, None),
            (None, Some(path)) => {
                let (key, lock) = starts::key_in(&*platform, path)?;
                (key, Some(lock))
            }
            (None, None) => (PeerKey::generate()?, None),
        };
        // Until the worker runs, the claim stays here: a start that fails
        // gives it up once its listeners are closed.
        let claim = Claim::new(&*platform, &key, key_lock, self.data_dir.as_deref())?;
        let mut claim = Some(claim);
        let key = Arc::new(key);
        let driver = self
            .driver
            .take()
            .unwrap_or_else(|| crate::driver::Driver::os(key.clone()));
        let data_dir = self.data_dir.take().map(|d| {
            let files = OfStart::new(driver.platform().storage());
            StoragePath::new(Arc::new(files), d)
        });
        if let Some(dir) = &data_dir {
            dir.open()?;
            dir.join("holds").open()?;
        }
        let taken = crate::incarnation::take(driver.platform(), data_dir.as_ref())?;
        let starts = Arc::new(KnownStarts::open(data_dir.as_ref())?);

        if self.listen.is_empty() {
            self.listen
                .push(joining::Listen::Addr("quic://127.0.0.1:0".into()));
        }
        let listeners = joining::listen(&driver, std::mem::take(&mut self.listen)).await?;
        let addr = member_address(&listeners[0].local_addr(), self.advertise.as_deref());
        let member_addr = match addr {
            Ok(addr) => addr,
            Err(e) => {
                joining::release(&driver, listeners).await;
                return Err(e);
            }
        };
        // Newcomers spread over the members: each starts from the members
        // in an order drawn at its own worker id and start.
        let join_key = noxerve_placement::draw::DrawKey::derive(
            self.seed.as_deref().unwrap_or(self.service.as_bytes()),
        );
        let draw = noxerve_placement::draw::draw(
            &join_key,
            &noxerve_placement::draw::node_pedigree(serve::worker_id(&key.peer_id()), taken.get()),
            noxerve_placement::draw::Purpose::JoinOrder,
            0,
        );
        // Whoever asks meanwhile is answered.
        let mut door = Door::open(
            joining::Config {
                driver: driver.clone(),
                hello: Mesh::hello_from(
                    &self.service,
                    &self.digest,
                    &member_addr,
                    taken.get(),
                    &self.credential,
                    &self.detail,
                ),
                peer: key.peer_id(),
                admit: admit.clone(),
                secret: self.secret.clone(),
                credentials: self.credentials.clone(),
                // Without an address, nobody can admit it.
                founding: if self.join.is_empty() {
                    Founding::Found
                } else {
                    self.founding
                },
                addrs: std::mem::take(&mut self.join),
                founder: self.tell_founder(),
                draw,
                starts: starts.clone(),
            },
            taken,
            listeners,
        );
        let started = self
            .start_behind(
                &mut door,
                handler,
                admit,
                key,
                driver,
                (starts, data_dir, &mut claim),
                member_addr,
            )
            .await;
        if started.is_err() {
            door.release().await;
        }
        started
    }

    /// Joins through `door`, then runs the worker behind it.
    #[allow(clippy::too_many_arguments)]
    async fn start_behind(
        mut self,
        door: &mut Door,
        handler: Handler,
        admit: Admit,
        key: Arc<PeerKey>,
        driver: Arc<crate::driver::Driver>,
        (starts, data_dir, claim): (Arc<KnownStarts>, Option<StoragePath>, &mut Option<Claim>),
        member_addr: String,
    ) -> Result<Worker, WorkerError> {
        // Join through a member before starting: it admits this worker and
        // gives it the group's seed.
        let Joined {
            taken,
            through,
            limbo,
        } = door.joined().await?;
        let incarnation = taken.get();
        // The member that admitted it: if its start goes away before it
        // sends the list of members, the worker in limbo joins again
        // through its addresses (`mesh::limbo`).
        let (seeds, admitted) = match through {
            Some((addr, answer)) => (vec![addr], Some(answer)),
            None => (Vec::new(), None),
        };
        let seed = match (&admitted, self.seed.take()) {
            (Some(a), _) => a.seed.clone(),
            (None, Some(seed)) => seed,
            (None, None) => self.service.as_bytes().to_vec(),
        };

        let me = serve::worker_id(&key.peer_id());
        let listed = admitted
            .as_ref()
            .map(|a| a.members.clone())
            .unwrap_or_default();
        let mut holds = BTreeMap::new();
        for (name, options) in std::mem::take(&mut self.holds) {
            let rt = HoldRt::new(&name, options, (me, incarnation), data_dir.as_ref())?;
            holds.insert(name, rt);
        }

        let mut blobs = BTreeMap::new();
        let place = crate::blob::Place {
            me,
            incarnation,
            service: &self.service,
            seed: &seed,
            replicas: self.replicas.max(1),
        };
        for (name, options) in std::mem::take(&mut self.blobs) {
            let (rt, machine) = BlobRt::new(&name, options, &place, data_dir.as_ref())?;
            blobs.insert(name, (Arc::new(rt), machine));
        }

        let lending = self
            .lend
            .iter()
            .filter_map(|name| {
                let rt = holds.get(name)?.clone();
                Some((name.clone(), Arc::new(Lending::new(rt))))
            })
            .collect();

        let (channel, _) = broadcast::channel(1024);
        let events = Events {
            channel,
            callback: self.on_event.take(),
        };
        let (mesh, inbox) = Mesh::new(MeshConfig {
            key: key.clone(),
            service: self.service.clone(),
            digest: self.digest.clone(),
            seed,
            replicas: self.replicas,
            loads: self.loads,
            state: self.state.clone(),
            holds,
            blobs,
            lending,
            credential: self.credential.clone(),
            secret: self.secret.clone(),
            detail: self.detail.clone(),
            announced: self
                .node
                .iter()
                .map(|n| (crate::wire::META_NODE.to_string(), n.clone()))
                .collect(),
            admit,
            credentials: self.credentials.clone(),
            relay_limits: self.relay_limits,
            events: events.clone(),
            incarnation,
            starts: starts.clone(),
            driver,
        });
        // A worker that the group knows from before this start has lost its
        // state if its register state is gone (no data directory, or one
        // that holds none). It need not be a member still: it may have
        // left, or have been declared dead.
        //
        // Every start without state learns the keys' pins before its
        // register replicas answer: a key used before it joined is pinned
        // to a set that a placement with it in view may not give.
        let known = |a: &Admitted| a.earlier.is_some() || a.members.contains(&me);
        let member = taken.is_passed() || admitted.as_ref().is_some_and(known);
        let fresh = match &data_dir {
            Some(dir) => mesh.state.open_dir(dir, member)?,
            None => {
                if member {
                    mesh.state.lost_state();
                }
                mesh.state.started_empty()?;
                true
            }
        };
        let limbo = limbo.map(|l| crate::mesh::limbo::Limbo { fresh, ..l });
        taken.settle()?;
        // The voters of a worker that lost its state recover before they
        // vote. A voter that lost its own state alone lost the set it is
        // pinned to as well: it learns it as a worker without state does.
        if mesh.state.is_amnesic() {
            for hold in mesh.holds.values() {
                hold.lost_state();
            }
        }
        if !fresh && mesh.holds.values().any(|h| h.lost_pin()) {
            mesh.state.started_empty()?;
        }
        let mut restored = mesh.state.take_restored();
        let catching_up = restored.catching_up;
        let asking = std::mem::take(&mut restored.asking);
        mesh.restore_pins(restored);
        if catching_up {
            // One that joins nobody asks every worker it has heard of. One
            // that did not catch up in an earlier start asks whom that
            // start asked too: one of them may be the only one that knows a
            // key's set, also if it is down now and its admission lists it
            // no more. That list is stored before the first question.
            let others = match &admitted {
                Some(_) => listed,
                None => starts.workers(),
            };
            let asks = crate::machines::pins::Pins::catch_up_asks;
            let others = asks(me, &others, asking.iter().copied());
            mesh.state.store_asking(&others)?;
            crate::replicas::Replicas::catch_up(&mesh, &others);
        } else {
            mesh.state.resolve_all(&mesh);
        }
        // A start whose loss of state this worker recorded is known, also
        // if the list of starts missed it.
        mesh.hear_all(mesh.state.recoveries());
        let (stop, stopped) = oneshot::channel();
        let claim = claim.take().expect("claimed by this start");
        let listed = admitted.as_ref().map(|a: &Admitted| a.members.clone());
        let complete = Arc::new(watch::channel(false).0);
        let inner = Arc::new(Inner {
            mesh: mesh.clone(),
            events,
            native: Mutex::new(BTreeMap::new()),
            next_local: AtomicU64::new(0),
            is_native: matches!(handler, Handler::Native(_)),
            admitted,
            complete: complete.clone(),
            stop: Mutex::new(Some(stop)),
            served: Mutex::new(None),
            claim: claim.keep(&mesh.driver),
            ended: OnceCell::new(),
        });
        let worker = Worker { inner };
        let (ended, served) = oneshot::channel::<()>();
        *worker.inner.served.lock().expect("served lock") = Some(served);
        // What a component's `lifecycle.start` gave, once it ends.
        let mut started = None;
        match handler {
            Handler::Native(functions) => {
                let laws: Vec<(String, Law)> = functions
                    .map
                    .iter()
                    .map(|(name, (law, _, _))| (name.clone(), *law))
                    .collect();
                mesh.set_description(
                    noxerve_pkg::Description::of_functions(&self.service, &self.digest, &laws)
                        .to_value(),
                );
                let keyed = functions
                    .map
                    .iter()
                    .map(|(name, (law, key, _))| {
                        let key = key.map(|param| EffectKey {
                            param,
                            function: name.clone(),
                        });
                        (name.clone(), *law, key)
                    })
                    .collect();
                mesh.set_functions(functions.map.keys().cloned().collect(), keyed, Vec::new());
                mesh.set_access(functions.access_lists());
                worker.mesh().driver.spawn({
                    let worker = worker.clone();
                    async move {
                        run_native(worker, functions, inbox, stopped).await;
                        drop(ended);
                    }
                });
            }
            Handler::Wasm(w) => {
                let config = HostedConfig {
                    mesh: mesh.clone(),
                    inbox,
                    root: w.root.clone(),
                    assets: w.assets.clone(),
                    kernel: w.kernel.clone(),
                };
                let w = *w;
                mesh.set_description(w.description.to_value());
                let mut hosted = Hosted::spawn(&w.host, &w.component, w.manifest, config).await?;
                mesh.set_functions(hosted.functions(), hosted.keyed_laws(), hosted.pinned());
                mesh.set_access(hosted.access());
                let events = worker.inner.events.clone();
                let host = w.host;
                let (began, begun) = oneshot::channel();
                // The stop reaches the tasks through their flag first: the
                // serving loop does not run while a task runs on without
                // waiting.
                let stopping = hosted.stopping();
                let (forward, forwarded) = oneshot::channel();
                worker.mesh().driver.spawn(async move {
                    let _ = stopped.await;
                    stopping.send_replace(true);
                    let _ = forward.send(());
                });
                worker.mesh().driver.spawn(async move {
                    run_wasm(hosted, &host, events, began, forwarded).await;
                    drop(host);
                    drop(ended);
                });
                started = Some(begun);
            }
        }
        // The mesh serves from here on, and answers those that asked.
        let (listeners, links) = door.close().await;
        mesh.start(listeners, member_addr, (seeds, limbo), listed, complete);
        for link in links {
            mesh.accept(link);
        }
        // A component's `lifecycle.start` runs once the mesh serves, so
        // that the calls it makes reach the other workers. Calls to this
        // worker meanwhile wait for it, in a bounded queue.
        if let Some(begun) = started {
            let began = begun.await.unwrap_or_else(|_| {
                Err(WorkerError::Invalid(
                    "the component stopped before it started".into(),
                ))
            });
            if let Err(e) = began {
                worker.shutdown().await;
                return Err(e);
            }
        }
        Ok(worker)
    }
}

/// The member address of a worker whose first listener is bound to
/// `bound`: `advertise` if given (with a port of 0 replaced by the bound
/// port), else `bound`, which others must be able to dial.
fn member_address(bound: &LinkAddr, advertise: Option<&str>) -> Result<String, WorkerError> {
    let Some(advertise) = advertise else {
        if let LinkAddr::Quic { host, .. } = bound
            && host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_unspecified())
        {
            return Err(WorkerError::Invalid(format!(
                "the worker listens on {bound}, which other workers cannot dial: \
                 advertise the address they reach it at"
            )));
        }
        return Ok(bound.to_string());
    };
    let parsed: LinkAddr = advertise
        .parse()
        .map_err(|e| WorkerError::Invalid(format!("{advertise}: {e}")))?;
    match (parsed, bound) {
        (
            LinkAddr::Quic { host, port },
            LinkAddr::Quic {
                port: bound_port, ..
            },
        ) => {
            if host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_unspecified())
            {
                return Err(WorkerError::Invalid(format!(
                    "the advertised address {advertise} is unspecified; other workers cannot dial it"
                )));
            }
            let port = if port == 0 { *bound_port } else { port };
            Ok(LinkAddr::Quic { host, port }.to_string())
        }
        (parsed, bound) if std::mem::discriminant(&parsed) == std::mem::discriminant(bound) => {
            Ok(parsed.to_string())
        }
        (_, bound) => Err(WorkerError::Invalid(format!(
            "the advertised address {advertise} is not of the first listener's link ({bound})"
        ))),
    }
}

struct Inner {
    mesh: Arc<Mesh>,
    events: Events,
    /// A native worker's callables, by local id.
    native: Mutex<BTreeMap<u64, Function>>,
    next_local: AtomicU64,
    is_native: bool,
    admitted: Option<Admitted>,
    complete: Arc<watch::Sender<bool>>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    /// Resolves once the worker no longer serves.
    served: Mutex<Option<oneshot::Receiver<()>>>,
    claim: Kept,
    /// What the shutdown returned, once it is done.
    ended: OnceCell<Handover>,
}

/// A running worker of a service, embedded in a program. Cloning it gives
/// another handle to the same worker.
#[derive(Clone)]
pub struct Worker {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("worker", &self.id())
            .field("service", &self.service())
            .finish_non_exhaustive()
    }
}

impl Worker {
    /// Starts building a worker of the service `service` (such as
    /// `org.example.greeter`). For a hosted component, the service may be
    /// empty: the component's manifest names it.
    pub fn builder(service: impl Into<String>) -> WorkerBuilder {
        WorkerBuilder {
            service: service.into(),
            key: None,
            key_file: None,
            digest: String::new(),
            seed: None,
            listen: Vec::new(),
            advertise: None,
            node: None,
            join: Vec::new(),
            founding: Founding::default(),
            founder: Founder::default(),
            credential: Vec::new(),
            secret: None,
            detail: Detail::new(),
            replicas: 3,
            loads: LoadConfig::default(),
            state: BTreeMap::new(),
            holds: BTreeMap::new(),
            blobs: BTreeMap::new(),
            lend: Vec::new(),
            data_dir: None,
            admit: None,
            admit_credentials: false,
            credentials: None,
            relay_limits: RelayLimits::default(),
            on_event: None,
            handler: None,
            driver: None,
        }
    }

    pub(crate) fn mesh(&self) -> &Arc<Mesh> {
        &self.inner.mesh
    }

    /// This worker's id.
    pub fn id(&self) -> WorkerId {
        self.mesh().me()
    }

    /// Whether this worker started without state (it joined the group, or
    /// it was a member before this start and has no data directory, or one
    /// without its state) and catches up: until it has, its replicas of
    /// keyed state with `linearizable` consistency answer nothing. One that
    /// lost its state then recovers the replicas it held before they
    /// answer, and a second worker of a replica set that loses its state
    /// meanwhile exceeds the fault bound. False once it caught up, and once
    /// this start ended before it did; [`caught_up`](Self::caught_up) tells
    /// which.
    pub fn is_catching_up(&self) -> bool {
        let mesh = self.mesh();
        !mesh.state.catch_up_ended() && mesh.pins(crate::machines::pins::Pins::is_catching_up)
    }

    /// Waits until this worker no longer [catches
    /// up](Self::is_catching_up), and says how that ended.
    ///
    /// `true`: it caught up, or it started with its state and had nothing
    /// to catch up on; that comes at once.
    ///
    /// `false`: this start ended before it caught up. Another worker knows
    /// a later start of this worker id ([`Event::Superseded`]), or this
    /// start left or could not store what it learned. It takes no more
    /// work and will not catch up. Shut it down and start the worker again
    /// with its data directory: the next start takes a later incarnation
    /// and catches up again.
    pub async fn caught_up(&self) -> bool {
        self.mesh().state.caught_up().await
    }

    /// How many register keys (each with its epoch counter) and holds of
    /// this worker are **unresolved**: it lost its state, and its replica or
    /// voter has not read yet, from the others, which set it belongs to and
    /// what it held. An unresolved one answers nothing, and counts as down.
    pub fn unresolved(&self) -> usize {
        self.mesh().state.unresolved(self.mesh())
    }

    /// The workers that this one knew of and has not heard since it lost its
    /// state, sorted. Each keeps every key from a first set it may know another
    /// set beside. Those a hold's voter hears again after it dropped its pin
    /// keep that hold alone, and are not listed. One of them may be the only
    /// one that still knows of a key that this worker held, so this worker
    /// answers nothing for a key that nobody named yet and whose replicas they
    /// would be. Each is asked when it comes back. One that never will is
    /// replaced by a worker started with its peer key and an empty data
    /// directory.
    pub fn unheard(&self) -> Vec<WorkerId> {
        self.mesh().pins(crate::machines::pins::Pins::unheard)
    }

    /// Waits until this worker is **restored**: it has
    /// [caught up](Self::is_catching_up), its first view is complete,
    /// nothing is [unresolved](Self::unresolved) and nobody
    /// [unheard](Self::unheard). Until then another worker that loses its
    /// state may be one too many. Returns at once after that, and for a
    /// worker that lost nothing once its first view is complete.
    /// [`Event::Restored`] reports the same moment.
    pub async fn restored(&self) {
        let mut restored = self.mesh().state.restored();
        let _ = restored.wait_for(|&r| r).await;
    }

    /// The catch-up questions that no link took: no link to the worker was
    /// held, and no relay passed it on. How many, in all, and by worker why
    /// the last one to it did not go, if none went since. Each is asked
    /// again once a link to it opens or the view changes.
    pub fn unsent(&self) -> (u64, BTreeMap<WorkerId, String>) {
        let unsent = &self.mesh().unsent;
        (unsent.count(), unsent.why())
    }

    /// Whether this worker is restored; see [`restored`](Self::restored).
    pub fn is_restored(&self) -> bool {
        *self.mesh().state.restored().borrow()
    }

    /// The service it runs.
    pub fn service(&self) -> &str {
        self.mesh().service()
    }

    /// Where it can be reached: the member address first.
    pub fn addrs(&self) -> Vec<String> {
        self.mesh().addrs()
    }

    /// The first answer of a member that admitted it, if it joined through
    /// one. A worker admitted while its admitter's start ended, before it
    /// had the group's list, is admitted again: the members that answer
    /// lists are those its holds and its catch-up go by, not these.
    pub fn admitted(&self) -> Option<&Admitted> {
        self.inner.admitted.as_ref()
    }

    /// Waits until the worker's first view is complete: the member it
    /// joined through answered, every member that member named is in the
    /// view (or known to have died or left), and the view then stayed the
    /// same for one protocol period of membership (1 second by default). A
    /// worker that started a group has a complete view at once. Returns at
    /// once after that. [`Event::ViewComplete`] reports the same moment.
    pub async fn view_complete(&self) -> View {
        let mut done = self.inner.complete.subscribe();
        let _ = done.wait_for(|&d| d).await;
        self.view()
    }

    /// Whether the worker's first view is complete; see
    /// [`view_complete`](Self::view_complete).
    pub fn is_view_complete(&self) -> bool {
        *self.inner.complete.borrow()
    }

    /// The workers in its view, itself included, in ascending order.
    pub fn peers(&self) -> Vec<WorkerId> {
        self.mesh().view().members().to_vec()
    }

    /// Its view.
    pub fn view(&self) -> View {
        self.mesh().view()
    }

    /// Whether this worker is cut off: others are in its view, but its own
    /// last probes went unanswered, by their targets and by every helper
    /// (three in a row by default; protocol.md, section 9.2). A worker cut
    /// off alone accuses nobody, so it keeps its view, while the others may declare it dead; once
    /// its links work again, it rejoins them. Placement still computes
    /// over its view, so work that must not run twice on both sides of a
    /// partition should check this, or use state that needs a majority.
    /// It is not the [`health`](Self::health) the worker announces.
    pub fn is_degraded(&self) -> bool {
        self.mesh()
            .with_membership(|m| m.is_degraded())
            .unwrap_or(false)
    }

    /// What the group knows about worker `worker`.
    pub fn peer(&self, worker: WorkerId) -> Option<PeerInfo> {
        self.mesh().peer_info(worker)
    }

    /// The node this worker runs on, if its host named it.
    pub fn node(&self) -> Option<String> {
        self.mesh().announced(crate::wire::META_NODE)
    }

    /// The healthiest worker of the view on `node`, if any runs there:
    /// for a per-node service, the one worker that serves that node.
    pub fn on_node(&self, node: &str) -> Option<PeerInfo> {
        let mesh = self.mesh();
        mesh.view()
            .members()
            .iter()
            .filter_map(|&id| crate::nodes::info(mesh, id))
            .filter(|p| p.node.as_deref() == Some(node))
            .min_by_key(|p| p.health)
    }

    /// How this worker says it is doing.
    pub fn health(&self) -> Health {
        Health::of_meta(self.mesh().announced(crate::wire::META_HEALTH).as_deref())
    }

    /// Announces how this worker is doing; the group sees it in
    /// [`PeerInfo::health`], and keyed work prefers healthier workers.
    /// While one of the worker's durable stores fails, the group sees it
    /// degraded at least.
    pub fn set_health(&self, health: Health) {
        self.mesh().set_health(health);
    }

    /// The `k` workers placement ranks first for `key`, as every member
    /// with the same view computes them.
    pub fn place(&self, key: &[u8], k: usize) -> Vec<WorkerId> {
        self.mesh().place(key, k)
    }

    /// A stream of [`Event`]s from now on. A subscriber that falls more
    /// than 1024 events behind loses the oldest.
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.inner.events.channel.subscribe()
    }

    /// Calls `function` on worker `worker` of the service (this one
    /// included) with `args`, whose [`Value::Callable`]s refer to
    /// `callables`.
    pub async fn call(
        &self,
        worker: WorkerId,
        function: &str,
        args: Vec<Value>,
        callables: Vec<Callable>,
    ) -> Result<Reply, Failure> {
        self.mesh().takes_writes()?;
        let handles = callables.into_iter().map(|c| c.0).collect();
        let (pedigree, _root) = self.mesh().begin(None, function, &args);
        let deadline = self.mesh().driver.deadline(CALL_DEADLINE);
        let answer = if worker == self.id() {
            self.mesh()
                .call_local(
                    function.to_string(),
                    args,
                    handles,
                    Origin {
                        pedigree: Some(pedigree),
                        ..Origin::default()
                    },
                    deadline,
                )
                .await
        } else {
            self.mesh()
                .peer_call(worker, function, args, handles, None, pedigree, deadline)
                .await
        };
        answer.map(Reply::from_answer)
    }

    /// Calls `function` on the worker responsible for `key`: the first in
    /// placement's ranking, unless this worker sees it overloaded (bounded
    /// loads), then the next in rank. If the function's law, as this
    /// worker's service declares it, is `read-only` or `idempotent`, a
    /// failed attempt is tried on the next worker of that order, and the
    /// call goes to other workers while the first may still answer if
    /// membership suspects that one; a `once` function is sent to one worker only.
    pub async fn call_key(
        &self,
        key: &[u8],
        function: &str,
        args: Vec<Value>,
        callables: Vec<Callable>,
    ) -> Result<Reply, Failure> {
        self.mesh().takes_writes()?;
        let handles = callables.into_iter().map(|c| c.0).collect();
        let deadline = self.mesh().driver.deadline(CALL_DEADLINE);
        let (pedigree, _root) = self.mesh().begin(None, function, &args);
        self.mesh()
            .route(
                function.to_string(),
                args,
                handles,
                key.to_vec(),
                deadline,
                Origin {
                    pedigree: Some(pedigree),
                    ..Origin::default()
                },
            )
            .await
            .map(Reply::from_answer)
    }

    /// Calls `function` on one worker of the service, this one included,
    /// that this worker chooses by load: the cheapest of two workers drawn
    /// from the view and this one, by calls in flight and latency. Retried
    /// on another worker only if the function's law allows it.
    pub async fn call_any(
        &self,
        function: &str,
        args: Vec<Value>,
        callables: Vec<Callable>,
    ) -> Result<Reply, Failure> {
        self.mesh().takes_writes()?;
        let handles = callables.into_iter().map(|c| c.0).collect();
        let deadline = self.mesh().driver.deadline(CALL_DEADLINE);
        let (pedigree, _root) = self.mesh().begin(None, function, &args);
        self.mesh()
            .route_any(
                function.to_string(),
                args,
                handles,
                deadline,
                Origin {
                    pedigree: Some(pedigree),
                    ..Origin::default()
                },
                true,
            )
            .await
            .map(Reply::from_answer)
    }

    /// Calls `function` on every other worker in the view, all at once.
    pub async fn broadcast(
        &self,
        function: &str,
        args: Vec<Value>,
        callables: Vec<Callable>,
    ) -> Vec<(WorkerId, Result<Reply, Failure>)> {
        let handles = callables.into_iter().map(|c| c.0).collect();
        let (pedigree, _root) = self.mesh().begin(None, function, &args);
        let deadline = self.mesh().driver.deadline(CALL_DEADLINE);
        self.mesh()
            .broadcast(function, args, handles, None, pedigree, deadline)
            .await
            .into_iter()
            .map(|(w, a)| (w, a.map(Reply::from_answer)))
            .collect()
    }

    /// Opens the declared `map` named `name`.
    pub fn map(&self, name: &str) -> Result<Store, Failure> {
        self.open(name, StateKind::Map)
    }

    /// Opens the declared `register` named `name`.
    pub fn register(&self, name: &str) -> Result<Store, Failure> {
        self.open(name, StateKind::Register)
    }

    /// Opens the declared hold `name`.
    pub fn hold(&self, name: &str) -> Result<Hold, Failure> {
        match self.mesh().holds.get(name) {
            Some(rt) => Ok(Hold::new(self.mesh().clone(), rt.clone())),
            None => Err(Failure::new(
                FailureKind::NotFound,
                format!("no hold {name} is declared"),
            )),
        }
    }

    /// Opens the declared `blob` object `name`.
    pub fn blob(&self, name: &str) -> Result<Blob, Failure> {
        match self.mesh().blobs.get(name) {
            Some(rt) => Ok(Blob::new(self.mesh().clone(), rt.clone())),
            None => Err(Failure::new(
                FailureKind::NotFound,
                format!("no blob {name} is declared"),
            )),
        }
    }

    fn open(&self, name: &str, kind: StateKind) -> Result<Store, Failure> {
        // The effect records are the runtime library's own.
        let kind_of = (name != crate::effects::EFFECTS)
            .then(|| self.mesh().state.kind(name))
            .flatten();
        match kind_of {
            Some(k) if k == kind => Ok(Store {
                worker: self.clone(),
                name: name.to_string(),
            }),
            Some(k) => Err(Failure::new(
                FailureKind::Invalid,
                format!("{name} is declared as a {k:?}, not a {kind:?}"),
            )),
            None => Err(Failure::new(
                FailureKind::NotFound,
                format!("no state object {name} is declared"),
            )),
        }
    }

    /// Announces new addresses (besides the member address, which stays)
    /// and a new detail to the group. Peers get [`Event::Updated`].
    pub fn update(&self, addrs: Vec<String>, detail: Detail) {
        self.mesh().update(addrs, detail);
    }

    /// Statistics for tests and diagnostics: (links, export entries,
    /// import entries).
    pub fn table_sizes(&self) -> (usize, usize, usize) {
        self.mesh().table_sizes()
    }
}

/// A declared state object, opened with [`Worker::map`] or
/// [`Worker::register`].
///
/// A `map` is coordination-free: a write applies at once and spreads; the
/// last writer wins per key. A `register` is a leaderless quorum register:
/// a write is visible to every read that starts after it returns.
pub struct Store {
    worker: Worker,
    name: String,
}

impl Store {
    /// The value under `key`, if any. Callables in it come back by name,
    /// and are invoked through their owner.
    pub async fn get(&self, key: &[u8]) -> Result<Option<Reply>, Failure> {
        let mesh = self.worker.mesh();
        mesh.state
            .get(mesh, &self.name, key)
            .await?
            .map(reply_of)
            .transpose()
    }

    /// For a `register`: stores `new` under `key` (removes it, with `None`)
    /// if the register holds `expected` (`None`: nothing, never written or
    /// removed), as one atomic step; otherwise changes nothing and returns
    /// the value it holds. Values are compared by their encoding, so a
    /// value that holds callables never matches.
    ///
    /// It runs as a round of Paxos over the key's replica set: two
    /// compare-and-sets from the same value never both succeed. Under
    /// contention it may fail with `failed`, having taken effect or not;
    /// read the register to find out. A `put` on the same register at the
    /// same time may fail the same way. A `map` fails with `invalid`.
    pub async fn compare_and_set(
        &self,
        key: &[u8],
        expected: Option<&Value>,
        new: Option<&Value>,
        callables: Vec<Callable>,
    ) -> Result<Swap, Failure> {
        let mesh = self.worker.mesh();
        mesh.takes_writes()?;
        let encode = |value: &Value, n: usize| {
            noxerve_datatype::Payload::encode(value, vec![(); n])
                .map(|p| p.data)
                .map_err(|e| Failure::new(FailureKind::Invalid, e.to_string()))
        };
        let expected = expected
            .map(|v| {
                encode(v, 0).map(|data| Stored {
                    data,
                    callables: Vec::new(),
                })
            })
            .transpose()?;
        let new = match new {
            Some(v) => Some(Stored {
                data: encode(v, callables.len())?,
                callables: callables
                    .into_iter()
                    .map(|c| {
                        let n = c.0.pin(mesh.counts());
                        (n.owner, n.local_id)
                    })
                    .collect(),
            }),
            None => None,
        };
        match mesh
            .state
            .compare_and_set(mesh, &self.name, key, expected, new)
            .await?
        {
            Ok(()) => Ok(Swap::Done),
            Err(found) => Ok(Swap::Found(found.map(reply_of).transpose()?)),
        }
    }

    /// Stores `value`, whose [`Value::Callable`]s refer to `callables`,
    /// under `key`. Stored callables stay alive.
    pub async fn put(
        &self,
        key: &[u8],
        value: &Value,
        callables: Vec<Callable>,
    ) -> Result<(), Failure> {
        let mesh = self.worker.mesh();
        let data = noxerve_datatype::Payload::encode(value, vec![(); callables.len()])
            .map_err(|e| Failure::new(FailureKind::Invalid, e.to_string()))?
            .data;
        let callables = callables
            .into_iter()
            .map(|c| {
                let n = c.0.pin(mesh.counts());
                (n.owner, n.local_id)
            })
            .collect();
        mesh.state
            .put(
                mesh,
                &self.name,
                key.to_vec(),
                Some(Stored { data, callables }),
            )
            .await
    }

    /// Removes `key`.
    pub async fn remove(&self, key: &[u8]) -> Result<(), Failure> {
        let mesh = self.worker.mesh();
        mesh.state.put(mesh, &self.name, key.to_vec(), None).await
    }

    /// Lists the keys of a `map` that start with `prefix`, in ascending
    /// byte order, a page of at most `limit` (at least 1) at a time. Pass
    /// `None` for the first page and the previous page's
    /// [`Keys::next`] for the next one.
    ///
    /// It lists this worker's copy of the map, which holds every key: a
    /// key this worker wrote is listed at once, and one written elsewhere
    /// once anti-entropy brings it, within a few seconds. A `register`
    /// lists no keys: it fails with `invalid`.
    pub async fn keys(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
        limit: usize,
    ) -> Result<Keys, Failure> {
        let mesh = self.worker.mesh();
        let (keys, more) = mesh.state.keys(&self.name, prefix, after, limit.max(1))?;
        let next = if more { keys.last().cloned() } else { None };
        Ok(Keys { keys, next })
    }
}

impl Store {
    /// Watches the keys of a `map` that start with `prefix` (all of them,
    /// with an empty prefix): a stream of their changes, from the start or
    /// from where `from`, a [`Cursor`] of an earlier watch, left off.
    ///
    /// The watch is a read-only copy of those keys, kept on this worker and
    /// served by a replica that the runtime library picks and moves when it
    /// is gone. Delivery is at least once and applied idempotently: a
    /// batch holds only what changed the copy, so a change is never
    /// reported twice, a removal comes as [`Change::Removed`], and a
    /// value overwritten before it was delivered may never be seen. The
    /// cursor never goes back; the values it reports may be overwritten or
    /// removed. A `register` cannot be watched yet: it fails with
    /// `invalid`, and so does a cursor of another map or prefix.
    ///
    /// [`Change::Removed`]: crate::watch::Change::Removed
    pub fn watch(&self, prefix: &[u8], from: Option<Cursor>) -> Result<Watch, Failure> {
        let mesh = self.worker.mesh();
        if mesh.state.kind(&self.name) != Some(StateKind::Map) {
            return Err(Failure::new(
                FailureKind::Invalid,
                format!("[state.{}] is not a map; only a map is watched", self.name),
            ));
        }
        let view = crate::watch::view_of(&self.name, prefix, from)?;
        Ok(Watch::start(mesh, &self.name, view))
    }
}

/// What [`Store::compare_and_set`] did.
#[derive(Debug)]
pub enum Swap {
    /// The register held the expected value; it holds the new one now.
    Done,
    /// The register held this value instead (`None`: nothing), and was not
    /// changed.
    Found(Option<Reply>),
}

/// A stored value as a reply: callables come back by name, and are invoked
/// through their owner.
pub(crate) fn reply_of(stored: Stored) -> Result<Reply, Failure> {
    let handles: Vec<Handle> = stored
        .callables
        .iter()
        .map(|&(owner, local_id)| Handle::named(CallableRef { owner, local_id }))
        .collect();
    let value = noxerve_datatype::Payload {
        data: stored.data,
        callables: vec![(); handles.len()],
    }
    .decode()
    .map_err(|e| Failure::new(FailureKind::Invalid, e.to_string()))?;
    Ok(Reply::from_answer((value, handles)))
}

/// A page of keys, from [`Store::keys`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    /// The keys, in ascending byte order.
    pub keys: Vec<Vec<u8>>,
    /// Where the next page starts, to pass as `after`; `None` when this is
    /// the last page.
    pub next: Option<Vec<u8>>,
}

/// Runs a native worker's jobs until it stops: each call and invocation in
/// its own task.
async fn run_native(
    worker: Worker,
    functions: Functions,
    mut inbox: mpsc::UnboundedReceiver<Job>,
    mut stopped: oneshot::Receiver<()>,
) {
    let mut counts: BTreeMap<u64, i64> = BTreeMap::new();
    loop {
        let job = tokio::select! {
            biased;
            _ = &mut stopped => break,
            job = inbox.recv() => match job {
                Some(job) => job,
                None => break,
            },
        };
        let (f, args, handles, local, caller, pedigree, reply) = match job {
            Job::Call {
                function,
                args,
                handles,
                local,
                caller,
                pedigree,
                reply,
                ..
            } => match functions.map.get(&function) {
                Some((_, _, f)) => (f.clone(), args, handles, local, caller, pedigree, reply),
                None => {
                    let _ = reply.send(Err(Failure::new(
                        FailureKind::NotFound,
                        format!("no function {function}"),
                    )));
                    continue;
                }
            },
            Job::Invoke {
                local_id,
                args,
                handles,
                pedigree,
                reads,
                reply,
                ..
            } => {
                // A callable of Rust code has no law of its own, so its id
                // says that it may change something, and a call that reads
                // invokes none.
                if let Some(refused) = crate::callables::law_refusal(reads, local_id) {
                    let _ = reply.send(Err(refused));
                    continue;
                }
                let f = worker
                    .inner
                    .native
                    .lock()
                    .expect("native lock")
                    .get(&local_id)
                    .cloned();
                match f {
                    Some(f) => {
                        let pedigree = Some(pedigree);
                        (f, vec![args], handles, None, None, pedigree, reply)
                    }
                    None => {
                        let _ = reply.send(Err(Failure::new(
                            FailureKind::NotFound,
                            format!("no callable {local_id}"),
                        )));
                        continue;
                    }
                }
            }
            Job::Count(local_id, delta) => {
                let count = counts.entry(local_id).or_default();
                *count += i64::from(delta);
                if *count <= 0 {
                    counts.remove(&local_id);
                    // Dropped with the lock released: what the function
                    // keeps may take locks as it goes.
                    let gone = (worker.inner.native.lock())
                        .expect("native lock")
                        .remove(&local_id);
                    drop(gone);
                }
                continue;
            }
            Job::Closed(_) => continue,
        };
        let request = Request {
            worker: worker.clone(),
            args,
            callables: handles.into_iter().map(Callable).collect(),
            local,
            caller,
        };
        worker.mesh().driver.spawn(async move {
            // The calls the function makes are children of this one.
            let answer: Answer = match pedigree {
                Some(p) => crate::pedigree::CURRENT.scope(p, f(request)).await,
                None => f(request).await,
            }
            .map(Reply::into_answer);
            let _ = reply.send(answer);
        });
    }
}

/// Calls a hosted component's `lifecycle.start`, and tells `began` what it
/// gave. If it started, runs its jobs, many at once in its one instance,
/// until the worker stops; then calls `lifecycle.stop`.
///
/// An instance that ends, as a stuck task ends it, is made again in place
/// and started again, every time, and the worker serves on in its group
/// with its holds. Only a new instance that cannot be made, or whose
/// `start` fails, takes the worker out of its group.
async fn run_wasm(
    mut hosted: Hosted,
    host: &crate::host::Host,
    events: Events,
    began: oneshot::Sender<Result<(), WorkerError>>,
    stopped: oneshot::Receiver<()>,
) {
    let fault = |e: crate::host::HostError| events.emit(Event::Fault(e.fault()));
    let mut stopped = Some(stopped);
    let start = match hosted.start(&mut stopped).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(WorkerError::Invalid(format!(
            "the component did not start: {e:?}"
        ))),
        Err(e) if e.trapped() => {
            let failed =
                WorkerError::Invalid(format!("the component did not start: {}", e.fault()));
            fault(e);
            Err(failed)
        }
        Err(e) => Err(e.into()),
    };
    let failed = start.is_err();
    let _ = began.send(start);
    if failed {
        return;
    }
    // Told to stop while `start` ran, it serves nothing.
    while stopped.is_some() {
        let Err(e) = hosted.serve(&mut stopped, &fault).await else {
            break;
        };
        let trapped = e.trapped();
        fault(e);
        if !trapped {
            break;
        }
        // After a trap nothing runs in the instance, `stop` included.
        let renewed = match hosted.renew(host).await {
            Ok(()) => match hosted.start(&mut stopped).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(f)) => Err(crate::host::HostError::Wasm(wasmtime::Error::msg(format!(
                    "the component did not start again: {f:?}"
                )))),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        if let Err(e) = renewed {
            // A worker that serves nothing leaves its group: the calls
            // queued for it end with `unavailable` as it drops them, and
            // later ones go to the workers that stay.
            fault(e);
            let mesh = hosted.mesh().clone();
            drop(hosted);
            mesh.leave().await;
            return;
        }
    }
    if let Err(e) = hosted.stop().await {
        fault(e);
    }
}

#[cfg(all(test, unix))]
// The tests act as programs do: they start tasks and wait on the clock.
#[allow(clippy::disallowed_methods)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::wire::{Frame, RefusedReason};
    use noxerve_net::Link as _;

    /// A member at a Unix socket under `dir` that refuses every join with
    /// `reason`, as a member that has just started refuses with
    /// `not-announced`.
    async fn refusing(dir: &std::path::Path, reason: RefusedReason) -> String {
        let addr = format!("unix://{}", dir.join("refusing.s").display());
        let parsed: LinkAddr = addr.parse().unwrap();
        let key = Arc::new(PeerKey::generate().unwrap());
        let listener = noxerve_net::UnixLink::new(key)
            .listen(&parsed)
            .await
            .unwrap();
        tokio::spawn(async move {
            while let Ok(conn) = listener.accept().await {
                tokio::spawn(async move {
                    while let Ok(Some(bytes)) = conn.recv().await {
                        if let Ok(Frame::Join(join)) = wire::decode(&bytes) {
                            let refused = Frame::Refused(wire::Refused {
                                id: join.id,
                                reason,
                                message: "refused by the test".into(),
                                incarnation: None,
                            });
                            let _ = conn.send(wire::encode(&refused).unwrap()).await;
                        }
                    }
                });
            }
        });
        addr
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_join_refused_by_one_member_tries_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let busy = refusing(dir.path(), RefusedReason::NotAnnounced).await;
        let worker = || Worker::builder("org.example.handshake").admit_any();
        let founder = worker().start().await.unwrap();
        let at = founder.addrs()[0].clone();
        // The order is random: whichever answers first, the founder admits.
        for _ in 0..8 {
            let joined = worker().join(&busy).join(&at).start().await.unwrap();
            assert!(joined.admitted().is_some());
            joined.shutdown().await;
        }
        // Alone, the refusal is the answer.
        let refused = worker().join(&busy).start().await.unwrap_err();
        assert!(
            matches!(
                refused,
                WorkerError::Join(JoinError::Refused {
                    reason: RefusedReason::NotAnnounced,
                    ..
                })
            ),
            "{refused}"
        );
        // A worker that may found does.
        let founded = worker()
            .join(&busy)
            .founding(Founding::Found)
            .start()
            .await
            .unwrap();
        assert!(founded.admitted().is_none());
        founded.shutdown().await;
        // A denial ends the join, whatever the other addresses would say.
        let denying = tempfile::tempdir().unwrap();
        let denied = refusing(denying.path(), RefusedReason::Denied).await;
        for founding in [Founding::Fail, Founding::Wait, Founding::Found] {
            let refused = worker()
                .join(&denied)
                .founding(founding)
                .start()
                .await
                .unwrap_err();
            assert!(
                matches!(
                    refused,
                    WorkerError::Join(JoinError::Refused {
                        reason: RefusedReason::Denied,
                        ..
                    })
                ),
                "{refused}"
            );
        }
        founder.shutdown().await;
    }

    /// Workers started one after another, each joining through the one
    /// started just before, find each other: a member that is still
    /// joining answers the next one's join once it is in the group itself.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_chain_of_starting_workers_forms_one_group() {
        let mut workers = vec![
            Worker::builder("org.example.chain")
                .admit_any()
                .start()
                .await
                .unwrap(),
        ];
        for _ in 0..4 {
            let last = workers.last().unwrap().addrs()[0].clone();
            let w = Worker::builder("org.example.chain")
                .admit_any()
                .join(last)
                .start()
                .await
                .unwrap();
            workers.push(w);
        }
        let mut all: Vec<WorkerId> = workers.iter().map(Worker::id).collect();
        all.sort_unstable();
        for _ in 0..200 {
            if workers.iter().all(|w| w.peers() == all) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for w in &workers {
            assert_eq!(w.peers(), all);
        }
        for w in workers {
            w.shutdown().await;
        }
    }
}
