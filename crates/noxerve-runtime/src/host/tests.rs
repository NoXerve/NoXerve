//! Tests of hosted workers: calls, callables, access and storage spaces.

use super::*;
use crate::mesh::{Events, MeshConfig};

mod calls;
mod levels;
mod reads;
mod renew;
use noxerve_net::PeerKey;
use noxerve_pkg::Law;
use wasmtime::component::Val;

/// The hello component's manifest; the component itself is built from
/// source (crate::testdata).
pub(super) const HELLO_MANIFEST: &str = include_str!("../../testdata/hello.toml");
/// A service that writes to its storage spaces (examples/files), with
/// a `/data` of 1 MiB.
const FILES_MANIFEST: &str = include_str!("../../testdata/files.toml");

/// The state of a component that runs on the worker of `mesh`.
fn state_on(mesh: &Arc<Mesh>) -> WorkerState {
    let root = tempfile::tempdir().unwrap();
    let (wasi, spaces) = sandbox(&Default::default(), root.path(), None).unwrap();
    WorkerState {
        wasi,
        spaces,
        table: ResourceTable::new(),
        limits: crate::host::isolation::Budget::new(usize::MAX),
        me: mesh.me(),
        service: "org.example.component".into(),
        mesh: mesh.clone(),
        declared: BTreeMap::new(),
        kernel: None,
        groups: Default::default(),
        counts: BTreeMap::new(),
        sessions: BTreeMap::new(),
        next_session: 0,
        lends: Default::default(),
        staging: Arc::new(std::sync::Mutex::new(
            crate::host::isolation::Staging::of_megabytes(u32::MAX),
        )),
        generation: 0,
        told: BTreeMap::new(),
    }
}

/// What a component on the worker of `mesh` gets when it calls `function`
/// with `args` through `peer.call-key`, or through `peer.call-any` without
/// a key.
pub(crate) async fn call_as_component(
    mesh: &Arc<Mesh>,
    key: Option<Vec<u8>>,
    function: &str,
    args: Vec<Value>,
) -> Result<Value, String> {
    use bindings::platform::peer::Host;
    let mut s = state_on(mesh);
    let args = s.give(&Value::List(args), Vec::new()).unwrap();
    let got = match key {
        Some(key) => s.call_key(key, 0, function.into(), args).await,
        None => s.call_any(function.into(), args).await,
    };
    let payload = got.unwrap().map_err(|e| format!("{e:?}"))?;
    Ok(s.take(payload).unwrap().unwrap().0)
}

/// A component on the worker of `mesh`, as the host sees it: what it gets
/// from the platform's imports. `state` is what its manifest declares.
pub(crate) struct Component(
    WorkerState,
    /// The hold it holds, and its token.
    Option<(
        wasmtime::component::Resource<holds::HoldingRef>,
        wasmtime::component::Resource<holds::TokenRef>,
    )>,
);

/// Which worker a component's call with a deadline goes to. None names
/// a worker (rule G1).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Peer<'a> {
    /// One the host chooses by load: `peer.call-any-within`.
    Any,
    /// The one responsible for this key: `peer.call-key-within`.
    Key(&'a [u8]),
}

impl Component {
    pub(crate) fn on(mesh: &Arc<Mesh>, state: &[(&str, StateKind)]) -> Self {
        let mut s = state_on(mesh);
        s.declared = state.iter().map(|&(n, k)| (n.to_string(), k)).collect();
        Self(s, None)
    }

    fn reply(&mut self, got: Result<WitPayload, WitError>) -> Result<Value, String> {
        let payload = got.map_err(|e| format!("{e:?}"))?;
        Ok(self.0.take(payload).unwrap().unwrap().0)
    }

    /// `peer.call-any` of `function`, ending by the host's own deadline.
    pub(crate) async fn call_any(
        &mut self,
        function: &str,
        args: Vec<Value>,
    ) -> Result<Value, String> {
        use bindings::platform::peer::Host;
        let args = self.0.give(&Value::List(args), Vec::new()).unwrap();
        let got = self.0.call_any(function.into(), args).await.unwrap();
        self.reply(got)
    }

    /// `function` with `args` through `peer.call-any-within` or
    /// `call-key-within`, as `to` says, ending `within` nanoseconds from
    /// now.
    pub(crate) async fn call_within(
        &mut self,
        to: Peer<'_>,
        function: &str,
        args: Vec<Value>,
        within: u64,
    ) -> Result<Value, String> {
        use bindings::platform::peer::Host;
        let args = self.0.give(&Value::List(args), Vec::new()).unwrap();
        let f = function.to_string();
        let got = match to {
            Peer::Any => self.0.call_any_within(f, args, within).await,
            Peer::Key(key) => {
                self.0
                    .call_key_within(key.to_vec(), 0, f, args, within)
                    .await
            }
        };
        self.reply(got.unwrap())
    }

    /// `peer.broadcast-within` of `function`, ending `within` nanoseconds
    /// from now: each other worker's answer.
    pub(crate) async fn broadcast_within(
        &mut self,
        function: &str,
        args: Vec<Value>,
        within: u64,
    ) -> Vec<(WorkerId, Result<Value, String>)> {
        use bindings::platform::peer::Host;
        let args = self.0.give(&Value::List(args), Vec::new()).unwrap();
        let got = self.0.broadcast_within(function.into(), args, within).await;
        let got = got.unwrap().into_iter();
        got.map(|(w, answer)| (w, self.reply(answer))).collect()
    }

    fn store(&mut self, name: &str) -> wasmtime::component::Resource<StoreRef> {
        self.0.table.push(StoreRef { name: name.into() }).unwrap()
    }

    /// `state.store.get` of `key` in `name`.
    pub(crate) async fn get(&mut self, name: &str, key: &[u8]) -> Result<Option<Value>, String> {
        use bindings::platform::state::HostStore;
        let store = self.store(name);
        let got = self.0.get(store, key.to_vec()).await.unwrap();
        match got.map_err(|e| format!("{e:?}"))? {
            Some(payload) => self.reply(Ok(payload)).map(Some),
            None => Ok(None),
        }
    }

    /// `state.store.put` of `value` under `key` in `name`.
    pub(crate) async fn put(
        &mut self,
        name: &str,
        key: &[u8],
        value: &Value,
    ) -> Result<(), String> {
        use bindings::platform::state::HostStore;
        let store = self.store(name);
        let value = self.0.give(value, Vec::new()).unwrap();
        let got = self.0.put(store, key.to_vec(), value).await.unwrap();
        got.map_err(|e| format!("{e:?}"))
    }

    /// `hold.holding.try-acquire` of the hold `name`: whether it got it.
    pub(crate) async fn try_acquire(&mut self, name: &str) -> Result<bool, String> {
        use bindings::platform::hold::HostHolding;
        use wasmtime::component::Resource;
        let open = self.0.open(name.into(), None).await.unwrap();
        let holding = open.map_err(|e| format!("{e:?}"))?;
        let again = Resource::<holds::HoldingRef>::new_borrow(holding.rep());
        match self.0.try_acquire(holding).await.unwrap() {
            Ok(token) => {
                self.1 = Some((again, token));
                Ok(true)
            }
            Err(_) => Ok(false),
        }
    }

    /// `hold.holding.release` of the hold it got last.
    pub(crate) async fn release(&mut self) -> Result<(), String> {
        use bindings::platform::hold::HostHolding;
        let (holding, token) = self.1.take().ok_or("holds nothing")?;
        let released = self.0.release(holding, token).await.unwrap();
        released.map_err(|e| format!("{e:?}"))
    }
}

/// Hosts the hello component as the service `manifest` describes,
/// with the grant `kernel`.
pub(super) async fn spawn_with(
    root: &Path,
    manifest: Manifest,
    kernel: Option<crate::kernel::Kernel>,
) -> Result<Hosted, HostError> {
    spawn_component(root, crate::testdata::hello(), manifest, kernel, None).await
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
    spawn_on(&host, root, wasm, manifest, kernel, assets).await
}

/// Hosts `wasm` on `host`, as [`spawn_component`] does. The host's epoch
/// advances while the caller keeps it.
pub(super) async fn spawn_on(
    host: &Host,
    root: &Path,
    wasm: &[u8],
    manifest: Manifest,
    kernel: Option<crate::kernel::Kernel>,
    assets: Option<PathBuf>,
) -> Result<Hosted, HostError> {
    let component = host.compile(wasm, manifest.service.min_level).unwrap();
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
        secret: None,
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
    Hosted::spawn(host, &component, manifest, config).await
}

async fn hello(root: &Path) -> Hosted {
    let manifest = Manifest::parse(HELLO_MANIFEST).unwrap();
    spawn_with(root, manifest, None).await.unwrap()
}

#[tokio::test]
async fn the_manifest_says_who_may_call_and_the_guest_sees_its_caller() {
    if crate::testdata::skip() {
        return;
    }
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
    )
    .unwrap();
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
    state.set_outside(tasks::Context {
        caller,
        ..Default::default()
    });
    let seen = peer::Host::caller(state).await.unwrap().unwrap();
    assert_eq!(seen.subject, "ada");
    assert_eq!(seen.groups, ["ops"]);
    assert_eq!(seen.issuer, issuer.public_key());
    assert_eq!(seen.credential_id.len(), 64);
}

/// A component alone in its group, whose call has no other worker to run
/// on, is told to call its function directly: the host refuses it, and
/// the SDK leaves that to the host.
#[tokio::test]
async fn a_component_cannot_call_its_own_worker() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let w = hello(dir.path()).await;
    let mut c = Component::on(w.mesh(), &[]);
    for to in [Peer::Any, Peer::Key(b"ada")] {
        let hi = vec![Value::Text("hi".into())];
        let err = c
            .call_within(to, "greet.echo", hi, 10_000_000_000)
            .await
            .unwrap_err();
        assert!(
            err.starts_with(&format!("Error::Invalid(\"{NO_OTHER_WORKER}")),
            "{to:?}: {err}"
        );
    }
}

/// The host's refusal of a level-1 call with no other worker keeps the
/// words the SDK of level 1 reads, for the packages built with it. The
/// SDK of level 2 reads none: the host runs such a call in place.
#[test]
fn the_refusal_of_a_call_with_no_other_worker_keeps_its_words() {
    assert_eq!(NO_OTHER_WORKER, "no-other-worker:");
}

#[test]
fn short_names() {
    assert_eq!(short_name("example:hello/greet@0.1.0"), "greet");
    assert_eq!(short_name("example:hello/greet"), "greet");
    assert_eq!(short_name("greet"), "greet");
}

#[tokio::test]
async fn hosts_the_hello_service() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut w = hello(dir.path()).await;
    let me = w.id();
    w.start(&mut None).await.unwrap().unwrap();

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
    // Called here, `relay` runs for no call, so its call by key has no
    // deadline to inherit, and the host refuses it.
    let relayed = w
        .call("greet.relay", &[Val::String("ada".into())])
        .await
        .unwrap();
    assert!(
        matches!(&relayed[..], [Val::Result(Err(Some(e)))]
            if matches!(&**e, Val::String(m) if m.contains("no deadline to inherit"))),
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
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut w = hello(dir.path()).await;
    let me = w.id();
    w.start(&mut None).await.unwrap().unwrap();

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
async fn own_callables_are_handed_back_to_a_component_of_level_one() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut w = hello(dir.path()).await;
    let state = w.store.data_mut();
    let empty = || WitPayload {
        data: noxerve_datatype::Payload::<()>::encode(&Value::Null, vec![])
            .unwrap()
            .data,
        callables: vec![],
    };

    // A component of level 2 invokes its own callables through
    // `call.invoke`, and level 1's import refuses it one of its own.
    let own = types::HostCallable::new(state, 5).await.unwrap();
    let answer = types::HostCallable::call(state, own, empty())
        .await
        .unwrap();
    assert!(
        matches!(&answer, Err(WitError::Invalid(m))
            if m.starts_with(super::guest::OWN_AT_LEVEL_TWO) && m.contains("call.invoke")),
        "{answer:?}"
    );

    // A component of level 1 calls a handle to its own callable 5 through
    // that import, which holds the store. The host cannot enter the worker
    // again, so it tells the component to run it.
    state.set_level_two(false);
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
    let mut w = spawn_component(
        root,
        crate::testdata::files(),
        manifest,
        None,
        Some(assets.into()),
    )
    .await
    .unwrap();
    w.start(&mut None).await.unwrap().unwrap();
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
    if crate::testdata::skip() {
        return;
    }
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
    // without asking for its code; newer releases of the standard library
    // name that kind `InputOutputError`.
    let Err((kind, written)) = fill(&mut w, "/data/a", MIB).await else {
        panic!("more than 1 MiB went into a space of 1 MiB");
    };
    assert!(
        matches!(
            kind.as_str(),
            "StorageFull" | "Uncategorized" | "InputOutputError"
        ),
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

/// Rule G1: no function of the user world takes or returns a worker or a
/// node, but those listed here, which only show this worker, its view or a
/// holder, and which no call takes back. Every function the world
/// `service-worker` imports is checked, resource methods included, through
/// each type its parameters and result hold, however deep. A function that
/// names a worker or a node and is not listed fails the test, and so does
/// one listed that no longer does.
///
/// The walk matches types by name: `worker-id` is an alias of `u64`, so a
/// bare `u64` that carries a worker id would pass unseen.
#[test]
fn the_user_world_names_no_worker() {
    use std::collections::BTreeSet;
    use wit_parser::{Resolve, Type, TypeDefKind, WorldItem};

    /// The functions that may show a worker, each with why.
    const READ_ONLY: &[(&str, &str)] = &[
        ("group.my-id", "this worker's id, for logs and status"),
        ("group.peers", "the view, for logs and status"),
        ("peer.broadcast", "which worker gave each reply"),
        ("peer.broadcast-within", "which worker gave each reply"),
        (
            "hold.[method]token.holder",
            "the holder a certificate names, which a sink checks",
        ),
        (
            "hold.[method]holding.try-acquire",
            "a refusal names the holder",
        ),
    ];

    /// Whether `ty` is, or holds, a worker id or something named a node.
    fn names_a_worker(resolve: &Resolve, ty: &Type) -> bool {
        let Type::Id(id) = ty else {
            return false;
        };
        let def = &resolve.types[*id];
        if def
            .name
            .as_deref()
            .is_some_and(|n| n == "worker-id" || n.contains("node"))
        {
            return true;
        }
        let inner: Vec<&Type> = match &def.kind {
            TypeDefKind::Record(r) => r.fields.iter().map(|f| &f.ty).collect(),
            TypeDefKind::Tuple(t) => t.types.iter().collect(),
            TypeDefKind::Variant(v) => v.cases.iter().filter_map(|c| c.ty.as_ref()).collect(),
            TypeDefKind::Result(r) => r.ok.iter().chain(r.err.iter()).collect(),
            TypeDefKind::Map(k, v) => vec![k, v],
            TypeDefKind::Option(t)
            | TypeDefKind::List(t)
            | TypeDefKind::FixedLengthList(t, _)
            | TypeDefKind::Type(t) => vec![t],
            TypeDefKind::Future(t) | TypeDefKind::Stream(t) => t.iter().collect(),
            _ => Vec::new(),
        };
        inner.into_iter().any(|t| names_a_worker(resolve, t))
    }

    // The newest level's user world, which imports every interface of
    // the levels before it.
    let wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit");
    let mut resolve = Resolve::default();
    resolve.push_dir(&wit).unwrap();
    let (pkg, _) = resolve.push_dir(wit.join("level-2")).unwrap();
    let world = resolve
        .select_world(&[pkg], Some("service-worker"))
        .unwrap();
    let mut functions = Vec::new();
    for item in resolve.worlds[world].imports.values() {
        match item {
            WorldItem::Interface { id, .. } => {
                let interface = &resolve.interfaces[*id];
                let name = interface.name.clone().unwrap_or_default();
                functions.extend(
                    interface
                        .functions
                        .values()
                        .map(|f| (format!("{name}.{}", f.name), f)),
                );
            }
            WorldItem::Function(f) => functions.push((f.name.clone(), f)),
            WorldItem::Type { .. } => {}
        }
    }
    assert!(functions.len() > 10, "{} functions", functions.len());
    let naming: BTreeSet<String> = functions
        .iter()
        .filter(|(_, f)| {
            let params = f.params.iter();
            let named = params.clone().any(|p| p.name.contains("node"));
            let types = params.map(|p| &p.ty).chain(f.result.iter());
            named || types.into_iter().any(|t| names_a_worker(&resolve, t))
        })
        .map(|(name, _)| name.clone())
        .collect();
    let allowed: BTreeSet<String> = READ_ONLY.iter().map(|(f, _)| f.to_string()).collect();
    assert_eq!(
        naming, allowed,
        "the functions that name a worker or a node"
    );
}

/// A package whose `min-level` is above the node's API level is refused
/// when it loads.
#[tokio::test]
async fn a_package_above_the_nodes_level_is_refused() {
    if crate::testdata::skip() {
        return;
    }
    use noxerve_version::ApiLevel;
    let dir = tempfile::tempdir().unwrap();
    let newer = ApiLevel::new(ApiLevel::NEWEST.get() + 1).unwrap();
    let mut manifest = Manifest::parse(HELLO_MANIFEST).unwrap();
    manifest.service.min_level = newer;
    manifest.service.target_level = newer;
    let r = spawn_with(dir.path(), manifest, None).await;
    assert!(matches!(r, Err(HostError::Level(_))), "{:?}", r.err());
}
