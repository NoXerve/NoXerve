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
use crate::callables::READER;
use crate::mesh::Mesh;

/// The bits of a callable's id that the instance chose. The bits above
/// them hold its generation, and the top bit its law.
pub(super) const LOCAL_BITS: u32 = 40;

/// How many instances a worker makes at most, as many as the bits
/// between [`LOCAL_BITS`] and [`READER`] number. It leaves its group
/// rather than make one more, as the next would reuse the ids of the
/// first.
const GENERATIONS: u64 = 1 << (63 - LOCAL_BITS);

/// What a call of a callable of an instance that ended hears.
pub(super) const GONE: &str = "the callable belonged to an instance of the worker that ended";

/// The id the host gives the callable `local` of the instance of
/// `generation`, minted in a call that reads if `reads`, or `None` if the
/// instance chose an id past its bits.
pub(super) fn mint(generation: u64, local: u64, reads: bool) -> Option<u64> {
    let law = if reads { READER } else { 0 };
    (local >> LOCAL_BITS == 0).then_some(law | (generation << LOCAL_BITS) | local)
}

/// The id the instance of `generation` chose for the callable `id`, or
/// `None` if another instance made it.
pub(super) fn local_of(generation: u64, id: u64) -> Option<u64> {
    ((id & !READER) >> LOCAL_BITS == generation).then_some(id & ((1u64 << LOCAL_BITS) - 1))
}

/// Whether the callable `id` was minted in a call that reads, so that it
/// runs as one.
pub(super) fn reads_of(id: u64) -> bool {
    id & READER != 0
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
    let linker = linker(host, manifest, place)?;
    let mut store = store(host, manifest, mesh, place, carried)?;
    let instance = linker.instantiate_async(&mut store, component).await?;
    Ok((store, instance))
}

/// The linker for a worker of `manifest` at `place`, the kernel world's if
/// the place grants kernel mode, and the user world's otherwise.
fn linker<'h>(
    host: &'h Host,
    manifest: &Manifest,
    place: &Place,
) -> Result<&'h wasmtime::component::Linker<WorkerState>, HostError> {
    let level = host.at(manifest.service.min_level)?;
    Ok(if place.kernel.is_some() {
        &level.kernel
    } else {
        &level.user
    })
}

/// A store for a worker of `manifest`, with no instance in it yet.
fn store(
    host: &Host,
    manifest: &Manifest,
    mesh: &Arc<Mesh>,
    place: &Place,
    carried: Option<Carried>,
) -> Result<Store<WorkerState>, HostError> {
    let level = host.at(manifest.service.min_level)?;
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
    Ok(store)
}

impl Hosted {
    /// Drops the instance, which ended, and makes a new one of the same
    /// component in its place, which `lifecycle.start` has yet to start.
    /// The worker keeps its membership, its holds and the calls queued for
    /// it; the new instance hears of the assigned holds it has, once each.
    /// Nothing runs in an instance that ended, so its store goes before
    /// the new instance is made, and the new one runs in the room the
    /// worker holds in the node's memory. A renewal takes no room of its
    /// own, so a node whose memory is full never takes a worker out of its
    /// group. It takes the worker and gives it back renewed, so a renewal
    /// that fails leaves no worker half made, and its room frees as the
    /// worker drops.
    pub(crate) async fn renew(mut self, host: &Host) -> Result<Self, HostError> {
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
        let linker = linker(host, &self.manifest, &self.place)?;
        let fresh = store(host, &self.manifest, &self.mesh, &self.place, Some(carried))?;
        // The old store, and the memory of the instance that ended, go here.
        self.store = fresh;
        self.instance = linker
            .instantiate_async(&mut self.store, &self.component)
            .await?;
        // What came for the old instance is told again from what holds
        // now; news that comes meanwhile is told once ([`WorkerState::told`]).
        while self.hold_news.try_recv().is_ok() {}
        for news in holds::held_now(&self.mesh) {
            let _ = self.news.send(news);
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_callable_id_names_its_instance() {
        let id = mint(3, 7, false).unwrap();
        assert_eq!(local_of(3, id), Some(7));
        assert_eq!(local_of(4, id), None);
        assert_eq!(local_of(0, 7), Some(7));
        assert_eq!(mint(0, 1 << LOCAL_BITS, false), None);
        // The last generation still has its own ids.
        let last = GENERATIONS - 1;
        assert_eq!(local_of(last, mint(last, 7, false).unwrap()), Some(7));
        assert_eq!(local_of(0, mint(last, 7, false).unwrap()), None);
        // The law rides in the id, and leaves the instance and the local id
        // as they are.
        for g in [0, 3, last] {
            let reader = mint(g, 7, true).unwrap();
            assert!(reads_of(reader) && !reads_of(mint(g, 7, false).unwrap()));
            assert_eq!(local_of(g, reader), Some(7));
        }
        assert_eq!(local_of(4, mint(3, 7, true).unwrap()), None);
    }
}
