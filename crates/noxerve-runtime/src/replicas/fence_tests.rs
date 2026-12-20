//! The increments that fence a key whose replica set changed.

use std::sync::atomic::AtomicUsize;

use tokio::sync::Semaphore;

use super::*;

fn replicas() -> Replicas {
    let kinds = BTreeMap::from([("r".to_string(), StateKind::Register)]);
    Replicas::new(1, 1, kinds)
}

fn key(k: &str) -> RegisterKey {
    ("r".to_string(), k.as_bytes().to_vec())
}

fn epoch(number: u64) -> Epoch {
    Epoch {
        number,
        ..Epoch::ZERO
    }
}

/// An increment that nobody may run.
async fn none() -> Result<Epoch, Failure> {
    panic!("an increment that is not needed")
}

/// The operations that wait while a key's set changed share one increment,
/// and another key's increment does not wait for it.
#[tokio::test]
async fn operations_of_one_key_share_one_increment() {
    let replicas = replicas();
    let (old, new) = (vec![1, 2, 3], vec![1, 2, 4]);
    for k in ["a", "b"] {
        let first = replicas.fence_by(key(k), old.clone(), none()).await;
        assert_eq!(first.unwrap(), 0, "the first operation on a key");
        replicas.completed(&key(k), &old, 0);
    }
    let (made, answered) = (AtomicUsize::new(0), Semaphore::new(0));
    let increment = || async {
        let number = made.fetch_add(1, Ordering::Relaxed) as u64 + 7;
        answered.acquire().await.unwrap().forget();
        Ok(epoch(number))
    };
    let one = || replicas.fence_by(key("a"), new.clone(), increment());
    let other = async {
        let set = new.clone();
        let quick = async { Ok(epoch(3)) };
        let fenced = replicas.fence_by(key("b"), set, quick).await;
        assert_eq!(made.load(Ordering::Relaxed), 1, "the first is under way");
        answered.add_permits(3);
        fenced
    };
    let (a, b, c, other) = tokio::join!(one(), one(), one(), other);
    assert_eq!([a, b, c].map(Result::unwrap), [7; 3]);
    assert_eq!(other.unwrap(), 3);
    assert_eq!(made.into_inner(), 1, "increments made");
    assert!(replicas.fencing.lock().unwrap().is_empty());
    let later = replicas.fence_by(key("a"), new, none()).await;
    assert_eq!(later.unwrap(), 7);
}

/// A set that holds the last one, or lies in it, needs no increment: the
/// grown set holds the old one, and the value with it.
#[tokio::test]
async fn a_set_that_grew_needs_no_increment() {
    let replicas = replicas();
    replicas.completed(&key("a"), &[1, 2], 4);
    let grown = replicas.fence_by(key("a"), vec![1, 2, 3], none()).await;
    assert_eq!(grown.unwrap(), 4);
}

/// An increment that fails answers only its own operation: the next in turn
/// makes one of its own.
#[tokio::test]
async fn a_failed_increment_is_made_again() {
    let replicas = replicas();
    let first = replicas.fence_by(key("a"), vec![1, 2, 3], none()).await;
    assert_eq!(first.unwrap(), 0);
    replicas.completed(&key("a"), &[1, 2, 3], 0);
    let failing = async {
        tokio::task::yield_now().await;
        Err(Failure::new(FailureKind::Timeout, "no majority"))
    };
    let set = vec![1, 2, 4];
    let (a, b) = tokio::join!(
        replicas.fence_by(key("a"), set.clone(), failing),
        replicas.fence_by(key("a"), set, async { Ok(epoch(5)) }),
    );
    assert!(a.is_err());
    assert_eq!(b.unwrap(), 5);
}
