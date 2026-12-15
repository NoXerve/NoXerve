//! Hosting one worker: the wasmtime engine, the platform imports
//! (`noxerve:platform`), and dynamic calls into the worker's own exports.
//!
//! A node runs exactly one worker, so a [`Worker`] owns its whole wasmtime
//! store. Several workers never share a process.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noxerve_datatype::Value;
use noxerve_pkg::{Manifest, StateKind, Storage};
use noxerve_placement::{ClusterSalt, View, WorkerId};
use wasmtime::component::types::ComponentItem;
use wasmtime::component::{Component, HasSelf, Instance, Linker, Resource, ResourceTable, Val};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

mod bindings {
    wasmtime::component::bindgen!({
        path: "../../wit",
        world: "noxerve:platform/service-worker",
        imports: { default: async | trappable },
        exports: { default: async },
        with: {
            "noxerve:platform/types.callable": super::CallableRef,
            "noxerve:platform/state.store": super::StoreRef,
            "noxerve:platform/dynamic.session": super::SessionRef,
        },
    });
}

use bindings::noxerve::platform::types::{Error as WitError, Payload as WitPayload};
use bindings::noxerve::platform::{dynamic, log, node, peer, state, types};

pub use bindings::noxerve::platform::types::Error as CallError;

/// How often the engine's epoch advances. A running worker yields to the
/// node's other tasks at every tick.
const EPOCH_TICK: Duration = Duration::from_millis(10);

/// A callable handle: which worker created it, and its id there. This is
/// all a handle is, wherever it travels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CallableRef {
    /// The worker that created the callable and answers its calls.
    pub owner: WorkerId,
    /// The id that worker chose for it.
    pub local_id: u64,
}

/// An open `state.store` handle.
#[derive(Debug)]
pub struct StoreRef {
    name: String,
}

/// An open `dynamic.session` handle. Not reachable yet: dynamic sessions
/// need routing between nodes.
#[derive(Debug)]
pub struct SessionRef;

/// A stored value: encoded data plus the callables it refers to.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredValue {
    /// CBOR encoding of a NoxDataType value.
    pub data: Vec<u8>,
    /// The callables the value refers to.
    pub callables: Vec<CallableRef>,
}

/// This node's copy of the declared state objects: object name, then key.
///
/// Only the local copy for now. Replication across nodes follows the
/// coordination ladder (see docs/replication.md).
pub type LocalState = Arc<Mutex<BTreeMap<String, BTreeMap<Vec<u8>, StoredValue>>>>;

/// Errors from hosting.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// The engine, the component or a call failed.
    #[error("{0}")]
    Wasm(#[from] wasmtime::Error),
    /// A file or directory could not be prepared.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The function name does not match any export.
    #[error("no exported function `{0}`")]
    NoSuchFunction(String),
    /// A NoxDataType value could not be encoded or decoded.
    #[error("{0}")]
    Data(#[from] noxerve_datatype::Error),
}

/// The engine and the platform imports. One per node process.
pub struct Host {
    engine: Engine,
    linker: Linker<WorkerState>,
    ticking: Arc<AtomicBool>,
}

impl Host {
    /// Creates the engine. With `cache_dir`, compiled components are cached
    /// there, so a node that restarts, or another node of the same service
    /// on this machine, skips compilation.
    pub fn new(cache_dir: Option<&Path>) -> Result<Self, HostError> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.epoch_interruption(true);
        if let Some(dir) = cache_dir {
            std::fs::create_dir_all(dir)?;
            let mut cache = wasmtime::CacheConfig::new();
            cache.with_directory(dir);
            config.cache(Some(wasmtime::Cache::new(cache)?));
        }
        let engine = Engine::new(&config)?;

        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)?;
        bindings::ServiceWorker::add_to_linker::<_, HasSelf<_>>(&mut linker, |s| s)?;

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
            linker,
            ticking,
        })
    }

    /// Compiles a component (or loads it from the cache).
    pub fn compile(&self, wasm: &[u8]) -> Result<Component, HostError> {
        Ok(Component::new(&self.engine, wasm)?)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.ticking.store(false, Ordering::Relaxed);
    }
}

/// Where a worker runs and what it can see.
pub struct WorkerConfig {
    /// This worker's id.
    pub me: WorkerId,
    /// The deployment's placement salt.
    pub salt: ClusterSalt,
    /// The current membership view of this service.
    pub view: View,
    /// This worker's own directory. `data/` and `cache/` are created under
    /// it when the manifest declares them.
    pub root: PathBuf,
    /// The package's read-only assets, if it has any.
    pub assets: Option<PathBuf>,
    /// This node's copy of the declared state.
    pub state: LocalState,
}

/// The per-worker data the platform imports work on.
pub struct WorkerState {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    me: WorkerId,
    service: String,
    salt: ClusterSalt,
    view: View,
    declared: BTreeMap<String, StateKind>,
    state: LocalState,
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
    /// Takes ownership of the callables a guest passed in.
    fn take_callables(
        &mut self,
        handles: Vec<Resource<CallableRef>>,
    ) -> wasmtime::Result<Vec<CallableRef>> {
        handles
            .into_iter()
            .map(|h| Ok(self.table.delete(h)?))
            .collect()
    }

    /// Hands callables to the guest as new handles.
    fn give_callables(
        &mut self,
        refs: &[CallableRef],
    ) -> wasmtime::Result<Vec<Resource<CallableRef>>> {
        refs.iter().map(|r| Ok(self.table.push(*r)?)).collect()
    }

    fn take(&mut self, p: WitPayload) -> wasmtime::Result<StoredValue> {
        Ok(StoredValue {
            data: p.data,
            callables: self.take_callables(p.callables)?,
        })
    }

    fn give(&mut self, v: &StoredValue) -> wasmtime::Result<WitPayload> {
        Ok(WitPayload {
            data: v.data.clone(),
            callables: self.give_callables(&v.callables)?,
        })
    }

    fn not_routed(&self, what: &str) -> WitError {
        WitError::Unavailable(format!("{what}: calls between nodes are not routed yet"))
    }
}

impl types::Host for WorkerState {}

impl types::HostCallable for WorkerState {
    async fn new(&mut self, local_id: u64) -> wasmtime::Result<Resource<CallableRef>> {
        Ok(self.table.push(CallableRef {
            owner: self.me,
            local_id,
        })?)
    }

    async fn call(
        &mut self,
        callable: Resource<CallableRef>,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        let target = *self.table.get(&callable)?;
        self.take(args)?;
        if target.owner == self.me {
            return Ok(Err(WitError::Invalid(
                "this callable belongs to the calling worker; call the function directly".into(),
            )));
        }
        Ok(Err(self.not_routed("callable")))
    }

    async fn drop(&mut self, callable: Resource<CallableRef>) -> wasmtime::Result<()> {
        self.table.delete(callable)?;
        Ok(())
    }
}

impl node::Host for WorkerState {
    async fn my_id(&mut self) -> wasmtime::Result<WorkerId> {
        Ok(self.me)
    }

    async fn peers(&mut self) -> wasmtime::Result<Vec<WorkerId>> {
        Ok(self.view.members().to_vec())
    }

    async fn place(&mut self, key: Vec<u8>, k: u32) -> wasmtime::Result<Vec<WorkerId>> {
        Ok(noxerve_placement::place(
            &self.salt,
            &self.view,
            self.service.as_bytes(),
            &key,
            k as usize,
        ))
    }
}

impl peer::Host for WorkerState {
    async fn call(
        &mut self,
        target: WorkerId,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        self.take(args)?;
        if target == self.me {
            return Ok(Err(WitError::Invalid(format!(
                "`{function}` is this worker's own function; call it directly"
            ))));
        }
        if !self.view.contains(target) {
            return Ok(Err(WitError::NotFound(format!("no worker {target}"))));
        }
        Ok(Err(self.not_routed(&function)))
    }

    async fn broadcast(
        &mut self,
        function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Vec<(WorkerId, Result<WitPayload, WitError>)>> {
        self.take(args)?;
        let others: Vec<_> = self
            .view
            .members()
            .iter()
            .copied()
            .filter(|&w| w != self.me)
            .collect();
        Ok(others
            .into_iter()
            .map(|w| (w, Err(self.not_routed(&function))))
            .collect())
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
                self.state
                    .lock()
                    .expect("state lock")
                    .entry(name.clone())
                    .or_default();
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
        let value = self
            .state
            .lock()
            .expect("state lock")
            .get(&name)
            .and_then(|m| m.get(&key))
            .cloned();
        match value {
            Some(v) => Ok(Ok(Some(self.give(&v)?))),
            None => Ok(Ok(None)),
        }
    }

    async fn put(
        &mut self,
        store: Resource<StoreRef>,
        key: Vec<u8>,
        value: WitPayload,
    ) -> wasmtime::Result<Result<(), WitError>> {
        let name = self.table.get(&store)?.name.clone();
        let value = self.take(value)?;
        self.state
            .lock()
            .expect("state lock")
            .entry(name)
            .or_default()
            .insert(key, value);
        Ok(Ok(()))
    }

    async fn remove(
        &mut self,
        store: Resource<StoreRef>,
        key: Vec<u8>,
    ) -> wasmtime::Result<Result<(), WitError>> {
        let name = self.table.get(&store)?.name.clone();
        if let Some(m) = self.state.lock().expect("state lock").get_mut(&name) {
            m.remove(&key);
        }
        Ok(Ok(()))
    }

    async fn drop(&mut self, store: Resource<StoreRef>) -> wasmtime::Result<()> {
        self.table.delete(store)?;
        Ok(())
    }
}

impl dynamic::Host for WorkerState {
    async fn describe(&mut self, service_id: String) -> wasmtime::Result<Result<String, WitError>> {
        Ok(Err(self.not_routed(&service_id)))
    }

    async fn call(
        &mut self,
        service_id: String,
        _function: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        self.take(args)?;
        Ok(Err(self.not_routed(&service_id)))
    }
}

impl dynamic::HostSession for WorkerState {
    async fn open(
        &mut self,
        service_id: String,
        _resource: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<Resource<SessionRef>, WitError>> {
        self.take(args)?;
        Ok(Err(self.not_routed(&service_id)))
    }

    async fn call(
        &mut self,
        _session: Resource<SessionRef>,
        method: String,
        args: WitPayload,
    ) -> wasmtime::Result<Result<WitPayload, WitError>> {
        self.take(args)?;
        Ok(Err(self.not_routed(&method)))
    }

    async fn drop(&mut self, session: Resource<SessionRef>) -> wasmtime::Result<()> {
        self.table.delete(session)?;
        Ok(())
    }
}

impl log::Host for WorkerState {
    async fn write(&mut self, level: log::Level, message: String) -> wasmtime::Result<()> {
        eprintln!("[{level:?}] {}#{}: {message}", self.service, self.me);
        Ok(())
    }
}

/// One running worker.
pub struct Worker {
    store: Store<WorkerState>,
    instance: Instance,
    bindings: bindings::ServiceWorker,
    component: Component,
    manifest: Manifest,
}

impl Worker {
    /// Instantiates `component` as the worker described by `config`, with
    /// only what `manifest` grants: its declared storage spaces, its state
    /// objects and its memory limit. `lifecycle.start` is not called yet.
    pub async fn spawn(
        host: &Host,
        component: &Component,
        manifest: Manifest,
        config: WorkerConfig,
    ) -> Result<Self, HostError> {
        let wasi = sandbox(&manifest.storage, &config.root, config.assets.as_deref())?;
        let limits = StoreLimitsBuilder::new()
            .memory_size(manifest.limits.memory_mb as usize * 1024 * 1024)
            .build();
        let state = WorkerState {
            wasi,
            table: ResourceTable::new(),
            limits,
            me: config.me,
            service: manifest.service.id.clone(),
            salt: config.salt,
            view: config.view,
            declared: manifest
                .state
                .iter()
                .map(|(name, s)| (name.clone(), s.kind))
                .collect(),
            state: config.state,
        };
        let mut store = Store::new(&host.engine, state);
        store.limiter(|s| &mut s.limits);
        store.epoch_deadline_async_yield_and_update(1);

        let instance = host.linker.instantiate_async(&mut store, component).await?;
        let bindings = bindings::ServiceWorker::new(&mut store, &instance)?;
        Ok(Self {
            store,
            instance,
            bindings,
            component: component.clone(),
            manifest,
        })
    }

    /// The manifest this worker runs under.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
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

    /// Invokes one of this worker's callables, as if a holder of the
    /// handle had called it.
    pub async fn invoke(
        &mut self,
        local_id: u64,
        args: &Value,
    ) -> Result<Result<Value, CallError>, HostError> {
        let encoded = noxerve_datatype::Payload::<CallableRef>::encode(args, vec![])?;
        let args = self.store.data_mut().give(&StoredValue {
            data: encoded.data,
            callables: encoded.callables,
        })?;
        let reply = self
            .bindings
            .noxerve_platform_callables()
            .call_invoke(&mut self.store, local_id, &args)
            .await?;
        match reply {
            Ok(p) => {
                let stored = self.store.data_mut().take(p)?;
                let value = noxerve_datatype::Payload {
                    data: stored.data,
                    callables: stored.callables,
                }
                .decode()?;
                Ok(Ok(value))
            }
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

    /// Calls an exported function by name with component values.
    ///
    /// `function` is `interface.function`, where `interface` is either the
    /// short name (`greet`) or the full name (`example:hello/greet@0.1.0`)
    /// of one of the interfaces the manifest declares under `[interfaces]`.
    pub async fn call(&mut self, function: &str, args: &[Val]) -> Result<Vec<Val>, HostError> {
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
        let func = self
            .instance
            .get_func(&mut self.store, index)
            .ok_or_else(missing)?;
        let mut results = vec![Val::Bool(false); func.ty(&self.store).results().len()];
        func.call_async(&mut self.store, args, &mut results).await?;
        Ok(results)
    }

    /// Reads a callable handle that a call returned.
    pub fn callable(&mut self, value: Val) -> Result<CallableRef, HostError> {
        let Val::Resource(any) = value else {
            return Err(HostError::Wasm(wasmtime::format_err!(
                "not a resource: {value:?}"
            )));
        };
        let handle: Resource<CallableRef> = any.try_into_resource(&mut self.store)?;
        self.store
            .data_mut()
            .table
            .delete(handle)
            .map_err(|e| HostError::Wasm(e.into()))
    }

    /// Drops a resource handle (a session, for instance) that a call
    /// returned, which tells the worker that its holder is gone.
    pub async fn drop_handle(&mut self, value: Val) -> Result<(), HostError> {
        if let Val::Resource(any) = value {
            any.resource_drop_async(&mut self.store).await?;
        }
        Ok(())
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

/// `example:hello/greet@0.1.0` → `greet`.
fn short_name(interface: &str) -> &str {
    let tail = interface.rsplit_once('/').map_or(interface, |(_, t)| t);
    tail.split_once('@').map_or(tail, |(n, _)| n)
}

/// The worker's WASI context: no environment, no arguments, no network
/// sockets, and no files except the spaces its manifest declares.
fn sandbox(storage: &Storage, root: &Path, assets: Option<&Path>) -> Result<WasiCtx, HostError> {
    let mut b = WasiCtxBuilder::new();
    b.inherit_stderr();
    b.allow_tcp(false)
        .allow_udp(false)
        .allow_ip_name_lookup(false);
    if storage.data.is_some() {
        let dir = root.join("data");
        std::fs::create_dir_all(&dir)?;
        b.preopened_dir(&dir, Storage::DATA, FsPerms::ReadWrite)?;
    }
    if storage.cache.is_some() {
        let dir = root.join("cache");
        std::fs::create_dir_all(&dir)?;
        b.preopened_dir(&dir, Storage::CACHE, FsPerms::ReadWrite)?;
    }
    if let Some(dir) = assets.filter(|d| d.is_dir()) {
        b.preopened_dir(dir, Storage::ASSETS, FsPerms::ReadOnly)?;
    }
    Ok(b.build())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO_WASM: &[u8] = include_bytes!("../testdata/hello.wasm");
    const HELLO_MANIFEST: &str = include_str!("../testdata/hello.toml");

    async fn hello(me: WorkerId, state: LocalState, root: &Path) -> Worker {
        let host = Host::new(None).unwrap();
        let component = host.compile(HELLO_WASM).unwrap();
        let manifest = Manifest::parse(HELLO_MANIFEST).unwrap();
        let config = WorkerConfig {
            me,
            salt: ClusterSalt::derive(b"test"),
            view: View::new(0, [me]),
            root: root.into(),
            assets: None,
            state,
        };
        Worker::spawn(&host, &component, manifest, config)
            .await
            .unwrap()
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
        let state = LocalState::default();
        let mut w = hello(7, state.clone(), dir.path()).await;
        w.start().await.unwrap().unwrap();

        let names = w.functions();
        assert!(names.contains(&"greet.echo".to_string()), "{names:?}");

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
                ("worker".into(), Val::U64(7)),
                ("peers".into(), Val::List(vec![Val::U64(7)])),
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
        assert_eq!(greet, vec![Val::String("hello, ada, from worker 7".into())]);
        let count = w
            .call(
                "greet.[method]session.count",
                std::slice::from_ref(&session),
            )
            .await
            .unwrap();
        assert_eq!(count, vec![Val::U32(1)]);
        w.drop_handle(session).await.unwrap();
        assert!(state.lock().unwrap()["visitors"].contains_key(b"ada".as_slice()));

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
        assert_eq!(
            greeter,
            CallableRef {
                owner: 7,
                local_id: 1
            }
        );
        assert_eq!(
            w.invoke(greeter.local_id, &Value::Null)
                .await
                .unwrap()
                .unwrap(),
            Value::Text("hello from worker 7".into())
        );
        assert!(w.invoke(99, &Value::Null).await.unwrap().is_err());

        w.stop().await.unwrap();
    }
}
