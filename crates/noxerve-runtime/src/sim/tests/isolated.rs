//! A worker cut off from every other, which then shuts down, as a crash in
//! the challenge tests begins: its leave ends, whoever it cannot reach.

use super::*;

/// The most of the world's time a shutdown takes here: many rounds of
/// membership. A shutdown that waits for nothing it can hear of never ends.
const SHUTDOWN: Duration = Duration::from_secs(120);

/// Starts three workers that serve one register each, with their data
/// directories, each joining through the ones before.
async fn three(world: &World, seed: u64) -> Vec<(u64, Worker)> {
    let mut workers: Vec<(u64, Worker)> = Vec::new();
    for machine in 1..=3 {
        let key = World::key(machine);
        let home = world.home(machine, &key);
        let mut builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir("data")
            .register("count")
            .driver(home.driver());
        for &(other, _) in &workers {
            builder = builder.join(format!("quic://127.0.0.1:{other}"));
        }
        match builder.start().await {
            Ok(worker) => workers.push((machine, worker)),
            Err(e) => panic!("seed {seed}: worker {machine} did not start: {e}"),
        }
    }
    let mut ids: Vec<WorkerId> = workers.iter().map(|(_, w)| w.id()).collect();
    ids.sort_unstable();
    while !workers.iter().all(|(_, w)| w.peers() == ids) {
        world.sleep(millis(100)).await;
    }
    workers
}

/// Each worker writes to its register; then one is cut off from both
/// others, its links broken at once, while it may still write, and is shut
/// down. Its shutdown ends, whatever it cannot reach.
#[test]
fn a_worker_cut_off_from_every_other_shuts_down() {
    let (seeds, usual) = seeds();
    let seeds = if usual { 0..40 } else { seeds };
    for seed in seeds {
        let world = World::new(seed);
        // As the challenge tests' network: a proxy in front of each worker
        // refuses a link across a cut at once.
        world.refuse_across_cuts();
        let w = world.clone();
        world.run(async move {
            let mut workers = three(&w, seed).await;
            for (_, worker) in &workers {
                let count = worker.register("count").unwrap();
                count.put(b"n", &Value::Int(1), vec![]).await.unwrap();
            }
            // Every link may drop just before, as in the counter test.
            if w.draw(2) == 1 {
                w.sever();
                w.sleep(millis(w.draw(200))).await;
            }
            let at = usize::try_from(w.draw(3)).unwrap();
            let (machine, gone) = workers.remove(at);
            // It may be writing as it is cut off.
            if w.draw(2) == 1 {
                let count = gone.register("count").unwrap();
                w.spawn(async move {
                    let _ = count.put(b"n", &Value::Int(2), vec![]).await;
                });
            }
            for &(other, _) in &workers {
                w.cut(machine, other);
                w.break_way(machine, other);
                w.break_way(other, machine);
            }
            let ended = tokio::select! {
                handover = gone.shutdown() => Some(handover),
                () = w.sleep(SHUTDOWN) => None,
            };
            assert!(
                ended.is_some(),
                "seed {seed}: machine {machine}, cut off, did not end its shutdown in {SHUTDOWN:?}"
            );
        });
    }
}
