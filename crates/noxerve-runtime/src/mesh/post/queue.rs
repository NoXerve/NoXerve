//! The frames to a worker that wait for a link to it. While no link to it
//! is open, a frame waits in one queue for that worker, in order, and one
//! task sends what waits there as a link opens. A frame that waits is data
//! and not a task, and nothing wakes it before the outcome of the open it
//! waits for. While frames to a worker wait, every frame to it waits
//! behind them. A frame sent from a task that no link took is counted, and
//! its sender hears of it if it asked to.

use std::collections::VecDeque;

use super::*;

/// The frames that wait for a link, by the worker they go to. A worker is
/// here while the task that sends to it runs, under that task's number.
#[derive(Default)]
pub(crate) struct Queues {
    queues: Mutex<BTreeMap<WorkerId, Queue>>,
    tasks: AtomicU64,
    /// The frames sent from a task that no link took, in all.
    unsent: AtomicU64,
    /// The most frames that waited for a link to one worker at once
    /// (tests only).
    #[cfg(test)]
    pub(crate) most: AtomicUsize,
}

/// The frames that wait for a link to one worker, oldest first, and the
/// number of the task that sends them.
struct Queue {
    task: u64,
    frames: VecDeque<Queued>,
}

/// A frame to send, with what to do if no link takes it.
pub(super) struct Queued {
    pub(super) frame: Frame,
    pub(super) failed: Option<Failed>,
    /// Whether tests keep it if no link takes it, as the costs count.
    #[cfg(test)]
    pub(super) kept: bool,
}

impl Queues {
    /// How many frames sent from a task no link took (tests only).
    #[cfg(test)]
    pub(crate) fn unsent(&self) -> u64 {
        self.unsent.load(Ordering::Relaxed)
    }

    /// No link took a frame sent from a task.
    fn not_sent(&self) {
        self.unsent.fetch_add(1, Ordering::Relaxed);
    }

    /// Whether frames to `to` wait, or one is under way.
    pub(super) fn waits(&self, to: WorkerId) -> bool {
        self.queues.lock().expect("queues lock").contains_key(&to)
    }

    /// Lets `queued` wait for a link to `to`. If it is the first to wait,
    /// the caller is to send what waits, as the task of the number given.
    fn add(&self, to: WorkerId, queued: Queued) -> Option<u64> {
        let mut queues = self.queues.lock().expect("queues lock");
        if let Some(queue) = queues.get_mut(&to) {
            queue.frames.push_back(queued);
            #[cfg(test)]
            self.most.fetch_max(queue.frames.len(), Ordering::Relaxed);
            return None;
        }
        let task = self.tasks.fetch_add(1, Ordering::Relaxed);
        let frames = VecDeque::from([queued]);
        queues.insert(to, Queue { task, frames });
        #[cfg(test)]
        self.most.fetch_max(1, Ordering::Relaxed);
        Some(task)
    }

    /// The oldest frame that waits for a link to `to`. If none does, the
    /// task that sends to `to` ends, as `to` is no longer here, and the
    /// next frame to it begins anew.
    fn next(&self, to: WorkerId) -> Option<Queued> {
        let mut queues = self.queues.lock().expect("queues lock");
        let queue = queues.get_mut(&to)?;
        let Some(queued) = queue.frames.pop_front() else {
            queues.remove(&to);
            return None;
        };
        Some(queued)
    }

    /// Every frame that waits for a link to `to`.
    fn take(&self, to: WorkerId) -> Vec<Queued> {
        let mut queues = self.queues.lock().expect("queues lock");
        let Some(queue) = queues.get_mut(&to) else {
            return Vec::new();
        };
        queue.frames.drain(..).collect()
    }

    /// Ends the queue for `to` that task `task` sends, if it still stands,
    /// with every frame that waits there.
    fn end(&self, to: WorkerId, task: u64) -> Vec<Queued> {
        let mut queues = self.queues.lock().expect("queues lock");
        if queues.get(&to).is_none_or(|q| q.task != task) {
            return Vec::new();
        }
        let queue = queues.remove(&to).expect("the queue just found");
        queue.frames.into_iter().collect()
    }
}

/// The task that sends to one worker what waits for a link to it. If it
/// stops before it ends, as the worker stops, the queue ends with it. No
/// link takes the frame it was sending or any that waited. Each is counted,
/// as every frame sent from a task that no link took is, and nothing else
/// runs for it as the task stops.
struct Sending<'a> {
    mesh: &'a Mesh,
    to: WorkerId,
    task: u64,
    held: Option<Queued>,
}

impl Drop for Sending<'_> {
    fn drop(&mut self) {
        let left = self.mesh.queued.end(self.to, self.task);
        for _ in self.held.take().into_iter().chain(left) {
            self.mesh.queued.not_sent();
        }
    }
}

impl Mesh {
    /// Sends `queued` to worker `to`, from a task. It goes over the link
    /// that refused it as it closed, if one did, through the next that
    /// opens. Else it goes at once over the pooled link if no frame to
    /// `to` waits, and after those that wait if any does or no link is
    /// open.
    pub(super) async fn send_or_queue(
        self: &Arc<Self>,
        to: WorkerId,
        queued: Queued,
        refused: Option<(Failure, Arc<Link>)>,
    ) {
        let (why, link) = match refused {
            Some(refused) => refused,
            None => {
                let pooled = if self.queued.waits(to) {
                    None
                } else {
                    self.pool.lock().expect("pool lock").open(to)
                };
                let Some(link) = pooled else {
                    if let Some(task) = self.queued.add(to, queued) {
                        self.send_queued(to, task).await;
                    }
                    return;
                };
                match link.post(&queued.frame) {
                    Ok(()) => return self.sent(&queued.frame, &link),
                    Err(why) => (why, link),
                }
            }
        };
        match follow(&queued.frame, why, link, || self.member_link(to)).await {
            Ok(took) => self.sent(&queued.frame, &took),
            Err(_) => self.not_sent(queued),
        }
    }

    /// Sends the frames that wait for a link to `to`, oldest first, until
    /// none does, as the task numbered `task`. Each goes on the link
    /// [`Mesh::member_link`] gives, which every frame that waits meanwhile
    /// shares. If none opens, no link takes any frame that waited for it,
    /// and the next frame waits for a new one.
    async fn send_queued(self: &Arc<Self>, to: WorkerId, task: u64) {
        let mut sending = Sending {
            mesh: self,
            to,
            task,
            held: None,
        };
        while let Some(queued) = self.queued.next(to) {
            sending.held = Some(queued);
            let link = match self.member_link(to).await {
                Ok(link) => link,
                Err(_) => {
                    let lost = sending.held.take().into_iter();
                    for queued in lost.chain(self.queued.take(to)) {
                        self.not_sent(queued);
                    }
                    continue;
                }
            };
            let frame = &sending.held.as_ref().expect("the frame it sends").frame;
            let sent = match link.post(frame) {
                Ok(()) => Ok(link),
                Err(why) => follow(frame, why, link, || self.member_link(to)).await,
            };
            let queued = sending.held.take().expect("the frame it sends");
            match sent {
                Ok(took) => self.sent(&queued.frame, &took),
                Err(_) => self.not_sent(queued),
            }
        }
    }

    /// `frame` went on `link`.
    fn sent(&self, _frame: &Frame, _link: &Link) {
        #[cfg(test)]
        self.sent_hold(_frame, _link);
    }

    /// No link took `queued`. It is counted, as every frame sent from a
    /// task that no link took is, and its sender hears of it if it asked
    /// to.
    fn not_sent(&self, queued: Queued) {
        self.queued.not_sent();
        #[cfg(test)]
        if queued.kept {
            (self.undelivered.lock().expect("undelivered lock")).push(queued.frame);
        }
        if let Some(failed) = queued.failed {
            failed();
        }
    }
}
