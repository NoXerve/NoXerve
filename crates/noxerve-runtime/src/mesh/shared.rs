//! Work that callers share, one at a time for each key, run while some
//! caller waits for its outcome, and stopped once none does. A worker's
//! dials to an address ([`super::dialing`]) and its opens of a link to a
//! member ([`Mesh::member_link`]) are such. A caller that waits is woken
//! once, by the outcome, and by no other event of the worker, so what an
//! event costs does not grow with the callers that wait for one key.

use std::future::Future;
use std::pin::Pin;

use tokio::sync::watch;

use super::*;
use crate::driver::Running;

/// The work under way for each key, shared by those that wait for its
/// outcome.
pub(super) type Under<K, T> = Mutex<BTreeMap<K, Weak<Shared<T>>>>;

/// The work, with what it does once it ended. It frees its key and tells
/// whoever waits.
type Work = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Work for one key under way. Each caller that waits for its outcome
/// holds it, and the last one to stop waiting stops the work.
pub(super) struct Shared<T> {
    /// The work, once the caller that began it stopped waiting while others
    /// still wait. It runs on in a task of its own, which stops with this.
    handed: Mutex<Option<Running<()>>>,
    outcome: watch::Receiver<Option<T>>,
}

/// The wait of one caller for shared work's outcome. The caller that began
/// the work carries it, and drives it as it waits. If it stops waiting
/// first, the work runs on for those that still wait, or stops if none
/// does, and the key is free for new work at that moment.
pub(super) struct Waiting<K: Ord, T> {
    mesh: Arc<Mesh>,
    under: fn(&Mesh) -> &Under<K, T>,
    key: K,
    shared: Arc<Shared<T>>,
    work: Option<Work>,
}

impl<K: Ord, T: Clone> Waiting<K, T> {
    /// Waits for the work's outcome, driving the work if it carries it.
    /// `None` if the work stopped before it ended, as the worker stopped.
    pub(super) async fn outcome(&mut self) -> Option<T> {
        if let Some(work) = &mut self.work {
            work.await;
            self.work = None;
        }
        let mut outcome = self.shared.outcome.clone();
        let mesh = &self.mesh;
        let ended = outcome.wait_for(|o| mesh.looked(o.is_some())).await;
        ended
            .ok()
            .map(|o| (*o).clone().expect("work that ended gave its outcome"))
    }
}

impl<K: Ord, T> Drop for Waiting<K, T> {
    fn drop(&mut self) {
        let Some(work) = self.work.take() else {
            return;
        };
        // Under the lock under which a caller joins work, so that none
        // joins work that stops.
        let mut under = (self.under)(&self.mesh).lock().expect("shared lock");
        let others = Arc::strong_count(&self.shared) > 1;
        let ours = |s: &Weak<Shared<T>>| std::ptr::eq(s.as_ptr(), Arc::as_ptr(&self.shared));
        if !others && under.get(&self.key).is_some_and(ours) {
            under.remove(&self.key);
        }
        drop(under);
        if others {
            let task = self.mesh.driver.run(work);
            *self.shared.handed.lock().expect("handed lock") = Some(task);
        }
    }
}

impl Mesh {
    /// A wait for the work under way for `key` in `under`, or for new work
    /// that `work` gives.
    pub(super) fn waiting<K, T, F>(
        self: &Arc<Self>,
        under: fn(&Mesh) -> &Under<K, T>,
        key: K,
        work: impl FnOnce() -> F,
    ) -> Waiting<K, T>
    where
        K: Ord + Clone + Send + 'static,
        T: Send + Sync + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let mut shared = under(self).lock().expect("shared lock");
        let waiting = |shared: Arc<Shared<T>>, work: Option<Work>| Waiting {
            mesh: self.clone(),
            under,
            key: key.clone(),
            shared,
            work,
        };
        if let Some(found) = shared.get(&key).and_then(Weak::upgrade) {
            return waiting(found, None);
        }
        let (tell, outcome) = watch::channel(None);
        let found = Arc::new(Shared {
            handed: Mutex::new(None),
            outcome,
        });
        let me = Arc::downgrade(&found);
        shared.insert(key.clone(), me.clone());
        let (mesh, at, work) = (self.clone(), key.clone(), work());
        let work: Work = Box::pin(async move {
            let got = work.await;
            // A caller that comes from now on begins anew.
            let mut shared = under(&mesh).lock().expect("shared lock");
            if shared.get(&at).is_some_and(|s| s.ptr_eq(&me)) {
                shared.remove(&at);
            }
            drop(shared);
            tell.send_replace(Some(got));
        });
        waiting(found, Some(work))
    }

    /// Counts a look of a caller that waits whether what it waits for came
    /// (tests only), and gives `came`.
    pub(super) fn looked(&self, came: bool) -> bool {
        #[cfg(test)]
        self.looks.fetch_add(1, Ordering::Relaxed);
        came
    }
}
