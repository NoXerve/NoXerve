//! Tests of kernel mode: describing and calling another service, sessions,
//! resends, and the credential a call presents.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use noxerve_pkg::Manifest;
use wasmtime::component::Resource;

use super::super::tests::{HELLO_MANIFEST, spawn_with};
use super::super::{Host, HostError, Hosted, check_mode, types};
use super::*;
use crate::kernel::{Kernel, ServiceEntry, Services};
use crate::worker::{Decision, Functions, Reply, Wasm, Worker};

mod manage;
mod mode;

const HELLO: &str = "org.noxerve.example.hello";
const GREET: &str = "example:hello/greet@0.1.0";
const CONSOLE: &str = "org.example.console";

/// The hello manifest, as service `id`, in kernel mode.
fn kernel_manifest(id: &str) -> Manifest {
    let text = HELLO_MANIFEST
        .replacen("[service]\n", "[service]\nmode = \"kernel\"\n", 1)
        .replace(HELLO, id);
    Manifest::parse(&text).unwrap()
}

/// Waits, a bounded number of rounds, until `done`.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("gave up waiting until {what}");
}

/// Two workers of the hello service, joined.
async fn hellos(host: &Arc<Host>, root: &Path) -> Vec<Worker> {
    let mut workers: Vec<Worker> = Vec::new();
    for i in 0..2 {
        let manifest = Manifest::parse(HELLO_MANIFEST).unwrap();
        let wasm = Wasm::new(
            host.clone(),
            crate::testdata::hello(),
            manifest,
            "test",
            root.join(i.to_string()),
        )
        .unwrap();
        let mut b = Worker::builder("").wasm(wasm).admit(|_| Decision::Allow);
        if let Some(first) = workers.first() {
            b = b.join(first.addrs()[0].clone());
        }
        workers.push(b.start().await.unwrap());
    }
    until("both hello workers see both", || {
        workers.iter().all(|w| w.peers().len() == 2)
    })
    .await;
    workers
}

fn entry(id: &str, workers: &[Worker], exports: &[&str]) -> ServiceEntry {
    ServiceEntry {
        id: id.into(),
        version: "0.1.0".into(),
        digest: "test".into(),
        exports: exports.iter().map(|e| e.to_string()).collect(),
        kernel: false,
        addrs: workers.iter().map(|w| w.addrs()[0].clone()).collect(),
        package: None,
    }
}

/// A component in kernel mode, as service `CONSOLE`.
async fn console(root: &Path, grant: Kernel) -> Hosted {
    spawn_with(root, kernel_manifest(CONSOLE), Some(grant))
        .await
        .unwrap()
}

fn payload(s: &mut WorkerState, args: Vec<Value>) -> WitPayload {
    s.give(&Value::List(args), Vec::new()).unwrap()
}

fn text(s: &str) -> Value {
    Value::Text(s.into())
}

/// The value a call returned, with its callables.
fn unpack(s: &mut WorkerState, returned: &mut dynamic::Returned) -> (Value, Vec<Handle>) {
    let p = WitPayload {
        data: returned.value.data.clone(),
        callables: std::mem::take(&mut returned.value.callables),
    };
    s.take(p).unwrap().unwrap()
}

fn borrow(r: &Resource<SessionRef>) -> Resource<SessionRef> {
    Resource::new_borrow(r.rep())
}

#[tokio::test(flavor = "multi_thread")]
async fn describes_and_calls_another_service() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(crate::host::tests::test_host());
    let hello = hellos(&host, &dir.path().join("hello")).await;
    let ids: Vec<_> = hello.iter().map(Worker::id).collect();
    let directory = Services::new(vec![entry(HELLO, &hello, &[GREET])]);
    let mut console = console(&dir.path().join("console"), Kernel::new(directory)).await;
    let s = console.store.data_mut();

    // The deployment's services, as the directory lists them.
    let services = dynamic::Host::services(s).await.unwrap().unwrap();
    assert_eq!(services.len(), 1);
    assert_eq!(services[0].id, HELLO);
    assert_eq!(services[0].exports, vec![GREET.to_string()]);

    // The description, from a worker: functions, types and laws.
    let described = dynamic::Host::describe(s, HELLO.into())
        .await
        .unwrap()
        .unwrap();
    let (value, _) = s.take(described).unwrap().unwrap();
    let d = Description::from_value(&value).unwrap();
    assert_eq!(d.service, HELLO);
    assert_eq!(d.interfaces[0].name, GREET);
    let (_, echo) = d.function("greet.echo").unwrap();
    assert_eq!(echo.law, Some(Law::ReadOnly));
    let (_, open) = d.function("greet.[constructor]session").unwrap();
    assert_eq!(open.law, Some(Law::Once));
    assert!(d.types.contains_key(&format!("{GREET}#whoami-info")));

    // Calls by name, short or full.
    for name in ["greet.echo", &format!("{GREET}.echo")] {
        let args = payload(s, vec![text("hi")]);
        let mut r = dynamic::Host::call(s, HELLO.into(), name.into(), args)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unpack(s, &mut r).0, text("hi"));
        assert!(r.sessions.is_empty());
    }
    let args = payload(s, vec![]);
    let mut r = dynamic::Host::call(s, HELLO.into(), "greet.whoami".into(), args)
        .await
        .unwrap()
        .unwrap();
    let Value::Map(who) = unpack(s, &mut r).0 else {
        panic!("whoami is a record")
    };
    assert!(matches!(who["worker"], Value::Int(w) if ids.contains(&(w as u64))));

    // A callable in the result is borrowed from the worker that gave it.
    let args = payload(s, vec![]);
    let mut r = dynamic::Host::call(s, HELLO.into(), "greet.greeter".into(), args)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.value.callables.len(), 1);
    let greeter = r.value.callables.remove(0);
    let args = s.give(&Value::Null, Vec::new()).unwrap();
    let greeting = types::HostCallable::call(s, greeter, args)
        .await
        .unwrap()
        .unwrap();
    let (greeting, _) = s.take(greeting).unwrap().unwrap();
    assert!(
        matches!(&greeting, Value::Text(t) if t.starts_with("hello")),
        "{greeting:?}"
    );

    // What is not there.
    let args = payload(s, vec![]);
    let r = dynamic::Host::call(s, HELLO.into(), "greet.nope".into(), args).await;
    assert!(matches!(r.unwrap(), Err(WitError::NotFound(_))));
    let args = payload(s, vec![]);
    let r = dynamic::Host::call(s, "org.example.none".into(), "a.b".into(), args).await;
    assert!(matches!(r.unwrap(), Err(WitError::NotFound(_))));
    let args = payload(s, vec![]);
    let r = dynamic::Host::call(s, CONSOLE.into(), "greet.echo".into(), args).await;
    assert!(matches!(r.unwrap(), Err(WitError::Invalid(_))));
    let args = payload(s, vec![text("hi"), text("again")]);
    let r = dynamic::Host::call(s, HELLO.into(), "greet.echo".into(), args).await;
    assert!(r.unwrap().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_stay_on_their_worker() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(crate::host::tests::test_host());
    let hello = hellos(&host, &dir.path().join("hello")).await;
    let directory = Services::new(vec![entry(HELLO, &hello, &[GREET])]);
    let mut console = console(&dir.path().join("console"), Kernel::new(directory)).await;
    let s = console.store.data_mut();

    let args = payload(s, vec![text("ada")]);
    let session = dynamic::HostSession::open(s, HELLO.into(), "greet.session".into(), args)
        .await
        .unwrap()
        .unwrap();
    let (link, number) = {
        let r = s.table.get(&session).unwrap();
        (r.link.clone(), r.number)
    };
    for expected in [1, 2] {
        let args = payload(s, vec![]);
        let mut r = dynamic::HostSession::call(s, borrow(&session), "greet".into(), args)
            .await
            .unwrap()
            .unwrap();
        let (greeting, _) = unpack(s, &mut r);
        assert!(
            matches!(&greeting, Value::Text(t) if t.starts_with("hello, ada, from worker")),
            "{greeting:?}"
        );
        let args = payload(s, vec![]);
        let mut r = dynamic::HostSession::call(s, borrow(&session), "count".into(), args)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unpack(s, &mut r).0, Value::Int(expected));
    }
    let args = payload(s, vec![]);
    let r = dynamic::HostSession::call(s, borrow(&session), "nope".into(), args).await;
    assert!(matches!(r.unwrap(), Err(WitError::NotFound(_))));

    // The service refuses a session without a name: its error.
    let args = payload(s, vec![text("")]);
    let refused = dynamic::HostSession::open(s, HELLO.into(), "greet.session".into(), args)
        .await
        .unwrap();
    assert!(
        matches!(&refused, Err(WitError::Remote(m)) if m == "a session needs a name"),
        "{refused:?}"
    );

    // Dropping the handle closes the session on its worker.
    let count = "greet.[method]session.count";
    let at = || vec![Value::Text(format!("{SESSION}{number}"))];
    let deadline = || link.driver.deadline(crate::mesh::CALL_DEADLINE);
    assert!(
        link.call_any(count, at(), vec![], None, deadline(), None)
            .await
            .is_ok()
    );
    dynamic::HostSession::drop(s, session).await.unwrap();
    let mut closed = false;
    for _ in 0..400 {
        if link
            .call_any(count, at(), vec![], None, deadline(), None)
            .await
            .is_err()
        {
            closed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(closed, "the session stayed open");
    let again = link
        .call_any(DROP_SESSION, at(), vec![], None, deadline(), None)
        .await;
    assert_eq!(again.unwrap_err().kind, FailureKind::NotFound);
}

/// Runs of the functions of a program's own service whose first run of each
/// fails as if its worker were unreachable.
#[derive(Default)]
struct Runs {
    once: AtomicUsize,
    idempotent: AtomicUsize,
}

fn flaky(count: &AtomicUsize) -> Result<Reply, Failure> {
    if count.fetch_add(1, Ordering::SeqCst) == 0 {
        Err(Failure::new(
            FailureKind::Unavailable,
            "the first run fails",
        ))
    } else {
        Ok(Reply::new(Value::Text("done".into())))
    }
}

async fn flaky_worker(runs: &Arc<Runs>, join: Option<String>) -> Worker {
    let (a, b) = (runs.clone(), runs.clone());
    let functions = Functions::new()
        .add("flaky.charge", move |_| {
            let runs = a.clone();
            async move { flaky(&runs.once) }
        })
        .add_with("flaky.put", Law::Idempotent, move |_| {
            let runs = b.clone();
            async move { flaky(&runs.idempotent) }
        });
    let mut b = Worker::builder("org.example.flaky")
        .admit(|_| Decision::Allow)
        .functions(functions);
    if let Some(addr) = join {
        b = b.join(addr);
    }
    b.start().await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_callee_law_decides_resends() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let runs = Arc::new(Runs::default());
    let a = flaky_worker(&runs, None).await;
    let b = flaky_worker(&runs, Some(a.addrs()[0].clone())).await;
    until("both flaky workers see both", || {
        a.peers().len() == 2 && b.peers().len() == 2
    })
    .await;
    // An address where nothing listens comes first: nothing is sent
    // there, so the call moves on whatever its law.
    let mut listed = entry("org.example.flaky", &[a, b], &[]);
    let nowhere = dir.path().join("nowhere.sock");
    listed
        .addrs
        .insert(0, format!("unix://{}", nowhere.display()));
    let directory = Services::new(vec![listed]);
    let mut console = console(&dir.path().join("console"), Kernel::new(directory)).await;
    let s = console.store.data_mut();

    // A program's own functions are described by their names and laws.
    let described = dynamic::Host::describe(s, "org.example.flaky".into())
        .await
        .unwrap()
        .unwrap();
    let (value, _) = s.take(described).unwrap().unwrap();
    let d = Description::from_value(&value).unwrap();
    assert_eq!(
        d.function("flaky.put").unwrap().1.law,
        Some(Law::Idempotent)
    );
    assert_eq!(d.function("flaky.charge").unwrap().1.law, Some(Law::Once));

    // `once`: it ran, failed, and is not sent again.
    let args = payload(s, vec![]);
    let r = dynamic::Host::call(s, "org.example.flaky".into(), "flaky.charge".into(), args)
        .await
        .unwrap();
    assert!(matches!(r, Err(WitError::Unavailable(_))), "{r:?}");
    assert_eq!(runs.once.load(Ordering::SeqCst), 1);

    // `idempotent`: it runs again, on another worker, and succeeds.
    let args = payload(s, vec![]);
    let mut r = dynamic::Host::call(s, "org.example.flaky".into(), "flaky.put".into(), args)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unpack(s, &mut r).0, text("done"));
    assert_eq!(runs.idempotent.load(Ordering::SeqCst), 2);
}

/// A worker alone in its group, of service `org.example.fading`, whose
/// idempotent `fading.put` fails as if its worker were unreachable the
/// first time any such worker runs it, and as if it had no such function
/// after.
async fn fading_worker(runs: &Arc<AtomicUsize>) -> Worker {
    let runs = runs.clone();
    let functions = Functions::new().add_with("fading.put", Law::Idempotent, move |_| {
        let first = runs.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            let (kind, why) = if first {
                (FailureKind::Unavailable, "the first run fails")
            } else {
                (FailureKind::NotFound, "no such function here")
            };
            Err::<Reply, _>(Failure::new(kind, why))
        }
    });
    Worker::builder("org.example.fading")
        .admit(|_| Decision::Allow)
        .functions(functions)
        .start()
        .await
        .unwrap()
}

/// A call to another service whose first send went out and gave no
/// answer, and whose next send a worker answers with a failure that says
/// it ran nothing there, fails as not known, since the first may have run.
#[tokio::test(flavor = "multi_thread")]
async fn a_failure_that_ran_nothing_after_an_unknown_send_is_unknown() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let runs = Arc::new(AtomicUsize::new(0));
    let workers = [fading_worker(&runs).await, fading_worker(&runs).await];
    let directory = Services::new(vec![entry("org.example.fading", &workers, &[])]);
    let mut console = console(&dir.path().join("console"), Kernel::new(directory)).await;
    let s = console.store.data_mut();
    let args = payload(s, vec![]);
    let r = dynamic::Host::call(s, "org.example.fading".into(), "fading.put".into(), args)
        .await
        .unwrap();
    assert!(matches!(r, Err(WitError::Unavailable(_))), "{r:?}");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kernel_call_acts_as_its_caller_with_a_narrowed_credential() {
    if crate::testdata::skip() {
        return;
    }
    use crate::credentials::{Credentials, checked};
    use noxerve_credential::{Claims, IssuerKey, TrustSet};
    use noxerve_pkg::Who;

    const NOTES: &str = "org.example.notes";
    let issuer = IssuerKey::from_seed(&[8; 32]);
    let credentials = Credentials::new(
        TrustSet::new([issuer.public_key()]).at_epoch(2),
        Default::default(),
    )
    .unwrap();
    // The callee: who called, and the credential it was shown.
    let shown: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let functions = {
        let shown = shown.clone();
        Functions::new()
            .add_with("notes.who", Law::ReadOnly, move |req| {
                let shown = shown.clone();
                async move {
                    let caller = req.caller().expect("only callers with credentials");
                    shown.lock().unwrap().push(caller.credential().to_vec());
                    Ok(Reply::new(Value::Text(caller.subject.clone())))
                }
            })
            .access("*", [Who::Authenticated])
    };
    let notes = Worker::builder(NOTES)
        .credentials(credentials.clone())
        .admit(|_| Decision::Allow)
        .functions(functions)
        .start()
        .await
        .unwrap();
    let directory = Services::new(vec![entry(NOTES, std::slice::from_ref(&notes), &[])]);
    let dir = tempfile::tempdir().unwrap();
    let mut console = console(dir.path(), Kernel::new(directory)).await;
    let me = console.store.data().mesh.peer_id();
    let s = console.store.data_mut();
    let call = async |s: &mut WorkerState| {
        let args = payload(s, vec![]);
        dynamic::Host::call(s, NOTES.into(), "notes.who".into(), args)
            .await
            .unwrap()
    };

    // Running a call for no caller, the console presents nothing: it
    // never acts as itself.
    let r = call(s).await;
    assert!(matches!(r, Err(WitError::Denied(_))), "{r:?}");

    // Running a call for ada, it acts as ada, twice with one copy.
    let ada = Credential::issue(&issuer, &Claims::new("ada", 2))
        .unwrap()
        .to_bytes();
    s.set_outside(crate::host::tasks::Context {
        caller: Some(checked(
            &credentials,
            ada.clone(),
            CONSOLE,
            "greet.echo",
            noxerve_net::PeerId([4; 32]),
        )),
        ..Default::default()
    });
    for _ in 0..2 {
        let mut r = call(s).await.unwrap();
        assert_eq!(unpack(s, &mut r).0, text("ada"));
    }
    let shown = shown.lock().unwrap().clone();
    assert_eq!(shown.len(), 2);
    assert_eq!(shown[0], shown[1]);
    // The copy is narrowed: to calls of this service, from this worker.
    let copy = Credential::from_bytes(&shown[0]).unwrap();
    assert_eq!(copy.blocks(), 2);
    let other = noxerve_credential::Request::call(
        NOTES,
        "notes.who",
        noxerve_credential::CallHint::ReadOnly,
    );
    assert!(
        credentials
            .check(&shown[0], &other.clone().with_peer(me.0))
            .is_err(),
        "no policy"
    );
    let checker = noxerve_credential::Checker::new(credentials.trust(), Default::default());
    let authenticate = |request: &noxerve_credential::Request| {
        checker.authenticate(&shown[0], request).map(|_| ())
    };
    assert!(authenticate(&other.clone().with_peer(me.0)).is_ok());
    assert_eq!(
        authenticate(&other.clone().with_peer([4; 32]))
            .unwrap_err()
            .name(),
        "peer"
    );
    let elsewhere = noxerve_credential::Request::call(
        HELLO,
        "greet.echo",
        noxerve_credential::CallHint::ReadOnly,
    );
    assert!(authenticate(&elsewhere.with_peer(me.0)).is_err());
    assert!(authenticate(&noxerve_credential::Request::manage(NOTES).with_peer(me.0)).is_err());

    // Revoking ada's credential revokes the copy.
    let mut trust = credentials.trust();
    let checker = noxerve_credential::Checker::new(trust.clone(), Default::default());
    let scope = noxerve_credential::Revoked::of(&checker.verify(&ada).unwrap());
    trust
        .revoked
        .insert(Credential::from_bytes(&ada).unwrap().id(), scope);
    credentials.set_trust(trust).unwrap();
    let r = call(s).await;
    assert!(
        matches!(&r, Err(WitError::Denied(m)) if m.contains("revoked")),
        "{r:?}"
    );
    notes.shutdown().await;
}

#[test]
fn a_copy_allows_its_callee_its_worker_and_nothing_else() {
    use noxerve_credential::{
        CallHint, Checker, Claims, IssuerKey, Policy, Principal, Request, Rule, TrustSet,
    };

    const NOTES: &str = "org.example.notes";
    let me = [1; 32];
    let issuer = IssuerKey::from_seed(&[8; 32]);
    let policy = Policy::new(
        [Action::Call, Action::Manage]
            .map(|action| Rule {
                principal: Principal::Subject("root".into()),
                action,
                target: Target::parse(NOTES).unwrap(),
            })
            .into(),
    );
    let checker = Checker::new(TrustSet::new([issuer.public_key()]).at_epoch(2), policy);
    let check = |credential: &[u8], request: Request, peer: [u8; 32]| {
        checker
            .check(credential, &request.with_peer(peer))
            .map(|_| ())
            .map_err(|refusal| refusal.name())
    };
    let read = || Request::call(NOTES, "notes.who", CallHint::ReadOnly);
    let manage = || Request::manage(NOTES);
    let root = Credential::issue(&issuer, &Claims::new("root", 2)).unwrap();

    // For a service: its functions, and no management.
    let copy = narrowed(&root.to_bytes(), Some(NOTES), me).unwrap();
    assert_eq!(check(&copy, read(), me), Ok(()));
    assert_eq!(check(&copy, manage(), me), Err("action"));
    assert_eq!(check(&copy, read(), [2; 32]), Err("peer"));

    // For the service manager: both, from this worker only.
    let copy = narrowed(&root.to_bytes(), None, me).unwrap();
    assert_eq!(check(&copy, read(), me), Ok(()));
    assert_eq!(check(&copy, manage(), me), Ok(()));
    assert_eq!(check(&copy, manage(), [2; 32]), Err("peer"));

    // What the holder restricted to calls manages nothing.
    let calls = root
        .attenuate(&Restrictions::none().actions([Action::Call]))
        .unwrap();
    let copy = narrowed(&calls.to_bytes(), None, me).unwrap();
    assert_eq!(check(&copy, read(), me), Ok(()));
    assert_eq!(check(&copy, manage(), me), Err("action"));

    // A credential with no room for one more block is never presented
    // as it is: its receiver could act as the caller.
    let mut full = root;
    while full.blocks() < MAX_BLOCKS {
        assert!(narrowed(&full.to_bytes(), None, me).is_ok());
        full = full
            .attenuate(&Restrictions::none().actions([Action::Call]))
            .unwrap();
    }
    assert_eq!(check(&full.to_bytes(), read(), [2; 32]), Ok(()));
    for service in [Some(NOTES), None] {
        let refused = narrowed(&full.to_bytes(), service, me);
        assert!(matches!(refused, Err(WitError::Denied(_))), "{refused:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_package_describes_its_service() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("manifest.toml"), HELLO_MANIFEST).unwrap();
    std::fs::write(src.join("service.wasm"), crate::testdata::hello()).unwrap();
    let package = noxerve_pkg::pack(&src, &dir.path().join("out")).unwrap();
    let store = crate::packages::PackageStore::new(
        dir.path(),
        crate::packages::InstallPolicy::AllowUnsigned,
    );
    let (installed, _) = store.install(&package).unwrap();
    // No worker runs it: the description comes from the package alone.
    let directory = Services::new(vec![ServiceEntry {
        id: HELLO.into(),
        digest: installed.digest.clone(),
        package: Some(installed.clone()),
        ..Default::default()
    }]);
    let mut console = console(&dir.path().join("console"), Kernel::new(directory)).await;
    let s = console.store.data_mut();
    let described = dynamic::Host::describe(s, HELLO.into())
        .await
        .unwrap()
        .unwrap();
    let (value, _) = s.take(described).unwrap().unwrap();
    let d = Description::from_value(&value).unwrap();
    assert_eq!(d.digest, installed.digest);
    assert_eq!(d.mode, Some(noxerve_pkg::Mode::User));
    assert!(d.function("greet.echo").is_some());
    // Calling it needs a worker.
    let args = payload(s, vec![text("hi")]);
    let r = dynamic::Host::call(s, HELLO.into(), "greet.echo".into(), args).await;
    assert!(matches!(r.unwrap(), Err(WitError::Unavailable(_))));
}
