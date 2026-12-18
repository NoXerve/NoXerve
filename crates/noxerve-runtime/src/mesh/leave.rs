//! How a worker leaves its group: it hands off its holds, tells the others
//! and closes every link. From then on the start is over: it takes no link
//! and no frame, and writes nothing to its data directory, so that a later
//! start of the worker is the only one that acts.

use super::*;

impl Mesh {
    /// Leaves the group, tells a few members, stops listening and closes
    /// every link.
    pub async fn leave(self: &Arc<Self>) {
        // Assigned holds move to their next candidate, and other holds this
        // worker has are released, while the holds' rounds still run.
        for hold in self.holds.values() {
            hold.hand_off(self).await;
        }
        self.halt();
        let running = self.core.lock().expect("core lock").view.is_some();
        self.step_view_then(view::Input::Leave, || self.in_group.notify_waiters());
        if running {
            // Let the announcements go out.
            self.driver
                .platform()
                .sleep(Duration::from_millis(200))
                .await;
        }
        self.end().await;
    }

    /// Stops every round, listener and hold, without a word to the group.
    pub(super) fn halt(&self) {
        self.driver.stop();
        for task in self.tasks.lock().expect("tasks lock").drain(..) {
            task.abort();
        }
        for hold in self.holds.values() {
            hold.stop();
        }
    }

    /// Closes every link, and ends this start.
    pub(super) async fn end(self: &Arc<Self>) {
        // From here on this start takes no link: each is among these, or
        // refused.
        let links: Vec<_> = {
            let links = self.links.lock().expect("links lock");
            self.over.store(true, Ordering::Relaxed);
            links.values().cloned().collect()
        };
        let closing: Vec<_> = (links.iter().cloned())
            .map(|link| self.driver.run(async move { link.conn.close().await }))
            .collect();
        let closed = self.driver.deadline(Duration::from_secs(3));
        let all = async {
            for link in closing {
                link.join().await;
            }
        };
        let _ = self.driver.within(closed, all).await;
        for link in links {
            link.shut();
        }
        // Nor does it write to its data directory, once the writes under
        // way are done: a later start loads what this one wrote last.
        let mesh = self.clone();
        let _ = self.driver.block(move || mesh.state.close()).await;
    }

    /// Whether this worker has left, and takes no link or frame.
    pub(crate) fn is_over(&self) -> bool {
        self.over.load(Ordering::Relaxed)
    }

    /// Why a worker that has left opens no link.
    pub(super) fn may_dial(&self) -> Result<(), Failure> {
        if self.is_over() {
            let why = "this worker has left its group";
            return Err(Failure::new(FailureKind::Unavailable, why));
        }
        Ok(())
    }
}
