//! Where workers run and how well: the node each worker announces, its
//! health, the `members` request that lists both, and the count of calls
//! a worker is running, which draining waits on.

#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

use std::collections::BTreeMap;
use std::sync::Arc;

use noxerve_datatype::Value;
use noxerve_placement::WorkerId;
use tokio::sync::watch;

use crate::mesh::Mesh;
use crate::wire;
use crate::worker::{Detail, Health, PeerInfo};

impl Health {
    /// The value of the `health` metadata entry, absent for `Serving`.
    pub(crate) fn meta(self) -> Option<String> {
        match self {
            Health::Serving => None,
            Health::Degraded => Some("degraded".into()),
            Health::Draining => Some("draining".into()),
        }
    }

    /// Reads a `health` metadata entry. An entry this worker does not know
    /// counts as `Degraded`: the worker says something is wrong.
    pub(crate) fn of_meta(value: Option<&str>) -> Health {
        match value {
            None | Some("serving") => Health::Serving,
            Some("draining") => Health::Draining,
            Some(_) => Health::Degraded,
        }
    }
}

impl PeerInfo {
    /// What a member's address and metadata say about it.
    pub(crate) fn from_meta(
        worker: WorkerId,
        addr: &str,
        meta: &BTreeMap<String, String>,
    ) -> PeerInfo {
        let mut addrs = vec![addr.to_string()];
        if let Some(more) = meta.get(wire::META_ADDRS) {
            addrs.extend(more.split(' ').filter(|a| !a.is_empty()).map(String::from));
        }
        let detail = meta
            .iter()
            .filter_map(|(k, v)| {
                k.strip_prefix(wire::META_DETAIL)
                    .map(|k| (k.to_string(), v.clone()))
            })
            .collect();
        PeerInfo {
            worker,
            addrs,
            detail,
            node: meta.get(wire::META_NODE).cloned(),
            health: Health::of_meta(meta.get(wire::META_HEALTH).map(String::as_str)),
        }
    }

    fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("worker".into(), Value::Int(self.worker as i64));
        m.insert(
            "addrs".into(),
            Value::List(self.addrs.iter().cloned().map(Value::Text).collect()),
        );
        m.insert(
            "node".into(),
            self.node.clone().map_or(Value::Null, Value::Text),
        );
        m.insert(
            "health".into(),
            Value::Text(self.health.meta().unwrap_or_else(|| "serving".into())),
        );
        m.insert(
            "detail".into(),
            Value::Map(
                self.detail
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::Text(v.clone())))
                    .collect(),
            ),
        );
        Value::Map(m)
    }

    fn of_value(value: Value) -> Result<PeerInfo, String> {
        let Value::Map(mut m) = value else {
            return Err(format!("not a member: {value:?}"));
        };
        let text = |v: Value| match v {
            Value::Text(t) => Ok(t),
            other => Err(format!("not text: {other:?}")),
        };
        let worker = match m.remove("worker") {
            Some(Value::Int(w)) if w >= 0 => w as WorkerId,
            other => return Err(format!("not a worker id: {other:?}")),
        };
        let addrs = match m.remove("addrs") {
            Some(Value::List(a)) => a.into_iter().map(text).collect::<Result<_, _>>()?,
            other => return Err(format!("not a list of addresses: {other:?}")),
        };
        let node = match m.remove("node") {
            None | Some(Value::Null) => None,
            Some(v) => Some(text(v)?),
        };
        let health = match m.remove("health") {
            None => Health::Serving,
            Some(v) => Health::of_meta(Some(&text(v)?)),
        };
        let detail: Detail = match m.remove("detail") {
            None => Detail::new(),
            Some(Value::Map(d)) => d
                .into_iter()
                .map(|(k, v)| Ok((k, text(v)?)))
                .collect::<Result<_, String>>()?,
            Some(other) => return Err(format!("not a detail: {other:?}")),
        };
        Ok(PeerInfo {
            worker,
            addrs,
            detail,
            node,
            health,
        })
    }
}

/// The answer to a `members` request: every member of the view, in the
/// view's order, as the group knows it.
pub(crate) fn members(mesh: &Mesh) -> Value {
    Value::List(
        mesh.view()
            .members()
            .iter()
            .filter_map(|&id| info(mesh, id))
            .map(|p| p.to_value())
            .collect(),
    )
}

/// What the group knows about worker `id`; for this worker, what it
/// announces.
pub(crate) fn info(mesh: &Mesh, id: WorkerId) -> Option<PeerInfo> {
    if id != mesh.me() {
        return mesh.peer_info(id);
    }
    let addrs = mesh.addrs();
    Some(PeerInfo::from_meta(id, addrs.first()?, &mesh.meta()))
}

/// Reads the answer to a `members` request.
pub(crate) fn members_of(value: Value) -> Result<Vec<PeerInfo>, String> {
    match value {
        Value::List(items) => items.into_iter().map(PeerInfo::of_value).collect(),
        other => Err(format!("not a list: {other:?}")),
    }
}

/// Puts serving workers first, then degraded ones, then draining ones,
/// keeping placement's order within each: new keyed work goes to a
/// draining worker only when no other is left.
pub(crate) fn by_health(mesh: &Mesh, ranked: Vec<WorkerId>) -> Vec<WorkerId> {
    let mut ranked: Vec<(Health, WorkerId)> = ranked
        .into_iter()
        .map(|id| (info(mesh, id).map_or(Health::Serving, |p| p.health), id))
        .collect();
    ranked.sort_by_key(|&(health, _)| health);
    ranked.into_iter().map(|(_, id)| id).collect()
}

/// Keeps, among `members` and `local` (this worker, if it may run the
/// call), only the healthiest: the serving ones if any, else the degraded
/// ones, else the draining ones.
pub(crate) fn healthiest(
    mesh: &Mesh,
    members: Vec<WorkerId>,
    local: Option<WorkerId>,
) -> (Vec<WorkerId>, Option<WorkerId>) {
    let health = |id| info(mesh, id).map_or(Health::Serving, |p| p.health);
    let members: Vec<(Health, WorkerId)> = members.into_iter().map(|w| (health(w), w)).collect();
    let local = local.map(|w| (health(w), w));
    let Some(best) = members.iter().chain(&local).map(|&(h, _)| h).min() else {
        return (Vec::new(), None);
    };
    (
        members
            .into_iter()
            .filter(|&(h, _)| h == best)
            .map(|(_, w)| w)
            .collect(),
        local.filter(|&(h, _)| h == best).map(|(_, w)| w),
    )
}

/// Counts the calls and invocations a worker is running.
#[derive(Debug)]
pub(crate) struct InFlight(Arc<watch::Sender<usize>>);

impl Default for InFlight {
    fn default() -> Self {
        InFlight(Arc::new(watch::channel(0).0))
    }
}

/// One running call; dropping it ends it.
pub(crate) struct Running(Arc<watch::Sender<usize>>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

impl InFlight {
    /// Counts a call until the returned guard drops.
    pub(crate) fn enter(&self) -> Running {
        self.0.send_modify(|n| *n += 1);
        Running(self.0.clone())
    }

    /// Waits until no call runs, and returns 0; or, at `deadline`,
    /// returns how many still run.
    pub(crate) async fn idle(
        &self,
        driver: &std::sync::Arc<crate::driver::Driver>,
        deadline: crate::driver::Deadline,
    ) -> usize {
        let mut rx = self.0.subscribe();
        match driver.within(deadline, rx.wait_for(|&n| n == 0)).await {
            Ok(_) => 0,
            Err(_) => *self.0.borrow(),
        }
    }
}
