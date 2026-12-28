//! A worker's instance made again in place. An instance that ends, as one
//! whose task runs on past its call's deadline does ([`tasks::TICKS_TO_END`]),
//! leaves the worker in its group with its holds: rule S1 says that an
//! instance keeps nothing that the group needs, so a new one serves in its
//! place. The calls queued meanwhile wait for it. Every worker runs the
//! same code, so leaving the group would fix nothing, and would let any
//! caller take workers out with calls aimed by key: only a new instance
//! that cannot start takes the worker out.
//!
//! The ids of the callables an instance makes name it, by its generation:
//! a handle to a callable of an instance that ended reaches nothing, and
//! its references count for nothing, whatever the new instance numbers
//! its own callables.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use noxerve_pkg::Manifest;
use wasmtime::Store;
use wasmtime::component::{Component, Instance};

use super::{Host, HostError, Hosted, WorkerState, holds, kernel, sandbox, tasks};
use crate::mesh::Mesh;

/// The bits of a callable's id that the instance chose. The bits above
/// them hold its generation.
const LOCAL_BITS: u32 = 40;

/// How many instances a worker makes, at most: as many as the bits above
/// [`LOCAL_BITS`] number. It leaves its group rather than make one more,
/// as the next would reuse the ids of the first.
const GENERATIONS: u64 = 1 << (64 - LOCAL_BITS);

/// What a call of a callable of an instance that ended hears.
pub(super) const GONE: &str = "the callable belonged to an instance of the worker that ended";

/// The id the host gives the callable `local` of the instance of
/// `generation`, or `None` if the instance chose an id past its bits.
pub(super) fn mint(generation: u64, local: u64) -> Option<u64> {
    (local >> LOCAL_BITS == 0).then_some((generation << LOCAL_BITS) | local)
}

/// The id the instance of `generation` chose for the callable `id`, or
/// `None` if another instance made it.
pub(super) fn local_of(generation: u64, id: u64) -> Option<u64> {
    (id >> LOCAL_BITS == generation).then_some(id & ((1u64 << LOCAL_BITS) - 1))
}

/// What a new instance takes over from the one it replaces: the flag the
/// worker sets when it stops, the generation after it, and the number of
/// its last session, so that no session name comes twice.
pub(super) struct Carried {
    stopping: tasks::Cancel,
    generation: u64,
    next_session: u64,
}

/// Where a worker's instance runs: its directory, its assets and its grant
/// of kernel mode.
pub(super) struct Place {
    pub(super) root: PathBuf,
    pub(super) assets: Option<PathBuf>,
    pub(super) kernel: Option<crate::kernel::Kernel>,
}

/// A store and an instance of `component` for the worker of `mesh`, with
/// only what `manifest` grants. A new instance in place of one that ended
/// takes over what that one `carried`.
pub(super) async fn instantiate(
    host: &Host,
    component: &Component,
    manifest: &Manifest,
    mesh: &Arc<Mesh>,
    place: &Place,
    carried: Option<Carried>,
) -> Result<(Store<WorkerState>, Instance), HostError> {
    let level = host.at(manifest.service.min_level)?;
    let linker = if place.kernel.is_some() {
        &level.kernel
    } else {
        &level.user
    };
    let (wasi, spaces) = sandbox(&manifest.storage, &place.root, place.assets.as_deref())?;
    // The manifest's memory is the worker's, for all its memories and
    // tables together.
    let limits = super::isolation::Budget::of_megabytes(manifest.limits.memory_mb);
    let level_two = super::isolation::calls(manifest.service.min_level);
    let mut groups = tasks::Groups::new(level_two);
    let (generation, next_session) = match carried {
        Some(c) => {
            groups.share_stopping(c.stopping);
            (c.generation, c.next_session)
        }
        None => (0, 0),
    };
    let groups = Arc::new(std::sync::Mutex::new(groups));
    let state = WorkerState {
        wasi,
        spaces,
        table: super::isolation::resource_table(manifest.limits.memory_mb),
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
        minted: BTreeMap::new(),
        sessions: BTreeMap::new(),
        next_session,
        lends: Arc::default(),
        staging: Arc::new(std::sync::Mutex::new(
            super::isolation::Staging::of_megabytes(manifest.limits.memory_mb),
        )),
        generation,
        told: BTreeMap::new(),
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
    /// it; the new instance hears of the assigned holds it has, once each.
    pub(crate) async fn renew(&mut self, host: &Host) -> Result<(), HostError> {
        let old = self.store.data();
        let generation = old.generation + 1;
        if generation >= GENERATIONS {
            return Err(HostError::Wasm(wasmtime::Error::msg(format!(
                "the worker made {GENERATIONS} instances, and makes no more"
            ))));
        }
        let carried = Carried {
            stopping: self.stopping(),
            generation,
            next_session: old.next_session,
        };
        let (store, instance) = instantiate(
            host,
            &self.component,
            &self.manifest,
            &self.mesh,
            &self.place,
            Some(carried),
        )
        .await?;
        self.store = store;
        self.instance = instance;
        // What came for the old instance is told again from what holds
        // now; news that comes meanwhile is told once ([`WorkerState::told`]).
        while self.hold_news.try_recv().is_ok() {}
        for news in holds::held_now(&self.mesh) {
            let _ = self.news.send(news);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_callable_id_names_its_instance() {
        let id = mint(3, 7).unwrap();
        assert_eq!(local_of(3, id), Some(7));
        assert_eq!(local_of(4, id), None);
        assert_eq!(local_of(0, 7), Some(7));
        assert_eq!(mint(0, 1 << LOCAL_BITS), None);
        // The last generation still has its own ids.
        let last = GENERATIONS - 1;
        assert_eq!(local_of(last, mint(last, 7).unwrap()), Some(7));
        assert_eq!(local_of(0, mint(last, 7).unwrap()), None);
    }
}
