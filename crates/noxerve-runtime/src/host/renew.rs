//! A worker's instance made again in place. An instance that ends, as one
//! whose task runs on past its call's deadline does ([`tasks::TICKS_TO_END`]),
//! leaves the worker in its group with its holds: rule S1 says that an
//! instance keeps nothing that the group needs, so a new one serves in its
//! place. The calls queued meanwhile wait for it. Only a worker whose
//! instance ends [`FAULTS_TO_LEAVE`] times within [`FAULT_WINDOW`] calls
//! leaves its group.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use noxerve_pkg::Manifest;
use noxerve_version::ApiLevel;
use wasmtime::component::{Component, Instance, ResourceTable};
use wasmtime::{Store, StoreLimitsBuilder};

use super::{Host, HostError, Hosted, WorkerState, holds, kernel, sandbox, tasks};
use crate::mesh::Mesh;

/// How many times a worker's instance may end within [`FAULT_WINDOW`]
/// calls before the worker leaves its group: then it is no longer one
/// stuck call that ends it, and the program that runs it should know.
pub(crate) const FAULTS_TO_LEAVE: usize = 3;

/// The calls, counted as the worker takes them to serve, within which
/// [`FAULTS_TO_LEAVE`] ends of its instance make it leave.
pub(crate) const FAULT_WINDOW: u64 = 100;

/// Where a worker's instance runs: its directory, its assets and its grant
/// of kernel mode.
pub(super) struct Place {
    pub(super) root: PathBuf,
    pub(super) assets: Option<PathBuf>,
    pub(super) kernel: Option<crate::kernel::Kernel>,
}

/// A store and an instance of `component` for the worker of `mesh`, with
/// only what `manifest` grants. A new instance in place of one that ended
/// shares its flag `stopping`, which the worker sets when it stops.
pub(super) async fn instantiate(
    host: &Host,
    component: &Component,
    manifest: &Manifest,
    mesh: &Arc<Mesh>,
    place: &Place,
    stopping: Option<tasks::Cancel>,
) -> Result<(Store<WorkerState>, Instance), HostError> {
    let level = host.at(manifest.service.min_level);
    let linker = if place.kernel.is_some() {
        &level.kernel
    } else {
        &level.user
    };
    let (wasi, spaces) = sandbox(&manifest.storage, &place.root, place.assets.as_deref())?;
    let limits = StoreLimitsBuilder::new()
        .memory_size(manifest.limits.memory_mb as usize * 1024 * 1024)
        .build();
    let level_two = manifest.service.min_level >= ApiLevel::SECOND;
    let mut groups = tasks::Groups::new(level_two);
    if let Some(stopping) = stopping {
        groups.share_stopping(stopping);
    }
    let groups = Arc::new(std::sync::Mutex::new(groups));
    let state = WorkerState {
        wasi,
        spaces,
        table: ResourceTable::new(),
        limits,
        me: mesh.me(),
        service: manifest.service.id.clone(),
        mesh: mesh.clone(),
        declared: manifest
            .state
            .iter()
            .map(|(name, s)| (name.clone(), s.kind))
            .collect(),
        kernel: place.kernel.clone().map(kernel::KernelState::new),
        groups: groups.clone(),
        counts: BTreeMap::new(),
        sessions: BTreeMap::new(),
        next_session: 0,
        lends: Arc::default(),
    };
    let mut store = Store::new(&level.engine, state);
    store.limiter(|s| &mut s.limits);
    store.task_group_hook(tasks::Hook(groups));
    // Level 2 bounds a task that never waits (`tasks::TICKS_TO_END`);
    // level 1 only yields.
    if level_two {
        store.epoch_deadline_callback(|store| store.data().tick());
    } else {
        store.epoch_deadline_async_yield_and_update(1);
    }
    let instance = linker.instantiate_async(&mut store, component).await?;
    Ok((store, instance))
}

impl Hosted {
    /// Drops the instance, which ended, and makes a new one of the same
    /// component in its place, which `lifecycle.start` has yet to start.
    /// The worker keeps its membership, its holds and the calls queued for
    /// it; the new instance hears of the assigned holds it has.
    pub(crate) async fn renew(&mut self, host: &Host) -> Result<(), HostError> {
        let stopping = self.stopping();
        let (store, instance) = instantiate(
            host,
            &self.component,
            &self.manifest,
            &self.mesh,
            &self.place,
            Some(stopping),
        )
        .await?;
        self.store = store;
        self.instance = instance;
        for news in holds::held_now(&self.mesh) {
            let _ = self.news.send(news);
        }
        Ok(())
    }

    /// How many calls and invocations the worker took to serve so far.
    pub(crate) fn calls(&self) -> u64 {
        self.calls
    }
}

/// The recent ends of a worker's instance, by the count of calls when
/// each came.
#[derive(Default)]
pub(crate) struct Faults(VecDeque<u64>);

impl Faults {
    /// Counts an end of the instance when the worker had taken `calls`
    /// calls, and says whether it makes [`FAULTS_TO_LEAVE`] within
    /// [`FAULT_WINDOW`] calls.
    pub(crate) fn too_many(&mut self, calls: u64) -> bool {
        self.0.push_back(calls);
        while self.0.front().is_some_and(|&c| calls - c > FAULT_WINDOW) {
            self.0.pop_front();
        }
        self.0.len() >= FAULTS_TO_LEAVE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_leaves_after_so_many_ends_within_so_many_calls() {
        let mut faults = Faults::default();
        assert!(!faults.too_many(0));
        assert!(!faults.too_many(FAULT_WINDOW + 1));
        // The first is out of the window: two within it.
        assert!(!faults.too_many(FAULT_WINDOW + 2));
        assert!(faults.too_many(FAULT_WINDOW + 3));
    }
}
