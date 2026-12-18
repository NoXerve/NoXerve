//! A worker that a second process starts while the first still runs it.

use super::*;
use crate::WorkerError;

/// The second start is refused at once, and what the group promises holds
/// on; it succeeds as soon as the first process has crashed, or has shut
/// the worker down.
#[test]
fn a_second_process_starts_a_worker_only_once_the_first_is_over() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group {
            seed,
            world: world.clone(),
            up: Arc::default(),
            ledger: Arc::default(),
        };
        world.run(group.started_twice());
        assert_eq!(world.noise(), Vec::<String>::new(), "seed {seed}");
    }
}

impl Group {
    async fn started_twice(self) {
        for machine in 1..=3 {
            self.start(machine).await;
        }
        for crashes in [true, false] {
            let wait = self.world.draw(3_000);
            self.world.sleep(millis(wait)).await;
            let key = World::key(2);
            let second = self.world.home(2, &key);
            let refused = Worker::builder(SERVICE)
                .key(key)
                .admit_any()
                .listen("quic://127.0.0.1:2")
                .join("quic://127.0.0.1:1")
                .data_dir("data")
                .driver(second.driver())
                .start()
                .await;
            assert!(
                matches!(&refused, Err(WorkerError::Locked(p)) if p.as_os_str() == "data"),
                "{refused:?}"
            );
            if crashes {
                self.crash(2);
            } else {
                self.stop(2).await;
            }
            self.start(2).await;
        }
    }
}
