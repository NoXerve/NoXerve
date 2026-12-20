//! The workers seen on this worker's node, among which a machine hold
//! places its voters (docs/protocol.md, section 9.5, voter set): those
//! that were in its view with its own `node` metadata, and those that
//! another worker on the node named as this one caught up.
//!
//! Like the universe, they only grow, also when a worker leaves the view,
//! and they are stored before they count. So a voter that is not pinned
//! and does not place a set never places it later, after a restart too:
//! placement ranks each worker the same way whatever else is among them,
//! and a set that is not the first among some workers is not the first
//! among more.
//! Its `voters` with an empty set is final for a machine hold as it is for
//! a hold of the group.

use super::*;
use crate::wire::NodeWorkers;

/// The file, among the registers' state, that keeps them, with the node.
const NEARBY: &str = "nearby";

/// The workers seen on this worker's node.
#[derive(Default)]
pub(super) struct Nearby {
    /// Those stored, this worker among them; `None` before the first use.
    known: Option<Arc<BTreeSet<WorkerId>>>,
    /// What the data directory held as this worker started.
    found: Option<NodeWorkers>,
    /// [`Mesh::changes`] when the view was last read.
    read: Option<u64>,
    /// The last store failed.
    failed: bool,
}

impl Replicas {
    /// Reads what the data directory `root` holds of the workers seen on
    /// this worker's node: part of opening it.
    pub(super) fn open_nearby(&self, root: &StoragePath) -> std::io::Result<()> {
        let Some(bytes) = root.join(NEARBY).read()? else {
            return Ok(());
        };
        let invalid = |f: Failure| std::io::Error::new(std::io::ErrorKind::InvalidData, f.message);
        let found = wire::from_cbor(&bytes).map_err(invalid)?;
        self.nearby.lock().expect("nearby lock").found = Some(found);
        Ok(())
    }

    /// The workers seen on this worker's node, as stored: the members of
    /// the view on it are taken in first, once each time what this worker
    /// knows of its group changed. Only this worker if its host named no
    /// node.
    pub(crate) fn nearby(&self, mesh: &Mesh) -> Arc<BTreeSet<WorkerId>> {
        let mut near = self.nearby.lock().expect("nearby lock");
        let changes = mesh.changes();
        if let Some(known) = near.known.as_ref().filter(|_| near.read == Some(changes)) {
            return known.clone();
        }
        let Some(node) = mesh.announced(wire::META_NODE) else {
            near.read = Some(changes);
            return near
                .known
                .get_or_insert_with(|| Arc::new([self.me].into()))
                .clone();
        };
        let mut seen = mesh.peer_meta_of(wire::META_NODE);
        seen.retain(|_, n| *n == node);
        if self.grow_nearby(mesh, &mut near, &node, seen.into_keys()) {
            near.read = Some(changes);
        }
        near.known.clone().expect("the workers seen on the node")
    }

    /// The workers seen on this worker's node, to name to a worker that
    /// catches up; `None` if its host named no node.
    pub(super) fn nearby_named(&self, mesh: &Mesh) -> Option<NodeWorkers> {
        let node = mesh.announced(wire::META_NODE)?;
        let workers = self.nearby(mesh).iter().copied().collect();
        Some(NodeWorkers { node, workers })
    }

    /// Takes in the workers that another worker named as seen on its node,
    /// if that is this worker's own. Returns whether they are stored.
    pub(super) fn take_nearby(&self, mesh: &Mesh, named: &NodeWorkers) -> bool {
        if mesh.announced(wire::META_NODE).as_ref() != Some(&named.node) {
            return true;
        }
        self.nearby(mesh);
        let mut near = self.nearby.lock().expect("nearby lock");
        self.grow_nearby(mesh, &mut near, &named.node, named.workers.iter().copied())
    }

    /// Adds `more`, seen on `node`, to the workers known there, and stores
    /// them if they grew. Returns whether they are stored; if not, those
    /// stored before stay, and the program is told once.
    fn grow_nearby(
        &self,
        mesh: &Mesh,
        near: &mut Nearby,
        node: &str,
        more: impl IntoIterator<Item = WorkerId>,
    ) -> bool {
        let known = near.known.get_or_insert_with(|| {
            let found = near.found.take().filter(|f| f.node == node);
            let stored = found.into_iter().flat_map(|f| f.workers);
            Arc::new(stored.chain([self.me]).collect())
        });
        let mut grown = BTreeSet::clone(known);
        grown.extend(more);
        if grown.len() == known.len() {
            return true;
        }
        let stored = match self.dir.get() {
            Some(root) => {
                let workers = grown.iter().copied().collect();
                let named = NodeWorkers {
                    node: node.to_string(),
                    workers,
                };
                root.join(NEARBY).write(&wire::to_cbor(&named))
            }
            None => Ok(()),
        };
        let told = std::mem::replace(&mut near.failed, stored.is_err());
        match stored {
            Ok(()) => {
                near.known = Some(Arc::new(grown));
                true
            }
            Err(e) => {
                if !told {
                    mesh.fault(format!("cannot store the workers seen on this node: {e}"));
                }
                false
            }
        }
    }
}
