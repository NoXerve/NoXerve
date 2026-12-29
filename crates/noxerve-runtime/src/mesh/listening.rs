//! Where a worker's mesh listens: the tasks that accept on its
//! listeners, and their release once its start ends.

use super::*;
use crate::driver::Running;

/// A task that accepts on a listener, with what stops it.
pub(super) type Accepting = (oneshot::Sender<()>, Running<Box<dyn Listener>>);

impl Mesh {
    /// Accepts on each of `listeners` until this start ends. Each task
    /// gives its listener back once stopped, for [`unlisten`](Self::unlisten).
    pub(super) fn accept_on(self: &Arc<Self>, listeners: Vec<Box<dyn Listener>>) {
        for listener in listeners {
            let mesh = Arc::downgrade(self);
            let (stop, mut stopped) = oneshot::channel::<()>();
            let task = self.driver.run(async move {
                loop {
                    let accepted = tokio::select! {
                        biased;
                        _ = &mut stopped => break,
                        accepted = listener.accept() => accepted,
                    };
                    let Some(m) = mesh.upgrade() else { break };
                    match accepted {
                        // A dial that hangs (tests only) is held open until
                        // the dialer ends it: ended here first, it could
                        // fail the dial before it hangs.
                        Ok(conn) if !m.driver.stopped() && m.hangs_direct(&conn.peer_id()) => {
                            m.driver
                                .spawn(async move { while let Ok(Some(_)) = conn.recv().await {} });
                        }
                        // A worker that leaves takes no new link. The peer
                        // hears at once that it closed, before any hello, so
                        // its dial fails as one not answered now, and the
                        // address does not count as unreachable.
                        Ok(conn) if m.driver.stopped() || m.refuses_direct(&conn.peer_id()) => {
                            conn.abort();
                        }
                        Ok(conn) => {
                            m.accept(conn);
                        }
                        Err(LinkError::Closed) => break,
                        Err(_) => {}
                    }
                }
                listener
            });
            self.listening
                .lock()
                .expect("listening lock")
                .push((stop, task));
        }
    }

    /// Stops listening, and returns once every address this start
    /// listened on is free. A dial there finds nobody from then on, and a
    /// later start may listen there.
    pub(super) async fn unlisten(&self) {
        let listening = std::mem::take(&mut *self.listening.lock().expect("listening lock"));
        let mut listeners = Vec::new();
        for (stop, task) in listening {
            drop(stop);
            listeners.extend(task.join().await);
        }
        joining::release(&self.driver, listeners).await;
    }
}
