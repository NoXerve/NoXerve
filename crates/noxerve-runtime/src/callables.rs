//! Callables across workers: handles, and the per-connection import and
//! export tables.
//!
//! A callable always belongs to the worker that created it. Its runtime
//! lends it to a peer by putting it in the export table of their connection;
//! the peer's runtime records it in its import table and invokes it through
//! that connection. A runtime that passes a borrowed callable on to a third
//! party lends a proxy: calls go through it to the owner (no third-party
//! handoff). The counting follows CapTP: the exporter counts how often it
//! sent an export, the importer gives back what it received, and an entry
//! goes when the count is zero or the connection closes.
//!
//! Within a worker process, the runtime library counts its references to each of
//! the worker's own callables (one per export entry, one per handle the
//! worker holds that came from the runtime library). When none is left, the
//! worker's `callables.drop` runs.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use noxerve_placement::WorkerId;
use tokio::sync::mpsc;

use crate::mesh::Link;
use crate::serve::Job;
use crate::wire::{Desc, Failure, FailureKind};

/// A callable's name: which worker created it, and its id there. It names
/// the callable for people and in replicated state; on a connection, the
/// tables decide what a handle may reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct CallableRef {
    /// The worker that created the callable and answers its calls.
    pub owner: WorkerId,
    /// The id that worker chose for it.
    pub local_id: u64,
}

/// The bit of a callable's local id that says it was minted in a call
/// that reads. A callable runs under the law of the call that minted it,
/// and its id carries that law wherever its handles go, so no table of
/// laws is kept.
pub(crate) const READER: u64 = 1 << 63;

/// The refusal of an invocation of the callable `local_id` from a call
/// that reads, if `reads`, when the callable was minted in a call that
/// changes something. Every run of such an invocation is refused alike,
/// and the law is in the id the invoker already holds, so the invoker
/// checks it before the invocation is routed or anything says whether the
/// callable is gone, wherever the callable lives, and the refusal is its
/// own and `read-only` at level 2. A callable that is gone or dropped is
/// refused alike, since refusing it on its law tells the invoker nothing
/// it did not know. The owner checks it again, at the same point, for an
/// invocation that comes on a link.
pub(crate) fn law_refusal(reads: bool, local_id: u64) -> Option<Failure> {
    (reads && local_id & READER == 0).then(|| {
        Failure::read_only(
            "the invoking call reads, and this callable was minted in a call that changes \
             something",
        )
    })
}

impl std::fmt::Display for CallableRef {
    /// An opaque name for the handle: `callable:<owner>/<local-id>`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "callable:{}/{}", self.owner, self.local_id)
    }
}

/// A callable handle as the runtime library holds it: in the worker's resource
/// table, in a value on its way somewhere, or in an export table.
#[derive(Debug)]
pub struct Handle {
    name: CallableRef,
    pub(crate) route: Route,
}

/// How a call of a [`Handle`] reaches the callable.
#[derive(Debug)]
pub(crate) enum Route {
    /// One of this worker's own callables. `Some` holds a reference that
    /// keeps it alive; handles the worker made itself hold none.
    Own(Option<OwnRef>),
    /// Borrowed through a connection.
    Import(Arc<ImportRef>),
    /// Named by owner and local id, as in replicated state: invoked through
    /// a link to the owner, and not counted.
    Named,
}

impl Handle {
    /// The callable's name.
    pub fn name(&self) -> CallableRef {
        self.name
    }

    /// A handle to one of this worker's own callables that holds no
    /// reference, as the worker creates them.
    pub(crate) fn own_uncounted(name: CallableRef) -> Self {
        Handle {
            name,
            route: Route::Own(None),
        }
    }

    /// A handle named by owner and local id.
    pub(crate) fn named(name: CallableRef) -> Self {
        Handle {
            name,
            route: Route::Named,
        }
    }

    /// A handle borrowed through a connection.
    pub(crate) fn imported(name: CallableRef, import: Arc<ImportRef>) -> Self {
        Handle {
            name,
            route: Route::Import(import),
        }
    }

    /// Another handle to the same callable, holding its own reference.
    pub fn duplicate(&self) -> Self {
        let route = match &self.route {
            Route::Own(r) => Route::Own(r.clone()),
            Route::Import(i) => Route::Import(i.clone()),
            Route::Named => Route::Named,
        };
        Handle {
            name: self.name,
            route,
        }
    }

    /// Makes sure an own handle holds a reference: the runtime library counts every
    /// own handle that leaves the worker.
    pub(crate) fn counted(mut self, counts: &Counts) -> Self {
        if let Route::Own(r @ None) = &mut self.route {
            *r = Some(OwnRef::new(self.name.local_id, counts.clone()));
        }
        self
    }

    /// Keeps the callable alive for good, as replicated state does: the
    /// reference this handle holds is never given back.
    pub(crate) fn pin(self, counts: &Counts) -> CallableRef {
        let name = self.name;
        if let Route::Own(Some(r)) = self.counted(counts).route {
            r.pin();
        }
        name
    }
}

/// Where the runtime library reports references to the worker's own callables.
pub(crate) type Counts = mpsc::UnboundedSender<Job>;

/// One counted reference to one of this worker's own callables.
#[derive(Debug)]
pub(crate) struct OwnRef {
    local_id: u64,
    counts: Option<Counts>,
}

impl OwnRef {
    pub(crate) fn new(local_id: u64, counts: Counts) -> Self {
        let _ = counts.send(Job::Count(local_id, 1));
        OwnRef {
            local_id,
            counts: Some(counts),
        }
    }

    fn pin(mut self) {
        self.counts = None;
    }
}

impl Clone for OwnRef {
    fn clone(&self) -> Self {
        if let Some(c) = &self.counts {
            let _ = c.send(Job::Count(self.local_id, 1));
        }
        OwnRef {
            local_id: self.local_id,
            counts: self.counts.clone(),
        }
    }
}

impl Drop for OwnRef {
    fn drop(&mut self) {
        if let Some(c) = &self.counts {
            let _ = c.send(Job::Count(self.local_id, -1));
        }
    }
}

/// A borrowed callable: entry `export` of the peer's export table on
/// `link`. When the last reference goes, the runtime library gives back everything
/// it received of it.
#[derive(Debug)]
pub(crate) struct ImportRef {
    pub(crate) link: Arc<Link>,
    pub(crate) export: u64,
}

impl Drop for ImportRef {
    fn drop(&mut self) {
        self.link.drop_import(self.export);
    }
}

#[derive(Debug)]
enum Exported {
    Own(OwnRef),
    Proxy(Arc<ImportRef>),
    /// A callable named by owner and local id, lent to a peer outside the
    /// group, which may not name callables itself. Nothing counts it.
    Named,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ExportKey {
    Own(u64),
    Proxy(usize, u64),
    Named(u64, u64),
}

#[derive(Debug)]
struct Export {
    name: CallableRef,
    target: Exported,
    sent: u32,
}

/// References a table of exports gave up, to drop once its lock is
/// released: the last reference to an import tells that import's link.
#[derive(Default)]
#[must_use = "dropped once the table's lock is released"]
pub(crate) struct GivenUp(Vec<Exported>);

/// The callables this side lent on one connection.
#[derive(Debug, Default)]
pub(crate) struct Exports {
    next: u64,
    entries: BTreeMap<u64, Export>,
    index: BTreeMap<ExportKey, u64>,
}

/// What an export entry leads to, for an invocation.
pub(crate) enum ExportTarget {
    /// The worker's own callable.
    Own(u64),
    /// Through another connection.
    Proxy(Arc<ImportRef>),
    /// By name, through a link to its owner.
    Named(CallableRef),
}

impl Exports {
    /// Lends `handle` on the connection `this`; returns its descriptor.
    /// A reference the table does not keep goes to `given_up`.
    pub(crate) fn export(
        &mut self,
        this: &Arc<Link>,
        handle: Handle,
        given_up: &mut GivenUp,
    ) -> Desc {
        let name = handle.name;
        let (key, target) = match handle.route {
            // Only workers of the group name callables. A peer outside it
            // could make up a name, so it is lent the callable instead.
            Route::Named if this.is_member() => {
                return Desc::Named {
                    owner: name.owner,
                    local_id: name.local_id,
                };
            }
            Route::Named => (
                ExportKey::Named(name.owner, name.local_id),
                Some(Exported::Named),
            ),
            Route::Import(import) if Arc::ptr_eq(&import.link, this) => {
                let export = import.export;
                given_up.0.push(Exported::Proxy(import));
                return Desc::Returned { export };
            }
            Route::Import(import) => (
                ExportKey::Proxy(Arc::as_ptr(&import.link) as usize, import.export),
                Some(Exported::Proxy(import)),
            ),
            Route::Own(r) => (ExportKey::Own(name.local_id), r.map(Exported::Own)),
        };
        if let Some(&id) = self.index.get(&key) {
            let entry = self.entries.get_mut(&id).expect("indexed entries exist");
            entry.sent += 1;
            given_up.0.extend(target);
            return Desc::Lent {
                export: id,
                owner: name.owner,
                local_id: name.local_id,
            };
        }
        // An own handle without a reference is the worker's own, and the
        // export entry must keep the callable alive.
        let target = match target {
            Some(t) => t,
            None => Exported::Own(OwnRef::new(name.local_id, this.counts().clone())),
        };
        self.next += 1;
        let id = self.next;
        self.index.insert(key, id);
        self.entries.insert(
            id,
            Export {
                name,
                target,
                sent: 1,
            },
        );
        Desc::Lent {
            export: id,
            owner: name.owner,
            local_id: name.local_id,
        }
    }

    /// The handle a [`Desc::Returned`] stands for: a new reference to the
    /// export's target.
    pub(crate) fn returned(&self, export: u64) -> Result<Handle, Failure> {
        let entry = self.entries.get(&export).ok_or_else(|| no_export(export))?;
        let route = match &entry.target {
            Exported::Own(r) => Route::Own(Some(r.clone())),
            Exported::Proxy(i) => Route::Import(i.clone()),
            Exported::Named => Route::Named,
        };
        Ok(Handle {
            name: entry.name,
            route,
        })
    }

    /// Where an invocation of `export` goes.
    pub(crate) fn target(&self, export: u64) -> Result<ExportTarget, Failure> {
        let entry = self.entries.get(&export).ok_or_else(|| no_export(export))?;
        Ok(match &entry.target {
            Exported::Own(r) => ExportTarget::Own(r.local_id),
            Exported::Proxy(i) => ExportTarget::Proxy(i.clone()),
            Exported::Named => ExportTarget::Named(entry.name),
        })
    }

    /// The peer gave back `count` references: the entry's target is given
    /// up once none is left.
    pub(crate) fn release(&mut self, export: u64, count: u32) -> GivenUp {
        let mut given_up = GivenUp::default();
        let Some(entry) = self.entries.get_mut(&export) else {
            return given_up;
        };
        entry.sent = entry.sent.saturating_sub(count);
        if entry.sent == 0 {
            let entry = self.entries.remove(&export).expect("present");
            self.index.retain(|_, id| *id != export);
            given_up.0.push(entry.target);
        }
        given_up
    }

    /// How many entries the table holds.
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

fn no_export(export: u64) -> Failure {
    Failure::new(
        FailureKind::NotFound,
        format!("no callable {export} was lent on this connection"),
    )
}

/// The callables this side borrowed on one connection.
#[derive(Debug, Default)]
pub(crate) struct Imports {
    entries: BTreeMap<u64, Import>,
}

#[derive(Debug)]
struct Import {
    received: u32,
    live: Weak<ImportRef>,
}

impl Imports {
    /// Records one more reception of `export`, and returns the reference
    /// that stands for it.
    pub(crate) fn receive(&mut self, link: &Arc<Link>, export: u64) -> Arc<ImportRef> {
        let entry = self.entries.entry(export).or_insert(Import {
            received: 0,
            live: Weak::new(),
        });
        entry.received += 1;
        if let Some(live) = entry.live.upgrade() {
            return live;
        }
        let fresh = Arc::new(ImportRef {
            link: link.clone(),
            export,
        });
        entry.live = Arc::downgrade(&fresh);
        fresh
    }

    /// The last reference to `export` went: returns how many receptions to
    /// give back, unless a new reception revived it.
    pub(crate) fn drop_import(&mut self, export: u64) -> Option<u32> {
        let entry = self.entries.get(&export)?;
        if entry.live.strong_count() > 0 {
            return None;
        }
        self.entries.remove(&export).map(|e| e.received)
    }

    /// How many entries the table holds.
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}
