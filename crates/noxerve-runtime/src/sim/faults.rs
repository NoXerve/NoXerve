//! What befalls a [`World`]: crashes, power losses, machines that stand
//! still, slow disks and links, and links that are cut.

use super::*;

impl World {
    /// Process `home` ends at once, as when its machine loses power: its
    /// tasks stop where they are, and its links break.
    pub(crate) fn crash(&self, home: &Home) {
        self.lock().ended.insert(home.id);
        self.end(|_, h| h == home.id);
        let mut s = self.lock();
        let ports: Vec<u16> = (s.listeners.iter())
            .filter(|(_, l)| l.home == home.id)
            .map(|(&port, _)| port)
            .collect();
        let gone: Vec<_> = (ports.iter()).map(|p| s.listeners.remove(p)).collect();
        drop(s);
        drop(gone);
        self.break_pipes(|p| p.homes.0 == home.id || p.homes.1 == home.id);
    }

    /// The machine of process `home` loses its power: its tasks stop where
    /// they are, its links say nothing more, and an attempt to open one to
    /// it gets no answer, until a worker listens there again.
    pub(crate) fn lose_power(&self, home: &Home) {
        let mine = |p: &Pipe| p.homes.0 == home.id || p.homes.1 == home.id;
        let mut s = self.lock();
        for p in s.pipes.values_mut().filter(|p| mine(p)) {
            p.silent = true;
        }
        let ports: Vec<u16> = (s.listeners.iter())
            .filter(|(_, l)| l.home == home.id)
            .map(|(&port, _)| port)
            .collect();
        s.dark.extend(ports.iter().copied());
        s.dead.insert(home.id);
        s.ended.insert(home.id);
        let gone: Vec<_> = (ports.iter()).map(|p| s.listeners.remove(p)).collect();
        drop(s);
        drop(gone);
        self.end(|_, h| h == home.id);
        let (world, id) = (self.clone(), home.id);
        self.spawn(async move {
            world.sleep(SILENCE).await;
            world.break_pipes(|p| p.silent && (p.homes.0 == id || p.homes.1 == id));
        });
    }

    /// The files that `machine` holds.
    pub(crate) fn files(&self, machine: u64) -> BTreeMap<PathBuf, Vec<u8>> {
        self.lock().files.get(&machine).cloned().unwrap_or_default()
    }

    /// Gives `machine` other files, such as none, or a copy it had.
    pub(crate) fn set_files(&self, machine: u64, files: BTreeMap<PathBuf, Vec<u8>>) {
        self.lock().files.insert(machine, files);
    }

    /// An attempt to open a link to `port` gets no answer, until a worker
    /// listens there.
    pub(crate) fn darken(&self, port: u16) {
        self.lock().dark.insert(port);
    }

    /// From now on, work on a machine's disk takes up to `most`.
    pub(crate) fn slow_disks(&self, most: Duration) {
        self.lock().disk = most;
    }

    /// From now on, a frame takes up to `most` to arrive, as when the
    /// machines have more to do than they can.
    pub(crate) fn slow_links(&self, most: Duration) {
        self.lock().delay = most;
    }

    /// Process `home` stands still for `how_long`, and then goes on where
    /// it was. Its links stay, and frames wait for it.
    pub(crate) fn stall(&self, home: &Home, how_long: Duration) {
        let id = home.id;
        let mut s = self.lock();
        s.stalled.insert(id);
        let mine = move |s: &State, task: &u64| s.tasks.get(task).is_some_and(|t| t.home == id);
        let held: Vec<u64> = (s.ready.iter()).filter(|t| mine(&s, t)).copied().collect();
        for task in held {
            s.ready.remove(&task);
            s.held.insert(task);
        }
        drop(s);
        let world = self.clone();
        self.spawn(async move {
            world.sleep(how_long).await;
            let mut s = world.lock();
            s.stalled.remove(&id);
            let held: Vec<u64> = (s.held.iter()).filter(|t| mine(&s, t)).copied().collect();
            for task in held {
                s.held.remove(&task);
                s.ready.insert(task);
            }
        });
    }

    /// From now on, writes of files whose names `fails` picks fail on that
    /// machine's disk.
    pub(crate) fn fail_writes(&self, fails: impl Fn(u64, &Path) -> bool + Send + 'static) {
        self.lock().fails = Box::new(fails);
    }

    /// For `wait`, what machine `from` sends to machine `to` waits on its
    /// way, and then arrives in order. The other way, and between other
    /// machines, everything passes.
    pub(crate) fn stall_way(&self, from: u64, to: u64, wait: Duration) {
        if !self.lock().stalls.insert((from, to)) {
            return;
        }
        let world = self.clone();
        self.spawn(async move {
            world.sleep(wait).await;
            let mut s = world.lock();
            s.stalls.remove(&(from, to));
            world.wake(s, |p| p.ends == (from, to));
        });
    }

    /// Calls `looks` whenever the clock moves. It draws nothing from the
    /// seed, so a run goes the same with it and without it.
    pub(crate) fn look(&self, looks: impl FnMut() + Send + 'static) {
        self.lock().looks = Some(Box::new(looks));
    }

    /// Asks `holds` of every frame that is sent, until the next call. If it
    /// says so, what goes the same way waits from that frame on, until
    /// [`World::pass`].
    pub(crate) fn hold(&self, holds: impl FnMut(u64, u64, &wire::Frame) -> bool + Send + 'static) {
        self.lock().holds = Some(Box::new(holds));
    }

    /// From now on, what machine `from` sends to machine `to` waits, until
    /// [`World::pass`].
    pub(crate) fn stop(&self, from: u64, to: u64) {
        self.lock().stalls.insert((from, to));
    }

    /// What waits on its way from machine `from` to machine `to` arrives.
    pub(crate) fn pass(&self, from: u64, to: u64) {
        let mut s = self.lock();
        s.stalls.remove(&(from, to));
        self.wake(s, |p| p.ends == (from, to));
    }

    /// The links between machines `a` and `b` break at once, and what is
    /// under way on them is lost. A new link opens as it did before.
    pub(crate) fn snap(&self, a: u64, b: u64) {
        self.break_pipes(|p| p.ends == (a, b) || p.ends == (b, a));
    }

    /// Cuts machines `a` and `b` off from each other, until
    /// [`World::heal`].
    pub(crate) fn cut(&self, a: u64, b: u64) {
        let pair = (a.min(b), a.max(b));
        if !self.lock().cuts.insert(pair) {
            return;
        }
        let world = self.clone();
        self.spawn(async move {
            world.sleep(BREAK).await;
            world.break_pipes(|p| (p.ends.0.min(p.ends.1), p.ends.0.max(p.ends.1)) == pair);
        });
    }

    /// From now on a frame that machine `a` sends to machine `b` waits to
    /// be sent, as on a link whose peer takes nothing, until its link
    /// closes or breaks. Nothing undoes it.
    pub(crate) fn hold_sends(&self, a: u64, b: u64) {
        self.lock().held_ways.insert((a, b));
    }

    /// Waits until a frame from machine `a` to machine `b` waits to be
    /// sent ([`World::hold_sends`]).
    pub(crate) async fn until_held(&self, a: u64, b: u64) {
        loop {
            let news = self.lock().waiting.1.clone();
            let changed = news.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.lock().waiting.0.get(&(a, b)).is_some_and(|&n| n > 0) {
                return;
            }
            changed.await;
        }
    }

    /// From now on a link opened across a cut is refused at once, as a
    /// proxy in front of each worker refuses it, rather than left
    /// unanswered until the driver gives up.
    pub(crate) fn refuse_across_cuts(&self) {
        self.lock().refuse_cut = true;
    }

    /// Breaks every link, as when the network drops them all at once. The
    /// workers open them again.
    pub(crate) fn sever(&self) {
        self.break_pipes(|_| true);
    }

    /// Machines `a` and `b` reach each other again.
    pub(crate) fn heal(&self, a: u64, b: u64) {
        let mut s = self.lock();
        s.cuts.remove(&(a.min(b), a.max(b)));
        self.wake(s, |_| true);
    }

    /// Breaks the links that `which` picks.
    fn break_pipes(&self, which: impl Fn(&Pipe) -> bool) {
        let mut s = self.lock();
        for p in s.pipes.values_mut().filter(|p| which(p)) {
            p.broken = true;
            p.frames.clear();
        }
        self.wake(s, which);
    }

    /// Breaks the links from machine `a` to machine `b` in that direction
    /// alone: `a` hears of it when it sends, and nothing else is cut off.
    pub(crate) fn break_way(&self, a: u64, b: u64) {
        self.break_pipes(|p| p.ends == (a, b));
    }

    /// Wakes the readers of the pipes that `which` picks, once the state is
    /// free.
    fn wake(&self, s: MutexGuard<'_, State>, which: impl Fn(&Pipe) -> bool) {
        let woken: Vec<Arc<Notify>> = (s.pipes.values())
            .filter(|p| which(p))
            .map(|p| p.moved.clone())
            .collect();
        drop(s);
        for moved in woken {
            moved.notify_waiters();
        }
    }
}
