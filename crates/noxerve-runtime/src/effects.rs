//! Effect keys on the callee's side (protocol.md, section 9.11): the
//! driver of [`noxerve_replication::effect`] over the service's reserved
//! register [`EFFECTS`].
//!
//! A call of a `once` function that names an effect key runs through
//! [`run`] on the worker that runs it: the attempt reads the key's slot,
//! takes the step the records say, and writes each change as one
//! compare-and-set from what it read. Only an attempt whose claim took
//! effect runs the function; it then records the outcome, which every
//! later copy of the call replays. Collection is folded into every write,
//! and this worker also collects the slots it wrote on its own rounds,
//! by what it knows of its callers' marks.
//!
//! Waiting for another attempt's outcome reads the slot again at the pace
//! of this worker's own loop, and ends with the outcome, with the other
//! attempt's start ending, or with the caller's deadline: no record expires
//! with time.

#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use noxerve_datatype::Value;
use noxerve_placement::WorkerId;
use noxerve_replication::effect::{self, Claim, KeyHash, Slot, Step};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::driver::Deadline;
use crate::mesh::{Answer, Mesh};
use crate::pedigree::Pedigree;
use crate::wire::{self, EffectClaim, EffectDone, EffectWait, Failure, FailureKind, Frame, Stored};

/// The register that holds the service's effect records. Its name cannot
/// be declared: a declared state name has no `:`.
pub(crate) const EFFECTS: &str = "noxerve:effects";

/// The ticks of the worker's pacer after which an attempt reads or writes
/// the slot again when the register failed to: a pace, which decides
/// nothing. An attempt that waits for another's outcome takes no ticks: an
/// event wakes it.
const WAIT_TICKS: u64 = 2;

/// An effect key of a function: which parameter it is, and the function's
/// name as its records know it, the same under every name a call may use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EffectKey {
    /// The parameter's position.
    pub param: usize,
    /// The function's full name.
    pub function: String,
}

/// A worker that waits for a run of this start, and the key it waits on.
type Waiter = (WorkerId, Vec<u8>);

/// What this worker keeps for its effect records.
#[derive(Default)]
pub(crate) struct Effects {
    /// The slots this worker wrote, to collect on its rounds.
    touched: Mutex<BTreeSet<Vec<u8>>>,
    /// Woken when an attempt this worker's attempts may wait for ended:
    /// one of its own, or one of another worker, which says so with an
    /// `effect-done`; and when the view changes, since a claim's start may
    /// be over.
    pub(crate) done: Notify,
    /// The workers that wait for a run of this start, by run: each gets an
    /// `effect-done` once the run ends.
    waiting: Mutex<BTreeMap<u64, Vec<Waiter>>>,
    /// A sweep is under way.
    sweeping: AtomicBool,
}

/// An outcome as a record keeps it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Outcome {
    /// The function's result.
    Value(Value),
    /// Its failure.
    Failure(Failure),
}

/// The failure a call of a key whose claim stopped mid-run answers with.
fn uncertain() -> Failure {
    Failure::new(
        FailureKind::Failed,
        "an attempt took this effect key and stopped before it finished: its effect may or may not have taken place",
    )
}

fn encode(answer: &Answer) -> Vec<u8> {
    let outcome = match answer {
        Ok((value, handles)) if handles.is_empty() => Outcome::Value(value.clone()),
        Ok(_) => Outcome::Failure(Failure::new(
            FailureKind::Failed,
            "the function ran; its result held callables, which a replay does not give again",
        )),
        Err(f) => Outcome::Failure(f.clone()),
    };
    wire::to_cbor(&outcome)
}

fn decode(bytes: &[u8]) -> Answer {
    match wire::from_cbor::<Outcome>(bytes)? {
        Outcome::Value(v) => Ok((v, Vec::new())),
        Outcome::Failure(f) => Err(f),
    }
}

/// A failure of the function itself: it ran, so another worker must not
/// run it again, and the failure is final.
fn settled(answer: Answer) -> Answer {
    answer.map_err(|f| {
        if f.is_retryable() {
            Failure::new(
                FailureKind::Failed,
                format!("the function ran and failed: {}", f.message),
            )
        } else {
            f
        }
    })
}

/// Reads slot `key`: what the register holds, to compare-and-set from, and
/// the slot it encodes.
async fn read(mesh: &Arc<Mesh>, key: &[u8]) -> Result<(Option<Stored>, Slot), Failure> {
    let stored = mesh.state.get(mesh, EFFECTS, key).await?;
    let slot = match &stored {
        None => Slot::default(),
        Some(s) => match wire::from_cbor::<Value>(&s.data)? {
            Value::Bytes(b) => {
                Slot::decode(&b).map_err(|e| Failure::new(FailureKind::Failed, e.to_string()))?
            }
            _ => return Err(Failure::new(FailureKind::Failed, "effect slot: not bytes")),
        },
    };
    Ok((stored, slot))
}

/// Writes `next` to slot `key` if it still holds `found`; whether it did.
async fn write(
    mesh: &Arc<Mesh>,
    key: &[u8],
    found: Option<Stored>,
    next: &Slot,
) -> Result<bool, Failure> {
    let new = (!next.records.is_empty() || !next.floors.is_empty()).then(|| Stored {
        data: wire::to_cbor(&Value::Bytes(next.encode())),
        callables: Vec::new(),
    });
    let done = mesh
        .state
        .compare_and_set(mesh, EFFECTS, key, found, new)
        .await?;
    mesh.effects
        .touched
        .lock()
        .expect("touched lock")
        .insert(key.to_vec());
    Ok(done.is_ok())
}

/// Ends a run's claim on this worker when the attempt ends, however it
/// ends.
struct Running {
    mesh: Arc<Mesh>,
    claim: Claim,
}

impl Drop for Running {
    fn drop(&mut self) {
        // Under the lock of the waiting workers, so that a wait that comes
        // now either finds the run running and is told below, or finds it
        // ended and is told at once.
        let waiting = {
            let mut waiting = self.mesh.effects.waiting.lock().expect("waiting lock");
            self.mesh.roots.ran(self.claim);
            waiting.remove(&self.claim.run).unwrap_or_default()
        };
        for (to, key) in waiting {
            self.mesh.send_frame(
                to,
                Frame::EffectDone(EffectDone {
                    key,
                    claim: wire_claim(self.claim),
                }),
            );
        }
        self.mesh.effects.done.notify_waiters();
    }
}

fn wire_claim(c: Claim) -> EffectClaim {
    EffectClaim {
        worker: c.worker,
        incarnation: c.incarnation,
        run: c.run,
    }
}

/// Worker `from` waits for the attempt that runs under a claim of this
/// worker: it gets an `effect-done` once no attempt runs under the claim
/// here, at once if none does.
pub(crate) fn wait_for(mesh: &Arc<Mesh>, from: WorkerId, wait: EffectWait) {
    let claim = Claim {
        worker: wait.claim.worker,
        incarnation: wait.claim.incarnation,
        run: wait.claim.run,
    };
    {
        let mut waiting = mesh.effects.waiting.lock().expect("waiting lock");
        if mesh.roots.runs(claim) {
            waiting.entry(claim.run).or_default().push((from, wait.key));
            return;
        }
    }
    mesh.send_frame(
        from,
        Frame::EffectDone(EffectDone {
            key: wait.key,
            claim: wait.claim,
        }),
    );
}

/// Runs a call of `function`, whose effect key has the value `key`, with
/// `args`: `body` runs at most once for the key, on whichever worker
/// claims it first, and every other copy of the call answers with its
/// outcome.
pub(crate) async fn run(
    mesh: &Arc<Mesh>,
    function: &str,
    key: &Value,
    args: &[Value],
    pedigree: Pedigree,
    deadline: Deadline,
    body: impl Future<Output = Answer>,
) -> Answer {
    let hash = effect::key_hash(function, &wire::to_cbor(key));
    let args = effect::args_hash(&wire::to_cbor(&args));
    let slot_key = effect::slot_key(function, effect::slot_of(&hash));
    let claim = mesh.roots.claim();
    let mut running = Some(Running {
        mesh: mesh.clone(),
        claim,
    });
    let mut last = Failure::new(FailureKind::Timeout, "the deadline passed");
    while !mesh.driver.passed(deadline) {
        let (found, slot) = match read(mesh, &slot_key).await {
            Ok(r) => r,
            Err(f) if f.is_retryable() => {
                last = f;
                if !mesh.ticks(WAIT_TICKS).await {
                    break;
                }
                continue;
            }
            Err(f) => return Err(f),
        };
        let known = mesh.roots.known();
        let base = effect::collect(&slot, &known, effect::RETAIN);
        match effect::step(&base, &hash, &args, pedigree.root, claim, &known) {
            Step::Closed => {
                return Err(Failure::new(
                    FailureKind::Failed,
                    "the call this copy belongs to has ended",
                ));
            }
            Step::Conflict => {
                return Err(Failure::new(
                    FailureKind::Invalid,
                    "the effect key was taken by a call with other arguments",
                ));
            }
            Step::Replay(outcome) => return decode(&outcome),
            Step::Mine => {
                let running = running.take().expect("one run");
                return finish(mesh, slot_key, hash, running, deadline, body).await;
            }
            Step::Claim(next) => match write(mesh, &slot_key, found, &next).await {
                Ok(true) => {
                    let running = running.take().expect("one run");
                    return finish(mesh, slot_key, hash, running, deadline, body).await;
                }
                // Taken by another, or not known: read again.
                Ok(false) => {}
                Err(f) => {
                    last = f;
                    if !mesh.ticks(WAIT_TICKS).await {
                        break;
                    }
                }
            },
            Step::Adopt(next) => {
                if let Err(f) = write(mesh, &slot_key, found, &next).await {
                    last = f;
                }
            }
            Step::Uncertain(stopped) => {
                if let Some(next) = effect::finish(&base, &hash, stopped, encode(&Err(uncertain())))
                    && let Err(f) = write(mesh, &slot_key, found, &next).await
                {
                    last = f;
                }
            }
            Step::Wait(claim) => {
                // Woken when the claim's run ends, or when the view
                // changes: the claim's start may be over.
                let woken = mesh.effects.done.notified();
                tokio::pin!(woken);
                woken.as_mut().enable();
                if !mesh.roots.mine(claim) {
                    mesh.send_frame(
                        claim.worker,
                        Frame::EffectWait(EffectWait {
                            key: hash.to_vec(),
                            claim: wire_claim(claim),
                        }),
                    );
                }
                tokio::select! {
                    () = woken => {}
                    () = mesh.driver.until(deadline) => {}
                }
            }
        }
    }
    Err(last)
}

/// Runs `body` under the claim `running` holds, then records its outcome
/// and answers. A claim is never left unrecorded while its start lives:
/// past the caller's deadline, the answer goes out and the outcome is
/// recorded in the background, the claim still held, until it lands or the
/// record no longer holds the claim.
async fn finish(
    mesh: &Arc<Mesh>,
    slot_key: Vec<u8>,
    hash: KeyHash,
    running: Running,
    deadline: Deadline,
    body: impl Future<Output = Answer>,
) -> Answer {
    let answer = settled(body.await);
    let outcome = encode(&answer);
    let claim = running.claim;
    if record(mesh, &slot_key, &hash, claim, &outcome, Some(deadline)).await {
        return answer;
    }
    let mesh = mesh.clone();
    tokio::spawn(async move {
        let _running = running;
        record(&mesh, &slot_key, &hash, claim, &outcome, None).await;
    });
    answer
}

/// Replaces `claim` with `outcome` in its record, read by read, at this
/// worker's pace, until it lands, the record no longer holds the claim,
/// or `until` passes: whether it ended.
async fn record(
    mesh: &Arc<Mesh>,
    slot_key: &[u8],
    hash: &KeyHash,
    claim: Claim,
    outcome: &[u8],
    until: Option<Deadline>,
) -> bool {
    while until.is_none_or(|d| !mesh.driver.passed(d)) {
        let Ok((found, slot)) = read(mesh, slot_key).await else {
            if !mesh.ticks(WAIT_TICKS).await {
                break;
            }
            continue;
        };
        let base = effect::collect(&slot, &mesh.roots.known(), effect::RETAIN);
        let Some(next) = effect::finish(&base, hash, claim, outcome.to_vec()) else {
            // The record holds the outcome already, or was collected.
            return true;
        };
        match write(mesh, slot_key, found, &next).await {
            Ok(true) => return true,
            Ok(false) => {}
            Err(_) => {
                if !mesh.ticks(WAIT_TICKS).await {
                    break;
                }
            }
        }
    }
    false
}

/// Collects the slots this worker wrote, by what it knows now; forgets a
/// slot once nothing is left in it to collect. One sweep at a time.
pub(crate) fn sweep(mesh: &Arc<Mesh>) {
    if mesh.effects.sweeping.swap(true, Ordering::AcqRel) {
        return;
    }
    let mesh = mesh.clone();
    tokio::spawn(async move {
        let keys: Vec<Vec<u8>> = mesh
            .effects
            .touched
            .lock()
            .expect("touched lock")
            .iter()
            .cloned()
            .collect();
        for key in keys {
            let Ok((found, slot)) = read(&mesh, &key).await else {
                continue;
            };
            // Runs of this worker that stopped without their outcome, as
            // when an attempt's deadline passed between its claim and its
            // read: settled as uncertain, so no copy waits for them.
            let known = mesh.roots.known();
            let settled = effect::settle_stopped(&slot, &known, &encode(&Err(uncertain())));
            let next = effect::collect(&settled, &known, effect::RETAIN);
            if next != slot && write(&mesh, &key, found, &next).await != Ok(true) {
                continue;
            }
            if next.records.is_empty() {
                mesh.effects
                    .touched
                    .lock()
                    .expect("touched lock")
                    .remove(&key);
            }
        }
        mesh.effects.sweeping.store(false, Ordering::Release);
    });
}
