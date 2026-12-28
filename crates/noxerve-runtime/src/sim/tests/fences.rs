//! A growth whose old set cannot answer: in the increment of the key's
//! epoch counter that it needs first, the growth ends once the view shows
//! that the set cannot answer; in its looks, the operations that wait for
//! it stop waiting then, and the growth goes on; once a round of looks
//! held it up, they run on the set as it is, and end the same way. Either
//! way they are told whom it waited for. No time ends either.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::Failure;
use crate::wire::{Frame, RegisterRequest, StateFrame, StateMessage};

/// What worker 1 holds back from worker 2 in [`Group::fence_out_of_view`].
#[derive(Clone, Copy, Debug)]
enum Held {
    /// The increment of the key's counter that the growth needs first.
    Increment,
    /// The growth's look, once no increment is needed.
    Look,
}

impl Group {
    /// Workers 1 and 2 use a key, which is then on the two of them, and
    /// worker 3 joins. With [`Held::Increment`], worker 1's last operation
    /// on the key completed on another set, so a growth of the key needs an
    /// increment of its counter on the two first. Worker 1 writes the key,
    /// and what `held` names does not reach worker 2, which then crashes:
    /// the growth waits for it until worker 2 is out of worker 1's view. A
    /// worker that leaves on purpose would grow the key to worker 3 first,
    /// as it hands its keys over. Gives
    /// how the write failed, worker 2, and how far apart in time the write
    /// failed and worker 1 saw worker 2 leave.
    async fn fence_out_of_view(self, held_back: Held) -> (Failure, WorkerId, Duration) {
        let (world, seed) = (&self.world, self.seed);
        self.start_stored(1).await;
        self.start_stored(2).await;
        self.see(&[1, 2], 2).await;
        let (one, two) = (self.worker(1).unwrap(), self.worker(2).unwrap());
        let two_id = two.id();
        let marks = one.register("marks").unwrap();
        marks.put(b"k", &Value::Int(1), vec![]).await.unwrap();
        let set = one.mesh().state.replica_of("marks", b"k").unwrap();
        assert_eq!(set.set().len(), 2, "seed {seed}");
        let three = self.start_stored(3).await;
        self.see(&[1, 2, 3], 3).await;
        self.until("3 caught up", || !three.is_catching_up()).await;
        if let Held::Increment = held_back {
            one.mesh().state.completed_on("marks", b"k", &[three.id()]);
        }

        // What worker 1 sends worker 2 waits from the first frame held on.
        let held = Arc::new(AtomicBool::new(false));
        world.hold({
            let held = held.clone();
            move |from, to, frame| {
                let Frame::State(StateFrame { message, .. }) = frame else {
                    return false;
                };
                let named = match (held_back, message) {
                    (Held::Increment, StateMessage::EpochRequest { .. }) => true,
                    (Held::Look, StateMessage::RegisterRequest { request, .. }) => {
                        matches!(request, RegisterRequest::Freeze { .. })
                    }
                    _ => false,
                };
                let holds = (from, to) == (1, 2) && named;
                if holds {
                    held.store(true, Ordering::Relaxed);
                }
                holds
            }
        });
        // When worker 1 sees worker 2 gone.
        let left = Arc::new(Mutex::new(None));
        world.look({
            let (one, world, left) = (one.clone(), world.clone(), left.clone());
            move || {
                let mut left = left.lock().unwrap();
                if left.is_none() && !one.peers().contains(&two_id) {
                    *left = Some(world.now());
                }
            }
        });
        let put = Arc::new(Mutex::new(None));
        world.spawn({
            let (world, put) = (world.clone(), put.clone());
            async move {
                let written = marks.put(b"k", &Value::Int(2), vec![]).await;
                *put.lock().unwrap() = Some((written, world.now()));
            }
        });
        self.until("the frame held is sent", || held.load(Ordering::Relaxed))
            .await;
        drop(two);
        self.crash(2);
        self.until("the write ended", || put.lock().unwrap().is_some())
            .await;
        let (written, failed) = put.lock().unwrap().take().unwrap();
        let failure = written.expect_err("a write without a majority of the key's set");
        let left = left.lock().unwrap();
        let left = left.unwrap_or_else(|| panic!("seed {seed}: worker 2 left the view: {failure}"));
        (failure, two_id, failed.abs_diff(left))
    }
}

/// The increment of a growth ends when the view shows its set cannot
/// answer, not at a deadline, and the write that waited for the growth
/// fails then, naming the member out of the view.
#[test]
fn a_growth_whose_set_left_the_view_ends_naming_who_left() {
    left_the_view(Held::Increment);
}

/// So does the wait for a growth that needs no increment, as it looks:
/// the write that waits for it, or that runs on the set as it is once a
/// round of looks held the growth up, ends on the view, not at a deadline.
#[test]
fn a_wait_for_a_growth_that_looks_at_a_set_that_left_the_view_ends_naming_who_left() {
    left_the_view(Held::Look);
}

fn left_the_view(held: Held) {
    for seed in 0..2 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let (failure, two, apart) = world.run(group.fence_out_of_view(held));
        assert_eq!(
            failure.kind,
            FailureKind::Unavailable,
            "seed {seed}, {held:?}: {failure}"
        );
        let named = format!("workers {:?} are out of this worker's view", [two]);
        assert!(failure.message.contains(&named), "seed {seed}: {failure}");
        assert!(
            apart < millis(100),
            "seed {seed}: {apart:?} from when it left"
        );
    }
}
