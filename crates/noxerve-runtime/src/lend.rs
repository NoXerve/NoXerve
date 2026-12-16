//! Lending a declared lease to the clients on the worker's node.
//!
//! A program lets local clients hold a lease through its worker with
//! [`WorkerBuilder::lend`](crate::WorkerBuilder::lend). The worker is the
//! lease's candidate; it holds the lease for one client at a time, the
//! **lessee**, and other clients that ask wait in turn. A client is local
//! when its link is a Unix socket, so that the kernel names its process
//! ([`noxerve_net::LocalPeer`]); clients on other links are refused.
//!
//! The lending is tied to the client:
//!
//! - its connection closes, or its process dies: the worker releases the
//!   lease at once;
//! - it stops asking whether it holds the lease: the worker releases the
//!   lease once [`LeaseOptions::stop_after`](crate::LeaseOptions::stop_after)
//!   of its own rounds have passed without a question;
//! - the worker loses the lease: the lending ends, and the client learns
//!   it on its next question.
//!
//! Each lending is a grant of its own: a client never gets the token of the
//! client before it. The rules and frames are in protocol.md, section 9.5.1.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};

use noxerve_placement::WorkerId;
use tokio::sync::{Notify, broadcast};

use crate::lease::{Lease, LeaseError, LeaseEvent, LeaseRt, Token, refusal_to_wire, token_to_wire};
use crate::mesh::{Link, Mesh};
use crate::wire::{
    Failure, FailureKind, Frame, LocalLeaseAnswer, LocalLeaseEvent, LocalLeaseHolder,
    LocalLeaseNews, LocalLeaseOp,
};

/// One lease that a worker lends to local clients.
pub(crate) struct Lending {
    rt: Arc<LeaseRt>,
    state: Mutex<LendState>,
    changed: Notify,
}

#[derive(Default)]
struct LendState {
    /// The client connection the lease is lent to, or acquired for.
    lessee: Option<u64>,
    /// Client connections waiting for their turn, in order.
    queue: VecDeque<u64>,
    /// Client connections that gave up waiting.
    cancelled: Vec<u64>,
    /// The token lent to the lessee, once the worker holds the lease for
    /// it.
    lent: Option<Token>,
    /// The last connection and token lent, so that its watchers learn
    /// when that token is lost.
    last: Option<(u64, Token)>,
    /// The worker's round in which the lessee last asked.
    asked: u64,
    /// A release is under way; no one becomes the lessee until it ends.
    releasing: bool,
    /// Clients that watch the lease: their connection and the id of their
    /// `watch` request.
    watchers: Vec<(Arc<Link>, u64)>,
}

impl Lending {
    pub(crate) fn new(rt: Arc<LeaseRt>) -> Self {
        Lending {
            rt,
            state: Mutex::new(LendState::default()),
            changed: Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LendState> {
        self.state.lock().expect("lending lock")
    }

    fn lease(&self, mesh: &Arc<Mesh>) -> Lease {
        Lease::new(mesh.clone(), self.rt.clone())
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
        op: LocalLeaseOp,
    ) -> Result<LocalLeaseAnswer, Failure> {
        match op {
            LocalLeaseOp::Acquire => self.acquire(mesh, link, false).await,
            LocalLeaseOp::Try => self.acquire(mesh, link, true).await,
            LocalLeaseOp::Held => {
                let mut st = self.lock();
                Ok(self.answer(mesh, &mut st, link.id))
            }
            LocalLeaseOp::Confirm => self.confirm(mesh, link.id).await,
            LocalLeaseOp::Release => self.give_up(mesh, link.id, None).await,
            LocalLeaseOp::Handover { to } => self.give_up(mesh, link.id, Some(to)).await,
            LocalLeaseOp::Holder => {
                let st = self.lock();
                let holder = self.lease(mesh).holder().map(|(worker, token)| {
                    let yours = worker == self.me()
                        && st.lessee == Some(link.id)
                        && st.lent == Some(token)
                        && !st.releasing;
                    LocalLeaseHolder {
                        worker,
                        token: token_to_wire(token),
                        yours,
                    }
                });
                Ok(LocalLeaseAnswer::Holder(holder))
            }
            LocalLeaseOp::Watch => {
                self.lock().watchers.push((link.clone(), id));
                Ok(LocalLeaseAnswer::Done)
            }
        }
    }

    /// Whether the client on `link` holds the lease; a question from the
    /// lessee counts as a sign of life.
    fn answer(&self, mesh: &Arc<Mesh>, st: &mut LendState, link: u64) -> LocalLeaseAnswer {
        let Some(lent) = st.lent.filter(|_| st.lessee == Some(link) && !st.releasing) else {
            return LocalLeaseAnswer::NotHeld;
        };
        if self.lease(mesh).held() != Some(lent) {
            return LocalLeaseAnswer::NotHeld;
        }
        st.asked = self.rt.rounds();
        LocalLeaseAnswer::Held {
            token: token_to_wire(lent),
        }
    }

    /// Asks a majority of the voters whether the lessee's token still
    /// stands.
    async fn confirm(
        self: &Arc<Self>,
        mesh: &Arc<Mesh>,
        link: u64,
    ) -> Result<LocalLeaseAnswer, Failure> {
        let lent = {
            let mut st = self.lock();
            if self.answer(mesh, &mut st, link) == LocalLeaseAnswer::NotHeld {
                return Ok(LocalLeaseAnswer::NotHeld);
            }
            st.lent
        };
        let confirmed = self.lease(mesh).confirm().await;
        let mut st = self.lock();
        match confirmed {
            Ok(token) if Some(token) == lent => Ok(self.answer(mesh, &mut st, link)),
            _ => Ok(LocalLeaseAnswer::NotHeld),
        }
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
    ) -> Result<LocalLeaseAnswer, Failure> {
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
                    return Ok(LocalLeaseAnswer::NotHeld);
                }
                // A lending of this client that is being released ends
                // first; then this client waits its turn like any other.
                if st.lessee == Some(link.id) && !st.releasing {
                    return match st.lent {
                        Some(_) => Ok(self.answer(mesh, &mut st, link.id)),
                        None => Err(Failure::new(
                            FailureKind::Invalid,
                            "this connection is already acquiring the lease",
                        )),
                    };
                }
                let turn = st.queue.front().is_none_or(|&f| f == link.id);
                if st.lessee.is_none() && !st.releasing && turn {
                    st.queue.retain(|&l| l != link.id);
                    st.lessee = Some(link.id);
                    break;
                }
                if once {
                    return Ok(LocalLeaseAnswer::NotHeld);
                }
                if !st.queue.contains(&link.id) {
                    st.queue.push_back(link.id);
                }
            }
            tokio::select! {
                () = changed => {}
                () = link.gone() => {
                    self.lock().queue.retain(|&l| l != link.id);
                    self.changed.notify_waiters();
                    return Err(Failure::new(FailureKind::Unavailable, "the client went away"));
                }
            }
        }

        let lease = self.lease(mesh);
        let attempt = async {
            if once {
                lease.try_acquire().await
            } else {
                lease.acquire().await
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
            r = attempt => r,
            () = link.gone() => Err(LeaseError::Stopped),
            () = cancelled => Err(LeaseError::NotHeld),
        };
        let mut st = self.lock();
        let gave_up = Self::take_cancel(&mut st, link.id);
        match result {
            Ok(token) if !link.is_closed() && !gave_up => {
                st.lent = Some(token);
                st.last = Some((link.id, token));
                let answer = self.answer(mesh, &mut st, link.id);
                if answer == LocalLeaseAnswer::NotHeld {
                    // Lost already.
                    self.release(mesh, &mut st);
                }
                Ok(answer)
            }
            other => {
                if link.is_closed() || gave_up || other.is_ok() {
                    // The client went away, or gave up: give up what this
                    // attempt may have won.
                    self.release(mesh, &mut st);
                } else {
                    st.lessee = None;
                    drop(st);
                    self.changed.notify_waiters();
                }
                match other {
                    _ if gave_up => Ok(LocalLeaseAnswer::NotHeld),
                    Ok(_) | Err(LeaseError::Stopped) => Err(Failure::new(
                        FailureKind::Unavailable,
                        "the client or the worker went away",
                    )),
                    Err(LeaseError::Refused(r)) => {
                        Ok(LocalLeaseAnswer::Refused(refusal_to_wire(r)))
                    }
                    Err(LeaseError::NoMajority) => Err(Failure::new(
                        FailureKind::Unavailable,
                        "no majority of the voters answered the attempt",
                    )),
                    Err(LeaseError::NotHeld) => Ok(LocalLeaseAnswer::NotHeld),
                }
            }
        }
    }

    /// The client stops acting and releases the lease, or hands it over to
    /// worker `to`; a client still waiting gives up.
    async fn give_up(
        self: &Arc<Self>,
        mesh: &Arc<Mesh>,
        link: u64,
        to: Option<WorkerId>,
    ) -> Result<LocalLeaseAnswer, Failure> {
        {
            let mut st = self.lock();
            let waiting =
                st.queue.contains(&link) || (st.lessee == Some(link) && st.lent.is_none());
            if waiting && to.is_none() {
                st.cancelled.push(link);
                drop(st);
                self.changed.notify_waiters();
                return Ok(LocalLeaseAnswer::Done);
            }
            if st.lessee != Some(link) || st.lent.is_none() || st.releasing {
                return Ok(LocalLeaseAnswer::NotHeld);
            }
            st.releasing = true;
            st.lent = None;
        }
        let lease = self.lease(mesh);
        let result = match to {
            Some(to) => lease.handover(to).await,
            None => lease.release().await,
        };
        self.end();
        match result {
            Ok(()) => Ok(LocalLeaseAnswer::Done),
            // Lost already; the client is no longer the holder.
            Err(LeaseError::NotHeld) => Ok(LocalLeaseAnswer::NotHeld),
            // It stopped acting either way; a release that no majority
            // took is repeated whenever a contender reports a voter that
            // still names this worker.
            Err(_) if to.is_none() => Ok(LocalLeaseAnswer::Done),
            Err(e) => Err(Failure::new(FailureKind::Unavailable, e.to_string())),
        }
    }

    /// Ends the lending in a task: releases the lease, then frees the
    /// lessee's place. The caller holds the state's lock.
    fn release(self: &Arc<Self>, mesh: &Arc<Mesh>, st: &mut LendState) {
        if st.releasing {
            return;
        }
        st.releasing = true;
        st.lent = None;
        let lease = self.lease(mesh);
        let this = self.clone();
        tokio::spawn(async move {
            let _ = lease.release().await;
            this.end();
        });
    }

    /// A release ended: the next client may take its turn.
    fn end(&self) {
        {
            let mut st = self.lock();
            st.releasing = false;
            st.lessee = None;
            st.lent = None;
        }
        self.changed.notify_waiters();
    }

    /// A client connection closed: it no longer waits or watches, and if
    /// it holds the lease, the worker releases it at once.
    pub(crate) fn closed(self: &Arc<Self>, mesh: &Arc<Mesh>, link: u64) {
        let mut st = self.lock();
        st.queue.retain(|&l| l != link);
        st.cancelled.retain(|&l| l != link);
        st.watchers.retain(|(l, _)| l.id != link);
        // A lessee that is still acquiring cleans up after itself.
        if st.lessee == Some(link) && st.lent.is_some() {
            self.release(mesh, &mut st);
        }
        drop(st);
        self.changed.notify_waiters();
    }

    /// Checks the lessee after every round of the worker, and forwards the
    /// lease's events to the watchers, until the worker stops.
    pub(crate) async fn drive(self: Arc<Self>, mesh: Weak<Mesh>) {
        let mut events = self.rt.subscribe();
        loop {
            tokio::select! {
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

    /// Ends a lending whose client stopped asking for the worker's
    /// `stop_after` rounds, or whose lease the worker lost; releases a
    /// lease the worker holds for no client, such as one handed over to it
    /// while no client waits.
    fn check(self: &Arc<Self>, mesh: &Arc<Mesh>) {
        let mut st = self.lock();
        if st.releasing {
            return;
        }
        let held = self.lease(mesh).held();
        match (st.lessee, st.lent) {
            (Some(_), Some(lent)) => {
                let limit = self.rt.options().stop_rounds();
                let silent = limit > 0 && self.rt.rounds().saturating_sub(st.asked) > limit;
                if silent || held != Some(lent) {
                    self.release(mesh, &mut st);
                }
            }
            (None, _) if held.is_some() => {
                if st.queue.is_empty() {
                    self.release(mesh, &mut st);
                } else {
                    drop(st);
                    self.changed.notify_waiters();
                }
            }
            _ => {}
        }
    }

    /// Tells the watchers what happened.
    fn forward(&self, event: LeaseEvent) {
        let st = self.lock();
        for (link, id) in &st.watchers {
            let news = match event {
                LeaseEvent::Held(t) if st.lessee == Some(link.id) => {
                    LocalLeaseNews::Held(token_to_wire(t))
                }
                LeaseEvent::Held(t) => LocalLeaseNews::Holder {
                    worker: self.me(),
                    token: token_to_wire(t),
                },
                LeaseEvent::Lost(t, _) if st.last == Some((link.id, t)) => {
                    LocalLeaseNews::Lost(token_to_wire(t))
                }
                LeaseEvent::Lost(..) | LeaseEvent::Confirmed(_) => continue,
                LeaseEvent::Holder(worker, t) => LocalLeaseNews::Holder {
                    worker,
                    token: token_to_wire(t),
                },
            };
            let _ = link.post(&Frame::LocalLeaseEvent(LocalLeaseEvent {
                id: *id,
                name: self.rt.name().to_string(),
                event: news,
            }));
        }
    }
}
