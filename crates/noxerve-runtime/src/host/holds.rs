//! The platform's `hold` import and `holds` export: a worker's holds, as a
//! component sees them.
//!
//! A `token` handle is a granted epoch with the certificate of its grant;
//! only a grant makes one. A `holding` handle names a declared hold. The
//! runtime library tells a component through its `holds` export when it
//! holds an assigned hold and when it lost it: one task per assigned hold
//! forwards the hold's events to the worker, which runs them one at a
//! time, between calls.

use std::sync::Arc;

use tokio::sync::{broadcast, mpsc};
use wasmtime::component::Resource;

use super::bindings::noxerve::platform::hold;
use super::{HostError, WitError, WorkerState};
use crate::driver::Driver;
use crate::hold::{Assign, Certificate, Hold, HoldError, HoldEvent, HoldRt, Token};
use crate::mesh::Mesh;
use crate::replication::hold::Refusal;
use noxerve_placement::WorkerId;

/// The platform interface a component exports for its assigned holds.
pub(super) const HOLDS_EXPORT: &str = "noxerve:platform/holds@0.1.0";

/// A `token` handle: a granted epoch and its certificate.
#[derive(Clone, Debug)]
pub struct TokenRef {
    stamp: Token,
    certificate: Certificate,
}

/// A `holding` handle: a declared hold of this worker.
#[derive(Debug)]
pub struct HoldingRef {
    name: String,
}

/// What a forwarder tells the worker about an assigned hold.
pub(crate) enum HoldNews {
    /// The worker holds `name` under the token.
    Held(String, TokenRef),
    /// The worker lost `name` under the token.
    Lost(String, TokenRef),
}

impl WorkerState {
    fn hold(&self, name: &str) -> Option<Hold> {
        let rt = self.mesh.holds.get(name)?;
        Some(Hold::new(self.mesh.clone(), rt.clone()))
    }

    fn holding(&self, h: &Resource<HoldingRef>) -> wasmtime::Result<Hold> {
        let name = &self.table.get(h)?.name;
        self.hold(name)
            .ok_or_else(|| wasmtime::Error::msg(format!("the hold {name} is gone")))
    }

    fn give_token(&mut self, token: TokenRef) -> wasmtime::Result<Resource<TokenRef>> {
        Ok(self.table.push(token)?)
    }
}

/// The token `stamp` with its certificate, if it is the token the worker
/// holds now.
fn tokened(hold: &Hold, stamp: Token) -> Option<TokenRef> {
    let certificate = hold.certificate().filter(|c| c.token == stamp)?;
    Some(TokenRef { stamp, certificate })
}

/// What a program is told of `e`, [`HoldError::FirstSets`], with the
/// dead first set and the other one named, empty if none.
pub(crate) fn first_sets_text(e: HoldError, sets: &(Vec<WorkerId>, Vec<WorkerId>)) -> String {
    let other = match sets.1.is_empty() {
        true => "none other named".to_string(),
        false => format!("{:?}", sets.1),
    };
    format!("{e}: first set {:?}, other {other}", sets.0)
}

/// What a program is told of `e`, which `hold` gave.
fn error(e: HoldError, hold: Option<&Hold>) -> WitError {
    match e {
        HoldError::Refused(_) => WitError::Unavailable(e.to_string()),
        HoldError::NoMajority => WitError::Unavailable(e.to_string()),
        HoldError::FirstSets => {
            let sets = hold.and_then(Hold::first_sets).unwrap_or_default();
            WitError::Unavailable(first_sets_text(e, &sets))
        }
        HoldError::CatchingUp => {
            let waits = hold.map(Hold::waits_for).unwrap_or_default();
            WitError::Unavailable(format!("{e}: workers {waits:?}"))
        }
        HoldError::Stopped => WitError::Unavailable(e.to_string()),
        HoldError::NotHeld | HoldError::Ended(..) | HoldError::Assigned => {
            WitError::Denied(e.to_string())
        }
        HoldError::UnknownSuccessor => WitError::NotFound(e.to_string()),
    }
}

fn stamp(t: Token) -> hold::Stamp {
    hold::Stamp {
        epoch: t.epoch,
        sequence: t.sequence,
    }
}

/// The token of an attempt: a granted token comes with its certificate; a
/// worker that lost the hold again before it was read did not get it.
fn granted(hold: &Hold, r: Result<Token, HoldError>) -> Result<TokenRef, HoldError> {
    let t = r?;
    tokened(hold, t).ok_or(HoldError::NotHeld)
}

impl hold::Host for WorkerState {}

impl hold::HostToken for WorkerState {
    async fn stamp(&mut self, t: Resource<TokenRef>) -> wasmtime::Result<hold::Stamp> {
        Ok(stamp(self.table.get(&t)?.stamp))
    }

    async fn holder(&mut self, t: Resource<TokenRef>) -> wasmtime::Result<WorkerId> {
        Ok(self.table.get(&t)?.certificate.holder.worker)
    }

    async fn certificate(&mut self, t: Resource<TokenRef>) -> wasmtime::Result<Vec<u8>> {
        let c = &self.table.get(&t)?.certificate;
        Ok(crate::hold::certificate_to_cbor(c))
    }

    async fn drop(&mut self, t: Resource<TokenRef>) -> wasmtime::Result<()> {
        self.table.delete(t)?;
        Ok(())
    }
}

impl hold::HostHolding for WorkerState {
    async fn open(
        &mut self,
        name: String,
        key: Option<Vec<u8>>,
    ) -> wasmtime::Result<Result<Resource<HoldingRef>, WitError>> {
        if self.hold(&name).is_none() {
            return Ok(Err(WitError::NotFound(format!(
                "no hold {name} is declared in [holds]"
            ))));
        }
        if key.is_some() {
            return Ok(Err(WitError::Invalid(format!(
                "the hold {name} is not declared per key"
            ))));
        }
        Ok(Ok(self.table.push(HoldingRef { name })?))
    }

    async fn acquire(
        &mut self,
        h: Resource<HoldingRef>,
    ) -> wasmtime::Result<Result<Resource<TokenRef>, WitError>> {
        let hold = self.holding(&h)?;
        let r = hold.acquire().await;
        match granted(&hold, r) {
            Ok(t) => Ok(Ok(self.give_token(t)?)),
            Err(e) => Ok(Err(error(e, Some(&hold)))),
        }
    }

    async fn try_acquire(
        &mut self,
        h: Resource<HoldingRef>,
    ) -> wasmtime::Result<Result<Resource<TokenRef>, hold::Refusal>> {
        let hold = self.holding(&h)?;
        let r = hold.try_acquire().await;
        match granted(&hold, r) {
            Ok(t) => Ok(Ok(self.give_token(t)?)),
            Err(HoldError::Refused(r)) => Ok(Err(wit_refusal(r))),
            // It had the hold, and a newer epoch may have come since.
            Err(HoldError::Ended(..)) => Ok(Err(hold::Refusal::Superseded)),
            // Too few answered, or the worker is stopping: nobody granted
            // it this time.
            Err(_) => Ok(Err(hold::Refusal::NoMajority)),
        }
    }

    async fn held(
        &mut self,
        h: Resource<HoldingRef>,
    ) -> wasmtime::Result<Option<Resource<TokenRef>>> {
        let hold = self.holding(&h)?;
        match hold.held().and_then(|t| tokened(&hold, t)) {
            Some(t) => Ok(Some(self.give_token(t)?)),
            None => Ok(None),
        }
    }

    async fn confirm(
        &mut self,
        h: Resource<HoldingRef>,
    ) -> wasmtime::Result<Result<Resource<TokenRef>, WitError>> {
        let hold = self.holding(&h)?;
        let r = hold.confirm().await;
        match granted(&hold, r) {
            Ok(t) => Ok(Ok(self.give_token(t)?)),
            Err(e) => Ok(Err(error(e, Some(&hold)))),
        }
    }

    async fn release(
        &mut self,
        h: Resource<HoldingRef>,
        token: Resource<TokenRef>,
    ) -> wasmtime::Result<Result<(), WitError>> {
        let hold = self.holding(&h)?;
        let stamp = self.table.get(&token)?.stamp;
        if hold.held() != Some(stamp) {
            return Ok(Err(error(HoldError::NotHeld, None)));
        }
        Ok(hold.release().await.map_err(|e| error(e, None)))
    }

    async fn handover(
        &mut self,
        h: Resource<HoldingRef>,
        token: Resource<TokenRef>,
    ) -> wasmtime::Result<Result<(), WitError>> {
        let hold = self.holding(&h)?;
        let stamp = self.table.get(&token)?.stamp;
        if hold.held() != Some(stamp) {
            return Ok(Err(error(HoldError::NotHeld, None)));
        }
        Ok(hold.handover_next().await.map_err(|e| error(e, None)))
    }

    async fn voters(
        &mut self,
        h: Resource<HoldingRef>,
    ) -> wasmtime::Result<Option<hold::VoterSet>> {
        let hold = self.holding(&h)?;
        Ok(hold.voter_set().map(|v| hold::VoterSet {
            instance: v.instance().as_bytes().to_vec(),
            keys: v.keys().iter().map(|k| k.to_vec()).collect(),
        }))
    }

    async fn drop(&mut self, h: Resource<HoldingRef>) -> wasmtime::Result<()> {
        self.table.delete(h)?;
        Ok(())
    }
}

/// The holds of `mesh` that the runtime library assigns, by name.
pub(super) fn assigned(mesh: &Mesh) -> Vec<(String, Arc<HoldRt>)> {
    mesh.holds
        .iter()
        .filter(|(_, rt)| rt.options().assign_of() == Assign::Runtime)
        .map(|(name, rt)| (name.clone(), rt.clone()))
        .collect()
}

/// Forwards the events of the assigned hold `rt` to the worker, until the
/// worker stops listening.
pub(super) fn forward(
    driver: &Driver,
    name: String,
    rt: Arc<HoldRt>,
    tx: mpsc::UnboundedSender<HoldNews>,
) {
    let mut events = rt.subscribe();
    driver.spawn(async move {
        let mut last: Option<TokenRef> = None;
        loop {
            let event = tokio::select! {
                biased;
                _ = tx.closed() => return,
                e = events.recv() => e,
            };
            let news = match event {
                Ok(HoldEvent::Held(t)) => {
                    let Some(certificate) = rt.certificate().filter(|c| c.token == t) else {
                        // Lost again before it was read: the `Lost` event
                        // follows, and the worker never heard it held.
                        continue;
                    };
                    let token = TokenRef {
                        stamp: t,
                        certificate,
                    };
                    last = Some(token.clone());
                    HoldNews::Held(name.clone(), token)
                }
                Ok(HoldEvent::Lost(t, _)) => match last.take() {
                    Some(token) if token.stamp == t => HoldNews::Lost(name.clone(), token),
                    other => {
                        last = other;
                        continue;
                    }
                },
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            };
            if tx.send(news).is_err() {
                return;
            }
        }
    });
}

impl super::Hosted {
    /// Tells the component, through its `holds` export, that it holds or
    /// lost an assigned hold.
    pub(super) async fn tell(&mut self, news: HoldNews) -> Result<(), HostError> {
        let (function, name, token) = match news {
            HoldNews::Held(name, token) => ("held", name, token),
            HoldNews::Lost(name, token) => ("lost", name, token),
        };
        let missing = || HostError::NoSuchFunction(format!("{HOLDS_EXPORT}#{function}"));
        let iface = self
            .instance
            .get_export_index(&mut self.store, None, HOLDS_EXPORT)
            .ok_or_else(missing)?;
        let index = self
            .instance
            .get_export_index(&mut self.store, Some(&iface), function)
            .ok_or_else(missing)?;
        let func = self
            .instance
            .get_typed_func::<(String, Option<Vec<u8>>, Resource<TokenRef>), ()>(
                &mut self.store,
                index,
            )?;
        let token = self.store.data_mut().give_token(token)?;
        func.call_async(&mut self.store, (name, None, token))
            .await?;
        Ok(())
    }
}

/// The refusal a component's `try-acquire` hears for the voters' `r`.
fn wit_refusal(r: Refusal) -> hold::Refusal {
    match r {
        Refusal::Held { holder } => hold::Refusal::Held(holder),
        Refusal::Behind { version } => hold::Refusal::Behind(version),
        Refusal::Recovering => hold::Refusal::Recovering,
        Refusal::Stale => hold::Refusal::Stale,
        Refusal::Superseded => hold::Refusal::Superseded,
        // Only a handover is refused so, never an attempt.
        Refusal::NoPath => hold::Refusal::NoMajority,
        // The voter set is moving: nobody granted it this time. No attempt
        // is refused for a certificate.
        Refusal::Moving | Refusal::Unproven => hold::Refusal::NoMajority,
        // The voters name a worker ranked before this one, which wants the
        // hold: this one gives way. The worker named stays unnamed, as a
        // service chooses no worker.
        Refusal::Named { .. } => hold::Refusal::GivesWay,
        // A voter that takes this lifetime for over by a verdict that may
        // be wrong: no majority granted it this time, and it asks again at
        // the heartbeat.
        Refusal::Dead => hold::Refusal::NoMajority,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A try that the voters refuse for a better-ranked worker they name
    /// hears that it gives way, not that no majority answered.
    #[test]
    fn a_try_refused_for_a_worker_named_gives_way() {
        let r = wit_refusal(Refusal::Named { holder: 7 });
        assert!(matches!(r, hold::Refusal::GivesWay), "{r:?}");
        let r = wit_refusal(Refusal::Held { holder: 7 });
        assert!(matches!(r, hold::Refusal::Held(7)), "{r:?}");
    }
}
