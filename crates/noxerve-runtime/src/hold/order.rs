//! The members in a hold's scope and their succession order, kept while
//! what this worker knows of its group stays the same, so that a round in
//! which nothing happens ranks nobody.

use super::*;

/// The members in scope, ranked.
pub(super) struct Ranked {
    /// [`Mesh::changes`] before they were read.
    changes: u64,
    /// The members in scope.
    pub(super) view: View,
    /// The same, in succession order.
    pub(super) order: Vec<WorkerId>,
    /// This worker's rank, if it is among them.
    mine: Option<usize>,
}

impl Ranked {
    /// The rank of `w`, if it is in scope.
    pub(super) fn rank(&self, w: WorkerId) -> Option<usize> {
        self.order.iter().position(|&o| o == w)
    }

    /// This worker's rank: the last, if it is not in scope.
    pub(super) fn own(&self) -> usize {
        self.mine.unwrap_or(self.order.len())
    }
}

impl HoldRt {
    /// The members in this hold's scope, ranked.
    /// Whether this worker ranks before `other` in the order of the hold,
    /// counting one out of the order as last.
    pub(super) fn ranks_before(&self, mesh: &Mesh, other: WorkerId) -> bool {
        let ranked = self.ranked(mesh);
        let place = |w| ranked.rank(w);
        place(self.me).is_some_and(|me| place(other).is_none_or(|o| me < o))
    }

    pub(super) fn ranked(&self, mesh: &Mesh) -> Arc<Ranked> {
        let mut kept = self.ranked.lock().expect("ranked lock");
        let changes = mesh.changes();
        if let Some(ranked) = kept.as_ref().filter(|r| r.changes == changes) {
            return ranked.clone();
        }
        let view = self.in_scope(mesh);
        let order = match kept.as_ref().filter(|r| r.view.members() == view.members()) {
            Some(same) => same.order.clone(),
            None => succession(mesh.salt(), &view, self.name.as_bytes()),
        };
        let ranked = Arc::new(Ranked {
            changes,
            mine: order.iter().position(|&w| w == self.me),
            view,
            order,
        });
        *kept = Some(ranked.clone());
        ranked
    }

    /// The view's workers in this hold's scope: all of them, or those on
    /// this worker's node.
    pub(super) fn scoped(&self, mesh: &Mesh) -> View {
        self.ranked(mesh).view.clone()
    }

    fn in_scope(&self, mesh: &Mesh) -> View {
        let view = mesh.view();
        match self.options.scope {
            Scope::Group => view,
            Scope::Machine => {
                let mine = mesh.announced(wire::META_NODE);
                let nodes = mesh.peer_meta_of(wire::META_NODE);
                let members = view
                    .members()
                    .iter()
                    .copied()
                    .chain([self.me])
                    .filter(|w| *w == self.me || (mine.is_some() && nodes.get(w) == mine.as_ref()))
                    .collect::<BTreeSet<_>>();
                View::new(view.epoch(), members)
            }
        }
    }

    /// The next candidate after this worker in the succession order whose
    /// lifetime this worker knows.
    pub(super) fn successor(&self, mesh: &Mesh, st: &RtState) -> Option<Holder> {
        let ranked = self.ranked(mesh);
        let mut others = ranked.order.iter().filter(|&&w| w != self.me);
        others.find_map(|&w| {
            Some(Holder {
                worker: w,
                incarnation: *st.lifetimes.get(&w)?,
            })
        })
    }
}

impl HoldRt {
    /// The members the answer that admitted this worker listed.
    pub(super) fn listed(&self) -> Vec<WorkerId> {
        self.admitted.lock().expect("admitted lock").clone()
    }

    /// A worker in limbo was admitted again, by an answer that listed
    /// `members`.
    pub(crate) fn relist(&self, members: Vec<WorkerId>) {
        *self.admitted.lock().expect("admitted lock") = members;
    }
}
