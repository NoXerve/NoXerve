//! Which members this worker sees a path from: the paths that the relay
//! order is sure to try, by the `via` records that membership spreads
//! (protocol section 9.8).

use noxerve_placement::WorkerId;

use super::Mesh;

impl Mesh {
    /// Whether this worker sees a path to itself from `from` that the
    /// relay order is sure to try: a direct link, or one or two relays
    /// along links that `via` records list. The last link is one that this
    /// worker lists, a middle one is listed by either of its ends, and the
    /// first is one of `from`'s own, counted only where a `via` record
    /// lists it, as this worker cannot see `from`'s links. It errs only
    /// toward seeing no path.
    pub(crate) fn sees_path_from(&self, from: WorkerId) -> bool {
        if from == self.me {
            return true;
        }
        let direct = (self.pool.lock().expect("pool lock").values())
            .any(|l| l.worker == from && !l.relayed && !l.is_closed());
        // Membership keeps no record of this worker itself: the last link
        // is one that its own `via` list names, as it announces it.
        let last = self.own_via();
        if direct || last.contains(&from) {
            return true;
        }
        let listed = |a: WorkerId, b: WorkerId| {
            self.member_via(a).contains(&b) || self.member_via(b).contains(&a)
        };
        let view = self.view();
        last.iter().any(|&b| {
            listed(from, b)
                || (view.members().iter()).any(|&a| {
                    a != from && a != b && a != self.me && listed(a, b) && listed(from, a)
                })
        })
    }

    /// The members this worker's own `via` list names.
    fn own_via(&self) -> Vec<WorkerId> {
        let (via, _) = self.relays.via();
        via.split(' ').filter_map(|w| w.parse().ok()).collect()
    }
}
