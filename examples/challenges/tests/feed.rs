//! Publish and subscribe: every message received once, when the serving
//! worker crashes and when a subscriber resumes from its cursor on another
//! worker.
#![cfg(unix)]

use std::collections::BTreeMap;

use noxerve_example_challenges::cluster::{Cluster, PATIENCE};
use noxerve_example_challenges::feed::{self, Publisher, Subscriber};

const SERVICE: &str = "org.example.challenges.feed";

/// Takes messages from `sub` into `got` until it holds `n`; each message
/// must arrive once.
async fn receive(sub: &mut Subscriber, got: &mut BTreeMap<String, String>, n: usize) {
    while got.len() < n {
        let batch = tokio::time::timeout(PATIENCE, sub.next())
            .await
            .unwrap_or_else(|_| panic!("{} of {n} messages", got.len()))
            .expect("the subscription ends only when its worker stops");
        for (key, message) in batch {
            assert!(got.insert(key.clone(), message).is_none(), "{key} twice");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn subscribers_get_every_message_once() {
    // Two replicas of each key, so that the subscriber's own worker need
    // not hold its topic, and another worker serves it.
    let mut c = Cluster::start(SERVICE, 4, false, |b, _| feed::declare(b).replicas(2)).await;
    // A subscriber on a worker that does not hold the topic itself.
    let mut found = None;
    for i in 0..4 {
        let mut sub = Subscriber::new(c.worker(i), "news", None).unwrap();
        sub.next().await.unwrap();
        if sub.serving() != Some(c.id(i)) {
            found = Some((i, sub));
            break;
        }
    }
    let (me, mut sub) = found.expect("a worker outside the topic's replicas");
    let mut got = BTreeMap::new();

    let publishers: Vec<usize> = (0..4).filter(|&i| i != me).collect();
    let mut pubs: Vec<Publisher> = publishers
        .iter()
        .map(|&i| Publisher::new(c.worker(i), "news", 1).unwrap())
        .collect();
    for n in 0..10 {
        for p in pubs.iter_mut() {
            p.publish(&format!("m{n}")).await.unwrap();
        }
    }
    receive(&mut sub, &mut got, 30).await;

    // The worker serving the subscription crashes. The subscription moves
    // to another replica and misses nothing published after.
    let serving = sub.serving().and_then(|w| c.index_of(w)).unwrap();
    assert_ne!(serving, me);
    let alive: Vec<usize> = publishers
        .iter()
        .copied()
        .filter(|&i| i != serving)
        .collect();
    c.crash(serving).await;
    let mut pubs: Vec<Publisher> = alive
        .iter()
        .map(|&i| Publisher::new(c.worker(i), "news", 2).unwrap())
        .collect();
    for n in 0..10 {
        for p in pubs.iter_mut() {
            p.publish(&format!("after {n}")).await.unwrap();
        }
    }
    let total = 30 + 10 * pubs.len();
    receive(&mut sub, &mut got, total).await;

    // The subscriber stops, and resumes from its cursor on another worker:
    // it gets exactly what was published since.
    let cursor = sub.cursor();
    drop(sub);
    for p in pubs.iter_mut() {
        p.publish("while away").await.unwrap();
    }
    let mut sub = Subscriber::new(c.worker(alive[0]), "news", Some(cursor)).unwrap();
    let mut later = BTreeMap::new();
    receive(&mut sub, &mut later, pubs.len()).await;
    assert!(later.values().all(|m| m == "while away"), "{later:?}");
    assert!(later.keys().all(|k| !got.contains_key(k)));
}
