//! The `effects` state machine: the attempts of calls whose function names
//! an effect key (protocol.md, section 9.11).
//!
//! An [`Attempt`] decides; the driver acts. The attempt asks for reads and
//! compare-and-sets of its slot, for its function to run, and for waits;
//! the driver carries them out and gives back what came of each, with the
//! tick of the pacer it came at, by which the attempt knows its deadline.
//! [`Effects`] keeps the attempts of a worker by number: it is the part of
//! the core that the driver steps.

use std::collections::BTreeMap;

use noxerve_machine::Machine;
use noxerve_replication::effect::{self, ArgsHash, Claim, KeyHash, Root, Slot, Step};

use crate::pedigree::Known;
use crate::wire::{Failure, FailureKind, Stored};

/// The ticks an attempt pauses after a read or a write of its slot failed,
/// before it tries again: a pace, which decides nothing.
pub(crate) const RETRY_TICKS: u64 = 2;

/// What comes of an action the attempt asked for, or of a wait.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// The attempt starts.
    Start,
    /// The slot was read: what the register holds and the slot it
    /// encodes, with what the worker knows of starts at that moment.
    Read(Result<(Option<Stored>, Slot), Failure>, Known),
    /// The compare-and-set took effect, or did not.
    Wrote(Result<bool, Failure>),
    /// The call was admitted to run again, after its slot was read and
    /// before its claim is written. The attempt decides again whether it
    /// may claim, and asks for the same write if it may.
    Admitted,
    /// The function ran, with this outcome, as the record keeps it.
    Ran(Vec<u8>),
    /// A wait ended: the run waited for ended, the view changed, a pause
    /// is over, or the deadline came.
    Woken,
    /// The worker left: nothing more can be read or written.
    Stopped,
}

/// One input: the tick of the pacer at which `event` came.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Input {
    /// The pacer's ticks so far.
    pub(crate) now: u64,
    /// What came.
    pub(crate) event: Event,
}

/// How the attempt answers its call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// With the outcome another attempt recorded.
    Replay(Vec<u8>),
    /// With what its own run of the function gave.
    Ran,
    /// With a failure.
    Failed(Failure),
}

/// One output of an attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// Read the slot.
    Read,
    /// Write `next` to the slot if it still holds `found`.
    Write {
        /// What the read found.
        found: Option<Stored>,
        /// The slot to write.
        next: Slot,
    },
    /// Run the function: the record runs under the attempt's claim.
    Run,
    /// Wait for the run under this claim to end, or for the view to
    /// change, or for the deadline: then give [`Event::Woken`].
    Wait(Claim),
    /// Pause this many ticks, then give [`Event::Woken`].
    Pause(u64),
    /// Answer the call.
    Answer(Answer),
    /// The attempt is over: its claim no longer runs. `recorded` says
    /// whether its outcome, if it ran, is in the record.
    Over {
        /// Whether the outcome of its run was written.
        recorded: bool,
    },
}

/// Where an attempt stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    /// Before it starts.
    New,
    /// Reading its slot, to decide.
    Reading,
    /// Writing a claim, with what the read found and the slot to write.
    /// The function runs if it takes effect.
    Claiming(Option<Stored>, Slot),
    /// Writing an adoption or an uncertain outcome; read again after.
    Writing,
    /// Waiting for another run, or pausing.
    Waiting,
    /// The function runs.
    Running,
    /// Writing the outcome: reading the slot.
    RecordReading,
    /// Writing the outcome: the compare-and-set.
    RecordWriting,
    /// Pausing before it reads the slot again to write the outcome.
    RecordPausing,
    /// Over.
    Over,
}

/// One attempt of a call of a function whose law names an effect key. See
/// the module documentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Attempt {
    key: KeyHash,
    args: ArgsHash,
    root: Root,
    claim: Claim,
    /// The tick at which the call's deadline passes.
    deadline: u64,
    state: State,
    /// The failure to answer with if the deadline passes.
    last: Failure,
    /// The outcome of its run, while it is written.
    outcome: Vec<u8>,
    /// Whether the call was answered.
    answered: bool,
}

impl Attempt {
    /// An attempt of a call whose effect key hashes to `key` and arguments
    /// to `args`, for the call with root `root`, under `claim`, until tick
    /// `deadline`.
    pub(crate) fn new(
        key: KeyHash,
        args: ArgsHash,
        root: Root,
        claim: Claim,
        deadline: u64,
    ) -> Self {
        Self {
            key,
            args,
            root,
            claim,
            deadline,
            state: State::New,
            last: Failure::new(FailureKind::Timeout, "the deadline passed"),
            outcome: Vec::new(),
            answered: false,
        }
    }

    /// Whether it is over.
    pub(crate) fn is_over(&self) -> bool {
        self.state == State::Over
    }

    fn answer(&mut self, answer: Answer, out: &mut Vec<Output>) {
        if !self.answered {
            self.answered = true;
            out.push(Output::Answer(answer));
        }
    }

    fn end(&mut self, recorded: bool, out: &mut Vec<Output>) {
        self.state = State::Over;
        out.push(Output::Over { recorded });
    }

    /// Fails the call and ends, before the function ran.
    fn fail(&mut self, failure: Failure, out: &mut Vec<Output>) {
        self.answer(Answer::Failed(failure), out);
        self.end(false, out);
    }

    /// Reads the slot again to decide, while the deadline allows.
    fn read(&mut self, now: u64, out: &mut Vec<Output>) {
        if now >= self.deadline {
            let last = self.last.clone();
            self.fail(last, out);
        } else {
            self.state = State::Reading;
            out.push(Output::Read);
        }
    }

    fn pause(&mut self, out: &mut Vec<Output>) {
        self.state = State::Waiting;
        out.push(Output::Pause(RETRY_TICKS));
    }

    /// Claims the key, writing `next` if the slot still holds `found`. It
    /// decides before it claims, as the call is read and as it is admitted
    /// again. Past the deadline the key stays unclaimed, so that a later
    /// copy runs.
    fn claim(&mut self, now: u64, found: Option<Stored>, next: Slot, out: &mut Vec<Output>) {
        if now >= self.deadline {
            let last = self.last.clone();
            self.fail(last, out);
        } else {
            self.state = State::Claiming(found.clone(), next.clone());
            out.push(Output::Write { found, next });
        }
    }

    fn run(&mut self, out: &mut Vec<Output>) {
        self.state = State::Running;
        out.push(Output::Run);
    }

    /// Reads the slot to write the outcome. Past the deadline the call is
    /// answered first, and the outcome is written after.
    fn record(&mut self, now: u64, out: &mut Vec<Output>) {
        if now >= self.deadline {
            self.answer(Answer::Ran, out);
        }
        self.state = State::RecordReading;
        out.push(Output::Read);
    }

    fn recorded(&mut self, out: &mut Vec<Output>) {
        self.answer(Answer::Ran, out);
        self.end(true, out);
    }

    /// Decides on the slot read.
    fn decide(
        &mut self,
        now: u64,
        found: Option<Stored>,
        slot: &Slot,
        known: &Known,
        out: &mut Vec<Output>,
    ) {
        let base = effect::collect(slot, known, effect::RETAIN);
        match effect::step(&base, &self.key, &self.args, self.root, self.claim, known) {
            // The first run of the key may have taken effect, so the copy's
            // outcome is unknown, so it is `unavailable`, never the function's own.
            Step::Closed => self.fail(
                Failure::new(
                    FailureKind::Unavailable,
                    "the call this copy belongs to has ended",
                )
                .settled(),
                out,
            ),
            Step::Conflict => self.fail(
                Failure::new(
                    FailureKind::Invalid,
                    "the effect key was taken by a call with other arguments",
                ),
                out,
            ),
            Step::Replay(outcome) => {
                self.answer(Answer::Replay(outcome), out);
                self.end(false, out);
            }
            Step::Mine => self.run(out),
            Step::Claim(next) => self.claim(now, found, next, out),
            Step::Adopt(next) => {
                self.state = State::Writing;
                out.push(Output::Write { found, next });
            }
            Step::Uncertain(stopped) => {
                match effect::finish(&base, &self.key, stopped, uncertain_outcome()) {
                    Some(next) => {
                        self.state = State::Writing;
                        out.push(Output::Write { found, next });
                    }
                    None => self.read(now, out),
                }
            }
            Step::Wait(claim) => {
                self.state = State::Waiting;
                out.push(Output::Wait(claim));
            }
        }
    }
}

/// The outcome recorded for a run that stopped before it finished.
pub(crate) fn uncertain_outcome() -> Vec<u8> {
    crate::effects::uncertain_outcome()
}

impl Machine for Attempt {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        let now = input.now;
        match (&self.state, input.event) {
            (State::New, Event::Start) => self.read(now, out),
            (State::Reading, Event::Read(Ok((found, slot)), known)) => {
                self.decide(now, found, &slot, &known, out);
            }
            (State::Reading, Event::Read(Err(f), _)) if f.is_retryable() => {
                self.last = f;
                self.pause(out);
            }
            (State::Reading, Event::Read(Err(f), _)) => self.fail(f, out),
            (State::Claiming(found, next), Event::Admitted) => {
                let (found, next) = (found.clone(), next.clone());
                self.claim(now, found, next, out);
            }
            (State::Claiming(..), Event::Wrote(Ok(true))) => self.run(out),
            // Taken by another, or not known: read again.
            (State::Claiming(..), Event::Wrote(Ok(false))) => self.read(now, out),
            (State::Claiming(..), Event::Wrote(Err(f))) => {
                self.last = f;
                self.pause(out);
            }
            (State::Writing, Event::Wrote(result)) => {
                if let Err(f) = result {
                    self.last = f;
                }
                self.read(now, out);
            }
            (State::Waiting, Event::Woken) => self.read(now, out),
            (State::Running, Event::Ran(outcome)) => {
                self.outcome = outcome;
                self.record(now, out);
            }
            (State::RecordReading, Event::Read(Ok((found, slot)), known)) => {
                let base = effect::collect(&slot, &known, effect::RETAIN);
                match effect::finish(&base, &self.key, self.claim, self.outcome.clone()) {
                    // The record holds the outcome already, or was
                    // collected.
                    None => self.recorded(out),
                    Some(next) => {
                        self.state = State::RecordWriting;
                        out.push(Output::Write { found, next });
                    }
                }
            }
            (State::RecordReading, Event::Read(Err(_), _))
            | (State::RecordWriting, Event::Wrote(Err(_))) => {
                if now >= self.deadline {
                    self.answer(Answer::Ran, out);
                }
                self.state = State::RecordPausing;
                out.push(Output::Pause(RETRY_TICKS));
            }
            (State::RecordWriting, Event::Wrote(Ok(true))) => self.recorded(out),
            (State::RecordWriting, Event::Wrote(Ok(false))) => self.record(now, out),
            (State::RecordPausing, Event::Woken) => self.record(now, out),
            // The worker left: what ran is answered, unwritten; what did
            // not run fails with its last failure.
            (State::Running | State::RecordReading | State::RecordWriting, Event::Stopped) => {}
            (State::RecordPausing, Event::Stopped) => {
                self.answer(Answer::Ran, out);
                self.end(false, out);
            }
            (State::Over, _) => {}
            (_, Event::Stopped) => {
                let last = self.last.clone();
                self.fail(last, out);
            }
            // Anything else does not belong to where the attempt stands:
            // the driver gives each event once, in answer to an output.
            _ => {}
        }
    }
}

/// The attempts of a worker, by number: the `effects` part of the core.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Effects {
    attempts: BTreeMap<u64, Attempt>,
    next: u64,
}

/// One input to [`Effects`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EffectsInput {
    /// A new attempt: it takes the next number, and starts.
    Begin(Attempt, u64),
    /// An input for attempt `id`.
    To(u64, Input),
    /// Forget attempt `id`: its driver is gone.
    Forget(u64),
}

impl Machine for Effects {
    type Input = EffectsInput;
    type Output = (u64, Output);

    fn step(&mut self, input: EffectsInput, out: &mut Vec<(u64, Output)>) {
        let (id, input) = match input {
            EffectsInput::Begin(attempt, now) => {
                self.next += 1;
                self.attempts.insert(self.next, attempt);
                (
                    self.next,
                    Input {
                        now,
                        event: Event::Start,
                    },
                )
            }
            EffectsInput::To(id, input) => (id, input),
            EffectsInput::Forget(id) => {
                self.attempts.remove(&id);
                return;
            }
        };
        let Some(attempt) = self.attempts.get_mut(&id) else {
            return;
        };
        let mut o = Vec::new();
        attempt.step(input, &mut o);
        if attempt.is_over() {
            self.attempts.remove(&id);
        }
        out.extend(o.into_iter().map(|o| (id, o)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noxerve_machine::law;

    fn root(n: u64) -> Root {
        Root {
            worker: 1,
            incarnation: 1,
            number: n,
        }
    }

    fn claim(worker: u64, run: u64) -> Claim {
        Claim {
            worker,
            incarnation: 1,
            run,
        }
    }

    fn known() -> Known {
        Known::test(1, 1)
    }

    fn at(now: u64, event: Event) -> Input {
        Input { now, event }
    }

    fn attempt() -> Attempt {
        Attempt::new([1; 32], [2; 32], root(5), claim(1, 0), 100)
    }

    /// Feeds `events` at tick 0 and gives every output.
    fn run(a: &mut Attempt, events: Vec<Event>) -> Vec<Output> {
        let mut out = Vec::new();
        for e in events {
            a.step(at(0, e), &mut out);
        }
        out
    }

    #[test]
    fn an_empty_slot_is_claimed_then_the_function_runs_and_its_outcome_is_written() {
        let mut a = attempt();
        let out = run(
            &mut a,
            vec![
                Event::Start,
                Event::Read(Ok((None, Slot::default())), known()),
            ],
        );
        let [Output::Read, Output::Write { found: None, next }] = &out[..] else {
            panic!("{out:?}");
        };
        let claimed = next.clone();
        let out = run(
            &mut a,
            vec![Event::Wrote(Ok(true)), Event::Ran(b"ok".to_vec())],
        );
        assert_eq!(out, [Output::Run, Output::Read]);
        let found = Some(Stored {
            data: vec![1],
            callables: Vec::new(),
        });
        let out = run(
            &mut a,
            vec![Event::Read(Ok((found.clone(), claimed)), known())],
        );
        assert!(matches!(&out[..], [Output::Write { .. }]), "{out:?}");
        let out = run(&mut a, vec![Event::Wrote(Ok(true))]);
        assert_eq!(
            out,
            [Output::Answer(Answer::Ran), Output::Over { recorded: true }]
        );
        assert!(a.is_over());
    }

    #[test]
    fn a_record_another_claim_runs_makes_the_attempt_wait() {
        let mut other = Attempt::new([1; 32], [2; 32], root(5), claim(2, 0), 100);
        let mut out = Vec::new();
        other.step(at(0, Event::Start), &mut out);
        other.step(
            at(0, Event::Read(Ok((None, Slot::default())), known())),
            &mut out,
        );
        let Some(Output::Write { next, .. }) = out.pop() else {
            panic!()
        };
        let mut a = Attempt::new([1; 32], [2; 32], root(5), claim(1, 0), 100);
        let out = run(
            &mut a,
            vec![Event::Start, Event::Read(Ok((None, next)), known())],
        );
        assert_eq!(out, [Output::Read, Output::Wait(claim(2, 0))]);
        // Woken, it reads again.
        assert_eq!(run(&mut a, vec![Event::Woken]), [Output::Read]);
    }

    #[test]
    fn a_failed_read_pauses_and_the_deadline_ends_the_attempt_with_it() {
        let mut a = attempt();
        let unavailable = Failure::new(FailureKind::Unavailable, "no majority");
        let out = run(
            &mut a,
            vec![Event::Start, Event::Read(Err(unavailable.clone()), known())],
        );
        assert_eq!(out, [Output::Read, Output::Pause(RETRY_TICKS)]);
        let mut out = Vec::new();
        a.step(at(100, Event::Woken), &mut out);
        assert_eq!(
            out,
            [
                Output::Answer(Answer::Failed(unavailable)),
                Output::Over { recorded: false }
            ]
        );
    }

    /// A first copy whose read comes back past its deadline, or that is
    /// admitted again past it, claims nothing, and a retry of the call
    /// with the same key runs.
    #[test]
    fn a_late_copy_claims_nothing_and_a_retry_runs() {
        let mut late = attempt();
        let mut out = Vec::new();
        late.step(at(0, Event::Start), &mut out);
        let read = Event::Read(Ok((None, Slot::default())), known());
        late.step(at(100, read), &mut out);
        let timeout = Failure::new(FailureKind::Timeout, "the deadline passed");
        assert_eq!(
            out,
            [
                Output::Read,
                Output::Answer(Answer::Failed(timeout.clone())),
                Output::Over { recorded: false }
            ]
        );
        // One that read in time and is admitted past the deadline claims
        // nothing either.
        let mut admitted_late = attempt();
        let read = Event::Read(Ok((None, Slot::default())), known());
        let out = run(&mut admitted_late, vec![Event::Start, read]);
        assert!(
            matches!(&out[..], [Output::Read, Output::Write { .. }]),
            "{out:?}"
        );
        let mut out = Vec::new();
        admitted_late.step(at(100, Event::Admitted), &mut out);
        assert_eq!(
            out,
            [
                Output::Answer(Answer::Failed(timeout)),
                Output::Over { recorded: false }
            ]
        );
        let mut retry = Attempt::new([1; 32], [2; 32], root(5), claim(1, 1), 200);
        let read = Event::Read(Ok((None, Slot::default())), known());
        let out = run(&mut retry, vec![Event::Start, read]);
        let write = out[1].clone();
        assert!(
            matches!(&out[..], [Output::Read, Output::Write { .. }]),
            "{out:?}"
        );
        // Admitted in time, it asks for the same write, and runs once it
        // took effect.
        assert_eq!(run(&mut retry, vec![Event::Admitted]), [write]);
        assert_eq!(run(&mut retry, vec![Event::Wrote(Ok(true))]), [Output::Run]);
    }

    #[test]
    fn past_the_deadline_a_run_answers_and_its_outcome_is_written_after() {
        let mut a = attempt();
        let mut out = Vec::new();
        a.step(at(0, Event::Start), &mut out);
        a.step(
            at(0, Event::Read(Ok((None, Slot::default())), known())),
            &mut out,
        );
        a.step(at(0, Event::Wrote(Ok(true))), &mut out);
        out.clear();
        a.step(at(150, Event::Ran(b"ok".to_vec())), &mut out);
        assert_eq!(out, [Output::Answer(Answer::Ran), Output::Read]);
    }

    #[test]
    fn the_effects_machine_obeys_the_laws_of_state_machines() {
        let unavailable = Failure::new(FailureKind::Unavailable, "no majority");
        let mut x = 11u64;
        let mut inputs = Vec::new();
        for now in 0..300u64 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            let id = 1 + (x >> 60) % 3;
            let event = match (x >> 40) % 7 {
                0 => {
                    inputs.push(EffectsInput::Begin(
                        Attempt::new(
                            [(x >> 58) as u8 % 2; 32],
                            [2; 32],
                            root(5),
                            claim(1, now),
                            now + 50,
                        ),
                        now,
                    ));
                    continue;
                }
                1 => Event::Read(Ok((None, Slot::default())), known()),
                2 => Event::Read(Err(unavailable.clone()), known()),
                3 => Event::Wrote(Ok((x >> 30).is_multiple_of(2))),
                4 => Event::Ran(b"ok".to_vec()),
                5 => Event::Woken,
                _ if (x >> 20).is_multiple_of(4) => {
                    inputs.push(EffectsInput::Forget(id));
                    continue;
                }
                _ => Event::Stopped,
            };
            inputs.push(EffectsInput::To(id, Input { now, event }));
        }
        law::determinism(Effects::default, &inputs).unwrap();
        law::whole_state(Effects::default(), &inputs).unwrap();
    }
}
