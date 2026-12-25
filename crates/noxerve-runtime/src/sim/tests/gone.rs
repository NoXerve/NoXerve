//! A worker that has left its group while its process goes on.

use super::*;

/// A worker that was shut down does nothing more, though its process goes
/// on and a program keeps using its handle, and its machine's next worker
/// is heard in its place. Every write it was told done stays in the group.
/// Each shutdown the plan drew happened, and the seeds drew some.
#[test]
fn a_worker_that_was_shut_down_is_silent() {
    let mut drawn = 0;
    let (seeds, usual) = seeds();
    let seeds = if usual { 0..10 } else { seeds };
    for seed in seeds {
        let Ended {
            ledger,
            sum,
            noise,
            stops,
            ..
        } = run(
            seed,
            Plan {
                stops: true,
                ..Plan::default()
            },
        );
        check(seed, &ledger, sum);
        let some = &noise[..noise.len().min(5)];
        assert!(
            noise.is_empty(),
            "seed {seed}: {} times: {some:#?}",
            noise.len()
        );
        assert_eq!(ledger.stopped, stops, "seed {seed}: shutdowns");
        drawn += stops;
    }
    assert!(!usual || drawn > 0, "the seeds drew no shutdown");
}

/// What a worker was before it left stays with it: it answers no request
/// for a register, a hold's vote, a blob or a call, and changes no file of
/// its data directory, though its program uses every object through the
/// handle it kept and the others ask for the same objects.
#[test]
fn a_worker_that_has_left_answers_nothing() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.leaves_one());
        let mut kinds: BTreeMap<String, u32> = BTreeMap::new();
        for noise in world.noise() {
            *kinds.entry(kind_of(&noise)).or_default() += 1;
        }
        assert!(kinds.is_empty(), "seed {seed}: {kinds:#?}");
    }
}

/// What a line of the noise is about: the kind of frame, and of what is in
/// it, or the file.
fn kind_of(noise: &str) -> String {
    let what = noise.split(" machine 2 ").last().unwrap_or(noise);
    let kind = what.split([' ', '(']).take(2).collect::<Vec<_>>().join(" ");
    let inner = what.split("message: ").nth(1).unwrap_or("");
    let inner: String = inner.chars().take_while(|c| c.is_alphanumeric()).collect();
    format!("{kind} {inner}").trim_end().to_string()
}

impl Group {
    async fn leaves_one(self) {
        let world = &self.world;
        for machine in 1..=3 {
            self.start(machine).await;
        }
        let workers: Vec<Worker> = (1..=3).filter_map(|m| self.worker(m)).collect();
        let all = || workers.iter().all(|w| w.peers().len() == 3);
        self.until("every worker sees every other", all).await;

        // It keeps a register, votes for a hold and keeps a blob.
        let [one, gone, three] = &workers[..] else {
            unreachable!("three workers");
        };
        let value = Value::Text("before".into());
        let marks = one.register("marks").unwrap();
        marks.put(b"k", &value, vec![]).await.unwrap();
        let lead = one.hold("lead").unwrap();
        lead.acquire().await.unwrap();
        lead.release().await.unwrap();
        let blob = (one.blob("files").unwrap().put(b"some bytes").await)
            .unwrap()
            .id();
        world.sleep(millis(1_000)).await;

        let to = gone.id();
        let _ = self.stop(2).await;
        for round in 0..3 {
            for worker in [gone, one, three] {
                self.uses(worker, to, blob);
            }
            world.sleep(millis(500 + 1_000 * round)).await;
        }
        world.sleep(millis(6_000)).await;
    }

    /// `worker` uses every object at once, and calls `to`.
    fn uses(&self, worker: &Worker, to: WorkerId, blob: BlobId) {
        let value = Value::Text(format!("by {}", worker.id()));
        let spawn = |task: BoxFuture<'static, ()>| self.world.spawn(task);
        let (w, v) = (worker.clone(), value.clone());
        spawn(Box::pin(async move {
            let _ = w.register("marks").unwrap().get(b"k").await;
            let _ = w.register("marks").unwrap().put(b"k", &v, vec![]).await;
        }));
        let (w, v) = (worker.clone(), value.clone());
        spawn(Box::pin(async move {
            let _ = w.map("notes").unwrap().put(b"k", &v, vec![]).await;
        }));
        let w = worker.clone();
        spawn(Box::pin(async move {
            let lead = w.hold("lead").unwrap();
            if lead.try_acquire().await.is_ok() {
                let _ = lead.release().await;
            }
        }));
        let w = worker.clone();
        spawn(Box::pin(async move {
            let files = w.blob("files").unwrap();
            let _ = files.get(blob).await;
            let _ = files.put(format!("more of {}", w.id()).as_bytes()).await;
        }));
        let w = worker.clone();
        spawn(Box::pin(async move {
            let _ = w.call(to, "w.echo", vec![value.clone()], vec![]).await;
            let _ = w.call_key(b"k", "w.once", vec![value], vec![]).await;
        }));
    }
}
