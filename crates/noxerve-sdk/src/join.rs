//! What [`join!`](crate::join) runs: a fixed number of tasks, each in its
//! own slot, polled together until all have their results or one fails.

use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::task::{Context, Poll};

use crate::Error;

/// One task of a `join!`, whose value is `T`: running, or done.
pub enum Slot<T, F> {
    /// Still running.
    Running(Pin<Box<F>>),
    /// Done, with its value until it is taken.
    Done(Option<T>),
}

impl<T, F: Future<Output = Result<T, Error>>> Slot<T, F> {
    /// The slot of `task`, which has not run yet.
    pub fn new<I: IntoFuture<IntoFuture = F>>(task: I) -> Self {
        Slot::Running(Box::pin(task.into_future()))
    }

    /// Polls the task if it still runs. Ready with `Ok` once it is done,
    /// and with its error if it failed.
    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        if let Slot::Running(task) = self {
            match task.as_mut().poll(cx) {
                Poll::Ready(Ok(value)) => *self = Slot::Done(Some(value)),
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            }
        }
        Poll::Ready(Ok(()))
    }

    /// The task's value, once it is done.
    fn take(&mut self) -> T {
        match self {
            Slot::Done(value) => value.take().expect("a joined task is taken once"),
            Slot::Running(_) => unreachable!("joined tasks are taken once all are done"),
        }
    }
}

/// A tuple of [`Slot`]s, which `join!` polls together.
pub trait Join {
    /// The tuple of the tasks' values.
    type Output;

    /// Polls every task that still runs. Ready with the first failure, or
    /// with `Ok` once every task is done; the tasks still running when one
    /// fails are dropped with the tuple, which cancels their calls.
    fn poll_all(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>>;

    /// The values, once every task is done.
    fn take(self) -> Self::Output;
}

macro_rules! joins {
    ($(($($t:ident $f:ident $i:tt),+))*) => {$(
        impl<$($t, $f: Future<Output = Result<$t, Error>>),+> Join for ($(Slot<$t, $f>,)+) {
            type Output = ($($t,)+);

            fn poll_all(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
                let mut pending = false;
                $(
                    match self.$i.poll(cx) {
                        Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                        Poll::Ready(Ok(())) => {}
                        Poll::Pending => pending = true,
                    }
                )+
                if pending { Poll::Pending } else { Poll::Ready(Ok(())) }
            }

            fn take(mut self) -> Self::Output {
                ($(self.$i.take(),)+)
            }
        }
    )*};
}
joins! {
    (A FA 0)
    (A FA 0, B FB 1)
    (A FA 0, B FB 1, C FC 2)
    (A FA 0, B FB 1, C FC 2, D FD 3)
    (A FA 0, B FB 1, C FC 2, D FD 3, E FE 4)
    (A FA 0, B FB 1, C FC 2, D FD 3, E FE 4, F FF 5)
    (A FA 0, B FB 1, C FC 2, D FD 3, E FE 4, F FF 5, G FG 6)
    (A FA 0, B FB 1, C FC 2, D FD 3, E FE 4, F FF 5, G FG 6, H FH 7)
    (A FA 0, B FB 1, C FC 2, D FD 3, E FE 4, F FF 5, G FG 6, H FH 7, I FI 8)
    (A FA 0, B FB 1, C FC 2, D FD 3, E FE 4, F FF 5, G FG 6, H FH 7, I FI 8, J FJ 9)
    (A FA 0, B FB 1, C FC 2, D FD 3, E FE 4, F FF 5, G FG 6, H FH 7, I FI 8, J FJ 9, K FK 10)
    (A FA 0, B FB 1, C FC 2, D FD 3, E FE 4, F FF 5, G FG 6, H FH 7, I FI 8, J FJ 9, K FK 10, L FL 11)
}
