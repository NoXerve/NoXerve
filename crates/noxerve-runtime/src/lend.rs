//! Lending a machine hold to the clients on the worker's node.
//!
//! A program lets local clients have a hold through its worker with
//! [`WorkerBuilder::lend`](crate::WorkerBuilder::lend). The hold must be
//! declared at [`Scope::Machine`](crate::Scope::Machine): its voters are the
//! group's workers on the node, so the hold a client is lent is the
//! machine's, and never reaches beyond it. The worker is the hold's
//! candidate; it has the hold for one client at a time, the **lessee**, and
//! other clients that ask wait in turn. Every answer that says the client
//! has the hold carries the certificate of its epoch, and `voters` gives
//! what a sink pins to check certificates. A client is local
//! when its link is a Unix socket, so that the kernel names its process
//! ([`noxerve_net::LocalPeer`]); clients on other links are refused.
//!
//! The lending is tied to the client:
//!
//! - its connection closes, or its process dies: the worker releases the
//!   hold at once;
//! - the worker loses the hold, whatever the reason: the lending ends, and
//!   the client learns it on its next question, or at once if it watches.
//!
//! A client that stays connected keeps the hold, also one that asks
//! nothing: no count of rounds ends a lending.
//!
//! Each lending is a grant of its own: a client never gets the token of the
//! client before it. The rules and frames are in protocol.md, section 9.5.1.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};

use noxerve_placement::WorkerId;
use tokio::sync::{Notify, broadcast, oneshot};

use crate::hold::{
    Hold, HoldError, HoldEvent, HoldRt, Token, certificate_to_wire, refusal_to_wire, token_to_wire,
};
use crate::mesh::{Link, Mesh};
use crate::replication::hold::Refusal;
use crate::wire::{
    Failure, FailureKind, Frame, HoldKey, LocalHoldAnswer, LocalHoldEvent, LocalHoldNews,
    LocalHoldOp, LocalHolder,
};

/// One hold that a worker lends to local clients.
pub(crate) struct Lending {
    rt: Arc<HoldRt>,
    state: Mutex<LendState>,
    changed: Notify,
}

#[derive(Default)]
struct LendState {
    /// The client connection the hold is lent to, or acquired for.
    lessee: Option<u64>,
    /// Client connections waiting for their turn, in order.
    queue: VecDeque<u64>,
    /// Client connections that gave up waiting.
    cancelled: Vec<u64>,
    /// The token lent to the lessee, once the worker has the hold for
    /// it.
    lent: Option<Token>,
    /// The last connection and token lent, so that its watchers learn
    /// when that token is lost.
    last: Option<(u64, Token)>,
    /// A release is under way; no one becomes the lessee until it ends.
    releasing: bool,
    /// Clients that watch the hold: their connection and the id of their
    /// `watch` request.
    watchers: Vec<(Arc<Link>, u64)>,
}

impl Lending {
    pub(crate) fn new(rt: Arc<HoldRt>) -> Self {
        Lending {
            rt,
            state: Mutex::new(LendState::default()),
            changed: Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LendState> {
        self.state.lock().expect("lending lock")
    }

    fn hold(&self, mesh: &Arc<Mesh>) -> Hold {
        Hold::new(mesh.clone(), self.rt.clone())
    }

    fn me(&self) -> WorkerId {
        self.rt.me()
    }

    /// Answers a client's request.
    pub(crate) async fn handle(
        self: &Arc<Self>,
        mesh: &Arc<Mesh>,
        link: &Arc<Link>,
        id: u64,
        op: LocalHoldOp,
    ) -> Result<LocalHoldAnswer, Failure> {
        match op {
            LocalHoldOp::Acquire => self.acquire(mesh, link, false).await,
            LocalHoldOp::Try => self.acquire(mesh, link, true).await,
            LocalHoldOp::Held => {
                let st = self.lock();
                Ok(self.answer(mesh, &st, link.id))
            }
            LocalHoldOp::Confirm => self.confirm(mesh, link.id).await,
            LocalHoldOp::Release => self.give_up(mesh, link.id, false).await,
            LocalHoldOp::Handover => self.give_up(mesh, link.id, true).await,
            LocalHoldOp::Holder => {
                let st = self.lock();
                let holder = self.hold(mesh).holder().map(|(worker, token)| {
                    let yours = worker == self.me()
                        && st.lessee == Some(link.id)
                        && st.lent == Some(token)
                        && !st.releasing;
                    LocalHolder {
                        worker,
                        token: token_to_wire(token),
                        yours,
                    }
                });
                Ok(LocalHoldAnswer::Holder(holder))
            }
            LocalHoldOp::Watch => {
                self.lock().watchers.push((link.clone(), id));
                Ok(LocalHoldAnswer::Done)
            }
            LocalHoldOp::Voters => match self.hold(mesh).voter_set() {
                Some(set) => Ok(LocalHoldAnswer::Voters {
                    instance: set.instance().as_bytes().to_vec(),
                    keys: set.keys().iter().map(|k| HoldKey(k.to_vec())).collect(),
                }),
                None => Err(Failure::new(
                    FailureKind::Unavailable,
                    "the worker does not know every voter's key yet",
                )),
            },
        }
    }

    /// Whether the client on `link` has the hold.
    fn answer(&self, mesh: &Arc<Mesh>, st: &LendState, link: u64) -> LocalHoldAnswer {
        let Some(lent) = st.lent.filter(|_| st.lessee == Some(link) && !st.releasing) else {
            return LocalHoldAnswer::NotHeld;
        };
        let hold = self.hold(mesh);
        let Some(certificate) = hold.certificate().filter(|c| c.token == lent) else {
            return LocalHoldAnswer::NotHeld;
        };
        LocalHoldAnswer::Held {
            token: token_to_wire(lent),
            certificate: certificate_to_wire(&certificate),
        }
    }

    /// Asks a majority of the voters whether the lessee's token still
    /// stands.
    async fn confirm(
        self: &Arc<Self>,
        mesh: &Arc<Mesh>,
        link: u64,
    ) -> Result<LocalHoldAnswer, Failure> {
        let lent = {
            let st = self.lock();
            if self.answer(mesh, &st, link) == LocalHoldAnswer::NotHeld {
                return Ok(LocalHoldAnswer::NotHeld);
            }
            st.lent
        };
        let confirmed = self.hold(mesh).confirm().await;
        let st = self.lock();
        match confirmed {
            Ok(token) if Some(token) == lent => Ok(self.answer(mesh, &st, link)),
            _ => Ok(LocalHoldAnswer::NotHeld),
        }
    }

    /// Whether the client on `link` may become the lessee now. It may if
    /// no client is, no release is under way, and no client waits before
    /// it.
    fn may_take_turn(st: &LendState, link: u64) -> bool {
        st.lessee.is_none() && !st.releasing && st.queue.front().is_none_or(|&f| f == link)
    }

    /// Whether the client on `link` gave up waiting; forgets it if so.
    fn take_cancel(st: &mut LendState, link: u64) -> bool {
        let before = st.cancelled.len();
        st.cancelled.retain(|&l| l != link);
        st.cancelled.len() != before
    }

    async fn acquire(
        self: &Arc<Self>,
        mesh: &Arc<Mesh>,
        link: &Arc<Link>,
        once: bool,
    ) -> Result<LocalHoldAnswer, Failure> {
        // Wait for this client's turn.
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut st = self.lock();
                if Self::take_cancel(&mut st, link.id) {
                    st.queue.retain(|&l| l != link.id);
                    drop(st);
                    self.changed.notify_waiters();
                    return Ok(LocalHoldAnswer::NotHeld);
                }
                // A lending of this client that is being released ends
                // first; then this client waits its turn like any other.
                if st.lessee == Some(link.id) && !st.releasing {
                    return match st.lent {
                        Some(_) => Ok(self.answer(mesh, &st, link.id)),
                        None => Err(Failure::new(
                            FailureKind::Invalid,
                            "this connection is already acquiring the hold",
                        )),
                    };
                }
                if Self::may_take_turn(&st, link.id) {
                    st.queue.retain(|&l| l != link.id);
                    st.lessee = Some(link.id);
                    break;
                }
                if once {
                    return Ok(LocalHoldAnswer::NotHeld);
                }
                if !st.queue.contains(&link.id) {
                    st.queue.push_back(link.id);
                }
            }
            tokio::select! {
                biased;
                () = changed => {}
                () = link.gone() => {
                    self.lock().queue.retain(|&l| l != link.id);
                    self.changed.notify_waiters();
                    return Err(Failure::new(FailureKind::Unavailable, "the client went away"));
                }
            }
        }

        let hold = self.hold(mesh);
        let attempt = async {
            if once {
                hold.try_acquire().await
            } else {
                hold.acquire().await
            }
        };
        let cancelled = async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if self.lock().cancelled.contains(&link.id) {
                    return;
                }
                changed.await;
            }
        };
        let result = tokio::select! {
            biased;
            r = attempt => r,
            () = link.gone() => Err(HoldError::Stopped),
            () = cancelled => Err(HoldError::NotHeld),
        };
        let mut st = self.lock();
        let gave_up = Self::take_cancel(&mut st, link.id);
        match result {
            Ok(token) if !link.is_closed() && !gave_up => {
                st.lent = Some(token);
                self.rt.set_lent(true);
                st.last = Some((link.id, token));
                let answer = self.answer(mesh, &st, link.id);
                if answer == LocalHoldAnswer::NotHeld {
                    // Lost already.
                    self.release(mesh, st);
                }
                Ok(answer)
            }
            other => {
                if link.is_closed() || gave_up || other.is_ok() {
                    // The client went away, or gave up: give up what this
                    // attempt may have won.
                    self.release(mesh, st);
                } else {
                    st.lessee = None;
                    drop(st);
                    self.changed.notify_waiters();
                }
                match other {
                    _ if gave_up => Ok(LocalHoldAnswer::NotHeld),
                    Ok(_) | Err(HoldError::Stopped) => Err(Failure::new(
                        FailureKind::Unavailable,
                        "the client or the worker went away",
                    )),
                    Err(HoldError::Refused(r)) => Ok(refused(r)),
                    Err(HoldError::NoMajority) => Err(Failure::new(
                        FailureKind::Unavailable,
                        "no majority of the voters answered the attempt",
                    )),
                    Err(e @ HoldError::FirstSets) => {
                        let sets = self.hold(mesh).first_sets().unwrap_or_default();
                        let what = crate::host::holds::first_sets_text(e, &sets);
                        Err(Failure::new(FailureKind::Unavailable, what))
                    }
                    Err(e @ HoldError::CatchingUp) => Err(Failure::new(
                        FailureKind::Unavailable,
                        format!("{e}: workers {:?}", mesh.state.catch_up_blocked(mesh)),
                    )),
                    Err(HoldError::NotHeld | HoldError::Ended(..)) => Ok(LocalHoldAnswer::NotHeld),
                    Err(e @ (HoldError::UnknownSuccessor | HoldError::Assigned)) => {
                        Err(Failure::new(FailureKind::Invalid, e.to_string()))
                    }
                }
            }
        }
    }

    /// The client stops acting and releases the hold, or hands it over to
    /// the worker the runtime library places next for it, or releases it
    /// if no other worker is known; a client still waiting gives up.
    async fn give_up(
        self: &Arc<Self>,
        mesh: &Arc<Mesh>,
        link: u64,
        handover: bool,
    ) -> Result<LocalHoldAnswer, Failure> {
        {
            let mut st = self.lock();
            let waiting =
                st.queue.contains(&link) || (st.lessee == Some(link) && st.lent.is_none());
            if waiting && !handover {
                st.cancelled.push(link);
                drop(st);
                self.changed.notify_waiters();
                return Ok(LocalHoldAnswer::Done);
            }
            if st.lessee != Some(link) || st.lent.is_none() || st.releasing {
                return Ok(LocalHoldAnswer::NotHeld);
            }
            st.releasing = true;
            st.lent = None;
            self.rt.set_lent(false);
        }
        // In a task of its own, as a release that `release` starts. The
        // release goes on if the client stops waiting for the answer, and
        // the lending ends however the task ends.
        let hold = self.hold(mesh);
        let ending = Released(self.clone());
        let (done, answer) = oneshot::channel();
        mesh.driver.spawn(async move {
            let result = match handover {
                true => match hold.handover_next().await {
                    Err(HoldError::UnknownSuccessor) => hold.release().await,
                    handed => handed,
                },
                false => hold.release().await,
            };
            drop(ending);
            let _ = done.send(result);
        });
        // The task ends without an answer only when the executor stops, and
        // then the release may not have begun.
        let Ok(result) = answer.await else {
            return Err(Failure::new(
                FailureKind::Unavailable,
                "the worker stopped, and the release may not have begun",
            ));
        };
        match result {
            Ok(()) => Ok(LocalHoldAnswer::Done),
            // Lost already; the client is no longer the holder.
            Err(HoldError::NotHeld) => Ok(LocalHoldAnswer::NotHeld),
            // It stopped acting either way, and the release goes on until
            // a majority took it.
            Err(_) if !handover => Ok(LocalHoldAnswer::Done),
            Err(e) => Err(Failure::new(FailureKind::Unavailable, e.to_string())),
        }
    }

    /// Ends the lending in a task: releases the hold, then frees the
    /// lessee's place. The caller gives the state's lock, which goes before
    /// the task starts: an executor that stops drops the task at once.
    fn release(self: &Arc<Self>, mesh: &Arc<Mesh>, mut st: std::sync::MutexGuard<'_, LendState>) {
        if st.releasing {
            return;
        }
        st.releasing = true;
        st.lent = None;
        self.rt.set_lent(false);
        drop(st);
        let hold = self.hold(mesh);
        let released = Released(self.clone());
        mesh.driver.spawn(async move {
            let _ = hold.release().await;
            drop(released);
        });
    }

    /// A release ended, or its task was dropped. The next client may take
    /// its turn.
    fn end(&self) {
        {
            let mut st = self.lock();
            st.releasing = false;
            st.lessee = None;
            st.lent = None;
            self.rt.set_lent(false);
        }
        self.changed.notify_waiters();
    }

    /// A client connection closed: it no longer waits or watches, and if
    /// it has the hold, the worker releases it at once.
    pub(crate) fn closed(self: &Arc<Self>, mesh: &Arc<Mesh>, link: u64) {
        let mut st = self.lock();
        st.queue.retain(|&l| l != link);
        st.cancelled.retain(|&l| l != link);
        st.watchers.retain(|(l, _)| l.id != link);
        // A lessee that is still acquiring cleans up after itself.
        if st.lessee == Some(link) && st.lent.is_some() {
            self.release(mesh, st);
        } else {
            drop(st);
        }
        self.changed.notify_waiters();
    }

    /// Checks the lessee after every round of the worker, and forwards the
    /// hold's events to the watchers, until the worker stops.
    pub(crate) async fn drive(self: Arc<Self>, mesh: Weak<Mesh>) {
        let mut events = self.rt.subscribe();
        loop {
            tokio::select! {
                biased;
                event = events.recv() => match event {
                    Ok(event) => self.forward(event),
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                () = self.rt.next_round() => {
                    let Some(m) = mesh.upgrade() else { break };
                    self.check(&m);
                }
            }
        }
    }

    /// Ends a lending whose hold the worker lost; releases a hold the
    /// worker holds for no client, such as one handed over to it while no
    /// client waits.
    fn check(self: &Arc<Self>, mesh: &Arc<Mesh>) {
        let st = self.lock();
        if st.releasing {
            return;
        }
        let held = self.hold(mesh).held();
        match (st.lessee, st.lent) {
            (Some(_), Some(lent)) => {
                if held != Some(lent) {
                    self.release(mesh, st);
                }
            }
            (None, _) if held.is_some() => {
                if st.queue.is_empty() {
                    self.release(mesh, st);
                } else {
                    drop(st);
                    self.changed.notify_waiters();
                }
            }
            _ => {}
        }
    }

    /// Tells the watchers what happened.
    fn forward(&self, event: HoldEvent) {
        let st = self.lock();
        for (link, id) in &st.watchers {
            let news = match event {
                HoldEvent::Held(t) if st.lessee == Some(link.id) => {
                    let Some(certificate) = self.rt.certificate().filter(|c| c.token == t) else {
                        continue;
                    };
                    LocalHoldNews::Held {
                        token: token_to_wire(t),
                        certificate: certificate_to_wire(&certificate),
                    }
                }
                HoldEvent::Held(t) => LocalHoldNews::Holder {
                    worker: self.me(),
                    token: token_to_wire(t),
                },
                HoldEvent::Lost(t, _) if st.last == Some((link.id, t)) => {
                    LocalHoldNews::Lost(token_to_wire(t))
                }
                HoldEvent::Lost(..)
                | HoldEvent::Confirmed(_)
                | HoldEvent::Unconfirmed(_)
                | HoldEvent::Evicted(_) => continue,
                HoldEvent::Holder(worker, t) => LocalHoldNews::Holder {
                    worker,
                    token: token_to_wire(t),
                },
            };
            let _ = link.post(&Frame::LocalHoldEvent(LocalHoldEvent {
                id: *id,
                name: self.rt.name().to_string(),
                event: news,
            }));
        }
    }
}

/// A release under way, until its task ends however it ends, also if it
/// is dropped before it runs, as by an executor that stops. Then the next
/// client may take its turn.
struct Released(Arc<Lending>);

impl Drop for Released {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// What a local client's `try` hears for the voters' refusal `r`. One that
/// names a worker ranked before this one, which wants the hold, is
/// "gives-way", which names no worker.
fn refused(r: Refusal) -> LocalHoldAnswer {
    match r {
        Refusal::Named { .. } => LocalHoldAnswer::GivesWay,
        r => LocalHoldAnswer::Refused(refusal_to_wire(r)),
    }
}

#[cfg(test)]
mod tests;
