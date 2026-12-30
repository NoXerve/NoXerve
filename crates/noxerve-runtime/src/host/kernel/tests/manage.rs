//! Tests of the `manage` import.

use crate::host::bindings::platform::manage;
use crate::manage as contract;

pub(super) use super::*;

/// The calls a service manager got: function and arguments.
type Calls = Arc<Mutex<Vec<(String, Vec<Value>)>>>;

/// The test double of a service manager: answers the `manage` contract
/// from a fixed deployment, and records the calls it gets.
async fn manager(deployment: contract::Deployment, calls: Calls) -> Worker {
    let mut functions = Functions::new();
    for (name, law) in contract::FUNCTIONS {
        let (deployment, calls) = (deployment.clone(), calls.clone());
        functions = functions.add_with(name, law, move |req| {
            let (deployment, calls) = (deployment.clone(), calls.clone());
            async move {
                calls
                    .lock()
                    .unwrap()
                    .push((name.to_string(), req.args.clone()));
                let value = match name {
                    contract::STATUS => deployment.to_value(),
                    contract::LOGS => contract::Output {
                        parts: vec![contract::LogPart {
                            service: HELLO.into(),
                            node: "node-a".into(),
                            worker: None,
                            text: "started\n".into(),
                        }],
                        cursor: "1".into(),
                    }
                    .to_value(),
                    _ => contract::generation(deployment.generation + 1),
                };
                Ok(Reply::new(value))
            }
        });
    }
    Worker::builder("org.example.manager")
        .admit_any()
        .functions(functions)
        .start()
        .await
        .unwrap()
}

fn deployment(hello: &[Worker]) -> contract::Deployment {
    contract::Deployment {
        generation: 4,
        services: vec![contract::ServiceStatus {
            id: HELLO.into(),
            version: "0.1.0".into(),
            digest: "test".into(),
            exports: vec![GREET.into()],
            kernel: false,
            bounds: contract::Bounds {
                min: Some(1),
                max: None,
            },
            running: hello.len() as u32,
        }],
        workers: hello
            .iter()
            .map(|w| contract::WorkerStatus {
                service: HELLO.into(),
                digest: "test".into(),
                node: "node-a".into(),
                worker: Some(w.id()),
                state: contract::WorkerState::Running,
                addrs: w.addrs(),
                restarts: 0,
            })
            .collect(),
        unreachable: vec![],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn manage_calls_the_service_manager() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(crate::host::tests::test_host());
    let hello = hellos(&host, &dir.path().join("hello")).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let m = manager(deployment(&hello), calls.clone()).await;
    let mut console = console(&dir.path().join("console"), Kernel::managed_by(m.addrs())).await;
    console.know_laws();
    let s = console.store.data_mut();

    let status = manage::Host::status(s).await.unwrap().unwrap();
    assert_eq!(status.generation, 4);
    assert_eq!(status.services[0].id, HELLO);
    assert_eq!(status.services[0].bounds.min, Some(1));
    assert_eq!(status.workers.len(), 2);
    assert!(matches!(
        status.workers[0].state,
        manage::WorkerState::Running
    ));

    let bounds = manage::Bounds {
        min: Some(2),
        max: None,
    };
    assert_eq!(
        manage::Host::start(s, HELLO.into(), bounds)
            .await
            .unwrap()
            .unwrap(),
        5
    );
    assert_eq!(
        manage::Host::stop(s, HELLO.into()).await.unwrap().unwrap(),
        5
    );
    let wanted = vec![manage::Wanted {
        digest: "ab".into(),
        bounds: manage::Bounds {
            min: None,
            max: Some(3),
        },
    }];
    assert_eq!(manage::Host::apply(s, wanted).await.unwrap().unwrap(), 5);
    assert_eq!(manage::Host::rollback(s).await.unwrap().unwrap(), 5);
    let logs = manage::Host::logs(s, HELLO.into(), String::new())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(logs.cursor, "1");
    assert_eq!(logs.parts[0].text, "started\n");

    // The manager got the contract's values.
    let got = calls.lock().unwrap().clone();
    let names: Vec<_> = got.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            contract::STATUS,
            contract::START,
            contract::STOP,
            contract::APPLY,
            contract::ROLLBACK,
            contract::LOGS
        ]
    );
    assert_eq!(
        got[1].1,
        vec![
            text(HELLO),
            contract::Bounds {
                min: Some(2),
                max: None
            }
            .to_value()
        ]
    );
    assert_eq!(
        contract::wanted_from(&got[3].1[0]).unwrap()[0].bounds.max,
        Some(3)
    );

    // The services and their workers come from the manager too.
    let services = dynamic::Host::services(s).await.unwrap().unwrap();
    assert_eq!(services[0].id, HELLO);
    let args = payload(s, vec![text("hi")]);
    let mut r = dynamic::Host::call(s, HELLO.into(), "greet.echo".into(), args)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unpack(s, &mut r).0, text("hi"));

    // In a call whose law is `read-only`, the host refuses every change
    // before it is sent, a write by `manage` and a call by `dynamic` of a
    // function that is not read-only. Reads still go through.
    s.set_outside(crate::host::tasks::Context {
        path: vec!["greet.echo".into()],
        reads: true,
        ..Default::default()
    });
    let refused =
        |e: &WitError| matches!(e, WitError::Invalid(m) if m.starts_with(crate::wire::READ_ONLY));
    let sent = calls.lock().unwrap().len();
    let r = manage::Host::stop(s, HELLO.into()).await.unwrap();
    assert!(r.as_ref().is_err_and(refused), "{r:?}");
    let r = manage::Host::rollback(s).await.unwrap();
    assert!(r.as_ref().is_err_and(refused), "{r:?}");
    assert_eq!(calls.lock().unwrap().len(), sent, "nothing was sent");
    assert!(manage::Host::status(s).await.unwrap().is_ok());
    let args = payload(s, vec![]);
    let r = dynamic::Host::call(s, HELLO.into(), "greet.greeter".into(), args)
        .await
        .unwrap();
    assert!(r.as_ref().is_err_and(refused), "{r:?}");
    let args = payload(s, vec![text("hi")]);
    let mut r = dynamic::Host::call(s, HELLO.into(), "greet.echo".into(), args)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unpack(s, &mut r).0, text("hi"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_directory_names_the_service_manager() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let m = manager(deployment(&[]), calls).await;
    let directory = Services::new(vec![]);
    let mut console = console(&dir.path().join("console"), Kernel::new(directory.clone())).await;
    let s = console.store.data_mut();

    // No service exports the contract: there is no manager to call.
    let r = manage::Host::status(s).await.unwrap();
    assert!(matches!(r, Err(WitError::Unavailable(_))), "{r:?}");

    // Once the host program lists one, it answers.
    directory.set(vec![entry(
        "org.example.manager",
        std::slice::from_ref(&m),
        &[contract::INTERFACE],
    )]);
    let status = manage::Host::status(s).await.unwrap().unwrap();
    assert_eq!(status.generation, 4);
}
