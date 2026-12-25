//! How a replica loses its state, and recovers it.

use super::*;

impl RegisterModel {
    /// Replica `r` starts without its state: it learns a set of the key from
    /// replica `told`, and recovers.
    pub(super) fn forget(&self, w: &mut World, r: usize, told: usize) {
        let id = r as WorkerId + 1;
        let node = &mut w.replicas[r];
        node.incarnation += 1;
        node.recovery = None;
        if self.mutant == RegisterMutant::Amnesia {
            node.replica = RegisterReplica::new(node.incarnation);
            return;
        }
        let d = w.replicas[told].replica.durable();
        let (set, from) = (d.set.clone(), d.from.clone());
        let lost = self.mutant != RegisterMutant::UnreadSet || set.contains(&id);
        let node = &mut w.replicas[r];
        node.replica = RegisterReplica::learned(id, &set, &from, lost, node.incarnation);
        if lost {
            self.recover(w, r);
        }
    }

    /// Replica `r` starts its recovery, again if it had one.
    pub(super) fn recover(&self, w: &mut World, r: usize) {
        let id = r as WorkerId + 1;
        let node = &mut w.replicas[r];
        let (mut rec, out) = Recovery::start(id, &node.replica, &self.group(), 1);
        if self.mutant == RegisterMutant::SmallSetWaits {
            rec.without_small_sets();
        }
        let set = rec.set().to_vec();
        node.recovery = Some(rec);
        w.net.retain(|(_, e)| e.from != id);
        Self::send(w, id, &set, out);
        self.recovered(w, r);
    }

    /// Replica `r`, which recovers, hears of the set that `told` is on.
    pub(super) fn hear(&self, w: &mut World, r: usize, told: usize) {
        let d = w.replicas[told].replica.durable();
        let (set, from) = (d.set.clone(), d.from.clone());
        let node = &mut w.replicas[r];
        node.replica.name(&set, &from);
        let Some(rec) = &mut node.recovery else {
            return;
        };
        let out = rec.name(&set, &from, &self.group());
        let set = rec.set().to_vec();
        Self::send(w, r as WorkerId + 1, &set, out);
        self.recovered(w, r);
    }

    /// Replica `r` takes what its recovery found, once it ended.
    pub(super) fn recovered(&self, w: &mut World, r: usize) {
        let node = &mut w.replicas[r];
        let Some(found) = node.recovery.as_ref().and_then(Recovery::done) else {
            return;
        };
        node.replica.recover(&found);
        node.recovery = None;
        w.recovered = true;
        let belongs = !found.from.is_empty() && !found.awaiting;
        w.early |= belongs && w.decided.as_ref().is_none_or(|(to, _)| *to != found.set);
    }

    /// Whether replica `id` can lose its state: every set in use that holds
    /// it has enough others that know theirs. A set a replica promised a
    /// growth to is in use: the growth's seals may still be on their way,
    /// also once its client is gone.
    pub(super) fn spares(&self, w: &World, id: WorkerId) -> bool {
        let mut sets: Vec<Vec<WorkerId>> = Vec::new();
        for n in &w.replicas {
            let d = n.replica.durable();
            sets.push(d.set.clone());
            sets.extend(d.sealed.iter().map(|s| s.to.clone()));
            sets.extend((!d.moving.is_empty()).then(|| d.moving.clone()));
        }
        for run in w.clients.iter().filter_map(|c| c.running.as_ref()) {
            sets.push(run.op.config().replicas().to_vec());
            sets.extend(run.grow.iter().map(|g| g.config().replicas().to_vec()));
            sets.extend(run.grow.is_some().then(|| self.group()));
        }
        let installed = |set: &[WorkerId]| {
            let here = |n: &&ReplicaNode| {
                let d = n.replica.durable();
                d.set == set && !d.awaiting && !n.replica.is_recovering()
            };
            let members = set.iter().map(|&m| &w.replicas[m as usize - 1]);
            2 * members.filter(here).count() > set.len()
        };
        let left: Vec<_> = sets.iter().filter(|s| installed(s)).cloned().collect();
        sets.retain(|s| !left.iter().any(|wide| precedes(s, wide)));
        sets.iter().filter(|s| s.contains(&id)).all(|s| {
            let know =
                |&&m: &&WorkerId| m != id && !w.replicas[m as usize - 1].replica.is_recovering();
            2 * s.iter().filter(know).count() >= s.len()
        })
    }
}
