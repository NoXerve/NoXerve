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
//! No time ends a growth, nor the wait of an operation for it. A growth
//! ends once its outcome is known, once this worker stops, or, in the
//! increment of the key's counter that it may need first, once the view
//! shows that its old set cannot answer. After that it goes on until it
//! ended: what it sealed is installed by it, not left for a later one.
//! An operation waits for it until it ended, or until the view shows that
//! the set its current phase asks cannot answer: the operation then fails,
//! told which members of the set are out of the view.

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
    /// The set that its current phase asks: the old one, and the new one
    /// once it installs.
    asked: watch::Receiver<Vec<WorkerId>>,
}

impl Replicas {
    /// Grows register key `k` to `to`, unless a growth of it runs already,
    /// and waits until the growth ended. Returns false if it is held up
    /// instead, and the operation runs on the set as it is; if replicas
    /// `sent` the operation to the growth, that is no way out. Fails as the
    /// growth did, if its old set cannot answer, and also once the view
    /// shows that the set the growth's current phase asks cannot answer,
    /// while the growth goes on. It waits for events alone: the growth's
    /// end, its being held up, and the view's changes.
    pub(super) async fn grow(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        to: Vec<WorkerId>,
        sent: bool,
    ) -> Result<bool, Failure> {
        let old = self.register_set(mesh, &k.0, &k.1);
        let (mut stage, mut asked) = {
            let mut growths = self.growths.lock().expect("growths lock");
            match growths.get(k) {
                Some(growing) => {
                    if sent {
                        *growing.told.lock().expect("told lock") = Some(to);
                    }
                    (growing.stage.clone(), growing.asked.clone())
                }
                None => {
                    let (tx, stage) = watch::channel(Stage::Runs);
                    let (asks, asked) = watch::channel(old);
                    let growing = Growing {
                        stage: stage.clone(),
                        told: Arc::default(),
                        asked: asked.clone(),
                    };
                    growths.insert(k.clone(), growing.clone());
                    let (mesh, k) = (mesh.clone(), k.clone());
                    mesh.driver.clone().spawn(async move {
                        let this = &mesh.state;
                        let to_ask = (&tx, &asks);
                        let failed = this.run_growth(&mesh, &k, to, to_ask, &growing.told).await;
                        this.growths.lock().expect("growths lock").remove(&k);
                        tx.send_replace(Stage::Ended(failed));
                    });
                    (stage, asked)
                }
            }
        };
        let done = stage.wait_for(|s| match s {
            Stage::Runs => false,
            Stage::HeldUp => !sent,
            Stage::Ended(_) => true,
        });
        let mut done = std::pin::pin!(done);
        let ended = loop {
            let set = asked.borrow_and_update().clone();
            let gone = tokio::select! {
                biased;
                ended = done.as_mut() => break ended.map(|s| s.clone()),
                failure = self.out_of_reach(mesh, &k.0, &set) => return Err(failure),
                changed = asked.changed() => changed.is_err(),
            };
            // The growth's task dropped its end of `asked`: it has ended.
            if gone {
                break done.as_mut().await.map(|s| s.clone());
            }
        };
        match ended {
            Ok(stage) => match stage {
                Stage::Ended(Some(failure)) => Err(failure),
                Stage::Ended(None) => Ok(true),
                _ => Ok(false),
            },
            // The growth's task is gone: this worker stops.
            Err(_) => Ok(true),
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
        (stage, asks): (&watch::Sender<Stage>, &watch::Sender<Vec<WorkerId>>),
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
                .drive_growth(mesh, k, config, epoch, to.clone(), (stage, asks), told)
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

    /// Drives one growth. `None` once this worker stops. No view ends it:
    /// once it sealed, only it installs the new set at once, and a worker
    /// that catches up may wait for that. It tells `asks` the set its
    /// current phase asks, for the operations that wait for it.
    #[allow(clippy::too_many_arguments)]
    async fn drive_growth(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        config: register::Config,
        epoch: u64,
        to: Vec<WorkerId>,
        (stage, asks): (&watch::Sender<Stage>, &watch::Sender<Vec<WorkerId>>),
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
            // The set the current phase must hear: the old one, and the new
            // one once the growth is decided and installs.
            asks.send_if_modified(|asked| {
                let now = op.config().replicas();
                let changed = asked.as_slice() != now;
                if changed {
                    *asked = now.to_vec();
                }
                changed
            });
            // Before the view is read, so that a change in between is not
            // missed.
            let viewed = self.viewed.notified();
            let mut viewed = std::pin::pin!(viewed);
            viewed.as_mut().enable();
            // The workers of the new set that cannot answer now, out of
            // this worker's view or its reach, count as unable to hold it:
            // the view's change and membership's verdicts end a look's wait
            // for them, not a round.
            let away: Vec<WorkerId> = mesh
                .with_membership(|m| {
                    to.iter()
                        .copied()
                        .filter(|&w| w != self.me && m.is_out_of_reach(w))
                        .collect()
                })
                .unwrap_or_default();
            op.away(away);
            if op.is_held_up() {
                let other = |next: &Vec<WorkerId>| *next != to;
                let frozen = told.lock().expect("told lock").take().filter(other);
                let view = || self.growth(mesh, &k.0, &k.1, &set).filter(other);
                if let Some(next) = frozen.or_else(view) {
                    stage.send_replace(Stage::HeldUp);
                    break Some(Grew::Replaced(next));
                }
            }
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
                    op.tick()
                }
                () = viewed.as_mut() => Vec::new(),
            };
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
