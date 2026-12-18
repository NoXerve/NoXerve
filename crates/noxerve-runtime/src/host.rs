//! Hosting one worker: the wasmtime engine, the platform imports
//! (`noxerve:platform`), and dynamic calls into the worker's own exports.
//!
//! Each worker is its own process, so a [`Hosted`] owns its whole wasmtime
//! store. Several workers never share a process. The platform imports
//! reach other workers through the worker's [`Mesh`].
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
use noxerve_pkg::{Law, Manifest, StateKind, Storage};
use noxerve_placement::WorkerId;
use tokio::sync::mpsc;
use wasmtime::component::types::ComponentItem;
use wasmtime::component::{
    Component, Func, HasSelf, Instance, Linker, Resource, ResourceAny, ResourceTable, ResourceType,
    Type, Val,
};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::spaces::wasi::{SpacesCtx, SpacesView};
use crate::spaces::{Mode, Spaces, local::Local};

use crate::callables::{Handle, Route};
use crate::effects::EffectKey;
use crate::mesh::{Answer, Mesh};
use crate::pedigree::Pedigree;
use crate::serve::Job;
use crate::wire::{DROP_SESSION, Failure, FailureKind, Stored};
use noxerve_replication::effect::RequestId;

pub use crate::callables::CallableRef;

mod holds;
mod kernel;

pub use holds::{HoldingRef, TokenRef};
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
        },
    });
}

use bindings::noxerve::platform::types::{Error as WitError, Payload as WitPayload};
use bindings::noxerve::platform::{group, hold, log, peer, state, types};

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
}

impl HostError {
    /// The failure a caller sees.
    pub fn failure(&self) -> Failure {
        let kind = match self {
            HostError::NoSuchFunction(_) => FailureKind::NotFound,
            HostError::Types { .. } | HostError::Data(_) => FailureKind::Invalid,
            HostError::KernelMode(_) | HostError::Holds(_) => FailureKind::Denied,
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

/// The engine and the platform imports. One per process is enough: it
/// can host any number of components.
pub struct Host {
    engine: Engine,
    /// The user world, `service-worker`, for every component.
    user: Linker<WorkerState>,
    /// The kernel world, `kernel-worker`, for components granted kernel
    /// mode only.
    kernel: Linker<WorkerState>,
    ticking: Arc<AtomicBool>,
}

impl Host {
    /// Creates the engine. With `cache_dir`, compiled components are cached
    /// there, so a process that restarts, or another process on the same
    /// machine, skips compilation.
    pub fn new(cache_dir: Option<&Path>) -> Result<Self, HostError> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.epoch_interruption(true);
        if let Some(dir) = cache_dir {
            std::fs::create_dir_all(dir)?;
            let mut cache = wasmtime::CacheConfig::new();
            cache.with_directory(std::path::absolute(dir)?);
            config.cache(Some(wasmtime::Cache::new(cache)?));
        }
        let engine = Engine::new(&config)?;

        let mut user = Linker::new(&engine);
        crate::spaces::wasi::add_to_linker(&mut user, WorkerState::spaces)?;
        types::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        group::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        peer::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        state::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        hold::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        log::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        let mut kernel = Linker::new(&engine);
        crate::spaces::wasi::add_to_linker(&mut kernel, WorkerState::spaces)?;
        bindings::KernelWorker::add_to_linker::<_, HasSelf<_>>(&mut kernel, |s| s)?;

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
        })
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
}

impl WasiView for WorkerState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl WorkerState {
    /// The worker's `wasi:filesystem`.
    fn spaces(&mut self) -> SpacesView<'_> {
        SpacesView {
            ctx: &self.spaces,
            table: &mut self.table,
        }
    }

    /// Takes the callables a guest passed in. Each own callable that leaves
    /// the worker is counted from now on.
    fn take_callables(&mut self, handles: Vec<Resource<Handle>>) -> wasmtime::Result<Vec<Handle>> {
        handles
            .into_iter()
            .map(|h| Ok(self.table.delete(h)?.counted(self.mesh.counts())))
            .collect()
    }

    /// Hands callables to the guest as new handles.
    fn give_callables(&mut self, handles: Vec<Handle>) -> wasmtime::Result<Vec<Resource<Handle>>> {
        handles
            .into_iter()
            .map(|h| Ok(self.table.push(h)?))
            .collect()
    }

    /// A payload from the guest: its value and its callables.
    fn take(&mut self, p: WitPayload) -> wasmtime::Result<Result<(Value, Vec<Handle>), WitError>> {
        let handles = self.take_callables(p.callables)?;
        let decoded = noxerve_datatype::Payload {
            data: p.data,
            callables: vec![(); handles.len()],
        }
        .decode();
        Ok(match decoded {
            Ok(value) => Ok((value, handles)),
            Err(e) => Err(WitError::Invalid(e.to_string())),
        })
    }

    /// A payload for the guest.
    fn give(&mut self, value: &Value, handles: Vec<Handle>) -> wasmtime::Result<WitPayload> {
        let n = handles.len();
        let data = noxerve_datatype::Payload::encode(value, vec![(); n])?.data;
        Ok(WitPayload {
            data,
            callables: self.give_callables(handles)?,
        })
    }

    /// An answer from the mesh, for the guest.
    fn answer(&mut self, answer: Answer) -> wasmtime::Result<Result<WitPayload, WitError>> {
        Ok(match answer {
            Ok((value, handles)) => Ok(self.give(&value, handles)?),
            Err(f) => Err(f.into()),
        })
    }
}

impl types::Host for WorkerState {}

impl types::HostCallable for WorkerState {
    async fn new(&mut self, local_id: u64) -> wasmtime::Result<Resource<Handle>> {
        Ok(self.table.push(Handle::own_uncounted(CallableRef {
            owner: self.me,
            local_id,
        }))?)
    }

    async fn call(
        &mut self,
        callable: Resource<Handle>,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        let handle = self.table.get(&callable)?;
        let name = handle.name();
        let own = name.owner == self.me && !matches!(handle.route, Route::Import(_));
        let target = handle.duplicate();
        let (value, handles) = match self.take(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        if own {
            // The SDK runs its own closure when it sees this answer.
            return Ok(Err(WitError::Invalid(if handles.is_empty() {
                format!("{OWN_CALLABLE}{}", name.local_id)
            } else {
                "this callable belongs to the calling worker, which cannot pass it \
                 callables through the host; call the function directly"
                    .into()
            })));
        }
        let answer = self.mesh.invoke(&target, value, handles).await;
        self.answer(answer)
    }

    async fn drop(&mut self, callable: Resource<Handle>) -> wasmtime::Result<()> {
        self.table.delete(callable)?;
        Ok(())
    }
}

impl group::Host for WorkerState {
    async fn my_id(&mut self) -> wasmtime::Result<WorkerId> {
        Ok(self.me)
    }

    async fn peers(&mut self) -> wasmtime::Result<Vec<WorkerId>> {
        Ok(self.mesh.view().members().to_vec())
    }

    async fn place(&mut self, key: Vec<u8>, k: u32) -> wasmtime::Result<Vec<WorkerId>> {
        Ok(self.mesh.place(&key, k as usize))
    }
}

/// The arguments of a peer call: the payload's value is the list of
/// arguments, one per parameter.
fn arguments(value: Value) -> Result<Vec<Value>, WitError> {
    match value {
        Value::List(args) => Ok(args),
        _ => Err(WitError::Invalid(
            "the arguments of a peer call are a list, one value per parameter".into(),
        )),
    }
}

impl WorkerState {
    /// The pedigree of a call of `function` with `args` that the component
    /// makes: a child of the call it runs, or a new root; and the attempt
    /// it is, counting the times the component sent the same call while
    /// running this one.
    pub(super) fn begin(
        &mut self,
        function: &str,
        args: &[Value],
    ) -> (Pedigree, Option<crate::pedigree::RootGuard>, u32) {
        let (pedigree, root) = self.mesh.begin(self.pedigree, function, args);
        let n = self.attempts.entry(pedigree.request).or_insert(0);
        let attempt = *n;
        *n += 1;
        (pedigree, root, attempt)
    }

    /// Sends a peer call once to the worker `choose` picks for its
    /// pedigree and attempt, with the deadline of every peer call.
    async fn call_chosen(
        &mut self,
        choose: impl FnOnce(&Mesh, &Pedigree, u32) -> Option<WorkerId>,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        let (value, handles) = match self.take(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        let args = match arguments(value) {
            Ok(args) => args,
            Err(e) => return Ok(Err(e)),
        };
        let (pedigree, _root, attempt) = self.begin(&function, &args);
        let Some(target) = choose(&self.mesh, &pedigree, attempt) else {
            return Ok(Err(WitError::Invalid(format!(
                "`{function}` has no other worker to run on; this worker calls its own functions directly"
            ))));
        };
        let deadline = self.mesh.driver.deadline(crate::mesh::CALL_DEADLINE);
        let answer = self
            .mesh
            .attempt(
                target,
                &function,
                &args,
                handles,
                crate::mesh::Origin {
                    caller: self.caller.clone(),
                    pedigree: Some(pedigree),
                    ..Default::default()
                },
                deadline,
                false,
            )
            .await;
        self.answer(answer)
    }
}

impl peer::Host for WorkerState {
    async fn call(
        &mut self,
        target: WorkerId,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        let (value, handles) = match self.take(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(Err(e)),
        };
        if target == self.me {
            return Ok(Err(WitError::Invalid(format!(
                "`{function}` is this worker's own function; call it directly"
            ))));
        }
        let args = match arguments(value) {
            Ok(args) => args,
            Err(e) => return Ok(Err(e)),
        };
        let (pedigree, _root, _) = self.begin(&function, &args);
        let answer = self
            .mesh
            .peer_call(
                target,
                &function,
                args,
                handles,
                self.caller.as_deref(),
                pedigree,
            )
            .await;
        self.answer(answer)
    }

    async fn call_any(
        &mut self,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        // Attempt n draws its two choices at the call's request id and n.
        let choose = |mesh: &Mesh, p: &Pedigree, n: u32| mesh.choose_any(false, &[], &p.request, n);
        self.call_chosen(choose, function, args).await
    }

    async fn call_key(
        &mut self,
        key: Vec<u8>,
        attempt: u32,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        let choose = |mesh: &Mesh, _: &Pedigree, _: u32| {
            let order = mesh.key_order(&key, false);
            (!order.is_empty()).then(|| order[attempt as usize % order.len()])
        };
        self.call_chosen(choose, function, args).await
    }

    async fn broadcast(
        &mut self,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Vec<(WorkerId, Result<WitPayload, WitError>)>> {
        let others: Vec<WorkerId> = self
            .mesh
            .view()
            .members()
            .iter()
            .copied()
            .filter(|&w| w != self.me)
            .collect();
        let (value, handles) = match self.take(args)? {
            Ok(taken) => taken,
            Err(e) => return Ok(others.into_iter().map(|w| (w, Err(e.clone()))).collect()),
        };
        let args = match arguments(value) {
            Ok(args) => args,
            Err(e) => return Ok(others.into_iter().map(|w| (w, Err(e.clone()))).collect()),
        };
        let (pedigree, _root, _) = self.begin(&function, &args);
        let answers = self
            .mesh
            .broadcast(&function, args, handles, self.caller.clone(), pedigree)
            .await;
        let mut out = Vec::with_capacity(answers.len());
        for (w, answer) in answers {
            out.push((w, self.answer(answer)?));
        }
        Ok(out)
    }

    async fn caller(&mut self) -> wasmtime::Result<Option<peer::CallerInfo>> {
        Ok(self.caller.as_deref().map(|c| peer::CallerInfo {
            subject: c.subject.clone(),
            groups: c.groups.clone(),
            credential_id: c.id.0.clone(),
            issuer: c.issuer.to_vec(),
        }))
    }
}

impl state::Host for WorkerState {}

impl state::HostStore for WorkerState {
    async fn open(
        &mut self,
        name: String,
    ) -> wasmtime::Result<Result<Resource<StoreRef>, WitError>> {
        match self.declared.get(&name) {
            None => Ok(Err(WitError::NotFound(format!(
                "no [state.{name}] in the manifest"
            )))),
            Some(StateKind::Map | StateKind::Register) => {
                Ok(Ok(self.table.push(StoreRef { name })?))
            }
            Some(kind) => Ok(Err(WitError::Invalid(format!(
                "[state.{name}] is a {kind:?}; a store opens maps and registers"
            )))),
        }
    }

    async fn get(
        &mut self,
        store: Resource<StoreRef>,
        key: Vec<u8>,
    ) -> wasmtime::Result<Result<Option<WitPayload>, WitError>> {
        let name = self.table.get(&store)?.name.clone();
        let mesh = self.mesh.clone();
        match mesh.state.get(&mesh, &name, &key).await {
            Ok(Some(stored)) => {
                let handles = stored
                    .callables
                    .iter()
                    .map(|&(owner, local_id)| Handle::named(CallableRef { owner, local_id }))
                    .collect();
                Ok(Ok(Some(WitPayload {
                    data: stored.data,
                    callables: self.give_callables(handles)?,
                })))
            }
            Ok(None) => Ok(Ok(None)),
            Err(f) => Ok(Err(f.into())),
        }
    }

    async fn put(
        &mut self,
        store: Resource<StoreRef>,
        key: Vec<u8>,
        value: WitPayload,
    ) -> wasmtime::Result<Result<(), WitError>> {
        let name = self.table.get(&store)?.name.clone();
        let handles = self.take_callables(value.callables)?;
        // State keeps callables by name, and keeps this worker's own alive.
        let callables = handles
            .into_iter()
            .map(|h| {
                let n = h.pin(self.mesh.counts());
                (n.owner, n.local_id)
            })
            .collect();
        let stored = Stored {
            data: value.data,
            callables,
        };
        let mesh = self.mesh.clone();
        Ok(mesh
            .state
            .put(&mesh, &name, key, Some(stored))
            .await
            .map_err(Into::into))
    }

    async fn remove(
        &mut self,
        store: Resource<StoreRef>,
        key: Vec<u8>,
    ) -> wasmtime::Result<Result<(), WitError>> {
        let name = self.table.get(&store)?.name.clone();
        let mesh = self.mesh.clone();
        Ok(mesh
            .state
            .put(&mesh, &name, key, None)
            .await
            .map_err(Into::into))
    }

    async fn drop(&mut self, store: Resource<StoreRef>) -> wasmtime::Result<()> {
        self.table.delete(store)?;
        Ok(())
    }
}

impl log::Host for WorkerState {
    async fn write(&mut self, level: log::Level, message: String) -> wasmtime::Result<()> {
        eprintln!("[{level:?}] {}#{}: {message}", self.service, self.me);
        Ok(())
    }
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
                reply,
                ..
            } => {
                let state = self.store.data_mut();
                state.caller = caller;
                state.pedigree = pedigree;
                let answer = match self.call_with(&function, args, handles, sessions).await {
                    Ok(r) => Ok((r.value, r.callables)),
                    Err(e) => Err(e.failure()),
                };
                let state = self.store.data_mut();
                state.caller = None;
                state.pedigree = None;
                state.attempts.clear();
                let _ = reply.send(answer);
            }
            Job::Invoke {
                local_id,
                args,
                handles,
                reply,
            } => {
                let answer = match self.invoke_with(local_id, &args, handles).await {
                    Ok(Ok(r)) => Ok((r.value, r.callables)),
                    Ok(Err(e)) => Err(e.into()),
                    Err(e) => Err(e.failure()),
                };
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

    /// Invokes one of this worker's callables, as if a holder of the
    /// handle had called it.
    #[cfg(test)]
    pub async fn invoke(
        &mut self,
        local_id: u64,
        args: &Value,
    ) -> Result<Result<Value, CallError>, HostError> {
        Ok(self
            .invoke_with(local_id, args, Vec::new())
            .await?
            .map(|r| r.value))
    }

    /// [`Hosted::invoke`], with the callables `args` refers to.
    pub async fn invoke_with(
        &mut self,
        local_id: u64,
        args: &Value,
        handles: Vec<Handle>,
    ) -> Result<Result<Reply, CallError>, HostError> {
        let args = self.store.data_mut().give(args, handles)?;
        let reply = self
            .bindings
            .noxerve_platform_callables()
            .call_invoke(&mut self.store, local_id, &args)
            .await?;
        match reply {
            Ok(p) => match self.store.data_mut().take(p)? {
                Ok((value, callables)) => Ok(Ok(Reply { value, callables })),
                Err(e) => Ok(Err(e)),
            },
            Err(e) => Ok(Err(e)),
        }
    }

    /// The functions this worker exports from its own interfaces, as
    /// `interface.function` (resource functions as
    /// `interface.[constructor]session`, `interface.[method]session.greet`).
    pub fn functions(&self) -> Vec<String> {
        let engine = self.store.engine();
        let mut out = Vec::new();
        for (name, export) in self.component.component_type().exports(engine) {
            if !self.manifest.interfaces.exports.iter().any(|e| e == name) {
                continue;
            }
            if let ComponentItem::ComponentInstance(instance) = export.ty {
                let short = short_name(name);
                for (function, item) in instance.exports(engine) {
                    if matches!(item.ty, ComponentItem::ComponentFunc(_)) {
                        out.push(format!("{short}.{function}"));
                    }
                }
            }
        }
        out
    }

    /// The law of each function [`Hosted::functions`] lists, from the
    /// manifest's `[laws]`, under both names a call may use: with the
    /// interface's short name (`greet.echo`) and with its full name
    /// (`example:hello/greet@0.1.0.echo`). A function without a law, which
    /// a checked package cannot have, is `once`. With each, its effect key
    /// if it names one: the position of the parameter, and the function's
    /// full name.
    pub(crate) fn keyed_laws(&self) -> Vec<(String, Law, Option<EffectKey>)> {
        let engine = self.store.engine();
        let mut out = Vec::new();
        for (name, export) in self.component.component_type().exports(engine) {
            if !self.manifest.interfaces.exports.iter().any(|e| e == name) {
                continue;
            }
            if let ComponentItem::ComponentInstance(instance) = export.ty {
                let short = short_name(name);
                for (function, item) in instance.exports(engine) {
                    if let ComponentItem::ComponentFunc(f) = item.ty {
                        let declared = self.manifest.law_of(Some(name), function);
                        let law = declared.map_or(Law::Once, |l| l.law);
                        let key = declared
                            .and_then(|l| l.effect_key.as_deref())
                            .and_then(|param| f.params().position(|(p, _)| p == param))
                            .map(|param| EffectKey {
                                param,
                                function: format!("{name}.{function}"),
                            });
                        out.push((format!("{short}.{function}"), law, key.clone()));
                        out.push((format!("{name}.{function}"), law, key));
                    }
                }
            }
        }
        out
    }

    /// Who may call each function [`Hosted::functions`] lists, from the
    /// manifest's `[access]`, under both names a call may use, with the
    /// name the deployment's policy knows it by (`greet.echo`).
    pub(crate) fn access(&self) -> crate::credentials::Access {
        let engine = self.store.engine();
        let mut out = Vec::new();
        for (name, export) in self.component.component_type().exports(engine) {
            if !self.manifest.interfaces.exports.iter().any(|e| e == name) {
                continue;
            }
            if let ComponentItem::ComponentInstance(instance) = export.ty {
                let short = short_name(name);
                for (function, item) in instance.exports(engine) {
                    if matches!(item.ty, ComponentItem::ComponentFunc(_)) {
                        let who = self.manifest.access_of(Some(name), function);
                        let policy_name = format!("{short}.{function}");
                        out.push((policy_name.clone(), policy_name.clone(), who.clone()));
                        out.push((format!("{name}.{function}"), policy_name, who));
                    }
                }
            }
        }
        let default = self.manifest.access_of(None, "");
        crate::credentials::Access::new(out, default)
    }

    /// The functions [`Hosted::functions`] lists that take or return a
    /// handle other than a callable, such as a session, under both names a
    /// call may use. Such a call runs on the worker its client is
    /// connected to, which holds the client's sessions.
    pub fn pinned(&mut self) -> Vec<String> {
        let callable = ResourceType::host::<Handle>();
        let mut out = Vec::new();
        for name in self.functions() {
            let Ok(func) = self.func(&name) else {
                continue;
            };
            let ty = func.ty(&self.store);
            let session = ty.params().any(|(_, t)| holds_session(&t, callable))
                || ty.results().any(|t| holds_session(&t, callable));
            if session {
                if let Some((interface, function)) = self.resolve(&name) {
                    out.push(format!("{interface}.{function}"));
                }
                out.push(name);
            }
        }
        out
    }

    /// Calls an exported function by name with component values.
    ///
    /// `function` is `interface.function`, where `interface` is either the
    /// short name (`greet`) or the full name (`example:hello/greet@0.1.0`)
    /// of one of the interfaces the manifest declares under `[interfaces]`.
    #[cfg(test)]
    pub async fn call(&mut self, function: &str, args: &[Val]) -> Result<Vec<Val>, HostError> {
        let func = self.func(function)?;
        let mut results = vec![Val::Bool(false); func.ty(&self.store).results().len()];
        func.call_async(&mut self.store, args, &mut results).await?;
        Ok(results)
    }

    /// Calls an exported function by name with NoxDataType values, converted
    /// to and from the function's WIT types: records are maps by field name,
    /// variants are `"case"` or `{"case": payload}`, results are
    /// `{"ok": ..}` or `{"err": ..}`, `option` is `Null` or the value.
    ///
    /// Callables in the result become [`Value::Callable`] entries of the
    /// reply. Other handles, such as sessions, cannot be returned this way:
    /// the worker drops them and the call fails with [`HostError::Types`].
    #[cfg(test)]
    pub async fn call_value(&mut self, function: &str, args: &[Value]) -> Result<Reply, HostError> {
        self.call_with(function, args.to_vec(), Vec::new(), None)
            .await
    }

    /// [`Hosted::call_value`], with the callables the arguments refer to
    /// (for parameters of type `callable`). With `sessions`, the number of
    /// a client's connection, sessions in the result are kept for that
    /// connection and written `session:<n>`, and arguments may name them.
    pub async fn call_with(
        &mut self,
        function: &str,
        args: Vec<Value>,
        handles: Vec<Handle>,
        sessions: Option<u64>,
    ) -> Result<Reply, HostError> {
        let func = self.func(function)?;
        let mismatch = |reason: String| HostError::Types {
            function: function.to_string(),
            reason,
        };
        let ty = func.ty(&self.store);
        if ty.params().len() != args.len() {
            let names: Vec<_> = ty.params().map(|(name, _)| name).collect();
            return Err(mismatch(format!(
                "takes {} argument(s) ({}), got {}",
                names.len(),
                names.join(", "),
                args.len()
            )));
        }

        // The callables in the arguments, as handles the guest can take.
        let callable_type = ResourceType::host::<Handle>();
        let mut offered: Vec<Option<ResourceAny>> = Vec::new();
        for handle in handles {
            let r = self
                .store
                .data_mut()
                .table
                .push(handle)
                .map_err(|e| HostError::Wasm(e.into()))?;
            offered.push(Some(ResourceAny::try_from_resource(r, &mut self.store)?));
        }
        let mut moved_sessions: Vec<u64> = Vec::new();
        let table = sessions.and_then(|c| self.sessions.get(&c));
        let converted = ty
            .params()
            .zip(&args)
            .map(|((name, t), v)| {
                let mut resource = |v: &Value, t: &Type| -> Result<Val, String> {
                    let (rt, owned) = match t {
                        Type::Own(rt) => (*rt, true),
                        Type::Borrow(rt) => (*rt, false),
                        _ => return Err("not a handle".into()),
                    };
                    match v {
                        Value::Callable(i) if rt == callable_type => {
                            let slot = offered
                                .get_mut(i.0 as usize)
                                .ok_or_else(|| format!("no callable {}", i.0))?;
                            let any =
                                slot.ok_or_else(|| format!("callable {} passed twice", i.0))?;
                            // A borrowed callable stays offered, and comes
                            // back after the call.
                            if owned {
                                *slot = None;
                            }
                            Ok(Val::Resource(any))
                        }
                        Value::Text(s) if s.starts_with(SESSION) => {
                            let n: u64 = s[SESSION.len()..]
                                .parse()
                                .map_err(|_| format!("not a session: {s}"))?;
                            let any = table
                                .and_then(|t| t.get(&n))
                                .copied()
                                .ok_or_else(|| format!("no {s} on this connection"))?;
                            if owned {
                                moved_sessions.push(n);
                            }
                            Ok(Val::Resource(any))
                        }
                        _ => Err(
                            "expected a handle: a callable, or a session as `session:<n>`".into(),
                        ),
                    }
                };
                crate::values::to_val(v, &t, &mut resource)
                    .map_err(|e| mismatch(format!("`{name}`: {e}")))
            })
            .collect::<Result<Vec<_>, _>>();
        // Callables the guest did not take (or only borrowed) come back.
        let unused: Vec<ResourceAny> = offered.into_iter().flatten().collect();
        let params = match converted {
            Ok(p) => p,
            Err(e) => {
                for any in unused {
                    self.forget_offered(any)?;
                }
                return Err(e);
            }
        };
        if let Some(c) = sessions {
            for n in moved_sessions {
                if let Some(t) = self.sessions.get_mut(&c) {
                    t.remove(&n);
                }
            }
        }
        let mut results = vec![Val::Bool(false); ty.results().len()];
        let called = func
            .call_async(&mut self.store, &params, &mut results)
            .await;
        for any in unused {
            self.forget_offered(any)?;
        }
        called?;

        let mut callables = Vec::new();
        let mut others: Vec<ResourceAny> = Vec::new();
        let mut kept: Vec<ResourceAny> = Vec::new();
        let mut taken: Vec<ResourceAny> = Vec::new();
        let mut value = Value::Null;
        let mut failed = None;
        let next_session = &mut self.next_session;
        for result in results {
            let converted = crate::values::from_val(result, &mut |any| {
                if any.ty() == callable_type {
                    taken.push(any);
                    Ok(Value::Callable(noxerve_datatype::CallableIndex(
                        (taken.len() - 1) as u32,
                    )))
                } else if sessions.is_some() {
                    *next_session += 1;
                    kept.push(any);
                    Ok(Value::Text(format!("{SESSION}{next_session}")))
                } else {
                    others.push(any);
                    Err(
                        "returns a session, which only a client connected to this worker \
                         can hold"
                            .into(),
                    )
                }
            });
            match converted {
                Ok(v) => value = v,
                Err(e) => failed = Some(e),
            }
        }
        for any in others {
            any.resource_drop_async(&mut self.store).await?;
        }
        if let Some(c) = sessions {
            let first = self.next_session + 1 - kept.len() as u64;
            let table = self.sessions.entry(c).or_default();
            for (i, any) in kept.into_iter().enumerate() {
                table.insert(first + i as u64, any);
            }
        }
        for any in taken {
            callables.push(self.callable(Val::Resource(any))?);
        }
        if let Some(reason) = failed {
            return Err(mismatch(reason));
        }
        Ok(Reply { value, callables })
    }

    /// Takes back a callable handle offered to the guest that it did not
    /// keep.
    fn forget_offered(&mut self, any: ResourceAny) -> Result<(), HostError> {
        if let Ok(r) = any.try_into_resource::<Handle>(&mut self.store) {
            let _ = self.store.data_mut().table.delete(r);
        }
        Ok(())
    }

    /// Reads a callable handle that a call returned. The runtime library holds it
    /// from now on; dropping it gives it back (see [`Hosted::release`]).
    pub fn callable(&mut self, value: Val) -> Result<Handle, HostError> {
        let Val::Resource(any) = value else {
            return Err(HostError::Wasm(wasmtime::format_err!(
                "not a resource: {value:?}"
            )));
        };
        let handle: Resource<Handle> = any.try_into_resource(&mut self.store)?;
        let handle = self
            .store
            .data_mut()
            .table
            .delete(handle)
            .map_err(|e| HostError::Wasm(e.into()))?;
        Ok(handle.counted(self.mesh.counts()))
    }

    /// Gives back a handle that [`Hosted::callable`] took. Once the runtime library
    /// holds no reference to one of this worker's callables, the worker's
    /// `callables.drop` frees it.
    ///
    /// The runtime library counts the handles it holds: those it took from the
    /// worker, those in export tables of its connections, and those it gave
    /// the worker back. Handles the worker made itself and kept are not
    /// counted.
    #[cfg(test)]
    pub async fn release(&mut self, callable: Handle) -> Result<(), HostError> {
        drop(callable);
        self.settle().await
    }

    /// Drops a resource handle (a session, for instance) that a call
    /// returned, which tells the worker that its holder is gone.
    #[cfg(test)]
    pub async fn drop_handle(&mut self, value: Val) -> Result<(), HostError> {
        if let Val::Resource(any) = value {
            any.resource_drop_async(&mut self.store).await?;
        }
        Ok(())
    }

    fn func(&mut self, function: &str) -> Result<Func, HostError> {
        let (interface, name) = self
            .resolve(function)
            .ok_or_else(|| HostError::NoSuchFunction(function.into()))?;
        let missing = || HostError::NoSuchFunction(function.to_string());
        let iface = self
            .instance
            .get_export_index(&mut self.store, None, &interface)
            .ok_or_else(missing)?;
        let index = self
            .instance
            .get_export_index(&mut self.store, Some(&iface), name)
            .ok_or_else(missing)?;
        self.instance
            .get_func(&mut self.store, index)
            .ok_or_else(missing)
    }

    fn resolve<'a>(&self, function: &'a str) -> Option<(String, &'a str)> {
        let exports = &self.manifest.interfaces.exports;
        if let Some(full) = exports.iter().find(|e| {
            function.len() > e.len()
                && function.starts_with(e.as_str())
                && function.as_bytes()[e.len()] == b'.'
        }) {
            return Some((full.clone(), &function[full.len() + 1..]));
        }
        let (short, name) = function.split_once('.')?;
        let full = exports.iter().find(|e| short_name(e) == short)?;
        Some((full.clone(), name))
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

/// Whether a value of type `t` holds a handle other than a `callable`.
fn holds_session(t: &Type, callable: ResourceType) -> bool {
    match t {
        Type::Own(r) | Type::Borrow(r) => *r != callable,
        Type::List(l) => holds_session(&l.ty(), callable),
        Type::FixedLengthList(l) => holds_session(&l.ty(), callable),
        Type::Map(m) => holds_session(&m.key(), callable) || holds_session(&m.value(), callable),
        Type::Record(r) => r.fields().any(|f| holds_session(&f.ty, callable)),
        Type::Tuple(t) => t.types().any(|t| holds_session(&t, callable)),
        Type::Variant(v) => v
            .cases()
            .any(|c| c.ty.as_ref().is_some_and(|t| holds_session(t, callable))),
        Type::Option(o) => holds_session(&o.ty(), callable),
        Type::Result(r) => {
            r.ok().is_some_and(|t| holds_session(&t, callable))
                || r.err().is_some_and(|t| holds_session(&t, callable))
        }
        Type::Future(_) | Type::Stream(_) => true,
        _ => false,
    }
}

/// `example:hello/greet@0.1.0` → `greet`.
fn short_name(interface: &str) -> &str {
    let tail = interface.rsplit_once('/').map_or(interface, |(_, t)| t);
    tail.split_once('@').map_or(tail, |(n, _)| n)
}

/// The worker's WASI context and its storage spaces: no environment, no
/// arguments, no network sockets, and no files except the spaces its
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
mod tests {
    use super::*;
    use crate::mesh::{Events, MeshConfig};
    use noxerve_net::PeerKey;

    pub(super) const HELLO_WASM: &[u8] = include_bytes!("../testdata/hello.wasm");
    pub(super) const HELLO_MANIFEST: &str = include_str!("../testdata/hello.toml");
    /// A service that writes to its storage spaces (examples/files), with
    /// a `/data` of 1 MiB.
    const FILES_WASM: &[u8] = include_bytes!("../testdata/files.wasm");
    const FILES_MANIFEST: &str = include_str!("../testdata/files.toml");

    /// Hosts the hello component as the service `manifest` describes,
    /// with the grant `kernel`.
    pub(super) async fn spawn_with(
        root: &Path,
        manifest: Manifest,
        kernel: Option<crate::kernel::Kernel>,
    ) -> Result<Hosted, HostError> {
        spawn_component(root, HELLO_WASM, manifest, kernel, None).await
    }

    /// Hosts `wasm` as the service `manifest` describes, with the grant
    /// `kernel` and the package assets `assets`.
    async fn spawn_component(
        root: &Path,
        wasm: &[u8],
        manifest: Manifest,
        kernel: Option<crate::kernel::Kernel>,
        assets: Option<PathBuf>,
    ) -> Result<Hosted, HostError> {
        let host = Host::new(None).unwrap();
        let component = host.compile(wasm).unwrap();
        let key = Arc::new(PeerKey::generate().unwrap());
        let (mesh, inbox) = Mesh::new(MeshConfig {
            key: key.clone(),
            service: manifest.service.id.clone(),
            digest: "test".into(),
            seed: b"test".to_vec(),
            replicas: 3,
            loads: Default::default(),
            state: manifest
                .state
                .iter()
                .map(|(name, s)| (name.clone(), s.kind))
                .collect(),
            holds: Default::default(),
            blobs: Default::default(),
            lending: Default::default(),
            credential: Vec::new(),
            detail: Default::default(),
            announced: Default::default(),
            admit: Arc::new(|_| crate::Decision::Allow),
            credentials: None,
            relay_limits: Default::default(),
            events: Events {
                channel: tokio::sync::broadcast::channel(16).0,
                callback: None,
            },
            incarnation: 1,
            starts: Arc::default(),
            driver: crate::driver::Driver::os(key),
        });
        let config = HostedConfig {
            mesh,
            inbox,
            root: root.into(),
            assets,
            kernel,
        };
        Hosted::spawn(&host, &component, manifest, config).await
    }

    async fn hello(root: &Path) -> Hosted {
        let manifest = Manifest::parse(HELLO_MANIFEST).unwrap();
        spawn_with(root, manifest, None).await.unwrap()
    }

    #[tokio::test]
    async fn the_manifest_says_who_may_call_and_the_guest_sees_its_caller() {
        let dir = tempfile::tempdir().unwrap();
        let text = format!(
            "{HELLO_MANIFEST}\n[access]\n\"*\" = [\"authenticated\"]\n\
             \"example:hello/greet@0.1.0#echo\" = [\"anyone\"]\n"
        );
        let manifest = Manifest::parse(&text).unwrap();
        let mut w = spawn_with(dir.path(), manifest, None).await.unwrap();
        let access = w.access();
        let anyone = |f: &str| {
            crate::credentials::admit_call(
                None,
                &access,
                crate::credentials::Asked {
                    service: "org.noxerve.example.hello",
                    function: f,
                    law: Law::ReadOnly,
                    held: None,
                    peer: noxerve_net::PeerId([1; 32]),
                    from_group: false,
                },
            )
            .is_ok()
        };
        assert!(anyone("greet.echo"));
        assert!(anyone("example:hello/greet@0.1.0.echo"));
        assert!(!anyone("greet.whoami"));
        assert!(!anyone("example:hello/greet@0.1.0.seen"));

        // `peer.caller`, as the guest reads it while it runs a call.
        let state = w.store.data_mut();
        assert!(peer::Host::caller(state).await.unwrap().is_none());
        let issuer = noxerve_credential::IssuerKey::from_seed(&[5; 32]);
        let credentials = crate::Credentials::new(
            noxerve_credential::TrustSet::new([issuer.public_key()]),
            Default::default(),
        );
        let bytes = noxerve_credential::Credential::issue(
            &issuer,
            &noxerve_credential::Claims::new("ada", 0).groups(["ops"]),
        )
        .unwrap()
        .to_bytes();
        let held = Arc::new(crate::credentials::Held::new(bytes));
        let caller = crate::credentials::admit_call(
            Some(&credentials),
            &access,
            crate::credentials::Asked {
                service: "org.noxerve.example.hello",
                function: "greet.whoami",
                law: Law::ReadOnly,
                held: Some(held),
                peer: noxerve_net::PeerId([1; 32]),
                from_group: false,
            },
        )
        .unwrap();
        state.caller = caller;
        let seen = peer::Host::caller(state).await.unwrap().unwrap();
        assert_eq!(seen.subject, "ada");
        assert_eq!(seen.groups, ["ops"]);
        assert_eq!(seen.issuer, issuer.public_key());
        assert_eq!(seen.credential_id.len(), 64);
    }

    #[test]
    fn short_names() {
        assert_eq!(short_name("example:hello/greet@0.1.0"), "greet");
        assert_eq!(short_name("example:hello/greet"), "greet");
        assert_eq!(short_name("greet"), "greet");
    }

    #[tokio::test]
    async fn hosts_the_hello_service() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = hello(dir.path()).await;
        let me = w.id();
        w.start().await.unwrap().unwrap();

        let names = w.functions();
        for f in [
            "greet.echo",
            "greet.whoami",
            "greet.greeter",
            "greet.seen",
            "greet.relay",
        ] {
            assert!(names.contains(&f.to_string()), "{f} in {names:?}");
        }

        // The laws come from the manifest, under both names of a function.
        let laws: std::collections::HashMap<String, Law> = w
            .keyed_laws()
            .into_iter()
            .map(|(name, law, key)| {
                assert_eq!(key, None, "{name} names no effect key");
                (name, law)
            })
            .collect();
        assert_eq!(laws["greet.echo"], Law::ReadOnly);
        assert_eq!(laws["example:hello/greet@0.1.0.echo"], Law::ReadOnly);
        assert_eq!(laws["greet.greeter"], Law::Idempotent);
        assert_eq!(laws["greet.[method]session.greet"], Law::Once);
        assert_eq!(laws.len(), 2 * names.len());

        // Session functions run where their client is connected; a
        // function that only takes or returns callables does not.
        let pinned = w.pinned();
        for f in [
            "greet.[constructor]session",
            "greet.[method]session.greet",
            "example:hello/greet@0.1.0.[constructor]session",
        ] {
            assert!(pinned.contains(&f.to_string()), "{f} in {pinned:?}");
        }
        for f in ["greet.echo", "greet.greeter", "greet.relay"] {
            assert!(!pinned.contains(&f.to_string()), "{f} in {pinned:?}");
        }

        // Plain typed functions, by short and by full interface name.
        let hi = vec![Val::String("hi".into())];
        assert_eq!(w.call("greet.echo", &hi).await.unwrap(), hi);
        assert_eq!(
            w.call("example:hello/greet@0.1.0.echo", &hi).await.unwrap(),
            hi
        );
        assert_eq!(
            w.call("greet.whoami", &[]).await.unwrap(),
            vec![Val::Record(vec![
                ("worker".into(), Val::U64(me)),
                ("peers".into(), Val::List(vec![Val::U64(me)])),
            ])]
        );
        assert!(matches!(
            w.call("greet.nope", &[]).await,
            Err(HostError::NoSuchFunction(_))
        ));

        // A session: constructed with a name, keeps a counter, and records
        // the visitor in the declared `visitors` map.
        let opened = w
            .call("greet.[constructor]session", &[Val::String("ada".into())])
            .await
            .unwrap();
        let Val::Result(Ok(Some(session))) = opened.into_iter().next().unwrap() else {
            panic!("session refused");
        };
        let session = *session;
        let greet = w
            .call(
                "greet.[method]session.greet",
                std::slice::from_ref(&session),
            )
            .await
            .unwrap();
        assert_eq!(
            greet,
            vec![Val::String(format!("hello, ada, from worker {me}"))]
        );
        let count = w
            .call(
                "greet.[method]session.count",
                std::slice::from_ref(&session),
            )
            .await
            .unwrap();
        assert_eq!(count, vec![Val::U32(1)]);
        w.drop_handle(session).await.unwrap();
        let mesh = w.mesh().clone();
        let visitor = mesh.state.get(&mesh, "visitors", b"ada").await.unwrap();
        let visitor = noxerve_datatype::Payload::<()>::decode(&noxerve_datatype::Payload {
            data: visitor.expect("ada visited").data,
            callables: vec![],
        })
        .unwrap();
        assert_eq!(visitor, Value::Int(me as i64));
        assert_eq!(
            w.call("greet.seen", &[Val::String("ada".into())])
                .await
                .unwrap(),
            vec![Val::Option(Some(Box::new(Val::U64(me))))]
        );
        assert_eq!(
            w.call("greet.seen", &[Val::String("bob".into())])
                .await
                .unwrap(),
            vec![Val::Option(None)]
        );
        // A peer call to this worker itself is refused: there is nobody
        // else in its view.
        let relayed = w.call("greet.relay", &[Val::U64(me)]).await.unwrap();
        assert!(
            matches!(&relayed[..], [Val::Result(Err(Some(_)))]),
            "{relayed:?}"
        );

        // The service refuses a session without a name.
        let refused = w
            .call("greet.[constructor]session", &[Val::String(String::new())])
            .await
            .unwrap();
        assert_eq!(
            refused,
            vec![Val::Result(Err(Some(Box::new(Val::String(
                "a session needs a name".into()
            )))))]
        );

        // A callable: the handle names this worker, and invoking it runs
        // the guest's `callables.invoke`.
        let handle = w.call("greet.greeter", &[]).await.unwrap().remove(0);
        let greeter = w.callable(handle).unwrap();
        let name = greeter.name();
        assert_eq!(
            name,
            CallableRef {
                owner: me,
                local_id: 1
            }
        );
        assert_eq!(
            w.invoke(name.local_id, &Value::Null)
                .await
                .unwrap()
                .unwrap(),
            Value::Text(format!("hello from worker {me}"))
        );
        assert!(w.invoke(99, &Value::Null).await.unwrap().is_err());

        // Released by the host, the callable is freed in the worker.
        w.release(greeter).await.unwrap();
        assert!(matches!(
            w.invoke(name.local_id, &Value::Null).await.unwrap(),
            Err(CallError::NotFound(_))
        ));

        w.stop().await.unwrap();
    }

    #[tokio::test]
    async fn calls_with_noxdatatype_values() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = hello(dir.path()).await;
        let me = w.id();
        w.start().await.unwrap().unwrap();

        let echo = w
            .call_value("greet.echo", &[Value::Text("hi".into())])
            .await
            .unwrap();
        assert_eq!(echo.value, Value::Text("hi".into()));
        assert!(echo.callables.is_empty());

        let whoami = w.call_value("greet.whoami", &[]).await.unwrap();
        assert_eq!(
            whoami.value,
            Value::Map(BTreeMap::from([
                ("worker".into(), Value::Int(me as i64)),
                ("peers".into(), Value::List(vec![Value::Int(me as i64)])),
            ]))
        );

        // Arguments must fit the WIT types.
        for args in [vec![], vec![Value::Int(1)]] {
            assert!(matches!(
                w.call_value("greet.echo", &args).await,
                Err(HostError::Types { .. })
            ));
        }

        // A callable in the result is a handle the caller holds until it
        // releases it.
        let greeter = w.call_value("greet.greeter", &[]).await.unwrap();
        assert_eq!(
            greeter.value,
            Value::Callable(noxerve_datatype::CallableIndex(0))
        );
        let mut callables = greeter.callables;
        assert_eq!(callables.len(), 1, "one callable expected");
        let handle = callables.remove(0);
        let name = handle.name();
        assert_eq!(name.owner, me);
        assert!(w.invoke(name.local_id, &Value::Null).await.unwrap().is_ok());
        w.release(handle).await.unwrap();
        assert!(
            w.invoke(name.local_id, &Value::Null)
                .await
                .unwrap()
                .is_err()
        );

        // Without a client connection to keep it, a session is closed.
        assert!(matches!(
            w.call_value("greet.[constructor]session", &[Value::Text("ada".into())])
                .await,
            Err(HostError::Types { .. })
        ));
        w.stop().await.unwrap();
    }

    #[tokio::test]
    async fn own_callables_are_handed_back_to_the_sdk() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = hello(dir.path()).await;
        let state = w.store.data_mut();
        let empty = || WitPayload {
            data: noxerve_datatype::Payload::<()>::encode(&Value::Null, vec![])
                .unwrap()
                .data,
            callables: vec![],
        };

        // The worker calls a handle to its own callable 5: the host cannot
        // enter the worker again, so it tells the SDK to run it.
        let own = types::HostCallable::new(state, 5).await.unwrap();
        let answer = types::HostCallable::call(state, own, empty())
            .await
            .unwrap();
        assert!(
            matches!(&answer, Err(WitError::Invalid(m)) if *m == format!("{OWN_CALLABLE}5")),
            "{answer:?}"
        );

        // With callables in the arguments, it refuses: they went to the
        // host with the call.
        let own = types::HostCallable::new(state, 5).await.unwrap();
        let arg = types::HostCallable::new(state, 6).await.unwrap();
        let mut args = empty();
        args.callables.push(arg);
        let answer = types::HostCallable::call(state, own, args).await.unwrap();
        let Err(WitError::Invalid(message)) = answer else {
            panic!("refusal expected: {answer:?}");
        };
        assert!(!message.starts_with(OWN_CALLABLE), "{message}");

        // Another worker's callable, named as in state: its owner is not
        // in the view.
        let theirs = state
            .table
            .push(Handle::named(CallableRef {
                owner: 8,
                local_id: 5,
            }))
            .unwrap();
        let answer = types::HostCallable::call(state, theirs, empty())
            .await
            .unwrap();
        assert!(matches!(answer, Err(WitError::Unavailable(_))));
    }

    /// The files service, as a worker whose directory is `root`.
    async fn files(root: &Path, assets: &Path) -> Hosted {
        let manifest = Manifest::parse(FILES_MANIFEST).unwrap();
        let mut w = spawn_component(root, FILES_WASM, manifest, None, Some(assets.into()))
            .await
            .unwrap();
        w.start().await.unwrap().unwrap();
        w
    }

    /// `files.fill`: appends `len` bytes to `path` through `std::fs`.
    async fn fill(w: &mut Hosted, path: &str, len: u64) -> Result<u64, (String, u64)> {
        let args = [Val::String(path.into()), Val::U64(len)];
        let out = w.call("files.fill", &args).await.unwrap();
        match &out[..] {
            [Val::Result(Ok(Some(n)))] => match **n {
                Val::U64(n) => Ok(n),
                ref other => panic!("{other:?}"),
            },
            [Val::Result(Err(Some(e)))] => match &**e {
                Val::Tuple(t) => match &t[..] {
                    [Val::String(kind), Val::U64(n)] => Err((kind.clone(), *n)),
                    other => panic!("{other:?}"),
                },
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    /// `files.size` or `files.remove` on `path`: the length, or the kind
    /// of the error.
    async fn on(w: &mut Hosted, function: &str, path: &str) -> Result<u64, String> {
        let out = w.call(function, &[Val::String(path.into())]).await.unwrap();
        match &out[..] {
            [Val::Result(Ok(None))] => Ok(0),
            [Val::Result(Ok(Some(n)))] => match **n {
                Val::U64(n) => Ok(n),
                ref other => panic!("{other:?}"),
            },
            [Val::Result(Err(Some(e)))] => match &**e {
                Val::String(kind) => Err(kind.clone()),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    /// `files.write-raw`: writes through `wasi:filesystem` itself.
    async fn write_raw(
        w: &mut Hosted,
        name: &str,
        offset: u64,
        len: u64,
        stream: bool,
    ) -> Result<u64, String> {
        let args = [
            Val::String("/data".into()),
            Val::String(name.into()),
            Val::U64(offset),
            Val::U64(len),
            Val::Bool(stream),
        ];
        let out = w.call("files.write-raw", &args).await.unwrap();
        match &out[..] {
            [Val::Result(Ok(Some(n)))] => match **n {
                Val::U64(n) => Ok(n),
                ref other => panic!("{other:?}"),
            },
            [Val::Result(Err(Some(e)))] => match &**e {
                Val::String(code) => Err(code.clone()),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_component_cannot_pass_the_size_of_its_space() {
        const KIB: u64 = 1024;
        const MIB: u64 = 1024 * KIB;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("worker");
        let assets = dir.path().join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("hello.txt"), b"hello").unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::write(root.join("outside/secret"), b"secret").unwrap();
        let data = root.join("data");
        let size = |name: &str| std::fs::metadata(data.join(name)).unwrap().len();

        let mut w = files(&root, &assets).await;
        assert_eq!(fill(&mut w, "/data/a", 512 * KIB).await, Ok(512 * KIB));
        // A hole counts as written: one byte at 1 MiB does not fit.
        assert_eq!(
            write_raw(&mut w, "sparse", MIB, 1, false).await,
            Err("insufficient-space".into())
        );
        assert_eq!(size("sparse"), 0);
        // `/data` holds 1 MiB: 4 KiB for each name, 512 KiB written. A
        // write past the rest fails with insufficient-space, through a
        // descriptor and through a stream, and writes nothing.
        let room = MIB - 2 * crate::spaces::ENTRY - 512 * KIB;
        assert_eq!(
            write_raw(&mut w, "a", 512 * KIB, room + 1, false).await,
            Err("insufficient-space".into())
        );
        assert_eq!(
            write_raw(&mut w, "a", 0, room + 1, true).await,
            Err("insufficient-space".into())
        );
        // The stream took the pieces of 4096 bytes that fitted, which
        // fill the space exactly.
        assert_eq!(size("a"), 512 * KIB + room / 4096 * 4096);
        assert_eq!(2 * crate::spaces::ENTRY + size("a"), MIB);
        assert_eq!(
            write_raw(&mut w, "a", 0, 1, true).await,
            Err("insufficient-space".into())
        );
        // The standard library's own writes stop there too. It writes
        // through the preview 1 adapter that Rust's wasm32-wasip2 target
        // embeds, which reports a failed stream write as an I/O error
        // without asking for its code.
        let Err((kind, written)) = fill(&mut w, "/data/a", MIB).await else {
            panic!("more than 1 MiB went into a space of 1 MiB");
        };
        assert!(
            matches!(kind.as_str(), "StorageFull" | "Uncategorized"),
            "{kind}"
        );
        assert_eq!(written, 0, "{written}");
        assert!(crate::spaces::ENTRY + size("a") <= MIB);

        // A new worker process on the same directory counts the same.
        drop(w);
        let mut w = files(&root, &assets).await;
        assert_eq!(
            write_raw(&mut w, "a", size("a"), MIB, false).await,
            Err("insufficient-space".into())
        );
        assert_eq!(on(&mut w, "files.remove", "/data/a").await, Ok(0));
        assert_eq!(fill(&mut w, "/data/b", 512 * KIB).await, Ok(512 * KIB));

        // Nothing outside the space is reachable, and assets are read-only.
        assert_eq!(
            on(&mut w, "files.size", "/data/../outside/secret").await,
            Err("PermissionDenied".into())
        );
        assert_eq!(on(&mut w, "files.size", "/assets/hello.txt").await, Ok(5));
        assert_eq!(
            fill(&mut w, "/assets/new", 1).await,
            Err(("ReadOnlyFilesystem".into(), 0))
        );
        assert_eq!(
            on(&mut w, "files.remove", "/assets/hello.txt").await,
            Err("ReadOnlyFilesystem".into())
        );
        assert!(assets.join("hello.txt").is_file());
        assert!(!assets.join("new").exists());
        // The worker has no /cache: its manifest declares none.
        assert_eq!(
            fill(&mut w, "/cache/x", 1).await.map_err(|(kind, _)| kind),
            Err("NotFound".into())
        );
    }
}
