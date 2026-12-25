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
    /// Whether this worker ranks before `other` in the order of the hold,
    /// counting one out of the order as last.
    pub(super) fn ranks_before(&self, mesh: &Mesh, other: WorkerId) -> bool {
        let ranked = self.ranked(mesh);
        let place = |w| ranked.rank(w);
        place(self.me).is_some_and(|me| place(other).is_none_or(|o| me < o))
    }

    /// The members in this hold's scope, ranked.
    pub(super) fn ranked(&self, mesh: &Mesh) -> Arc<Ranked> {
        let mut kept = self.ranked.lock().expect("ranked lock");
        let changes = mesh.changes();
        if let Some(ranked) = kept.as_ref().filter(|r| r.changes == changes) {
            return ranked.clone();
        }
        let view = mesh.view();
        let view = match self.options.scope {
            Scope::Group => view,
            Scope::Machine => {
                let (near, all) = (self.in_scope(mesh), view.members().iter().copied());
                View::new(view.epoch(), all.chain([self.me]).filter(|&w| near(w)))
            }
        };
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

    /// Whether a worker is in this hold's scope: any worker, or one seen
    /// on this worker's node, also if it left the view since
    /// ([`crate::replicas::Replicas::nearby`]). Those only grow, as the
    /// universe does: a set that placement over them does not give, it
    /// never gives later.
    pub(super) fn in_scope(&self, mesh: &Mesh) -> impl Fn(WorkerId) -> bool + use<> {
        let near = match self.options.scope {
            Scope::Group => None,
            Scope::Machine => Some(mesh.state.nearby(mesh)),
        };
        move |w| near.as_ref().is_none_or(|n| n.contains(&w))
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
