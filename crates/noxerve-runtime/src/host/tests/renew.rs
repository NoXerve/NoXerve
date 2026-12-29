//! A worker's instance made again in place: what the instance that ended
//! handed out reaches nothing of the new one, whatever the law of the call
//! that invokes it.

use super::*;

#[tokio::test]
async fn a_callable_of_an_instance_that_ended_reaches_nothing_of_the_next() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let host = crate::host::tests::test_host();
    let manifest = Manifest::parse(HELLO_MANIFEST).unwrap();
    let mut w = spawn_on(
        &host,
        dir.path(),
        crate::testdata::hello(),
        manifest,
        None,
        None,
    )
    .await
    .unwrap();
    w.start(&mut None).await.unwrap().unwrap();
    let mut handed = w.call_value("greet.greeter", &[]).await.unwrap();
    let old = handed.callables.remove(0);
    let old_id = old.name().local_id;
    assert!(w.invoke(old_id, &Value::Null).await.unwrap().is_ok());
    w.store.data_mut().next_session = 7;

    let mut w = w.renew(&host).await.unwrap();
    w.start(&mut None).await.unwrap().unwrap();
    // The new instance numbers its callables as the old one did; the ids
    // the host gives them name the instance.
    let mut handed = w.call_value("greet.greeter", &[]).await.unwrap();
    let new = handed.callables.remove(0);
    let new_id = new.name().local_id;
    assert_ne!(new_id, old_id);
    // The old handle reaches nothing.
    assert!(matches!(
        w.invoke(old_id, &Value::Null).await.unwrap(),
        Err(CallError::NotFound(_))
    ));
    // A call that reads is refused it on the law it was minted under
    // first, as for any callable, since that law is in the id the caller
    // holds and refusing on it says nothing of the next instance.
    let mesh = w.mesh().clone();
    let (pedigree, _root) = mesh.begin(None, "greet.greeter", &[]);
    let (reply, answer) = tokio::sync::oneshot::channel();
    let invoke = crate::serve::Job::Invoke {
        local_id: old_id,
        args: Value::Null,
        handles: Vec::new(),
        peer: None,
        pedigree,
        deadline: mesh.driver.deadline(std::time::Duration::from_secs(60)),
        reads: true,
        path: Vec::new(),
        reply,
    };
    w.one(crate::host::Work::Job(invoke)).await.unwrap();
    let failure = answer.await.unwrap().expect_err("it is refused");
    assert!(
        matches!(failure.local, Some(crate::wire::Local::ReadOnly(_))),
        "{failure:?}"
    );
    // Released, it frees no callable of the new instance.
    w.release(old).await.unwrap();
    assert!(w.invoke(new_id, &Value::Null).await.unwrap().is_ok());
    // Session numbers go on from the old instance's.
    assert_eq!(w.store.data().next_session, 7);
    w.release(new).await.unwrap();
    assert!(matches!(
        w.invoke(new_id, &Value::Null).await.unwrap(),
        Err(CallError::NotFound(_))
    ));
    w.stop().await.unwrap();
}
