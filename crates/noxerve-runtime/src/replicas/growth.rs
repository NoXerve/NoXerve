//! The growths of register keys that this worker runs.
//!
//! An operation on a key whose set is too small starts a growth, and waits
//! for it, so that what it stores is as durable as the manifest asks. A
//! growth runs as a task of its own, one at a time for a key: it first
//! looks whether enough workers of the new set are ready to hold it, which
//! one that lost its state is not until it recovered, and changes nothing
//! until then. An operation does not wait that long. Once a round of looks
//! has passed, it runs on the set as it is, and the growth goes on looking.
//!
//! A growth whose old set needs an increment of the key's counter first
//! waits for that until the view shows that the set cannot answer: it then
//! ends, and the operations that wait for it fail, told which members of
//! the set are out of the view.

use tokio::sync::watch;

use super::*;

/// How far a growth is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    /// It runs.
    Runs,
    /// It waits for workers of the new set to recover, and has changed
    /// nothing.
    HeldUp,
    /// It ended: the key's set is known, or this worker stops; or the old
    /// set cannot answer, which the failure says.
    Ended(Option<Failure>),
}

/// A growth that runs, as the operations see it.
#[derive(Clone)]
pub(super) struct Growing {
    stage: watch::Receiver<Stage>,
    /// Where replicas said that a growth under way moves the key, since
    /// this one began.
    told: Arc<Mutex<Option<Vec<WorkerId>>>>,
}

impl Replicas {
    /// Grows register key `k` to `to`, unless a growth of it runs already,
    /// and waits until the growth ended. Returns false if it is held up
    /// instead, and the operation runs on the set as it is; if replicas
    /// `sent` the operation to the growth, that is no way out. Fails as the
    /// growth did, if its old set cannot answer.
    pub(super) async fn grow(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        to: Vec<WorkerId>,
        sent: bool,
        deadline: Deadline,
    ) -> Result<bool, Failure> {
        let mut stage = {
            let mut growths = self.growths.lock().expect("growths lock");
            match growths.get(k) {
                Some(growing) => {
                    if sent {
                        *growing.told.lock().expect("told lock") = Some(to);
                    }
                    growing.stage.clone()
                }
                None => {
                    let (tx, stage) = watch::channel(Stage::Runs);
                    let growing = Growing {
                        stage: stage.clone(),
                        told: Arc::default(),
                    };
                    growths.insert(k.clone(), growing.clone());
                    let (mesh, k) = (mesh.clone(), k.clone());
                    mesh.driver.clone().spawn(async move {
                        let this = &mesh.state;
                        let failed = this.run_growth(&mesh, &k, to, &tx, &growing.told).await;
                        this.growths.lock().expect("growths lock").remove(&k);
                        tx.send_replace(Stage::Ended(failed));
                    });
                    stage
                }
            }
        };
        let done = stage.wait_for(|s| match s {
            Stage::Runs => false,
            Stage::HeldUp => !sent,
            Stage::Ended(_) => true,
        });
        match mesh.driver.within(deadline, done).await {
            Ok(Ok(stage)) => match &*stage {
                Stage::Ended(Some(failure)) => Err(failure.clone()),
                Stage::Ended(None) => Ok(true),
                _ => Ok(false),
            },
            Ok(Err(_)) => Ok(true),
            Err(_) => Err(Failure::new(
                FailureKind::Timeout,
                format!("a growth of the replicas of [state.{}] did not end", k.0),
            )),
        }
    }

    /// Runs a growth of `k` to `to` until it ended. While it is held up,
    /// one to another set replaces it: to the set that replicas are frozen
    /// for, or the one that the view gives now. Whichever has enough workers
    /// that are ready goes on. Gives why it ended, if the old set cannot
    /// answer.
    async fn run_growth(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        mut to: Vec<WorkerId>,
        stage: &watch::Sender<Stage>,
        told: &Mutex<Option<Vec<WorkerId>>>,
    ) -> Option<Failure> {
        loop {
            let set = self.register_set(mesh, &k.0, &k.1);
            let Ok(config) = register::Config::majority(set.iter().copied()) else {
                return None;
            };
            let epoch = match self.fence(mesh, &k.0, &k.1, &config, None).await {
                Ok(epoch) => epoch,
                Err(failure) => return Some(failure),
            };
            #[cfg(test)]
            {
                let now = self.growing[0].fetch_add(1, Ordering::Relaxed) + 1;
                self.growing[1].fetch_max(now, Ordering::Relaxed);
            }
            let end = self
                .drive_growth(mesh, k, config, epoch, to.clone(), stage, told)
                .await;
            #[cfg(test)]
            self.growing[0].fetch_sub(1, Ordering::Relaxed);
            match end {
                Some(Grew::Ended(outcome)) => {
                    self.moved(mesh, k, outcome, &set);
                    return None;
                }
                Some(Grew::Replaced(next)) => to = next,
                None => return None,
            }
        }
    }

    /// Drives one growth. `None` once this worker stops.
    #[allow(clippy::too_many_arguments)]
    async fn drive_growth(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        config: register::Config,
        epoch: u64,
        to: Vec<WorkerId>,
        stage: &watch::Sender<Stage>,
        told: &Mutex<Option<Vec<WorkerId>>>,
    ) -> Option<Grew> {
        let set = config.replicas().to_vec();
        let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let client = (self.me, self.incarnation);
        let (mut op, out) = Operation::grow(client, config, epoch, op_no, to.clone());
        op.set_ranking(self.ranking(mesh, &k.0, &k.1, &set));
        let (tx, mut replies) = mpsc::unbounded_channel();
        self.operations
            .lock()
            .expect("operations lock")
            .insert(op_no, tx.clone());
        self.send_requests(mesh, k, op.config().replicas(), out, &tx);
        let end = loop {
            if let Some(outcome) = op.outcome() {
                break Some(Grew::Ended(outcome.clone()));
            }
            let out = tokio::select! {
                biased;
                reply = replies.recv() => {
                    let Some((from, reply)) = reply else { break None };
                    op.handle(from, reply)
                }
                on = mesh.ticks(RESEND_TICKS) => {
                    if !on {
                        break None;
                    }
                    let out = op.tick();
                    if op.is_held_up() {
                        let other = |next: &Vec<WorkerId>| *next != to;
                        let frozen = told.lock().expect("told lock").take().filter(other);
                        let view = || self.growth(mesh, &k.0, &k.1, &set).filter(other);
                        if let Some(next) = frozen.or_else(view) {
                            stage.send_replace(Stage::HeldUp);
                            break Some(Grew::Replaced(next));
                        }
                    }
                    out
                }
            };
            let now = match op.is_held_up() {
                true => Stage::HeldUp,
                false => Stage::Runs,
            };
            stage.send_if_modified(|s| {
                let changed = *s != now;
                if changed {
                    *s = now;
                }
                changed
            });
            self.send_requests(mesh, k, op.config().replicas(), out, &tx);
        };
        self.operations
            .lock()
            .expect("operations lock")
            .remove(&op_no);
        end
    }
}

impl Replicas {
    /// Notes that this worker's last operation on `key` of `name` completed
    /// on `set`, as if one had.
    #[cfg(test)]
    pub(crate) fn completed_on(&self, name: &str, key: &[u8], set: &[WorkerId]) {
        self.completed(&(name.to_string(), key.to_vec()), set, 0);
    }
}

/// How a growth that was driven ended.
enum Grew {
    /// With this outcome.
    Ended(Outcome<Vec<u8>>),
    /// It changed nothing, and one to this set takes its place.
    Replaced(Vec<WorkerId>),
}
