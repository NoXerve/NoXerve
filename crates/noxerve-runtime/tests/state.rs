//! Declared state as a program sees it: listing a map's keys, and a
//! register's compare-and-set and durability.

use std::time::Duration;

use noxerve_runtime::{FailureKind, Value, Worker};

async fn pair(
    service: &str,
    build: impl Fn(noxerve_runtime::WorkerBuilder) -> noxerve_runtime::WorkerBuilder,
) -> (Worker, Worker) {
    let a = build(Worker::builder(service)).start().await.unwrap();
    let b = build(Worker::builder(service))
        .join(a.addrs()[0].clone())
        .start()
        .await
        .unwrap();
    b.view_complete().await;
    (a, b)
}

fn text(keys: &[Vec<u8>]) -> Vec<String> {
    keys.iter()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_map_lists_its_keys_by_prefix_in_pages() {
    let (a, b) = pair("org.example.keys", |w| w.map("users").register("one")).await;
    let users = a.map("users").unwrap();
    for k in ["user/3", "user/1", "group/1", "user/2", "user/4"] {
        users
            .put(k.as_bytes(), &Value::Int(1), vec![])
            .await
            .unwrap();
    }
    users.remove(b"user/2").await.unwrap();

    // The writer lists its own keys at once.
    let page = users.keys(b"user/", None, 2).await.unwrap();
    assert_eq!(text(&page.keys), ["user/1", "user/3"]);
    let page = users.keys(b"user/", page.next.as_deref(), 2).await.unwrap();
    assert_eq!(text(&page.keys), ["user/4"]);
    assert_eq!(page.next, None);

    // Another worker lists them once anti-entropy brings them.
    let other = b.map("users").unwrap();
    let mut listed = Vec::new();
    for _ in 0..100 {
        listed = Vec::new();
        let mut after = None;
        loop {
            let page = other.keys(b"user/", after.as_deref(), 1).await.unwrap();
            listed.extend(page.keys);
            match page.next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        if listed.len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(text(&listed), ["user/1", "user/3", "user/4"]);

    // A register lists no keys.
    let failure = a
        .register("one")
        .unwrap()
        .keys(b"", None, 10)
        .await
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::Invalid);
    b.shutdown().await;
    a.shutdown().await;
}
