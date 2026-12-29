//! Effect keys on the callee's side (protocol.md, section 9.11): the
//! driver of the `effects` state machine
//! ([`crate::machines::effects`]), which decides by
//! [`noxerve_replication::effect`], over the service's reserved register
//! [`EFFECTS`].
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
//! An attempt that waits for another attempt's outcome reads the slot
//! again when that attempt ends (on this worker, or through an
//! `effect-done` from the other), when the view changes, or at the
//! caller's deadline: it reads nothing on a timer, and no record expires
//! with time.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use noxerve_datatype::Value;
use noxerve_placement::WorkerId;
use noxerve_replication::effect::{self, Claim, KeyHash, Knowledge, Slot};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::budget::BUDGET;
use crate::driver::Deadline;
use crate::host::isolation::{Account, Shares};
use crate::machines::effects::{self as machine, Attempt, EffectsInput, Event, Output};
use crate::mesh::post::{most, too_large};
use crate::mesh::{Answer, MAX_FRAME, Mesh, Origin, Unstarted};
use crate::pedigree::Pedigree;
use crate::wire::{self, EffectClaim, EffectDone, EffectWait, Failure, FailureKind, Frame, Stored};

/// The register that holds the service's effect records. Its name cannot
/// be declared: a declared state name has no `:`.
pub(crate) const EFFECTS: &str = "noxerve:effects";

/// What a frame that carries an outcome's record keeps free for the rest of
/// the slot.
const REST: usize = 4 << 10;

/// What a slot of records is called when no frame can carry it.
const RECORDS: &str = "the records of calls with an effect key";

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

/// The copies of calls that wait for another run, which share the
/// worker's budget by account ([`Shares`]).
struct Copies(Shares<Account>);

impl Default for Copies {
    fn default() -> Self {
        Copies(Shares::of(BUDGET))
    }
}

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
    /// The copies of calls on this worker that wait for another run, by
    /// the account they count against.
    copies: Mutex<Copies>,
    /// A sweep is under way.
    sweeping: AtomicBool,
    /// Told each time a worker's `effect-wait` is kept (tests only).
    #[cfg(test)]
    pub(crate) asked: Notify,
    /// Told each time the end of a run sends an `effect-done` to a worker
    /// whose wait was kept (tests only).
    #[cfg(test)]
    pub(crate) told: Notify,
    /// Told each time a copy of a call here begins to wait for another run
    /// (tests only).
    #[cfg(test)]
    pub(crate) waits: Notify,
}

#[cfg(test)]
impl Effects {
    /// How many waits of other workers this worker keeps.
    pub(crate) fn waiters(&self) -> usize {
        let waiting = self.waiting.lock().expect("waiting lock");
        waiting.values().map(Vec::len).sum()
    }

    /// How many copies of calls here wait for another run.
    pub(crate) fn copies(&self) -> usize {
        self.copies.lock().expect("copies lock").0.total()
    }

    /// Takes all that `account` may hold of the budget for copies that
    /// wait, as if that many waited, and says how many.
    pub(crate) fn fill_copies(&self, account: &Account) -> usize {
        let mut copies = self.copies.lock().expect("copies lock");
        let mut n = 0;
        while copies.0.take(account, 1).is_ok() {
            n += 1;
        }
        n
    }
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
/// Its outcome is unknown, so it is `unavailable`, which a caller reads as
/// unknown, never as the function's own failure.
fn uncertain() -> Failure {
    Failure::new(
        FailureKind::Unavailable,
        "an attempt took this effect key and stopped before it finished: its effect may or may not have taken place",
    )
    .settled()
}

/// The outcome recorded for a run that stopped before it finished.
pub(crate) fn uncertain_outcome() -> Vec<u8> {
    encode(&Err(uncertain()))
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
/// run it again, and the failure is final. No refusal comes here, since
/// the worker admits the call before its claim, and a refusal that the
/// run passed up is `unavailable` already.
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

/// The answer as every copy of the call of `function` gets it, and as the
/// record keeps it: a failure if no record can hold it, so that the key is
/// not held by an outcome that is never recorded.
fn recorded(mesh: &Mesh, function: &str, answer: Answer) -> (Answer, Vec<u8>) {
    let outcome = encode(&answer);
    let most = most(mesh.state.most_replicas(mesh)).saturating_sub(REST);
    if outcome.len() <= most {
        return (answer, outcome);
    }
    let what = format!("the answer of {function}, which ran,");
    let why = too_large(&what, outcome.len() + (MAX_FRAME - most));
    let failed = Err(Failure::new(FailureKind::Failed, why));
    let outcome = encode(&failed);
    (failed, outcome)
}

/// Reads slot `key`: what the register holds, to compare-and-set from, and
/// the slot it encodes.
async fn read(mesh: &Arc<Mesh>, key: &[u8]) -> Result<(Option<Stored>, Slot), Failure> {
    let stored = mesh.state.get(mesh, EFFECTS, key).await?;
    let slot = slot_in(&stored)?;
    Ok((stored, slot))
}

/// The slot a register's value encodes: empty if it holds nothing.
pub(crate) fn slot_in(stored: &Option<Stored>) -> Result<Slot, Failure> {
    match stored {
        None => Ok(Slot::default()),
        Some(s) => match wire::from_cbor::<Value>(&s.data)? {
            Value::Bytes(b) => {
                Slot::decode(&b).map_err(|e| Failure::new(FailureKind::Failed, e.to_string()))
            }
            _ => Err(Failure::new(FailureKind::Failed, "effect slot: not bytes")),
        },
    }
}

/// The register's value for `slot`: nothing once the slot is empty.
pub(crate) fn stored_of(slot: &Slot) -> Option<Stored> {
    (!slot.records.is_empty() || !slot.floors.is_empty()).then(|| Stored {
        data: wire::to_cbor(&Value::Bytes(slot.encode())),
        callables: Vec::new(),
    })
}

/// Writes `next` to slot `key` if it still holds `found`; whether it did.
async fn write(
    mesh: &Arc<Mesh>,
    key: &[u8],
    found: Option<Stored>,
    next: &Slot,
) -> Result<bool, Failure> {
    let next = stored_of(next);
    // The register's name and the encoding around the slot take some more.
    let bytes = 64 + key.len() + next.as_ref().map_or(0, |s| s.data.len());
    if bytes <= most(mesh.state.most_replicas(mesh)) {
        mesh.oversized.fits(RECORDS, mesh.me(), key);
    } else {
        // Written again until older records are collected from the slot.
        let so = "an outcome waits to be recorded";
        (mesh.oversized).refused(RECORDS, mesh.me(), key.to_vec(), bytes, so);
    }
    let done = mesh
        .state
        .compare_and_set(mesh, EFFECTS, key, found, next)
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
            #[cfg(test)]
            self.mesh.effects.told.notify_waiters();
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
            #[cfg(test)]
            mesh.effects.asked.notify_waiters();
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

/// The worker's admission of a call that an attempt may run. It gives the
/// call, admitted and not started, or the failure that ended it before,
/// such as a refusal at the worker's limit.
pub(crate) trait Admit {
    /// Admits the call once more.
    fn admit(&mut self) -> impl Future<Output = Result<Unstarted, Failure>> + Send;
}

impl<F, Fut> Admit for F
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Unstarted, Failure>> + Send,
{
    fn admit(&mut self) -> impl Future<Output = Result<Unstarted, Failure>> + Send {
        self()
    }
}

/// Runs a call of `function`, whose effect key has the value `key`, with
/// `args`, from `from`. It is made for the account of its caller's
/// credential, its issuer and subject, if any. The call runs at most once
/// for the key of that account, on whichever worker claims it first, and
/// every other copy of the call answers with its outcome. While it waits
/// for another run, it counts against the account of its caller or the
/// peer it came from ([`Account`]).
///
/// The worker admits the call before the attempt reads the key's records,
/// so that a refusal leaves them as they were. Once the attempt has read
/// them, no failure of it is `refused`, as another copy of the call may
/// run meanwhile, and its outcome is not known. The call holds what its
/// worker gave it, a slot, a permit and its staged arguments, only while
/// it may claim the key and run. A copy that waits for another run gives
/// them back, and waits within its account's share of the worker's
/// budget, by the rule of a resource table's callers' part ([`Shares`]).
/// It admits the call again before it claims the key, and tells the
/// attempt, which alone decides before it claims. Past the deadline it
/// answers `timeout` and leaves the key unclaimed, so that a later copy
/// runs. Once it claimed, it runs.
///
/// The `effects` state machine decides (an [`Attempt`]); this is its
/// driver: it reads and writes the slot, runs the call, waits, and gives
/// back what came of each. A claim is never left unrecorded while its
/// start lives: past the caller's deadline, the answer goes out and the
/// outcome is recorded in the background, the claim still held, until it
/// lands or the record no longer holds the claim.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(
    mesh: &Arc<Mesh>,
    from: &Origin,
    function: &str,
    key: &Value,
    args: &[Value],
    pedigree: Pedigree,
    deadline: Deadline,
    mut call: impl Admit,
) -> Answer {
    let caller = from.caller.as_deref();
    let account = caller.map(|c| (&c.issuer, c.subject.as_str()));
    let waits_as = crate::host::isolation::account_of(caller, from.peer);
    let hash = effect::key_hash_of(account, function, &wire::to_cbor(key));
    let args = effect::args_hash(&wire::to_cbor(&args));
    let slot_key = effect::slot_key(function, effect::slot_of(&hash));
    // Admitted before anything of the key is read.
    let mut held = Some(call.admit().await?);
    let claim = mesh.roots.claim();
    let running = Running {
        mesh: mesh.clone(),
        claim,
    };
    let attempt = Attempt::new(hash, args, pedigree.root, claim, deadline.tick());
    let mut out = mesh.step_effects(EffectsInput::Begin(attempt, mesh.driver.now()));
    let id = out.first().map_or(0, |(id, _)| *id);
    let mut ran: Option<Answer> = None;
    // Whether the attempt was told of the admission its next claim holds.
    let mut admitted = false;
    let attempt = Driving {
        mesh: mesh.clone(),
        id,
        slot_key,
        hash,
        deadline,
        _running: running,
    };
    loop {
        let (mut answer, mut action) = (None, None);
        for (_, o) in out.drain(..) {
            match o {
                Output::Answer(a) => answer = Some(a),
                Output::Over { .. } => {}
                Output::Run => action = Some(Action::Run),
                other => action = Some(Action::Other(other)),
            }
        }
        if let Some(answer) = answer {
            let answer = match answer {
                machine::Answer::Replay(outcome) => decode(&outcome),
                machine::Answer::Ran => ran.take().unwrap_or_else(|| Err(attempt.last_failure())),
                machine::Answer::Failed(f) => Err(f),
            };
            // What is left writes the outcome: it needs no more of the
            // call, and goes on in the background.
            if action.is_some() {
                let mesh = mesh.clone();
                mesh.driver.spawn(attempt.drive(action));
            }
            return answer;
        }
        let event = match action {
            Some(Action::Run) => {
                let call = held
                    .take()
                    .expect("a run holds the admission it claimed with");
                let (answer, outcome) = recorded(mesh, function, settled(call.run().await));
                ran = Some(answer);
                Event::Ran(outcome)
            }
            Some(Action::Other(Output::Wait(other))) => {
                // It waits for another run, and holds none of the worker.
                held = None;
                let Some(_waiting) = Waiting::take(mesh, &waits_as) else {
                    return Err(Failure::new(
                        FailureKind::Unavailable,
                        "this caller has as many calls waiting for other runs on the worker as its share, and another copy of the call may run",
                    ));
                };
                attempt.act(Output::Wait(other)).await
            }
            // A claim waits for the call's admission, and the attempt
            // decides again once it has it, before it claims.
            Some(Action::Other(o)) if !admitted && attempt.claims(&o, claim) => {
                if held.is_none() {
                    let why = "refused after the call read its key's records";
                    held = Some(call.admit().await.map_err(|f| f.past_start(why))?);
                }
                admitted = true;
                Event::Admitted
            }
            Some(Action::Other(o)) => {
                admitted = false;
                attempt.act(o).await
            }
            None => return Err(attempt.last_failure()),
        };
        out = attempt.feed(event);
    }
}

/// A copy that waits for another run, counted against its account's share
/// of the worker's budget while it waits.
struct Waiting {
    mesh: Arc<Mesh>,
    account: Account,
}

impl Waiting {
    /// Counts a wait of `account`, if its share has room.
    fn take(mesh: &Arc<Mesh>, account: &Account) -> Option<Self> {
        let mut copies = mesh.effects.copies.lock().expect("copies lock");
        copies.0.take(account, 1).ok()?;
        #[cfg(test)]
        mesh.effects.waits.notify_waiters();
        Some(Waiting {
            mesh: mesh.clone(),
            account: account.clone(),
        })
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut copies = self.mesh.effects.copies.lock().expect("copies lock");
        copies.0.give_back(&self.account, 1);
    }
}

/// What the attempt asked the driver to do.
enum Action {
    /// Run the function.
    Run,
    /// Read, write or wait.
    Other(Output),
}

/// The driving of one attempt of the `effects` state machine: what it
/// acts on, and its claim, which runs until the attempt is over.
struct Driving {
    mesh: Arc<Mesh>,
    id: u64,
    slot_key: Vec<u8>,
    hash: KeyHash,
    deadline: Deadline,
    _running: Running,
}

impl Drop for Driving {
    /// An attempt whose driving ends, as when its call is dropped, is
    /// forgotten: nothing gives it inputs any more.
    fn drop(&mut self) {
        self.mesh.step_effects(EffectsInput::Forget(self.id));
    }
}

impl Driving {
    /// Gives the attempt `event`, at the pacer's tick now.
    fn feed(&self, event: Event) -> Vec<(u64, Output)> {
        self.mesh.step_effects(EffectsInput::To(
            self.id,
            machine::Input {
                now: self.mesh.driver.now(),
                event,
            },
        ))
    }

    /// Whether `o` writes `claim`, the attempt's own, to the key's record
    /// as running, before the attempt ran.
    fn claims(&self, o: &Output, claim: Claim) -> bool {
        let Output::Write { next, .. } = o else {
            return false;
        };
        let state = next.records.get(&self.hash).map(|r| &r.state);
        matches!(state, Some(effect::State::Running(c)) if *c == claim)
    }

    /// The failure of an attempt that ended without an answer, which the
    /// state machine never does.
    fn last_failure(&self) -> Failure {
        Failure::new(FailureKind::Failed, "the effect attempt ended unanswered")
    }

    /// Carries out `o`, and gives what came of it.
    async fn act(&self, o: Output) -> Event {
        let mesh = &self.mesh;
        match o {
            Output::Read => Event::Read(read(mesh, &self.slot_key).await, mesh.roots.known()),
            Output::Write { found, next } => {
                Event::Wrote(write(mesh, &self.slot_key, found, &next).await)
            }
            Output::Pause(ticks) => {
                if mesh.ticks(ticks).await {
                    Event::Woken
                } else {
                    Event::Stopped
                }
            }
            Output::Wait(claim) => {
                // Woken when the claim's run ends, or when the view
                // changes: the claim's start may be over.
                let woken = mesh.effects.done.notified();
                tokio::pin!(woken);
                woken.as_mut().enable();
                if mesh.roots.known().stopped(claim) {
                    // It ended between the read and now.
                    return Event::Woken;
                }
                if !mesh.roots.mine(claim) {
                    mesh.send_frame(
                        claim.worker,
                        Frame::EffectWait(EffectWait {
                            key: self.hash.to_vec(),
                            claim: wire_claim(claim),
                        }),
                    );
                }
                tokio::select! {
                    biased;
                    () = woken => {}
                    () = mesh.driver.until(self.deadline) => {}
                }
                Event::Woken
            }
            // Answers, runs and ends are not actions on the process.
            Output::Run | Output::Answer(_) | Output::Over { .. } => Event::Woken,
        }
    }

    /// Drives the attempt on from `action` until it is over: the writing
    /// of an outcome after its call was answered.
    async fn drive(self, mut action: Option<Action>) {
        while let Some(Action::Other(o)) = action.take() {
            let event = self.act(o).await;
            for (_, o) in self.feed(event) {
                match o {
                    Output::Over { .. } | Output::Answer(_) | Output::Run => {}
                    other => action = Some(Action::Other(other)),
                }
            }
        }
    }
}

/// Collects the slots this worker wrote, by what it knows now; forgets a
/// slot once nothing is left in it to collect. One sweep at a time.
pub(crate) fn sweep(mesh: &Arc<Mesh>) {
    if mesh.effects.sweeping.swap(true, Ordering::AcqRel) {
        return;
    }
    let mesh = mesh.clone();
    mesh.driver.clone().spawn(async move {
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

#[cfg(test)]
mod tests;
