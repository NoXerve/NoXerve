//! Three `lease` processes, end to end: one holds the lease and keeps it;
//! it is killed without a word; another holds the lease once the voters'
//! promises have run out, under a larger token, and no two hold it at once.
//! The checks use the times the processes print, from the system clock they
//! share with this test.

use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LEASE: &str = env!("CARGO_BIN_EXE_lease");

/// The lease the processes run with, in milliseconds.
const LEASE_MS: u128 = 2_000;

/// How much later than the lease's end a new holder may appear: a failed
/// attempt's wait before the next (half a lease), the rank's wait (a tenth
/// of a lease per rank), the rounds, and slack for a busy machine.
const BOUND_MS: u128 = 3_000;

/// How long the holder must keep the lease, with no tenure starting or
/// ending, before it is killed: more than two renewals, which come every
/// third of a lease.
const STABLE_MS: u64 = 1_500;

/// A running `lease`, killed if the test fails first.
struct Running {
    name: &'static str,
    child: Child,
    stdin: Option<ChildStdin>,
    worker: u64,
    addr: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Every line of every process, in the order they arrive.
struct Lines {
    rx: mpsc::Receiver<(usize, String)>,
    tx: mpsc::Sender<(usize, String)>,
    seen: Vec<(usize, String)>,
}

impl Lines {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Lines {
            rx,
            tx,
            seen: Vec::new(),
        }
    }

    fn start(&mut self, i: usize, name: &'static str, args: &[&str]) -> Running {
        let mut child = Command::new(LEASE)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("lease starts");
        let stdout = child.stdout.take().unwrap();
        let stdin = child.stdin.take();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send((i, line)).is_err() {
                    break;
                }
            }
        });
        let worker = self.expect(|p, l| p == i && l.starts_with("worker: "));
        let addr = self.expect(|p, l| p == i && l.starts_with("listen: "));
        Running {
            name,
            child,
            stdin,
            worker: worker.1["worker: ".len()..].parse().unwrap(),
            addr: addr.1["listen: ".len()..].to_string(),
        }
    }

    /// Waits for a line that `pick` accepts, among those seen or to come.
    fn expect(&mut self, pick: impl Fn(usize, &str) -> bool) -> (usize, String) {
        self.expect_from(0, pick)
    }

    /// As `expect`, among the lines seen from the `start`th on.
    fn expect_from(&mut self, start: usize, pick: impl Fn(usize, &str) -> bool) -> (usize, String) {
        if let Some(found) = self.seen[start..].iter().find(|(p, l)| pick(*p, l)) {
            return found.clone();
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if pick(line.0, &line.1) {
                        return line;
                    }
                }
                Err(_) => panic!("no such line; saw {:#?}", self.seen),
            }
        }
    }

    /// Takes in the lines that have arrived.
    fn drain(&mut self) {
        while let Ok(line) = self.rx.try_recv() {
            self.seen.push(line);
        }
    }
}

/// `held 2.5 at 1765800000000` → ("held", (2, 5), 1765800000000).
fn parse(line: &str) -> Option<(&str, (u64, u64), u128)> {
    let mut words = line.split(' ');
    let kind = words.next()?;
    if kind != "held" && kind != "lost" {
        return None;
    }
    let (epoch, sequence) = words.next()?.split_once('.')?;
    let token = (epoch.parse().ok()?, sequence.parse().ok()?);
    (words.next()? == "at").then_some(())?;
    Some((kind, token, words.next()?.parse().ok()?))
}

/// The worker that holds the lease once it has kept it for [`STABLE_MS`],
/// and its token. A holder hands the lease over to a worker that ranks
/// earlier in the succession order and asks after it, which happens at the
/// start, while the views fill: the first worker to ask need not rank
/// first. The protocol does not promise that the first holder keeps the
/// lease, only that handovers leave neither a gap nor an overlap (checked
/// with the other tenures below), and that a holder ranked first keeps it
/// while it is up. Every handover goes to an earlier rank, so among
/// `workers` there are fewer than `workers`, and each spoils at most two
/// windows.
fn stable_holder(lines: &mut Lines, workers: usize) -> (usize, (u64, u64)) {
    for _ in 0..2 * workers {
        let before = lines.seen.len();
        std::thread::sleep(Duration::from_millis(STABLE_MS));
        lines.drain();
        let changed = lines.seen[before..].iter().any(|(_, l)| parse(l).is_some());
        let mut current = None;
        for (p, l) in &lines.seen {
            match parse(l) {
                Some(("held", t, _)) if current.is_none_or(|(_, c)| t > c) => {
                    current = Some((*p, t));
                }
                Some(("lost", t, _)) if current == Some((*p, t)) => current = None,
                _ => {}
            }
        }
        if let (false, Some(holder)) = (changed, current) {
            return holder;
        }
    }
    panic!(
        "no worker kept the lease for {STABLE_MS} ms: {:#?}",
        lines.seen
    );
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

#[test]
fn a_new_holder_takes_over_from_a_killed_one() {
    let started = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let data = |n: &str| dir.path().join(n).to_string_lossy().into_owned();
    let mut lines = Lines::new();
    let names = ["ada", "bob", "cy"];
    let mut procs = vec![lines.start(0, names[0], &["--data", &data("ada")])];
    let at = procs[0].addr.clone();
    for (i, name) in names.iter().enumerate().skip(1) {
        procs.push(lines.start(i, name, &["--data", &data(name), "--join", &at]));
    }

    // One of them holds the lease, and keeps it across renewals.
    lines.expect(|_, l| l.starts_with("held "));
    let (h, t1) = stable_holder(&mut lines, names.len());

    // Kill it without a word.
    procs[h].child.kill().unwrap();
    procs[h].child.wait().unwrap();
    let killed = now_ms();
    lines.drain();
    let after = lines.seen.len();
    let (g, next) = lines.expect_from(after, |p, l| p != h && l.starts_with("held "));
    let (_, t2, at2) = parse(&next).unwrap();
    assert!(t2 > t1, "{t2:?} after {t1:?}");
    assert!(at2 > killed, "a new holder before the old one died");
    assert!(
        at2 - killed <= LEASE_MS + BOUND_MS,
        "the new holder took {} ms",
        at2 - killed
    );

    // Tenures from what the processes printed: the killed holder's ends
    // when it was killed. They must not overlap, and their tokens grow.
    std::thread::sleep(Duration::from_millis(200));
    lines.drain();
    let end = now_ms();
    let mut tenures: Vec<(usize, (u64, u64), u128, u128)> = Vec::new();
    for (p, l) in &lines.seen {
        match parse(l) {
            Some(("held", t, at)) => tenures.push((*p, t, at, end)),
            Some(("lost", t, at)) => {
                let open = tenures
                    .iter_mut()
                    .rev()
                    .find(|x| x.0 == *p && x.1 == t)
                    .expect("lost after held");
                open.3 = at;
            }
            _ => {}
        }
    }
    for x in tenures.iter_mut().filter(|x| x.0 == h) {
        x.3 = x.3.min(killed);
    }
    tenures.sort_by_key(|x| x.2);
    for pair in tenures.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        assert!(b.1 > a.1, "tokens must grow: {tenures:?}");
        assert!(b.2 >= a.3, "tenures overlap: {tenures:?}");
    }
    // The first new holder may hand the lease over to a live worker that
    // ranks earlier, whose attempts came later, but only to one of earlier
    // rank each time: two survivors make at most two tenures.
    let since: Vec<_> = tenures.iter().filter(|x| x.2 > killed).collect();
    assert_eq!(since.first().map(|x| (x.0, x.1)), Some((g, t2)));
    assert!(since.len() < names.len(), "{tenures:?}");

    // What each process printed, for people reading the test's output.
    for (p, l) in &lines.seen {
        eprintln!("{}: {l}", procs[*p].name);
    }
    eprintln!(
        "killed {} ({}) at {killed}; {} ({}) held {}.{} at {at2}, {} ms later",
        procs[h].name,
        procs[h].worker,
        procs[g].name,
        procs[g].worker,
        t2.0,
        t2.1,
        at2 - killed
    );

    // The others leave: the holder releases the lease first.
    for (i, p) in procs.iter_mut().enumerate() {
        if i != h {
            drop(p.stdin.take());
        }
    }
    for i in (0..procs.len()).filter(|&i| i != h) {
        lines.expect(|p, l| p == i && l == "left the group");
        let status = procs[i].child.wait().unwrap();
        assert!(status.success(), "{} exited with {status}", procs[i].name);
    }
    eprintln!("took {:?}", started.elapsed());
}
