//! Where the calls and invocations that a mesh sends and takes belong:
//! their request ids, and the roots of their call trees (protocol.md,
//! section 9.3).

use super::*;

/// The `request`, `root` and `mark` of a `call` or an `invoke` frame.
pub(super) type Fields = (Option<Vec<u8>>, Option<wire::Root>, Option<u64>);

impl Mesh {
    /// The pedigree of a call of `function` with `args` that this worker
    /// makes: a child of the call it runs in this task, or else a new
    /// root, which stays open while the guard lives.
    pub(crate) fn begin(
        &self,
        parent: Option<Pedigree>,
        function: &str,
        args: &[Value],
    ) -> (Pedigree, Option<RootGuard>) {
        match parent.or_else(crate::pedigree::current) {
            Some(p) => (self.roots.refresh(p.child(function, args)), None),
            None => {
                let (p, guard) = self.roots.open(None);
                (p, Some(guard))
            }
        }
    }

    /// The pedigree of a call or an invocation that arrived on `link` with
    /// these fields. One from another member of the group carries its own,
    /// and the mark in it is taken in; one from anyone else is a new root
    /// of this worker, which its connection keeps open a while after it
    /// ends, and keeps the request id it came with.
    ///
    /// The two ends must agree on which it is: an effect record under a
    /// root of this worker would end with this start, while the caller's
    /// call goes on. So a member's call without its root, and any other
    /// call with one, is refused before anything of it runs, with
    /// `invalid`, as its sender would send it alike to any worker.
    pub(super) fn pedigree_of(
        &self,
        link: &Arc<Link>,
        (request, root, mark): Fields,
    ) -> Result<(Pedigree, Option<RootGuard>), Failure> {
        let request: Option<RequestId> = request
            .as_deref()
            .and_then(|r| <[u8; 16]>::try_from(r).ok());
        if link.is_member()
            && let (Some(request), Some(root), Some(mark)) = (request, root, mark)
        {
            let p = Pedigree {
                request,
                root: noxerve_replication::effect::Root {
                    worker: root.worker,
                    incarnation: root.incarnation,
                    number: root.number,
                },
                mark,
            };
            self.roots.learn(&p);
            return Ok((self.roots.refresh(p), None));
        }
        if link.is_member() || root.is_some() || mark.is_some() {
            return Err(Failure::new(
                FailureKind::Invalid,
                "a call carries its request, root and mark between two workers of one group, and only there",
            ));
        }
        let (p, guard) = self.roots.open(request);
        Ok((p, Some(guard.hold_in(link.held.clone()))))
    }
}

impl Link {
    /// The request id, root and mark fields of a frame for `pedigree`: the
    /// root and mark only to another member of the group.
    pub(super) fn pedigree_fields(&self, pedigree: Option<&Pedigree>) -> Fields {
        let Some(p) = pedigree else {
            return (None, None, None);
        };
        let member = self.is_member();
        let root = member.then_some(wire::Root {
            worker: p.root.worker,
            incarnation: p.root.incarnation,
            number: p.root.number,
        });
        (Some(p.request.to_vec()), root, member.then_some(p.mark))
    }
}
