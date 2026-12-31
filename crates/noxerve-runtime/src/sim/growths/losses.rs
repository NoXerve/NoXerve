//! Workers that lose their data directories, as often as the bound allows:
//! one at a time, and the next only once every worker is restored. Every
//! second start without state crashes as it catches up, and starts again
//! with what it stored until then. Meanwhile links break, what goes one way waits, and other workers crash
//! and come back with their state. No addition told done is missing from a
//! read, and no epoch of a hold is held twice.

use tokio::sync::watch;

use super::*;
use crate::hold::{HoldError, HoldEvent};
use crate::{Event, JoinError, WorkerError};

/// How long the faults last.
const TIME: u64 = 40_000;

/// What befell a group besides its keys.
#[derive(Clone)]
struct Losses {
    group: Group,
    /// The data directory of each machine.
    dirs: Arc<Mutex<BTreeMap<u64, String>>>,
    /// Who held each epoch: the machine, and how often it had started.
    held: Arc<Mutex<BTreeMap<u64, (u64, u64)>>>,
    /// How often each machine has started.
    starts: Arc<Mutex<BTreeMap<u64, u64>>>,
    /// What a program was told that only a person ends: a start that was
    /// superseded, or a hold whose first set is dead.
    told: Arc<watch::Sender<Option<String>>>,
    /// When the group was last disturbed: a worker started or crashed, or
    /// a way between two stopped carrying frames for a while.
    calm: Arc<watch::Sender<Duration>>,
}

/// The ticks within which a worker that lost its state is restored once
/// the group is calm, with `replicas` replicas a key: the bound of the
/// protocol (docs/protocol.md, section 7, "A bound in rounds"), with a
/// frame carried within one tick, as the simulated links do.
fn restore_bound(replicas: u64) -> u64 {
    use crate::machines::view::ROUND_TICKS;
    use crate::replicas::{RESEND_TICKS, resolve::AT_ONCE};
    // A failed dial is tried again from the next membership round.
    let (round, link, resend, frame) = (ROUND_TICKS, ROUND_TICKS, RESEND_TICKS, 1);
    let read = resend + 2 * frame;
    let join = u64::from(noxerve_membership::Config::default().join_rounds) * round;
    let keys = KEYS.div_ceil(AT_ONCE as u64) * (replicas + 1) * read;
    let hold = (ALL + 1) * read;
    (join + link + 2 * frame) + 3 * round + (resend + link + 2 * frame) + keys + hold
}

/// What a run met.
#[derive(Debug, Default)]
struct Met {
    /// Data directories lost, and those lost while another worker crashed
    /// before all were restored.
    lost: u64,
    crossed: u64,
    /// Starts without state, and the workers that crashed while they
    /// caught up.
    fresh: u64,
    cut: u64,
    /// Faults not taken, as no other worker of the group was out of limbo.
    refused: u64,
    /// Additions told done, and epochs held.
    done: i64,
    epochs: usize,
}

impl Losses {
    fn new(group: Group) -> Self {
        Self {
            group,
            dirs: Arc::default(),
            held: Arc::default(),
            starts: Arc::default(),
            told: Arc::new(watch::channel(None).0),
            calm: Arc::new(watch::channel(Duration::ZERO).0),
        }
    }

    /// Starts a machine with the data directory that it has, or with an
    /// empty one, and runs its programs until the faults end.
    async fn start(&self, machine: u64, empty: bool, time: (Duration, Duration)) {
        let start = {
            let mut starts = self.starts.lock().unwrap();
            let n = starts.entry(machine).or_default();
            *n += 1;
            *n
        };
        let dir = {
            let mut dirs = self.dirs.lock().unwrap();
            let dir = dirs.entry(machine).or_insert_with(|| "data".to_string());
            if empty {
                *dir = format!("data-{start}");
            }
            dir.clone()
        };
        let mut started = Ok(());
        self.joined(machine, async {
            started = self.group.start_or(machine, &dir).await;
        })
        .await;
        if let Err(e) = started {
            self.fail(&format!("machine {machine} has not joined: {e}"));
        }
        self.disturbed(Duration::ZERO);
        self.group.programs(machine, time);
        let (home, worker) = self.group.up.lock().unwrap()[&machine].clone();
        let hold = worker.hold("lead").unwrap();
        let (mut events, all) = (worker.events(), self.clone());
        home.driver().spawn(async move {
            while let Ok(event) = events.recv().await {
                if let Event::Superseded { .. } = event {
                    all.told(format!("machine {machine} is superseded"));
                }
            }
        });
        let (mut news, all) = (hold.watch(), self.clone());
        home.driver().spawn(async move {
            while let Ok(event) = news.recv().await {
                if let HoldEvent::Held(token) = event {
                    let me = (machine, start);
                    let was = all.held.lock().unwrap().insert(token.epoch, me);
                    all.group
                        .befell(&format!("{me:?} holds epoch {}", token.epoch));
                    if let Some(other) = was.filter(|o| *o != me) {
                        all.fail(&format!("{other:?} held epoch {} too", token.epoch));
                    }
                }
            }
        });
        let (world, all) = (self.group.world.clone(), self.clone());
        home.driver().spawn(async move {
            while world.now() < time.1 {
                world.sleep(millis(world.draw(1_500))).await;
                match hold.acquire().await {
                    Ok(_) => {
                        world.sleep(millis(world.draw(800))).await;
                        let _ = hold.release().await;
                    }
                    Err(e @ HoldError::FirstSets) => all.told(format!("machine {machine}: {e}")),
                    Err(_) => {}
                }
            }
            let _ = hold.release().await;
        });
    }

    fn fail(&self, what: &str) -> ! {
        for line in self.group.log.lock().unwrap().iter() {
            eprintln!("{line}");
        }
        for (m, w) in self.group.workers() {
            eprintln!(
                "{m} ({}): catching up {}, unresolved {}, unheard {:?}, sees {:?}",
                w.id(),
                w.is_catching_up(),
                w.unresolved(),
                w.unheard(),
                w.peers()
            );
            for open in w.mesh().state.open(w.mesh()) {
                eprintln!("  {open}");
            }
        }
        panic!(
            "seed {}, {:?}: {what}",
            self.group.seed,
            self.group.world.now()
        );
    }

    /// Keeps what a program was told that only a person ends.
    fn told(&self, what: String) {
        self.group.befell(&what);
        self.told
            .send_if_modified(|told| told.replace(what).is_none());
    }

    /// Notes that the group is disturbed until `lasting` from now.
    fn disturbed(&self, lasting: Duration) {
        let until = self.group.world.now() + lasting;
        self.calm.send_if_modified(|calm| {
            let later = until > *calm;
            *calm = (*calm).max(until);
            later
        });
    }

    /// Waits until every worker is up, in every view, and restored; fails
    /// once a program is told what only a person ends, or once a worker is
    /// not restored within the protocol's bound after the group was last
    /// disturbed. Workers crash only between these waits.
    async fn restored(&self, size: u64) {
        self.group.whole(size).await;
        let ticks = restore_bound(self.group.replicas as u64);
        let bound = crate::machines::pacer::PACE * u32::try_from(ticks).expect("a bound");
        let (mut told, mut calm) = (self.told.subscribe(), self.calm.subscribe());
        for (machine, worker) in self.group.workers() {
            loop {
                let due = *calm.borrow_and_update() + bound;
                let wait = due.saturating_sub(self.group.world.now());
                tokio::select! {
                    () = worker.restored() => break,
                    Ok(why) = told.wait_for(Option::is_some) => {
                        let why = why.clone().unwrap_or_default();
                        self.fail(&format!("machine {machine} is not restored: {why}"));
                    }
                    Ok(()) = calm.changed() => {}
                    () = self.group.world.sleep(wait) => self.fail(&format!(
                        "machine {machine} is not restored {ticks} ticks after the group was \
                         last disturbed, the protocol's bound"
                    )),
                }
            }
        }
    }

    /// Waits for a start of `machine` to join; fails once it has not joined
    /// within the protocol's bound after the group was last disturbed, as
    /// [`restored`](Self::restored) does, so that a join that nobody ends
    /// fails the run, which would otherwise wait for ever.
    async fn joined(&self, machine: u64, start: impl Future<Output = ()>) {
        let ticks = restore_bound(self.group.replicas as u64);
        let bound = crate::machines::pacer::PACE * u32::try_from(ticks).expect("a bound");
        let mut calm = self.calm.subscribe();
        tokio::pin!(start);
        loop {
            let due = *calm.borrow_and_update() + bound;
            let wait = due.saturating_sub(self.group.world.now());
            tokio::select! {
                () = &mut start => return,
                Ok(()) = calm.changed() => {}
                () = self.group.world.sleep(wait) => self.fail(&format!(
                    "machine {machine} has not joined {ticks} ticks after the group was last \
                     disturbed, the protocol's bound"
                )),
            }
        }
    }

    /// Whether a key or the hold is on this machine's worker alone, which
    /// then must not lose its state.
    fn is_alone(&self, machine: u64) -> bool {
        let alone = [self.group.one(machine).id()];
        self.group.workers().iter().any(|(_, w)| {
            let state = &w.mesh().state;
            let voters = w.mesh().holds["lead"].pinned_set();
            voters.is_some_and(|set| set == alone)
                || (state.pinned_keys("sums").iter()).any(|(_, set)| *set == alone)
        })
    }

    /// Whether a loss or a crash of `machine` leaves the group a member, a
    /// worker out of limbo, one that joined and did not leave. This is the
    /// environment's rule, not a judgement of the run. A group whose every
    /// worker is in limbo or down starts again only from a start set to
    /// found (docs/protocol.md, section 9.7), and here every start but the
    /// very first joins, set to fail. So the faults stay within the bound
    /// the run's promise is stated for. A fault refused is counted in `met`.
    fn keeps_a_member(&self, machine: u64, met: &mut Met) -> bool {
        let keeps = self.group.workers().iter().any(|(m, w)| {
            *m != machine
                && w.mesh().with_membership(|s| s.is_joined() && !s.has_left()) == Some(true)
        });
        met.refused += u64::from(!keeps);
        keeps
    }

    /// A worker crashes, and comes back with its state.
    async fn bounce(&self, machine: u64, time: (Duration, Duration)) {
        self.group.crash(machine);
        self.disturbed(Duration::ZERO);
        let world = &self.group.world;
        world.sleep(millis(world.draw(2_000))).await;
        self.start(machine, false, time).await;
    }

    /// A worker that just started without state crashes as it catches up,
    /// every second such start, and comes back with what it stored. The
    /// crash comes as the catch-up sends a question, the first it sends
    /// after the start or one of the two after, drawn, so before an answer
    /// to it can come. One whose catch-up ends first is not cut.
    async fn cut_short(&self, machine: u64, time: (Duration, Duration), met: &mut Met) {
        met.fresh += 1;
        if met.fresh % 2 == 0 {
            return;
        }
        let worker = self.group.one(machine);
        let mesh = worker.mesh().clone();
        let asked = || mesh.pins_asked.lock().unwrap().len() as u64;
        let at = asked() + 1 + self.group.world.draw(3);
        let caught_up = worker.caught_up();
        tokio::pin!(caught_up);
        loop {
            let sent = mesh.pins_asks.notified();
            tokio::pin!(sent);
            sent.as_mut().enable();
            if asked() >= at {
                break;
            }
            tokio::select! {
                biased;
                _ = &mut caught_up => return,
                () = sent => {}
            }
        }
        if !self.keeps_a_member(machine, met) {
            return;
        }
        met.cut += u64::from(worker.is_catching_up());
        self.bounce(machine, time).await;
    }

    /// Links that break and messages that wait, until `end`.
    fn trouble(&self, end: Duration) {
        let (group, world, all) = (self.group.clone(), self.group.world.clone(), self.clone());
        world.clone().spawn(async move {
            while world.now() < end {
                let a = 1 + world.draw(ALL);
                let b = 1 + (a + world.draw(ALL - 1)) % ALL;
                if world.draw(3) == 0 {
                    group.befell(&format!("the links of {a} and {b} break"));
                    world.snap(a, b);
                    all.disturbed(Duration::ZERO);
                } else {
                    let wait = millis(50 + world.draw(1_000));
                    group.befell(&format!("from {a} to {b} all waits for {wait:?}"));
                    world.stall_way(a, b, wait);
                    all.disturbed(wait);
                }
                world.sleep(millis(world.draw(800))).await;
            }
        });
    }

    /// `first` machines start, and the others join during the faults.
    async fn run(self, first: u64) -> Met {
        let (group, world) = (&self.group, &self.group.world);
        let from = world.now();
        let time = (from, from + millis(TIME));
        let mut met = Met::default();
        let mut size = first;
        for machine in 1..=first {
            self.start(machine, false, time).await;
            self.restored(machine).await;
        }
        self.trouble(time.1);
        while world.now() < time.1 || size < ALL {
            self.restored(size).await;
            if size < ALL && world.draw(2) == 0 {
                size += 1;
                self.start(size, false, time).await;
                self.cut_short(size, time, &mut met).await;
                continue;
            }
            world.sleep(millis(world.draw(1_500))).await;
            let loses = 1 + world.draw(size);
            if self.is_alone(loses) || !self.keeps_a_member(loses, &mut met) {
                continue;
            }
            group.befell(&format!("machine {loses} loses its state"));
            group.crash(loses);
            self.disturbed(Duration::ZERO);
            met.lost += 1;
            world.sleep(millis(world.draw(2_500))).await;
            self.start(loses, true, time).await;
            self.cut_short(loses, time, &mut met).await;
            // Another worker crashes after every second loss, before the
            // group is restored.
            if size > 1 && met.lost % 2 == 1 {
                let other = 1 + (loses + world.draw(size - 1)) % size;
                world.sleep(millis(world.draw(200))).await;
                if self.keeps_a_member(other, &mut met) {
                    met.crossed += 1;
                    self.bounce(other, time).await;
                }
            }
        }
        self.restored(size).await;
        // The operations under way end.
        world.sleep(millis(35_000)).await;
        let keys = group.keys.lock().unwrap().clone();
        for (&key, additions) in &keys {
            for (machine, worker) in group.workers() {
                let Some(sum) = group.read(machine, &worker, key).await else {
                    self.fail(&format!("without faults, {machine} cannot read key {key}"));
                };
                if !(additions.done..=additions.begun).contains(&sum) {
                    self.fail(&format!("key {key} is {sum} after {additions:?}"));
                }
            }
        }
        let last = self.held.lock().unwrap().keys().next_back().copied();
        let (_, worker) = group.workers().remove(0);
        let token = worker.hold("lead").unwrap().acquire().await.unwrap();
        if Some(token.epoch) <= last {
            self.fail(&format!("epoch {} after {last:?}", token.epoch));
        }
        met.done = keys.values().map(|k| k.done).sum();
        met.epochs = self.held.lock().unwrap().len();
        met
    }
}

/// One run of `seed` with `replicas` replicas, `first` machines started
/// first.
fn one_run(seed: u64, replicas: u64, first: u64) -> Met {
    let world = World::new(seed);
    let mut group = Group::new(seed, replicas, &world);
    group.hold = true;
    world.run(Losses::new(group).run(first))
}

/// A run takes as long as many of the other tests: without seeds asked for,
/// as the nightly checks do, there is one, with `usual` replicas.
fn lose_one_at_a_time(first: u64, usual: u64) {
    let (seeds, few) = seeds();
    let mut all = Met::default();
    for seed in seeds.take(if few { 1 } else { usize::MAX }) {
        for replicas in [FIRST, ALL] {
            if few && replicas != usual {
                continue;
            }
            let met = one_run(seed, replicas, first);
            eprintln!("seed {seed}, {replicas} replicas: {met:?}");
            all.lost += met.lost;
            all.crossed += met.crossed;
            all.fresh += met.fresh;
            all.cut += met.cut;
            all.refused += met.refused;
            all.done += met.done;
            all.epochs += met.epochs;
        }
    }
    let enough = |case: &str, met: u64, least: u64| {
        assert!(met >= least, "{case}: {met}, of {least} at least; {all:?}");
    };
    enough("losses of state", all.lost, 5);
    enough("crashes of a second worker after a loss", all.crossed, 2);
    enough("crashes of a worker as it catches up", all.cut, 2);
    enough("additions told done", all.done.unsigned_abs(), 501);
    enough("epochs held", all.epochs as u64, 26);
}

#[test]
fn losing_one_state_at_a_time_breaks_no_promise() {
    lose_one_at_a_time(ALL, FIRST);
}

#[test]
fn losing_one_state_at_a_time_while_workers_join_breaks_no_promise() {
    lose_one_at_a_time(1, ALL);
}

/// Seed 20808010 of three replicas, with every worker started at once:
/// each start that lost its state is restored within the bound in ticks
/// after the group was last disturbed, which the run checks. A worker that
/// resolves nothing it learned as it caught up is not.
#[test]
fn seed_20808010_restores_every_start_within_the_bound() {
    let met = one_run(20_808_010, FIRST, ALL);
    assert!(met.lost > 0, "{met:?}");
}

/// Seed 20813002 of three replicas, as a worker joins while others lose
/// their state. Before a worker in limbo joined again once its admitter's
/// start was gone, machine 2's later start, joining only through machine
/// 1, and machine 1, admitted by machine 2's earlier start, waited for
/// each other for ever, and the run grew until the runner ran out of
/// memory. Once moves left tenures open at a voter, a waiting pre-vote
/// that an open tenure blocked was told it was behind, asked again at the
/// same instant, and so on for ever, while the clock stood still. It ends
/// now, each start joined within the restoration bound in ticks after the
/// group was last disturbed, which the run checks.
#[test]
fn seed_20813002_ends_with_every_start_joined_within_the_bound() {
    let met = one_run(20_813_002, FIRST, 1);
    assert!(met.lost > 0, "{met:?}");
}

/// Seed 20817012 of three replicas, as workers join while others lose
/// their state. Its schedule once crashed machine 2 just after machine 1
/// lost its state, while machine 1's new start, admitted by machine 2's,
/// had no list yet. No member was left, and neither start was set to found,
/// the limit `a_group_with_no_member_left_ends_both_starts` shows. The
/// faults now keep a member that holds its state, and each start joins
/// within the bound.
#[test]
fn seed_20817012_keeps_a_member_through_every_fault() {
    let met = one_run(20_817_012, FIRST, 1);
    assert!(met.lost > 0, "{met:?}");
}

/// The environment's rule that keeps the group a member. Machine 1 loses
/// its state and is admitted by machine 2, the group's only member while
/// machine 1 has no list yet. A fault of machine 2 then would leave no
/// member, and is refused; one of machine 1 is taken, as machine 2 stays a
/// member.
#[test]
fn a_fault_that_would_leave_no_member_is_refused() {
    let world = World::new(1);
    let group = Group::new(1, FIRST, &world);
    let losses = Losses::new(group.clone());
    world.run(async move {
        group.start(1).await;
        group.start(2).await;
        group.whole(2).await;
        group.crash(1);
        group.start_from(1, "data-2").await;
        let mut met = Met::default();
        assert!(
            !losses.keeps_a_member(2, &mut met),
            "a fault of machine 2 taken while machine 1 has no list"
        );
        assert!(
            losses.keeps_a_member(1, &mut met),
            "a fault of machine 1 refused while machine 2 is a member"
        );
        assert_eq!(met.refused, 1, "{met:?}");
    });
}

/// Seed 20817012 of five replicas, as workers join while others lose
/// their state. Machine 3 lost its state, crashed as it caught up and came
/// back with what it stored, and machine 4 crashed and came back as it
/// was asked. Events asked 4's new start twice, and it answered both
/// copies before its first view was complete, the second with fewer pins,
/// as its view had grown between. Its push followed the last of them, while
/// machine 3 counted the first, took the push for none of its answer, and
/// caught up never. The last answer to a place counts now, and each start
/// is restored within the bound.
#[test]
fn seed_20817012_of_five_replicas_counts_the_last_answer_to_a_place() {
    let met = one_run(20_817_012, ALL, 1);
    assert!(met.lost > 0, "{met:?}");
}

/// Seed 20818022 of three replicas met the same as seed 20817012 of five,
/// at machine 1, and the second answer of machine 4's new start named no
/// pin. It is run with five replicas too.
#[test]
fn seed_20818022_counts_the_last_answer_to_a_place() {
    for replicas in [FIRST, ALL] {
        let met = one_run(20_818_022, replicas, 1);
        assert!(met.lost > 0, "{replicas} replicas: {met:?}");
    }
}

/// The limit that section 9.7 of the protocol states, that a group whose
/// every member lost its state or crashed starts again only from a start
/// set to found. Machine 1 loses its state and is admitted by machine 2,
/// which crashes before machine 1 has the group's list, and comes back
/// with its state, joining through machine 1 alone. Each start is joining
/// and depends only on the other, and neither is set to found, so both end
/// unreachable at once, release their addresses, and nothing waits on.
///
/// This is the case that a start which holds a group's state and resumes
/// it changes, as machine 2's start then resumes the group and admits
/// machine 1 (docs/foundations.md, known limits).
#[test]
fn a_group_with_no_member_left_ends_both_starts() {
    let world = World::new(1);
    let group = Group::new(1, FIRST, &world);
    world.run(async move {
        group.start(1).await;
        group.start(2).await;
        group.whole(2).await;
        group.crash(1);
        group.start_from(1, "data-2").await;
        let mut events = group.one(1).events();
        group.crash(2);
        let end = group.start_or(2, "data").await;
        let end = end.expect_err("machine 2 joined through a worker in limbo");
        let unreachable = matches!(end, WorkerError::Join(JoinError::Unreachable { .. }));
        assert!(unreachable, "{end}");
        // The event names no kind, only its text, so the start's error
        // above is what tells it.
        loop {
            match events.recv().await {
                Ok(Event::JoinFailed { .. }) => break,
                Ok(_) => {}
                Err(e) => panic!("machine 1's start ended without a word: {e}"),
            }
        }
        assert!(!group.world.listens(1), "machine 1 still listens");
        assert!(!group.world.listens(2), "machine 2 still listens");
    });
}
