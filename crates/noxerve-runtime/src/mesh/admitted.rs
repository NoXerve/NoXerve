//! The links whose hello presented an admission credential, decided about
//! again when the trust set or the policy changes (protocol.md, section
//! 14.10).
//!
//! Each change wakes one task of the worker, and no timer does. The task
//! asks what the changes since it last looked touch, by subject for a
//! raised floor and by id for a revoked one, and decides again about the
//! links whose admission credential has one of those keys, by the same gate
//! as their hello. A change that may touch any credential, or a change of
//! the policy, has it decide again about every link that presented one. A
//! link it would now refuse is refused as a hello is, and closes. The links
//! of other subjects are not read.

use std::collections::BTreeSet;

use super::*;
use crate::credentials::{Key, Touched};

/// The links admitted with an admission credential that verified, by what
/// a change of the trust set touches the credential by.
#[derive(Default)]
pub(super) struct Admissions {
    by_key: BTreeMap<Key, BTreeSet<u64>>,
    of_link: BTreeMap<u64, Vec<Key>>,
}

impl Admissions {
    fn add(&mut self, link: u64, keys: Vec<Key>) {
        for key in &keys {
            self.by_key.entry(key.clone()).or_default().insert(link);
        }
        self.of_link.insert(link, keys);
    }

    /// Forgets `link`, which closed.
    pub(super) fn remove(&mut self, link: u64) {
        for key in self.of_link.remove(&link).unwrap_or_default() {
            if let Some(links) = self.by_key.get_mut(&key) {
                links.remove(&link);
                if links.is_empty() {
                    self.by_key.remove(&key);
                }
            }
        }
    }

    /// The links whose admission credential has one of `keys`.
    fn with(&self, keys: &[Key]) -> BTreeSet<u64> {
        let links = keys.iter().filter_map(|k| self.by_key.get(k));
        links.flatten().copied().collect()
    }
}

/// The version of the trust set and policy a worker last decided by, and
/// what wakes it on the next change.
pub(super) type TrustChanges = (u64, tokio::sync::watch::Receiver<u64>);

impl Mesh {
    /// Starts the task that decides again about admitted links on each
    /// change of the trust set or the policy.
    pub(super) fn watch_trust(self: &Arc<Self>) {
        let taken = self
            .trust_changes
            .lock()
            .expect("trust changes lock")
            .take();
        let Some((mut seen, mut changes)) = taken else {
            return;
        };
        let mesh = Arc::downgrade(self);
        let task = self.driver.spawn(async move {
            while changes.changed().await.is_ok() {
                let links = {
                    let Some(m) = mesh.upgrade() else { break };
                    let (links, now) = m.touched_links(seen);
                    seen = now;
                    links
                };
                // One link at a time, giving way to other tasks between
                // two, so that a change at a worker with many links holds
                // no thread for all of them.
                for link in links {
                    let Some(m) = mesh.upgrade() else { return };
                    m.decide_again(&link);
                    drop(m);
                    tokio::task::yield_now().await;
                }
                #[cfg(test)]
                if let Some(m) = mesh.upgrade() {
                    m.decided.send_replace(seen);
                }
            }
        });
        self.tasks.lock().expect("tasks lock").push(task);
    }

    /// The links that the changes after version `seen` touch, and the
    /// version of the latest change.
    fn touched_links(&self, seen: u64) -> (Vec<Arc<Link>>, u64) {
        let Some(credentials) = &self.credentials else {
            return (Vec::new(), seen);
        };
        let (touched, now) = credentials.touched_since(seen);
        let links: Vec<Arc<Link>> = match touched {
            Touched::Every => {
                let links = self.links.lock().expect("links lock");
                let presented =
                    |l: &&Arc<Link>| l.hello.get().is_some_and(|h| !h.credential.is_empty());
                links.values().filter(presented).cloned().collect()
            }
            Touched::Keys(keys) if keys.is_empty() => Vec::new(),
            Touched::Keys(keys) => {
                let ids = self.admissions.lock().expect("admissions lock").with(&keys);
                ids.into_iter().filter_map(|id| self.link(id)).collect()
            }
        };
        (links, now)
    }

    /// Records the keys of the admission credential that `link`'s hello
    /// presented, checked at `version` of the trust set, once the link is
    /// admitted. A change since is decided by at once.
    pub(super) fn admitted_by(self: &Arc<Self>, link: &Arc<Link>, keys: Vec<Key>, version: u64) {
        {
            let mut admissions = self.admissions.lock().expect("admissions lock");
            if link.is_closed() {
                return;
            }
            admissions.add(link.id, keys);
        }
        if self
            .credentials
            .as_ref()
            .is_some_and(|c| c.version() != version)
        {
            self.decide_again(link);
        }
    }

    /// Decides again about the hello of `link`, which was admitted, and
    /// refuses the link, as it refuses a hello, if the program now refuses
    /// it.
    fn decide_again(self: &Arc<Self>, link: &Arc<Link>) {
        if link.is_closed() || !link.is_admitted() {
            return;
        }
        let Some(hello) = link.hello.get() else {
            return;
        };
        let decided = self.gate(link).decide_keyed(&*link.conn, hello);
        match decided.decision {
            Decision::Deny(why) => self.refuse(link, 0, RefusedReason::Denied, why),
            // A member is a caller, or no longer a member.
            Decision::Allow if link.is_member() && !decided.calls => {
                let why = "the worker no longer admits it as a caller".to_string();
                self.refuse(link, 0, RefusedReason::Denied, why);
            }
            // It calls from now on only if it is still a caller.
            Decision::Allow => link.calls.store(decided.calls, Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests;
