//! What membership's record of the holder tells a voter: a voter that
//! restarted learns this way of deaths that happened before it, which no
//! membership event tells it again.

use noxerve_membership::Start;

use super::*;

impl HoldRt {
    /// Tells the voter what membership knows of the lifetimes that its
    /// state names, its newest vote's and those that may hold besides:
    /// whether each is over ([`ends`]).
    pub(super) fn seed(&self, mesh: &Arc<Mesh>) {
        for h in (self.desk.holders().into_iter()).filter(|h| h.worker != self.me) {
            let (status, start) = mesh
                .with_membership(|ms| {
                    let start = ms
                        .member(h.worker)
                        .and_then(|m| noxerve_membership::start_of(m.meta));
                    (ms.status(h.worker), start)
                })
                .unwrap_or_default();
            if ends(h, status, start, || self.settled(mesh)) {
                self.desk
                    .verdict(h.worker, Some(h.incarnation), Verdict::Dead);
            }
        }
    }
}

/// Whether membership's record of the worker of `holder`, of status
/// `status` and naming start `start`, ends the holder's lifetime. A dead or
/// left record counts only if it names the holder's own start, or one that
/// comes after it: one of an earlier start says nothing of the holder. A
/// worker that membership does not know counts as gone once the view has
/// `settled`.
pub(super) fn ends(
    holder: Holder,
    status: Option<Status>,
    start: Start,
    settled: impl FnOnce() -> bool,
) -> bool {
    let of_the_holder = |s: Incarnation| {
        s == holder.incarnation || noxerve_replication::starts_after(s, holder.incarnation)
    };
    match status {
        Some(Status::Dead | Status::Left) => start.is_some_and(of_the_holder),
        None => settled(),
        Some(Status::Alive | Status::Suspect) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dead or left record ends the holder only if it names the holder's
    /// start or a later one; a record of an earlier start, or of none,
    /// leaves it its hold, and so does a record alive or suspected. A
    /// worker that membership does not know is gone once the view settled.
    #[test]
    fn a_record_ends_the_holder_only_if_it_is_of_its_start_or_a_later_one() {
        let holder = Holder {
            worker: 7,
            incarnation: (2 << 32) + 5,
        };
        let never = || -> bool { panic!("the view is asked only of an unknown worker") };
        for status in [Status::Dead, Status::Left] {
            let ends = |start| ends(holder, Some(status), start, never);
            assert!(ends(Some(holder.incarnation)));
            assert!(ends(Some((3 << 32) + 1)));
            assert!(!ends(Some((2 << 32) + 4)));
            assert!(!ends(Some((1 << 32) + 9)));
            assert!(!ends(None));
        }
        for status in [Status::Alive, Status::Suspect] {
            assert!(!ends(holder, Some(status), Some((3 << 32) + 1), never));
        }
        assert!(ends(holder, None, None, || true));
        assert!(!ends(holder, None, None, || false));
    }
}
