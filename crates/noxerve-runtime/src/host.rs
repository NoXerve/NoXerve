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
use noxerve_version::ApiLevel;
use tokio::sync::mpsc;
use wasmtime::component::{Component, HasSelf, Instance, Linker, ResourceAny, ResourceTable};
use wasmtime::{Engine, Store};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder};

use crate::callables::Handle;
use crate::mesh::Mesh;
use crate::serve::Job;
use crate::spaces::wasi::SpacesCtx;
use crate::spaces::{Mode, Spaces, local::Local};
use crate::wire::{Failure, FailureKind};

pub use crate::callables::CallableRef;

mod call;
mod calls;
mod elements;
mod guest;
pub(crate) mod holds;
pub(crate) mod isolation;
mod kernel;
mod node;
mod renew;
pub(crate) mod room;
mod tasks;

#[cfg(test)]
pub(crate) use guest::MAX_WITHIN;
pub use holds::{HoldingRef, TokenRef};
pub use isolation::CLOCK_STEP;
pub(crate) use isolation::{coarse, push_all};
pub use kernel::SessionRef;
pub use node::{NoRoom, NodeMemory, Over, Refusal};
pub(crate) use tasks::in_place_path;
#[cfg(test)]
pub(crate) use tasks::{invocation, refusal, with_path};

/// The bindings of the kernel world, which includes the user world: one
/// set of types serves both, and the user linker takes only the user
/// world's interfaces from it.
mod bindings {
    wasmtime::component::bindgen!({
        path: ["../../wit", "../../wit/level-2"],
        world: "noxerve:platform/kernel-worker@1.2.0",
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

    /// The interfaces of both levels, under one name: level 1's
    /// (`noxerve:platform@0.1.0`) and level 2's (`@1.2.0`) have no name
    /// in common.
    pub mod platform {
        pub use super::noxerve::platform0_1_0::*;
        pub use super::noxerve::platform1_2_0::*;
    }
}

use bindings::platform::types::{Error as WitError, Payload as WitPayload};
use bindings::platform::{
    call as calling, dynamic, group, hold, log, manage, peer, state, types, values,
};

pub use bindings::platform::types::Error as CallError;

/// Why a call through level 2's `call` failed.
pub(crate) use bindings::platform::call::Failure as CallFailure;

/// How often the engine's epoch advances. A running worker yields to the
/// process's other tasks at every tick.
const EPOCH_TICK: Duration = Duration::from_millis(10);

/// How the host answers a component of level 1 that calls one of its own
/// callables through `callable.call`, with the error
/// `invalid("own-callable:<local-id>")`.
///
/// That import holds the store while it waits, and a component cannot be
/// entered again while it is running, so the host cannot run the call
/// itself. A component of level 1 recognizes this answer and runs its own
/// closure directly. The host gives it only when the arguments hold no
/// callables, since those were moved to the host with the call. A
/// component of level 2 never gets it. It invokes its own callables
/// through `call.invoke`, which gives up the store while it waits, so the
/// callable runs as another task of the instance, and `callable.call`
/// refuses it one of its own with another `invalid`.
pub const OWN_CALLABLE: &str = "own-callable:";

/// How the `invalid` error begins that refuses a component's call with no
/// other worker to run on, in a component of level 1: its worker is alone
/// in its group. The SDK of level 1 recognizes it and runs the function on
/// its own worker if the worker is still alone when it looks again, and
/// never for a keyed `once` function, which runs only through its effect
/// record. A call of level 2 runs in place instead.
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
    /// The package needs a newer API level than this node serves: its
    /// `min-level` is above [`noxerve_version::ApiLevel::NEWEST`].
    #[error("{0}")]
    Level(String),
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
    /// The component uses a WebAssembly feature that its package's API
    /// level does not allow. `docs/security.md` lists the features allowed.
    #[error(
        "the component uses a WebAssembly feature that API level {level} does not allow: {reason}"
    )]
    Feature {
        /// The API level the component was compiled for, its package's
        /// `min-level`.
        level: ApiLevel,
        /// What the validator found.
        reason: String,
    },
    /// The worker refused to start the call, since the handles it brings
    /// would go past the callers' part of the worker's resource table or
    /// past its caller's share of it. Nothing changed, and the room comes
    /// back as calls end.
    #[error("busy: {0}")]
    Busy(String),
    /// A call brings more callables than the worker takes in one call, so
    /// it could never be staged, whatever else runs.
    #[error("more callables than this worker takes in one call ({0} at most)")]
    TooManyHandles(usize),
    /// The node's memory has no room for the worker within its cap
    /// ([`NodeMemory`]). Nothing started, and the room comes back as the
    /// node's workers end.
    #[error("{0}")]
    NoRoom(Box<Refusal>),
    /// The host was given no node memory, and starts no worker without it
    /// ([`Host::node_memory`]).
    #[error("this host was given no node memory, so it starts no worker (Host::node_memory)")]
    NoNodeMemory,
}

impl HostError {
    /// Why the instance ended, if this error ended it: then nothing runs
    /// in it again.
    pub(crate) fn ended(&self) -> Option<String> {
        let HostError::Wasm(e) = self else {
            return None;
        };
        if let Some(stuck) = e.downcast_ref::<tasks::Stuck>() {
            return Some(stuck.to_string());
        }
        let trap = e.downcast_ref::<wasmtime::Trap>()?;
        Some(format!("the component trapped: {trap}"))
    }

    /// Whether the instance ended with this error.
    pub(crate) fn trapped(&self) -> bool {
        self.ended().is_some()
    }

    /// What a fault of this error says: why the instance ended, if it
    /// did, so that the program can start the worker again and say why.
    pub(crate) fn fault(&self) -> String {
        match self.ended() {
            Some(why) => format!("the worker's instance ended, and it serves no more: {why}"),
            None => self.to_string(),
        }
    }

    /// The failure a caller sees.
    pub fn failure(&self) -> Failure {
        // A refusal, since the call or the worker never started here, and
        // a worker with room may run it.
        if let HostError::Busy(_) | HostError::NoRoom(_) = self {
            return Failure::refused(self);
        }
        let kind = match self {
            HostError::NoSuchFunction(_) => FailureKind::NotFound,
            // A component that uses a feature off its level's list is
            // wrong for that level, as a value of the wrong type is.
            // A package whose level no node of its kind serves is a defect
            // of the package, the same on every worker.
            HostError::Types { .. }
            | HostError::Level(_)
            | HostError::Data(_)
            | HostError::Feature { .. }
            | HostError::TooManyHandles(_) => FailureKind::Invalid,
            HostError::KernelMode(_) | HostError::Holds(_) | HostError::OtherService { .. } => {
                FailureKind::Denied
            }
            _ => FailureKind::Failed,
        };
        Failure::new(kind, self.to_string())
    }
}

/// What a level-1 call gives for `f`. Level 1's error has no case for a
/// refusal and keeps its cases, so a refusal is `unavailable`, with a text
/// that begins `refused: `.
impl From<Failure> for CallError {
    fn from(f: Failure) -> Self {
        match f.kind {
            FailureKind::NotFound => CallError::NotFound(f.message),
            FailureKind::Unavailable => CallError::Unavailable(f.message),
            FailureKind::Denied => CallError::Denied(f.message),
            FailureKind::Invalid => CallError::Invalid(f.message),
            FailureKind::Timeout => CallError::Timeout,
            FailureKind::Failed => CallError::Remote(f.message),
            FailureKind::Refused => CallError::Unavailable(format!("refused: {}", f.message)),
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

/// What a level-2 call gives for `f`. A call ends by its deadline, so a
/// timeout is `cancelled`; a refusal, by this worker or another, is
/// `refused`; a cycle on this worker keeps its own case, which its local
/// part names.
impl From<Failure> for CallFailure {
    fn from(f: Failure) -> Self {
        match f.local {
            Some(crate::wire::Local::Cycle(path)) => return CallFailure::Cycle(path),
            Some(crate::wire::Local::ReadOnly(m)) => return CallFailure::ReadOnly(m),
            None => {}
        }
        match f.kind {
            FailureKind::NotFound => CallFailure::NotFound(f.message),
            FailureKind::Unavailable => CallFailure::Unavailable(f.message),
            FailureKind::Denied => CallFailure::Denied(f.message),
            FailureKind::Invalid => CallFailure::Invalid(f.message),
            FailureKind::Timeout => CallFailure::Cancelled,
            FailureKind::Failed => CallFailure::Remote(f.message),
            FailureKind::Refused => CallFailure::Refused(f.message),
        }
    }
}

impl From<CallFailure> for Failure {
    fn from(e: CallFailure) -> Self {
        match e {
            CallFailure::NotFound(m) => Failure::new(FailureKind::NotFound, m),
            CallFailure::Unavailable(m) => Failure::new(FailureKind::Unavailable, m),
            CallFailure::Denied(m) => Failure::new(FailureKind::Denied, m),
            CallFailure::Invalid(m) => Failure::new(FailureKind::Invalid, m),
            CallFailure::Remote(m) => Failure::new(FailureKind::Failed, m),
            CallFailure::Cancelled => Failure::new(FailureKind::Timeout, "cancelled"),
            CallFailure::Refused(m) => Failure::refused(m),
            CallFailure::Cycle(path) => Failure::cycle(path),
            // A refusal of a change in a call that reads is definite.
            CallFailure::ReadOnly(m) => Failure::read_only_message(m),
        }
    }
}

/// The engine and the platform imports, for the workers of one service:
/// the first whose component the host compiles or runs. It refuses any
/// other service ([`HostError::OtherService`]), so a process that embeds
/// it holds one service's code and secrets.
///
/// Each API level has its own engine and linkers. A component runs at its
/// package's `min-level`, and sees only that level's interfaces.
pub struct Host {
    /// Level 1: the interfaces of `noxerve:platform@0.1.0`, and no async
    /// exports or imports.
    first: Level,
    /// Level 2: level 1's interfaces, `values` and `call`, and async
    /// exports and imports.
    second: Level,
    ticking: Arc<AtomicBool>,
    service: isolation::OneService,
    /// The node's memory, as its program gave it, for the account whose
    /// workers this host runs.
    node: Option<Arc<node::Tenancy>>,
}

/// The engine and linkers of one API level.
struct Level {
    /// The WebAssembly features the engine allows, the list of the level
    /// it was made for ([`isolation::features`]).
    features: wasmtime::WasmFeatures,
    engine: Engine,
    /// The user world, `service-worker`, for every component.
    user: Linker<WorkerState>,
    /// The kernel world, `kernel-worker`, for components granted kernel
    /// mode only.
    kernel: Linker<WorkerState>,
}

impl Level {
    /// The engine and linkers of API level `level`, caching compiled
    /// components in `cache_dir`.
    fn new(cache_dir: Option<&Path>, level: ApiLevel) -> Result<Self, HostError> {
        let calls = isolation::calls(level);
        let mut config = isolation::config(level);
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
        types::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        group::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        peer::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        state::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        hold::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        log::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
        let mut kernel = Linker::new(&engine);
        crate::spaces::wasi::add_to_linker(&mut kernel, WorkerState::spaces)?;
        if calls {
            values::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
            calling::add_to_linker::<_, HasSelf<_>>(&mut user, |s| s)?;
            bindings::KernelWorker::add_to_linker::<_, HasSelf<_>>(&mut kernel, |s| s)?;
        } else {
            types::add_to_linker::<_, HasSelf<_>>(&mut kernel, |s| s)?;
            group::add_to_linker::<_, HasSelf<_>>(&mut kernel, |s| s)?;
            peer::add_to_linker::<_, HasSelf<_>>(&mut kernel, |s| s)?;
            state::add_to_linker::<_, HasSelf<_>>(&mut kernel, |s| s)?;
            hold::add_to_linker::<_, HasSelf<_>>(&mut kernel, |s| s)?;
            log::add_to_linker::<_, HasSelf<_>>(&mut kernel, |s| s)?;
            dynamic::add_to_linker::<_, HasSelf<_>>(&mut kernel, |s| s)?;
            manage::add_to_linker::<_, HasSelf<_>>(&mut kernel, |s| s)?;
        }
        Ok(Self {
            features: isolation::features(level),
            engine,
            user,
            kernel,
        })
    }
}

impl Host {
    /// Creates the engines. With `cache_dir`, compiled components are
    /// cached there, so a process that restarts, or another process of the
    /// same account on the same machine, skips compilation. The directory
    /// is made private to the account (see
    /// [`noxerve_net::create_private_dir`]), and one that cannot be is
    /// refused: wasmtime trusts the compiled code it finds there, and its
    /// names show which components run.
    pub fn new(cache_dir: Option<&Path>) -> Result<Self, HostError> {
        let first = Level::new(cache_dir, ApiLevel::FIRST)?;
        let second = Level::new(cache_dir, ApiLevel::SECOND)?;

        // Advance the epochs so running guests yield regularly.
        let ticking = Arc::new(AtomicBool::new(true));
        let engines = [first.engine.clone(), second.engine.clone()];
        let alive = ticking.clone();
        std::thread::Builder::new()
            .name("noxerve-epoch".into())
            .spawn(move || {
                while alive.load(Ordering::Relaxed) {
                    std::thread::sleep(EPOCH_TICK);
                    for engine in &engines {
                        engine.increment_epoch();
                    }
                }
            })?;

        Ok(Self {
            first,
            second,
            ticking,
            service: Default::default(),
            node: None,
        })
    }

    /// Holds the workers this host runs, for `account` at `weight`, to the
    /// node's memory, which every host needs before it starts a worker
    /// ([`HostError::NoNodeMemory`]). Each start takes its lease there
    /// first, its manifest's memory and what the host commits of its own
    /// for the worker ([`NodeMemory::lease_mb`]), within the node's cap, or
    /// is refused before it runs ([`HostError::NoRoom`]), and a new
    /// instance in place of one
    /// that ended runs in the room its worker holds. A host covers one
    /// account. The account and its weight are the program's to give, from
    /// the account entry of the installation it starts, and a weight is at
    /// least 1.
    pub fn node_memory(
        mut self,
        memory: NodeMemory,
        account: impl Into<String>,
        weight: u32,
    ) -> Result<Self, HostError> {
        self.node = Some(Arc::new(node::Tenancy::new(
            memory,
            account.into(),
            weight,
        )?));
        Ok(self)
    }

    /// Takes the node's memory for the worker of `mesh` and `manifest`, off
    /// the executor through the mesh's driver, since a start may wait for
    /// another's at the node's gate, or refuses. A host given no node
    /// memory refuses.
    async fn room(&self, mesh: &Mesh, manifest: &Manifest) -> Result<node::Lease, HostError> {
        let Some(node) = self.node.clone() else {
            return Err(HostError::NoNodeMemory);
        };
        let mb = u64::from(manifest.limits.memory_mb);
        let peer = mesh.peer_id();
        mesh.driver.block(move || node.take(mb, peer)).await?
    }

    /// The engine and linkers of API level `level`, which are the ones made
    /// for the level's own list of features, so that a level never compiles
    /// under another's list. A level that no engine of this host was made for is
    /// refused.
    fn at(&self, level: ApiLevel) -> Result<&Level, HostError> {
        let features = isolation::features(level);
        [&self.first, &self.second]
            .into_iter()
            .find(|l| l.features == features)
            .ok_or_else(|| {
                HostError::Level(format!("this host has no engine for API level {level}"))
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

    /// The user world's linker at `level`, for imports that only tests
    /// give.
    #[cfg(test)]
    pub(crate) fn user_linker(&mut self, level: ApiLevel) -> &mut Linker<WorkerState> {
        if isolation::calls(level) {
            &mut self.second.user
        } else {
            &mut self.first.user
        }
    }

    /// Compiles a component for a package at API level `level`, its
    /// `min-level` (or loads it from the cache). A component that imports
    /// an interface of a higher level is refused, as the packer refuses it.
    pub fn compile(&self, wasm: &[u8], level: ApiLevel) -> Result<Component, HostError> {
        check_imports(wasm, level)?;
        Component::new(&self.at(level)?.engine, wasm)
            .map_err(|e| isolation::refused(wasm, level, e))
    }
}

/// The engine of the driver: wasmtime runs the calls of hosted
/// components.
impl crate::driver::Engine for Host {
    type Component = Component;
    type Error = HostError;

    fn compile(&self, wasm: &[u8], level: ApiLevel) -> Result<Component, HostError> {
        Host::compile(self, wasm, level)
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
    limits: isolation::Budget,
    me: WorkerId,
    service: String,
    mesh: Arc<Mesh>,
    declared: BTreeMap<String, StateKind>,
    /// What the kernel interfaces keep, in kernel mode only.
    kernel: Option<kernel::KernelState>,
    /// What each call the worker runs runs for: its caller, pedigree and
    /// deadline, which the calls the component makes inherit.
    groups: Arc<std::sync::Mutex<tasks::Groups>>,
    /// How many references the runtime library holds to each of this
    /// worker's callables, by local id.
    counts: BTreeMap<u64, i64>,
    /// Sessions that clients hold, by connection, then by number.
    sessions: BTreeMap<u64, BTreeMap<u64, ResourceAny>>,
    /// The number of the last session, which a new instance goes on from.
    next_session: u64,
    /// The sessions running calls borrow, and those closed meanwhile.
    lends: Arc<std::sync::Mutex<tasks::Lends>>,
    /// The handles callers' calls have staged in `table`, by account.
    staging: Arc<std::sync::Mutex<isolation::Staging>>,
    /// Which of the worker's instances this is, counted from 0: the ids of
    /// the callables it makes name it ([`renew::mint`]).
    generation: u64,
    /// The token of each assigned hold this instance was told it holds,
    /// so that it hears each `held` once, and `lost` only after it.
    told: BTreeMap<String, crate::hold::Token>,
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
    component: Component,
    /// The component's `callables` export, level 2's or level 1's.
    callables: &'static str,
    manifest: Manifest,
    mesh: Arc<Mesh>,
    inbox: mpsc::UnboundedReceiver<Job>,
    backlog: VecDeque<Job>,
    /// What the runtime library tells the worker about its assigned holds.
    hold_news: mpsc::UnboundedReceiver<holds::HoldNews>,
    /// Where that news comes from, to tell a new instance what it holds.
    news: mpsc::UnboundedSender<holds::HoldNews>,
    /// Where the worker's instance runs, to make it again.
    place: renew::Place,
    /// The worker's room in the node's memory, where each of its instances
    /// runs. It goes last, so the store goes before it.
    _room: node::Lease,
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
        check_level(&manifest)?;
        host.claim(&manifest.service.id)?;
        let level = host.at(manifest.service.min_level)?;
        check_mode(&level.engine, component, &manifest, config.kernel.is_some())?;
        let place = renew::Place {
            root: config.root,
            assets: config.assets,
            kernel: config.kernel,
        };
        // The room comes first, so a worker the node cannot hold never runs.
        let room = host.room(&config.mesh, &manifest).await?;
        let (mut store, instance) =
            renew::instantiate(host, component, &manifest, &config.mesh, &place, None).await?;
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
            component: component.clone(),
            callables: calls::callables_of(component),
            manifest,
            mesh: config.mesh,
            inbox: config.inbox,
            backlog: VecDeque::new(),
            hold_news,
            news,
            place,
            _room: room,
        })
    }

    /// This worker's id.
    #[cfg(test)]
    pub fn id(&self) -> WorkerId {
        self.store.data().me
    }

    /// The worker's mesh.
    pub fn mesh(&self) -> &Arc<Mesh> {
        &self.mesh
    }

    /// Applies the references the runtime library took or gave back, without
    /// waiting, and keeps other jobs for later.
    #[cfg(test)]
    pub async fn settle(&mut self) -> Result<(), HostError> {
        while let Ok(job) = self.inbox.try_recv() {
            match job {
                Job::Count(local_id, delta) => {
                    self.one(Work::Job(Job::Count(local_id, delta))).await?
                }
                other => self.backlog.push_back(other),
            }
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

/// Refuses a package whose `min-level` is above the newest API level this
/// node serves.
fn check_level(manifest: &Manifest) -> Result<(), HostError> {
    crate::packages::too_new(manifest).map_or(Ok(()), |why| Err(HostError::Level(why)))
}

/// Refuses a component that imports or exports an interface of the
/// platform above `level`, the `min-level` of its package, naming the
/// interface and the level it needs.
fn check_imports(wasm: &[u8], level: ApiLevel) -> Result<(), HostError> {
    let Ok(interfaces) = noxerve_pkg::ComponentInterfaces::of_component(wasm) else {
        // Not a component the packer reads: wasmtime says why.
        return Ok(());
    };
    for name in interfaces.imports.iter().chain(&interfaces.exports) {
        match noxerve_pkg::component::platform_level(name) {
            Some(Some(needs)) if needs > level => {
                return Err(HostError::Level(format!(
                    "the component uses `{name}`, which needs API level {needs}; its \
                     package's min-level is {level}"
                )));
            }
            Some(None) => {
                return Err(HostError::Level(format!(
                    "the component uses `{name}`, a version of the platform that is no API level"
                )));
            }
            _ => {}
        }
    }
    Ok(())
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
