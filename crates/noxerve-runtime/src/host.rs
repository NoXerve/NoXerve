//! Hosting one worker: the wasmtime engine, the platform imports
//! (`noxerve:platform`), and dynamic calls into the worker's own exports.
//!
//! Each worker is its own process, so a [`Hosted`] owns its whole wasmtime
//! store. A [`Host`] runs workers of one service only, and refuses a
//! second; its guests read coarse clocks and get no threads (see
//! [`isolation`]). The platform imports reach other workers through the
//! worker's [`Mesh`].
//!
//! The host links one of two worlds into a component. Every component gets
//! the user world, `service-worker`. The kernel world, `kernel-worker`,
//! adds the kernel interfaces (`dynamic`, `manage`; see [`kernel`]) and is
//! linked only into a component whose manifest declares kernel mode and
//! whose host program granted it ([`crate::kernel::Kernel`]). Anywhere else
//! those imports have no definition, and the component does not start.
//!
//! A component reaches its declared holds through the `hold` import, and
//! hears about the holds the runtime library assigns through its `holds`
//! export (see [`holds`]).

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use noxerve_datatype::Value;
use noxerve_pkg::{Manifest, StateKind, Storage};
use noxerve_placement::WorkerId;
use tokio::sync::mpsc;
use wasmtime::component::{Component, HasSelf, Instance, Linker, ResourceAny, ResourceTable};
use wasmtime::{Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder};

use crate::callables::Handle;
use crate::mesh::{Answer, Mesh};
use crate::pedigree::Pedigree;
use crate::serve::Job;
use crate::spaces::wasi::SpacesCtx;
use crate::spaces::{Mode, Spaces, local::Local};
use crate::wire::{DROP_SESSION, Failure, FailureKind};
use noxerve_replication::effect::RequestId;

pub use crate::callables::CallableRef;

mod call;
mod calls;
mod elements;
mod guest;
mod holds;
mod isolation;
mod kernel;

#[cfg(test)]
pub(crate) use guest::MAX_WITHIN;
pub use holds::{HoldingRef, TokenRef};
pub use isolation::CLOCK_STEP;
pub use kernel::SessionRef;

/// The bindings of the kernel world, which includes the user world: one
/// set of types serves both, and the user linker takes only the user
/// world's interfaces from it.
mod bindings {
    wasmtime::component::bindgen!({
        path: "../../wit",
        world: "noxerve:platform/kernel-worker",
        imports: { default: async | trappable },
        exports: { default: async },
        with: {
            "noxerve:platform/types.callable": crate::callables::Handle,
            "noxerve:platform/state.store": super::StoreRef,
            "noxerve:platform/dynamic.session": super::kernel::SessionRef,
            "noxerve:platform/hold.token": super::holds::TokenRef,
            "noxerve:platform/hold.holding": super::holds::HoldingRef,
            "noxerve:platform/call.gather": super::call::GatherRef,
        },
    });
}

use bindings::noxerve::platform::types::{Error as WitError, Payload as WitPayload};
use bindings::noxerve::platform::{call as calling, group, hold, log, peer, state, types};

pub use bindings::noxerve::platform::types::Error as CallError;

/// How often the engine's epoch advances. A running worker yields to the
/// process's other tasks at every tick.
const EPOCH_TICK: Duration = Duration::from_millis(10);

/// How the host answers a worker that calls one of its own callables
/// through `callable.call`: the error `invalid("own-callable:<local-id>")`.
///
/// The host cannot run the call itself, because a component cannot be
/// entered again while it is running. The worker's SDK recognizes this
/// answer and runs its own closure directly (see the SDK's
/// `callables::call`). The host gives it only when the arguments hold no
/// callables, since those were moved to the host with the call.
pub const OWN_CALLABLE: &str = "own-callable:";

/// How the `invalid` error begins that refuses a component's call with no
/// other worker to run on: its worker is alone in its group. The SDK
/// recognizes it and runs the function on its own worker if the worker is
/// still alone when it looks again, and never for a keyed `once` function,
/// which runs only through its effect record.
pub const NO_OTHER_WORKER: &str = "no-other-worker:";

/// How a session handle that a client holds is written in values:
/// `session:<n>`, valid on the connection that opened it.
pub const SESSION: &str = "session:";

/// An open `state.store` handle.
#[derive(Debug)]
pub struct StoreRef {
    name: String,
}

/// Errors from hosting.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// The engine, the component or a call failed.
    #[error("{0}")]
    Wasm(#[from] wasmtime::Error),
    /// A file or directory could not be prepared.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The worker's storage spaces could not be opened.
    #[error("storage spaces: {0}")]
    Spaces(#[from] crate::spaces::Error),
    /// The function name does not match any export.
    #[error("no exported function `{0}`")]
    NoSuchFunction(String),
    /// A NoxDataType value could not be encoded or decoded.
    #[error("{0}")]
    Data(#[from] noxerve_datatype::Error),
    /// Arguments or results do not fit the function's WIT types.
    #[error("`{function}`: {reason}")]
    Types {
        /// The function called.
        function: String,
        /// What does not fit.
        reason: String,
    },
    /// The component, its manifest and its host program disagree about
    /// kernel mode: it imports a kernel interface or declares kernel mode
    /// without the grant, or was granted kernel mode it does not declare.
    #[error("{0}")]
    KernelMode(String),
    /// The manifest declares a hold that the runtime library assigns, and
    /// the component does not export `noxerve:platform/holds`.
    #[error("{0}")]
    Holds(String),
    /// The host runs workers of another service, and runs one service
    /// only: workers of different services do not share a process.
    #[error(
        "this host runs workers of {runs}, and runs one service only: {refused} needs a process of its own"
    )]
    OtherService {
        /// The service the host runs.
        runs: String,
        /// The service refused.
        refused: String,
    },
}

impl HostError {
    /// The failure a caller sees.
    pub fn failure(&self) -> Failure {
        let kind = match self {
            HostError::NoSuchFunction(_) => FailureKind::NotFound,
            HostError::Types { .. } | HostError::Data(_) => FailureKind::Invalid,
            HostError::KernelMode(_) | HostError::Holds(_) | HostError::OtherService { .. } => {
                FailureKind::Denied
            }
            _ => FailureKind::Failed,
        };
        Failure::new(kind, self.to_string())
    }
}

impl From<Failure> for CallError {
    fn from(f: Failure) -> Self {
        match f.kind {
            FailureKind::NotFound => CallError::NotFound(f.message),
            FailureKind::Unavailable => CallError::Unavailable(f.message),
            FailureKind::Denied => CallError::Denied(f.message),
            FailureKind::Invalid => CallError::Invalid(f.message),
            FailureKind::Timeout => CallError::Timeout,
            FailureKind::Failed => CallError::Remote(f.message),
        }
    }
}

impl From<CallError> for Failure {
    fn from(e: CallError) -> Self {
        match e {
            CallError::NotFound(m) => Failure::new(FailureKind::NotFound, m),
            CallError::Unavailable(m) => Failure::new(FailureKind::Unavailable, m),
            CallError::Denied(m) => Failure::new(FailureKind::Denied, m),
            CallError::Invalid(m) => Failure::new(FailureKind::Invalid, m),
            CallError::Timeout => Failure::new(FailureKind::Timeout, "the deadline passed"),
            CallError::Remote(m) => Failure::new(FailureKind::Failed, m),
        }
    }
}

/// The engine and the platform imports, for the workers of one service:
/// the first whose component the host compiles or runs. It refuses any
/// other service ([`HostError::OtherService`]), so a process that embeds
/// it holds one service's code and secrets.
pub struct Host {
    engine: Engine,
    /// The user world, `service-worker`, for every component.
    user: Linker<WorkerState>,
    /// The kernel world, `kernel-worker`, for components granted kernel
    /// mode only.
    kernel: Linker<WorkerState>,
    ticking: Arc<AtomicBool>,
    service: isolation::OneService,
}

impl Host {
    /// Creates the engine. With `cache_dir`, compiled components are cached
    /// there, so a process that restarts, or another process of the same
    /// account on the same machine, skips compilation. The directory is
    /// made private to the account (see [`noxerve_net::create_private_dir`]),
    /// and one that cannot be is refused: wasmtime trusts the compiled code
    /// it finds there, and its names show which components run.
    pub fn new(cache_dir: Option<&Path>) -> Result<Self, HostError> {
        let mut config = isolation::config();
        if let Some(dir) = cache_dir {
            // wasmtime runs the native code it finds there: the directory
            // is this account's alone, and another account's is refused.
            noxerve_net::create_private_dir(dir)?;
            let mut cache = wasmtime::CacheConfig::new();
            cache.with_directory(std::path::absolute(dir)?);
            config.cache(Some(wasmtime::Cache::new(cache)?));
        }
        let engine = Engine::new(&config)?;

        let mut user = Linker::new(&engine);
        crate::spaces::wasi::add_to_linker(&mut user, WorkerState::spaces)?;
        // The `calls` feature: the `values` and `call` interfaces.
        let mut with_calls = types::LinkOptions::default();
        with_calls.calls(true);
        types::add_to_linker::<_, HasSelf<_>>(&mut user, &with_calls, |s| s)?;
        group::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        peer::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        state::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        hold::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        log::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        let mut calls = calling::LinkOptions::default();
        calls.calls(true);
        calling::add_to_linker::<_, HasSelf<_>>(&mut user, &calls, |s| s)?;
        let mut kernel = Linker::new(&engine);
        crate::spaces::wasi::add_to_linker(&mut kernel, WorkerState::spaces)?;
        let mut kernel_calls = bindings::LinkOptions::default();
        kernel_calls.calls(true);
        bindings::KernelWorker::add_to_linker::<_, HasSelf<_>>(&mut kernel, &kernel_calls, |s| s)?;

        // Advance the epoch so running guests yield regularly.
        let ticking = Arc::new(AtomicBool::new(true));
        let (ticker_engine, alive) = (engine.clone(), ticking.clone());
        std::thread::Builder::new()
            .name("noxerve-epoch".into())
            .spawn(move || {
                while alive.load(Ordering::Relaxed) {
                    std::thread::sleep(EPOCH_TICK);
                    ticker_engine.increment_epoch();
                }
            })?;

        Ok(Self {
            engine,
            user,
            kernel,
            ticking,
            service: Default::default(),
        })
    }

    /// The service whose workers this host runs, once it runs one.
    pub fn service(&self) -> Option<&str> {
        self.service.get()
    }

    /// Takes `service` as this host's service, or refuses it if the host
    /// runs workers of another.
    pub(crate) fn claim(&self, service: &str) -> Result<(), HostError> {
        self.service.claim(service)
    }

    /// The user world's linker, for imports that only tests give.
    #[cfg(test)]
    pub(crate) fn user_linker(&mut self) -> &mut Linker<WorkerState> {
        &mut self.user
    }

    /// Compiles a component (or loads it from the cache).
    pub fn compile(&self, wasm: &[u8]) -> Result<Component, HostError> {
        Ok(Component::new(&self.engine, wasm)?)
    }
}

/// The engine of the driver: wasmtime runs the calls of hosted
/// components.
impl crate::driver::Engine for Host {
    type Component = Component;
    type Error = HostError;

    fn compile(&self, wasm: &[u8]) -> Result<Component, HostError> {
        Host::compile(self, wasm)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.ticking.store(false, Ordering::Relaxed);
    }
}

/// Where a worker runs and what it can reach.
pub(crate) struct HostedConfig {
    /// The worker's mesh: its id, view, links and replicated state.
    pub mesh: Arc<Mesh>,
    /// The jobs the mesh gives the worker, from [`Mesh::new`].
    pub inbox: mpsc::UnboundedReceiver<Job>,
    /// This worker's own directory. `data/` and `cache/` are created under
    /// it when the manifest declares them.
    pub root: PathBuf,
    /// The package's read-only assets, if it has any.
    pub assets: Option<PathBuf>,
    /// The grant of kernel mode from the host program, if it gave one.
    pub kernel: Option<crate::kernel::Kernel>,
}

/// The per-worker data the platform imports work on.
pub(crate) struct WorkerState {
    wasi: WasiCtx,
    /// The worker's storage spaces, its `wasi:filesystem`.
    spaces: SpacesCtx,
    table: ResourceTable,
    limits: StoreLimits,
    me: WorkerId,
    service: String,
    mesh: Arc<Mesh>,
    declared: BTreeMap<String, StateKind>,
    /// What the kernel interfaces keep, in kernel mode only.
    kernel: Option<kernel::KernelState>,
    /// Who made the call the worker is running, as its credential says.
    caller: Option<Arc<crate::credentials::Caller>>,
    /// The request id, root and mark of the call the worker is running:
    /// the calls the component makes are its children.
    pedigree: Option<Pedigree>,
    /// How many times the component sent each of its calls while running
    /// this one: a call sent again is its next attempt.
    attempts: BTreeMap<RequestId, u32>,
    /// When the caller of the call the worker is running stops waiting:
    /// the calls the component makes through `call` end by it.
    deadline: Option<crate::driver::Deadline>,
}

/// A call's result as a NoxDataType value.
#[derive(Debug)]
pub struct Reply {
    /// The result; `Null` for a function without one. Its
    /// [`Value::Callable`] indices refer to `callables`.
    pub value: Value,
    /// The callables the result holds. The caller owns them; dropping a
    /// handle gives it back.
    pub callables: Vec<Handle>,
}

/// One running worker.
pub(crate) struct Hosted {
    store: Store<WorkerState>,
    instance: Instance,
    bindings: bindings::KernelWorker,
    component: Component,
    manifest: Manifest,
    mesh: Arc<Mesh>,
    inbox: mpsc::UnboundedReceiver<Job>,
    backlog: VecDeque<Job>,
    /// How many references the runtime library holds to each of this worker's
    /// callables, by local id.
    counts: BTreeMap<u64, i64>,
    /// Sessions that clients hold, by connection, then by number.
    sessions: BTreeMap<u64, BTreeMap<u64, ResourceAny>>,
    next_session: u64,
    /// What the runtime library tells the worker about its assigned holds.
    hold_news: mpsc::UnboundedReceiver<holds::HoldNews>,
}

/// The worker's next piece of work: a job from the mesh, or news of an
/// assigned hold for its `holds` export.
pub(crate) enum Work {
    /// A job from the mesh.
    Job(Job),
    /// News of an assigned hold.
    Hold(holds::HoldNews),
}

impl Hosted {
    /// Instantiates `component` as the worker described by `config`, with
    /// only what `manifest` grants: its declared storage spaces, its state
    /// objects and its memory limit. `lifecycle.start` is not called yet.
    pub async fn spawn(
        host: &Host,
        component: &Component,
        manifest: Manifest,
        config: HostedConfig,
    ) -> Result<Self, HostError> {
        host.claim(&manifest.service.id)?;
        check_mode(&host.engine, component, &manifest, config.kernel.is_some())?;
        let linker = if config.kernel.is_some() {
            &host.kernel
        } else {
            &host.user
        };
        let (wasi, spaces) = sandbox(&manifest.storage, &config.root, config.assets.as_deref())?;
        let limits = StoreLimitsBuilder::new()
            .memory_size(manifest.limits.memory_mb as usize * 1024 * 1024)
            .build();
        let state = WorkerState {
            wasi,
            spaces,
            table: ResourceTable::new(),
            limits,
            me: config.mesh.me(),
            service: manifest.service.id.clone(),
            mesh: config.mesh.clone(),
            declared: manifest
                .state
                .iter()
                .map(|(name, s)| (name.clone(), s.kind))
                .collect(),
            kernel: config.kernel.map(kernel::KernelState::new),
            caller: None,
            pedigree: None,
            attempts: BTreeMap::new(),
            deadline: None,
        };
        let mut store = Store::new(&host.engine, state);
        store.limiter(|s| &mut s.limits);
        store.epoch_deadline_async_yield_and_update(1);

        let instance = linker.instantiate_async(&mut store, component).await?;
        // Both worlds export the same interfaces.
        let bindings = bindings::KernelWorker::new(&mut store, &instance)?;
        // A worker with assigned holds hears of them through its `holds`
        // export, which it must have.
        let driver = config.mesh.driver.clone();
        let assigned = holds::assigned(&config.mesh);
        let (news, hold_news) = mpsc::unbounded_channel();
        if !assigned.is_empty() {
            if instance
                .get_export_index(&mut store, None, holds::HOLDS_EXPORT)
                .is_none()
            {
                return Err(HostError::Holds(format!(
                    "{} declares the assigned holds {}, and does not export {}",
                    manifest.service.id,
                    assigned
                        .iter()
                        .map(|(n, _)| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    holds::HOLDS_EXPORT
                )));
            }
            for (name, rt) in assigned {
                holds::forward(&driver, name, rt, news.clone());
            }
        }
        Ok(Self {
            store,
            instance,
            bindings,
            component: component.clone(),
            manifest,
            mesh: config.mesh,
            inbox: config.inbox,
            backlog: VecDeque::new(),
            counts: BTreeMap::new(),
            sessions: BTreeMap::new(),
            next_session: 0,
            hold_news,
        })
    }

    /// This worker's id.
    #[cfg(test)]
    pub fn id(&self) -> WorkerId {
        self.store.data().me
    }

    /// The worker's mesh.
    #[cfg(test)]
    pub fn mesh(&self) -> &Arc<Mesh> {
        &self.mesh
    }

    /// Calls `lifecycle.start`.
    pub async fn start(&mut self) -> Result<Result<(), CallError>, HostError> {
        Ok(self
            .bindings
            .noxerve_platform_lifecycle()
            .call_start(&mut self.store)
            .await?)
    }

    /// Calls `lifecycle.stop`.
    pub async fn stop(&mut self) -> Result<(), HostError> {
        Ok(self
            .bindings
            .noxerve_platform_lifecycle()
            .call_stop(&mut self.store)
            .await?)
    }

    /// The next piece of work: a job from the mesh, or news of an assigned
    /// hold. `None` once the mesh gives no more jobs.
    pub async fn next_work(&mut self) -> Option<Work> {
        if let Some(job) = self.backlog.pop_front() {
            return Some(Work::Job(job));
        }
        // News is rare, jobs may be many: the news goes first.
        tokio::select! {
            biased;
            Some(news) = self.hold_news.recv() => Some(Work::Hold(news)),
            job = self.inbox.recv() => job.map(Work::Job),
        }
    }

    /// Runs one piece of work.
    pub async fn work(&mut self, work: Work) -> Result<(), HostError> {
        match work {
            Work::Job(job) => self.run(job).await,
            Work::Hold(news) => self.tell(news).await,
        }
    }

    /// Runs one job from the mesh. Errors of a call go back to its caller;
    /// only a failure of the worker itself is returned.
    pub async fn run(&mut self, job: Job) -> Result<(), HostError> {
        match job {
            Job::Call {
                function,
                args,
                sessions,
                reply,
                ..
            } if function == DROP_SESSION => {
                let answer = self.drop_session(&args, sessions).await;
                let _ = reply.send(answer);
            }
            Job::Call {
                function,
                args,
                handles,
                sessions,
                caller,
                pedigree,
                deadline,
                reply,
                ..
            } => {
                let state = self.store.data_mut();
                state.caller = caller;
                state.pedigree = pedigree;
                state.deadline = Some(deadline);
                let answer = match self.call_with(&function, args, handles, sessions).await {
                    Ok(r) => Ok((r.value, r.callables)),
                    Err(e) => Err(e.failure()),
                };
                let state = self.store.data_mut();
                state.caller = None;
                state.pedigree = None;
                state.deadline = None;
                state.attempts.clear();
                let _ = reply.send(answer);
            }
            Job::Invoke {
                local_id,
                args,
                handles,
                pedigree,
                deadline,
                reply,
            } => {
                let state = self.store.data_mut();
                state.pedigree = Some(pedigree);
                state.deadline = Some(deadline);
                let answer = match self.invoke_with(local_id, &args, handles).await {
                    Ok(Ok(r)) => Ok((r.value, r.callables)),
                    Ok(Err(e)) => Err(e.into()),
                    Err(e) => Err(e.failure()),
                };
                let state = self.store.data_mut();
                state.pedigree = None;
                state.deadline = None;
                state.attempts.clear();
                let _ = reply.send(answer);
            }
            Job::Count(local_id, delta) => self.count(local_id, delta).await?,
            Job::Closed(link) => {
                for (_, session) in self.sessions.remove(&link).unwrap_or_default() {
                    session.resource_drop_async(&mut self.store).await?;
                }
            }
        }
        Ok(())
    }

    /// Closes the session that `args` names, `session:<n>`, on the client
    /// connection `sessions`: its holder dropped it.
    async fn drop_session(&mut self, args: &[Value], sessions: Option<u64>) -> Answer {
        let not_found =
            || Failure::new(FailureKind::NotFound, "no such session on this connection");
        let [Value::Text(text)] = args else {
            return Err(Failure::new(
                FailureKind::Invalid,
                format!("{DROP_SESSION} takes one session, `{SESSION}<n>`"),
            ));
        };
        let n: u64 = text
            .strip_prefix(SESSION)
            .and_then(|n| n.parse().ok())
            .ok_or_else(not_found)?;
        let session = sessions
            .and_then(|c| self.sessions.get_mut(&c))
            .and_then(|t| t.remove(&n))
            .ok_or_else(not_found)?;
        session
            .resource_drop_async(&mut self.store)
            .await
            .map_err(|e| Failure::new(FailureKind::Failed, e.to_string()))?;
        Ok((Value::Null, Vec::new()))
    }

    /// Applies the references the runtime library took or gave back, without
    /// waiting, and keeps other jobs for later.
    #[cfg(test)]
    pub async fn settle(&mut self) -> Result<(), HostError> {
        while let Ok(job) = self.inbox.try_recv() {
            match job {
                Job::Count(local_id, delta) => self.count(local_id, delta).await?,
                other => self.backlog.push_back(other),
            }
        }
        Ok(())
    }

    async fn count(&mut self, local_id: u64, delta: i32) -> Result<(), HostError> {
        let count = self.counts.entry(local_id).or_default();
        *count += i64::from(delta);
        if *count <= 0 {
            self.counts.remove(&local_id);
            self.bindings
                .noxerve_platform_callables()
                .call_drop(&mut self.store, local_id)
                .await?;
        }
        Ok(())
    }
}

/// Checks kernel mode before a component starts: a component imports a
/// kernel interface only in kernel mode, a package that declares kernel
/// mode runs only with the grant, and the grant goes only to a package
/// that declares it.
fn check_mode(
    engine: &Engine,
    component: &Component,
    manifest: &Manifest,
    granted: bool,
) -> Result<(), HostError> {
    let id = &manifest.service.id;
    let declared = manifest.service.mode == noxerve_pkg::Mode::Kernel;
    let kernel_imports: Vec<String> = component
        .component_type()
        .imports(engine)
        .map(|(name, _)| name.to_string())
        .filter(|name| noxerve_pkg::component::is_kernel_interface(name))
        .collect();
    match (declared, granted) {
        (true, true) => Ok(()),
        (false, true) => Err(HostError::KernelMode(format!(
            "the host grants kernel mode to {id}, whose manifest does not declare \
             `mode = \"kernel\"`"
        ))),
        (true, false) => Err(HostError::KernelMode(format!(
            "{id} declares kernel mode, which its host program did not grant \
             (`Wasm::kernel`)"
        ))),
        (false, false) if kernel_imports.is_empty() => Ok(()),
        (false, false) => Err(HostError::KernelMode(format!(
            "{id} imports {}, kernel interfaces, without kernel mode",
            kernel_imports.join(", ")
        ))),
    }
}

/// `example:hello/greet@0.1.0` → `greet`.
fn short_name(interface: &str) -> &str {
    let tail = interface.rsplit_once('/').map_or(interface, |(_, t)| t);
    tail.split_once('@').map_or(tail, |(n, _)| n)
}

/// The worker's WASI context and its storage spaces: clocks in steps of
/// [`CLOCK_STEP`], no environment, no arguments, no network sockets, and
/// no files except the spaces its
/// manifest declares, each held to its size, and the package's assets,
/// read-only. The host serves `wasi:filesystem` itself (see
/// [`crate::spaces`]); wasmtime-wasi's has no preopens and is not linked.
fn sandbox(
    storage: &Storage,
    root: &Path,
    assets: Option<&Path>,
) -> Result<(WasiCtx, SpacesCtx), HostError> {
    let mut b = WasiCtxBuilder::new();
    b.inherit_stderr();
    b.wall_clock(isolation::CoarseWall)
        .monotonic_clock(isolation::CoarseMonotonic::new());
    b.allow_tcp(false)
        .allow_udp(false)
        .allow_ip_name_lookup(false);
    let mut dirs = Vec::new();
    let mut modes = Vec::new();
    let mut paths = Vec::new();
    for (space, name, path) in [
        (storage.data, "data", Storage::DATA),
        (storage.cache, "cache", Storage::CACHE),
    ] {
        if let Some(space) = space {
            // Private to the host's account, whoever made `root`.
            let dir = root.join(name);
            noxerve_net::create_private_dir(&dir)?;
            dirs.push(dir);
            modes.push(Mode::Sized(space.size_bytes()));
            paths.push(path);
        }
    }
    if let Some(dir) = assets.filter(|d| d.is_dir()) {
        dirs.push(dir.to_owned());
        modes.push(Mode::ReadOnly);
        paths.push(Storage::ASSETS);
    }
    let spaces = Spaces::new(Box::new(Local::new(&dirs)?), &modes)?;
    Ok((b.build(), SpacesCtx::new(Arc::new(spaces), &paths)))
}

#[cfg(test)]
pub(crate) mod tests;
