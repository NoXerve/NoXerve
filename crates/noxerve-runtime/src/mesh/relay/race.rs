//! The candidates of one open, in turn, and side by side while a hop holds
//! one (docs/protocol.md, section 9.8, "Giving up"). An open waits on each
//! candidate until it answers. A hop that has not heard of an end of the
//! stream yet holds the open until its view holds it, and says so with
//! `relay-held`. That is the event on which the open goes on to its next
//! candidate, while the one held stays open and may still answer. The
//! first that opens is taken, and the rest are given up as they drop, each
//! with `relay-close`. A held open counts within the open's limits of
//! streams and dials as any other.

use std::future::Future;
use std::pin::Pin;
use std::task::Poll;

use tokio::sync::oneshot;

use noxerve_placement::WorkerId;

/// The opens of one attempt under way, the one it waits on and those a
/// hop holds.
pub(super) struct Race<'a, T> {
    under_way: Vec<Run<'a, T>>,
    /// The candidate it waits on, and the notice that a hop holds its open.
    current: Option<(u64, Option<oneshot::Receiver<()>>)>,
    next: u64,
}

struct Run<'a, T> {
    id: u64,
    relay: WorkerId,
    /// A hop holds it, as it said.
    held: bool,
    work: Pin<Box<dyn Future<Output = T> + Send + 'a>>,
}

/// What came next of a [`Race`].
pub(super) enum Step<T> {
    /// A hop holds the open the attempt waited on, so it may go on to its
    /// next candidate.
    Held,
    /// The open through `relay` ended with `T`; `held` if a hop held it
    /// before.
    Done { relay: WorkerId, held: bool, got: T },
}

impl<'a, T> Race<'a, T> {
    pub(super) fn new() -> Self {
        Race {
            under_way: Vec::new(),
            current: None,
            next: 0,
        }
    }

    /// Whether it waits on no candidate, so that the next may start.
    pub(super) fn free(&self) -> bool {
        self.current.is_none()
    }

    /// Whether no open is under way, held or not.
    pub(super) fn is_empty(&self) -> bool {
        self.under_way.is_empty()
    }

    /// Starts the open through `relay`, and waits on it; `held` hears that
    /// a hop holds it.
    pub(super) fn start(
        &mut self,
        relay: WorkerId,
        work: impl Future<Output = T> + Send + 'a,
        held: oneshot::Receiver<()>,
    ) {
        self.next += 1;
        let id = self.next;
        self.under_way.push(Run {
            id,
            relay,
            held: false,
            work: Box::pin(work),
        });
        self.current = Some((id, Some(held)));
    }

    /// The next thing that comes, as the open it waits on is held or an open
    /// ended. Pending for good if none is under way.
    pub(super) async fn next(&mut self) -> Step<T> {
        std::future::poll_fn(|cx| {
            if let Some((id, notice)) = self.current.as_mut()
                && let Some(rx) = notice.as_mut()
            {
                match Pin::new(rx).poll(cx) {
                    Poll::Ready(Ok(())) => {
                        let id = *id;
                        self.current = None;
                        if let Some(run) = self.under_way.iter_mut().find(|r| r.id == id) {
                            run.held = true;
                        }
                        return Poll::Ready(Step::Held);
                    }
                    // The open ended with no notice, and its end comes below.
                    Poll::Ready(Err(_)) => *notice = None,
                    Poll::Pending => {}
                }
            }
            for i in 0..self.under_way.len() {
                if let Poll::Ready(got) = self.under_way[i].work.as_mut().poll(cx) {
                    let run = self.under_way.swap_remove(i);
                    if self.current.as_ref().is_some_and(|(id, _)| *id == run.id) {
                        self.current = None;
                    }
                    return Poll::Ready(Step::Done {
                        relay: run.relay,
                        held: run.held,
                        got,
                    });
                }
            }
            Poll::Pending
        })
        .await
    }
}
