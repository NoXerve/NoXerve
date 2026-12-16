//! # 9. Distributed lock with fencing
//!
//! **Problem.** Workers take turns at a shared resource, such as a file in
//! shared storage, under a lock. The classic bug: a holder pauses (a long
//! garbage collection, a stalled disk, a frozen virtual machine), its lock
//! runs out, another worker takes the lock and writes, and then the first
//! holder wakes up and writes too, sure that it still holds the lock.
//!
//! **Property.** Storage never takes a write from a holder whose lock was
//! superseded, however long the holder paused.
//!
//! **Solution.** The lock is a `lease`; taking it returns a fencing token,
//! and every write carries the token. Storage refuses a token older than
//! the newest it has seen. Two kinds of storage are shown:
//!
//! - outside the group, storage keeps a [`SinkFence`];
//! - inside the group, a `register` keeps the token next to the value, and
//!   a write is a compare-and-set that refuses an older token
//!   ([`fenced_put`]).
//!
//! [`Unfenced`] is the storage that has the bug.

use std::time::Duration;

use noxerve_runtime::{
    Failure, FailureKind, Lease, LeaseError, LeaseOptions, Reply, SinkFence, SinkRefusal, Store,
    Swap, Token, Value, Worker, WorkerBuilder,
};

use crate::values::{field, int, record, text};

/// The lease used as the lock.
pub const LOCK: &str = "lock";

/// The register that holds the fenced value inside the group.
pub const FILES: &str = "files";

/// Declares the lock and the register.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.lease_with(
        LOCK,
        LeaseOptions::new()
            .length(Duration::from_millis(1000))
            .margin(Duration::from_millis(100))
            .voters(3),
    )
    .register(FILES)
}

/// The lock, on one worker.
pub struct Lock {
    lease: Lease,
}

/// Proof of holding the lock when it was taken: the token to write with.
#[derive(Clone, Copy, Debug)]
pub struct Guard {
    /// The fencing token.
    pub token: Token,
}

impl Lock {
    /// The lock on `worker`.
    pub fn new(worker: &Worker) -> Lock {
        Lock {
            lease: worker.lease(LOCK).expect("the lock is declared"),
        }
    }

    /// Waits until this worker holds the lock.
    pub async fn lock(&self) -> Result<Guard, LeaseError> {
        loop {
            match self.lease.acquire().await {
                Ok(token) => return Ok(Guard { token }),
                Err(LeaseError::Timeout) => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Gives the lock up at once, for the next worker.
    pub async fn unlock(&self) -> Result<(), LeaseError> {
        self.lease.release().await
    }
}

/// Storage outside the group that trusts every writer: the bug.
#[derive(Debug, Default)]
pub struct Unfenced {
    /// The file's contents.
    pub contents: String,
}

impl Unfenced {
    /// Writes, whoever asks.
    pub fn write(&mut self, _guard: Guard, contents: &str) {
        self.contents = contents.to_string();
    }
}

/// Storage outside the group that refuses older tokens.
#[derive(Debug, Default)]
pub struct Fenced {
    fence: SinkFence<(Token, String)>,
    /// The file's contents.
    pub contents: String,
}

impl Fenced {
    /// Writes under `guard`, unless a newer token has written.
    pub fn write(&mut self, guard: Guard, contents: &str) -> Result<(), SinkRefusal> {
        self.fence
            .accept(guard.token, (guard.token, contents.to_string()))?;
        self.contents = contents.to_string();
        Ok(())
    }
}

fn token_value(t: Token) -> Value {
    Value::List(vec![
        Value::Int(t.epoch as i64),
        Value::Int(t.sequence as i64),
    ])
}

fn token_of(v: &Value) -> Result<Token, Failure> {
    match v {
        Value::List(parts) if parts.len() == 2 => Ok(Token {
            epoch: int(&parts[0])? as u64,
            sequence: int(&parts[1])? as u64,
        }),
        other => Err(crate::values::invalid("a token", other)),
    }
}

/// Writes `contents` to `key` of the register under `guard`, unless a
/// newer token has written there: a compare-and-set from the value read,
/// repeated while other writers change it. Fails with `denied` for an older
/// token.
pub async fn fenced_put(
    files: &Store,
    key: &[u8],
    guard: Guard,
    contents: &str,
) -> Result<(), Failure> {
    let new = record([
        ("token", token_value(guard.token)),
        ("contents", Value::Text(contents.to_string())),
    ]);
    let mut current = files.get(key).await?;
    loop {
        if let Some(r) = &current {
            let theirs = token_of(field(&r.value, "token")?)?;
            if theirs > guard.token {
                return Err(Failure::new(
                    FailureKind::Denied,
                    format!("fenced: {theirs:?} wrote after {:?}", guard.token),
                ));
            }
        }
        let expected = current.as_ref().map(|r: &Reply| r.value.clone());
        match files
            .compare_and_set(key, expected.as_ref(), Some(&new), vec![])
            .await?
        {
            Swap::Done => return Ok(()),
            Swap::Found(found) => current = found,
        }
    }
}

/// The contents of `key` of the register.
pub async fn read(files: &Store, key: &[u8]) -> Result<Option<String>, Failure> {
    match files.get(key).await? {
        Some(r) => Ok(Some(text(field(&r.value, "contents")?)?.to_string())),
        None => Ok(None),
    }
}
