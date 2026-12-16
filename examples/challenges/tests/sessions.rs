//! Sessions: every call of a session runs on one worker; when it dies the
//! calls fail, and a reopened session goes on from its saved state.
#![cfg(unix)]

use noxerve_example_challenges::cluster::{Cluster, eventually_async};
use noxerve_example_challenges::sessions;
use noxerve_runtime::client::{Client, Connect, Lent, Options};
use noxerve_runtime::{Value, WorkerId};

const SERVICE: &str = "org.example.challenges.sessions";

async fn open(client: &mut Client, id: &str) -> Lent {
    let options = Options {
        key: Some(id.as_bytes().to_vec()),
        ..Options::default()
    };
    let r = client
        .call_with("sess.open", vec![Value::Text(id.into())], &[], &options)
        .await
        .unwrap();
    r.callables.into_iter().next().expect("a session")
}

/// One call of the session: the count after it, and where it ran.
async fn add(client: &mut Client, session: &Lent, n: i64) -> Result<(i64, WorkerId), String> {
    let deadline = noxerve_runtime::CALL_DEADLINE;
    let r = client
        .invoke(session, Value::Int(n), &[], deadline)
        .await
        .map_err(|e| e.to_string())?;
    let field = |name: &str| match &r.value {
        Value::Map(m) => match m.get(name) {
            Some(Value::Int(i)) => *i,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    Ok((field("count"), field("by") as WorkerId))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_sticks_to_its_worker_and_survives_it() {
    let mut c = Cluster::start(SERVICE, 4, false, |b, _| sessions::declare(b)).await;
    // The client's id, and a worker to connect to that is not its home.
    let id = "client-7";
    let home = c.index_of(c.worker(0).place(id.as_bytes(), 1)[0]).unwrap();
    let door = (0..4).find(|&i| i != home).unwrap();
    let mut client = Client::connect(&c.worker(door).addrs()[0], &Connect::default())
        .await
        .unwrap();

    let session = open(&mut client, id).await;
    for n in 1..=10 {
        let (count, by) = add(&mut client, &session, 1).await.unwrap();
        assert_eq!(count, n);
        assert_eq!(by, c.id(home), "call {n} ran elsewhere");
    }

    // The saved count has reached the other workers; then the home worker
    // dies. The session's calls fail rather than run somewhere else with
    // an empty session.
    for i in (0..4).filter(|&i| i != home) {
        let w = c.worker(i).clone();
        eventually_async("the saved count reaches the other workers", || {
            let w = w.clone();
            async move {
                let saved = w
                    .map(sessions::SAVED)
                    .ok()?
                    .get(id.as_bytes())
                    .await
                    .ok()??;
                (saved.value == Value::Int(10)).then_some(())
            }
        })
        .await;
    }
    c.crash(home).await;
    assert!(add(&mut client, &session, 1).await.is_err());

    // Reopened, the session goes on from its saved count, on a new home.
    let others: Vec<usize> = (0..4).filter(|&i| i != home).collect();
    c.until_views(&others).await;
    let session = open(&mut client, id).await;
    let (count, by) = add(&mut client, &session, 1).await.unwrap();
    assert_eq!(count, 11);
    assert_ne!(by, c.id(home));
    let new_home = by;
    for _ in 0..5 {
        assert_eq!(add(&mut client, &session, 1).await.unwrap().1, new_home);
    }
}
