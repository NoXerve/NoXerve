//! Tests of the node's memory, through the host's own start of a worker
//! and of a new instance in place of one that ended, and through processes
//! of their own that hold leases and end.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::host::tests::spawn_compiled;
use crate::host::{Host, Hosted};
use noxerve_net::{Connection, Listener};
use noxerve_pkg::Manifest;
use wasmtime::component::Component;

/// A component with one memory of one page, which needs nothing built.
const COMPONENT: &str = "(component (core module $m (memory 1)) (core instance (instantiate $m)))";

/// The memory a manifest gives a worker whose lease is `lease` MiB, with
/// what the host commits of its own for it.
fn manifest_mb(lease: u64) -> u64 {
    lease - HOST_MB
}

/// A service whose workers get `mb` MiB of memory each.
fn manifest(mb: u32) -> Manifest {
    let text = format!(
        "[service]\nid = \"org.example.node\"\nname = \"Node\"\nversion = \"0.1.0\"\n\
         world = \"test:node/service@0.1.0\"\nmin-level = 2\n\n[limits]\nmemory-mb = {mb}\n"
    );
    Manifest::parse(&text).unwrap()
}

/// A process of the node that runs the workers of one account.
struct Process {
    host: Host,
    component: Component,
    /// The workers' own directories.
    roots: tempfile::TempDir,
}

impl Process {
    /// A host in the node's memory at `node`, for `account` at `weight`.
    fn new(node: &Path, account: &str, weight: u32) -> Self {
        let memory = NodeMemory {
            dir: node.to_owned(),
        };
        let host = Host::new(None)
            .unwrap()
            .node_memory(memory, account, weight)
            .unwrap();
        Self::of(host)
    }

    /// A process whose host is `host`.
    fn of(host: Host) -> Self {
        let level = manifest(32).service.min_level;
        let wasm = wat::parse_str(COMPONENT).unwrap();
        let component = host.compile(&wasm, level).unwrap();
        Process {
            host,
            component,
            roots: tempfile::tempdir().unwrap(),
        }
    }

    /// Starts a worker whose lease is `lease` MiB, through the host's own
    /// start.
    async fn start(&self, lease: u64) -> Result<Hosted, HostError> {
        let mb = u32::try_from(manifest_mb(lease)).unwrap();
        self.start_of(&self.component, manifest(mb)).await
    }

    /// Starts a worker of `component` and `manifest`, through the host's
    /// own start.
    async fn start_of(
        &self,
        component: &Component,
        manifest: Manifest,
    ) -> Result<Hosted, HostError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = self
            .roots
            .path()
            .join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
        std::fs::create_dir_all(&root).unwrap();
        spawn_compiled(&self.host, &root, component, manifest, None, None).await
    }
}

/// The refusal of `started`, which must be one.
fn refusal(started: Result<Hosted, HostError>) -> Refusal {
    match started {
        Err(HostError::NoRoom(r)) => *r,
        Err(e) => panic!("refused for another reason: {e}"),
        Ok(_) => panic!("started past the node's memory"),
    }
}

/// A node's memory in `dir`, capped at `cap` MiB.
fn fresh_node(dir: &tempfile::TempDir, cap: u64) -> PathBuf {
    let node = dir.path().join("node");
    NodeMemory::open(&node, cap).unwrap();
    node
}

/// What the node's live leases hold.
fn taken(node: &Path) -> u64 {
    held(node).0
}

/// The account furthest above its share that `refused` names, its MiB, its
/// share, and its oldest lease and that lease's worker.
fn over(refused: &Refusal) -> Option<(&str, u64, u64, u64, PeerId)> {
    match &refused.cause {
        NoRoom::Full {
            under_share: Some(o),
            ..
        } => Some((o.account.as_str(), o.held_mb, o.share_mb, o.lease, o.peer)),
        _ => None,
    }
}

/// A worker that takes room without a host, as the tests below do.
const PEER: PeerId = PeerId([1; 32]);

/// The name of a lease numbered `number` of `mb` MiB, as the host writes
/// one, of an account named `a`.
fn lease_name(number: u64, mb: u64) -> String {
    format!("{FORMAT}-{number:020}-{mb}-1-{PEER}-61{LEASE}")
}

/// The worker of `hosted`.
fn peer(hosted: &Hosted) -> PeerId {
    hosted.mesh().peer_id()
}

#[tokio::test]
async fn a_start_past_the_nodes_cap_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 128);
    // Alone, alice may fill the node, past what would be her share.
    let alice = Process::new(&node, "alice", 1);
    let mut hers = Vec::new();
    for _ in 0..4 {
        hers.push(alice.start(32).await.unwrap());
    }
    assert_eq!(taken(&node), 128);
    let bob = Process::new(&node, "bob", 1);
    let full = refusal(bob.start(32).await);
    assert_eq!(
        full.cause,
        NoRoom::Full {
            needs_mb: 32,
            held_mb: 128,
            cap_mb: 128,
            under_share: Some(Over {
                account: "alice".into(),
                held_mb: 128,
                share_mb: 64,
                lease: 1,
                lease_mb: 32,
                peer: peer(&hers[0]),
            }),
        }
    );
    assert!(full.odd.is_empty());
    let said = full.to_string();
    assert!(
        said.contains("full") && said.contains("under its share"),
        "{said}"
    );
    // A refusal is definite, and the same failure as a busy worker's.
    let failure = HostError::NoRoom(Box::new(full)).failure();
    assert!(matches!(
        failure.local,
        Some(crate::wire::Local::Refused(_))
    ));
    // Room taken back from alice, her oldest worker first, is bob's.
    drop(hers.remove(0));
    assert_eq!(taken(&node), 96);
    let _b = bob.start(32).await.unwrap();
    assert_eq!(taken(&node), 128);
    // Past his share, bob is refused without a name.
    let past = refusal(bob.start(64).await);
    assert!(over(&past).is_none(), "{past}");
}

#[tokio::test]
async fn accounts_arriving_in_turn_hear_who_is_furthest_above_its_share() {
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 120);
    let a = Process::new(&node, "a", 1);
    let mut workers_of_a = Vec::new();
    for _ in 0..4 {
        workers_of_a.push(a.start(30).await.unwrap());
    }
    // b, of weight 1, would hold half.
    let b = Process::new(&node, "b", 1);
    let refused = refusal(b.start(30).await);
    let oldest = peer(&workers_of_a[0]);
    assert_eq!(over(&refused), Some(("a", 120, 60, 1, oldest)));
    drop(workers_of_a.remove(0));
    let _b1 = b.start(30).await.unwrap();
    // c, of weight 2, would hold half, a and b a quarter each, and a holds
    // three.
    let c = Process::new(&node, "c", 2);
    let refused = refusal(c.start(30).await);
    let oldest = peer(&workers_of_a[0]);
    assert_eq!(over(&refused), Some(("a", 90, 30, 2, oldest)));
    drop(workers_of_a.remove(0));
    let _c1 = c.start(30).await.unwrap();
    assert_eq!(taken(&node), 120);
    // d, of weight 1, would hold a fifth, 24 MiB, so a worker of 30 would put
    // it past that, and one of 24 not.
    let d = Process::new(&node, "d", 1);
    let past = refusal(d.start(30).await);
    assert!(over(&past).is_none(), "{past}");
    let refused = refusal(d.start(24).await);
    let oldest = peer(&workers_of_a[0]);
    assert_eq!(over(&refused), Some(("a", 60, 24, 3, oldest)));
    // Each worker of a is one of its own.
    assert_ne!(oldest, peer(&workers_of_a[1]));
    // A worker larger than the cap never starts.
    let never = refusal(d.start(121).await);
    assert_eq!(
        never.cause,
        NoRoom::TooLarge {
            needs_mb: 121,
            most_mb: 120
        }
    );
}

#[tokio::test]
async fn a_renewal_takes_no_new_room_on_a_full_node() {
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 64);
    let alice = Process::new(&node, "alice", 1);
    let w = alice.start(32).await.unwrap();
    let _other = alice.start(32).await.unwrap();
    assert_eq!(taken(&node), 64);
    // The node is full, and the worker's new instance runs in its own room.
    let w = w.renew(&alice.host).await.unwrap();
    let _w = w.renew(&alice.host).await.unwrap();
    assert_eq!(taken(&node), 64);
    let bob = Process::new(&node, "bob", 1);
    refusal(bob.start(32).await);
    // A worker of 48 MiB on a node of 64, which could never hold two
    // instances of it at once.
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 64);
    let alice = Process::new(&node, "alice", 1);
    let w = alice.start(48).await.unwrap();
    let _w = w.renew(&alice.host).await.unwrap();
    assert_eq!(taken(&node), 48);
}

#[tokio::test]
async fn a_host_without_node_memory_starts_no_worker() {
    let process = Process::of(Host::new(None).unwrap());
    let Err(HostError::NoNodeMemory) = process.start(32).await else {
        panic!("a host without node memory started a worker");
    };
}

#[test]
fn a_lease_whose_process_ended_holds_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 128);
    let memory = NodeMemory { dir: node.clone() };
    // A lease nobody holds locked, as a process that ended leaves it.
    let ended = node.join(lease_name(9, 64));
    std::fs::write(&ended, b"").unwrap();
    assert_eq!(held(&node), (0, Vec::new()));
    assert!(!ended.exists());
    let alice = Tenancy::new(memory, "alice".into(), 1).unwrap();
    let lease = alice.take(manifest_mb(128), PEER).unwrap();
    assert_eq!(taken(&node), 128);
    drop(lease);
    assert_eq!(taken(&node), 0);
}

#[test]
fn an_entry_that_is_no_lease_counts_as_held_and_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 128);
    let memory = NodeMemory { dir: node.clone() };
    // A directory where a lease would be.
    let name = lease_name(7, 64);
    std::fs::create_dir(node.join(&name)).unwrap();
    let mut odd = vec![name];
    #[cfg(unix)]
    {
        // A link, which a lease is never opened through.
        let link = lease_name(8, 8);
        std::os::unix::fs::symlink(node.join(CAP), node.join(&link)).unwrap();
        odd.push(link);
        // A lease that cannot be opened, unless the tests run as root,
        // who opens anything.
        if !rustix::process::geteuid().is_root() {
            use std::os::unix::fs::PermissionsExt;
            let closed = lease_name(9, 8);
            let path = node.join(&closed);
            std::fs::write(&path, b"").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            odd.push(closed);
        }
    }
    odd.sort();
    let (total, seen) = held(&node);
    assert_eq!(seen, odd);
    let alice = Tenancy::new(memory, "alice".into(), 1).unwrap();
    let past = match alice.take(manifest_mb(128), PEER) {
        Err(HostError::NoRoom(r)) => r,
        other => panic!("took room the odd entries hold: {:?}", other.err()),
    };
    assert_eq!(past.odd, odd);
    assert!(matches!(past.cause, NoRoom::Full { held_mb, .. } if held_mb == total));
    assert!(past.to_string().contains("not leases"));
}

#[test]
fn a_lease_of_another_format_holds_the_node_while_its_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 128);
    // A lease of a host of another format, which its process holds.
    let other = format!("v0-{:020}-8-1-61{LEASE}", 1);
    let lease = File::create(node.join(&other)).unwrap();
    lease.lock().unwrap();
    assert_eq!(held(&node), (128, vec![other.clone()]));
    let alice = Tenancy::new(NodeMemory { dir: node.clone() }, "alice".into(), 1).unwrap();
    let Err(HostError::NoRoom(refused)) = alice.take(manifest_mb(8), PEER) else {
        panic!("took room beside a lease it cannot read");
    };
    assert_eq!(refused.odd, vec![other.clone()]);
    assert!(node.join(&other).exists());
    // Its process ended, so it is gone like any lease whose lock is free.
    drop(lease);
    assert_eq!(held(&node), (0, Vec::new()));
    assert!(!node.join(&other).exists());
    alice.take(manifest_mb(8), PEER).unwrap();
}

#[test]
fn a_leftover_lease_name_moves_the_new_lease_to_the_next_number() {
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 128);
    // A lease left where the next one would go, whose removal failed.
    std::fs::write(node.join(lease_name(1, 8)), b"").unwrap();
    let (path, _file) = create(&node, 1, |n| lease_name(n, 8)).unwrap();
    assert_eq!(path, node.join(lease_name(2, 8)));
}

#[test]
fn two_starts_race_for_the_last_room_from_threads() {
    for _ in 0..20 {
        let dir = tempfile::tempdir().unwrap();
        let node = fresh_node(&dir, 64);
        let barrier = std::sync::Barrier::new(2);
        let took: Vec<Result<Lease, HostError>> = std::thread::scope(|s| {
            let racers: Vec<_> = ["alice", "bob"]
                .into_iter()
                .map(|account| {
                    let memory = NodeMemory { dir: node.clone() };
                    let barrier = &barrier;
                    s.spawn(move || {
                        let tenancy = Tenancy::new(memory, account.into(), 1).unwrap();
                        barrier.wait();
                        tenancy.take(manifest_mb(64), PEER)
                    })
                })
                .collect();
            racers.into_iter().map(|r| r.join().unwrap()).collect()
        });
        assert_eq!(took.iter().filter(|t| t.is_ok()).count(), 1, "{took:?}");
    }
}

/// The variable that makes [`lease_child`] take a lease, as
/// `dir|cap|account|mb`.
const CHILD: &str = "NOXERVE_TEST_LEASE_CHILD";

/// In a process of its own, started by the tests below, takes a lease and
/// says whether it did, then holds it until its input closes. Run by the
/// tests themselves, it does nothing.
#[test]
fn lease_child() {
    let Ok(spec) = std::env::var(CHILD) else {
        return;
    };
    let parts: Vec<&str> = spec.split('|').collect();
    let memory = NodeMemory::open(parts[0], parts[1].parse().unwrap()).unwrap();
    let tenancy = Tenancy::new(memory, parts[2].into(), 1).unwrap();
    let lease = tenancy.take(manifest_mb(parts[3].parse().unwrap()), PEER);
    println!("lease {}", if lease.is_ok() { "took" } else { "refused" });
    std::io::stdout().flush().unwrap();
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
    drop(lease);
}

/// A process of the test binary that takes `mb` MiB of the node's memory
/// at `node` for `account`, and whether it took them.
fn child(node: &Path, cap: u64, account: &str, mb: u64) -> (Child, bool) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "host::node::tests::lease_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, format!("{}|{cap}|{account}|{mb}", node.display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = BufReader::new(child.stdout.take().unwrap());
    // The test harness writes the test's name on the same line first.
    for line in out.lines() {
        let line = line.unwrap();
        if line.ends_with("lease took") {
            return (child, true);
        }
        if line.ends_with("lease refused") {
            return (child, false);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("the child said nothing of its lease");
}

#[test]
fn a_killed_process_frees_its_room() {
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 64);
    let (mut holder, took) = child(&node, 64, "alice", 64);
    assert!(took);
    assert_eq!(taken(&node), 64);
    // SIGKILL on Unix and TerminateProcess on Windows, so nothing of it runs on.
    holder.kill().unwrap();
    holder.wait().unwrap();
    // Its end is seen, so its room is free on the next read.
    freed_after_its_end(&node);
    let memory = NodeMemory { dir: node.clone() };
    let bob = Tenancy::new(memory, "bob".into(), 1).unwrap();
    bob.take(manifest_mb(64), PEER).unwrap();
}

/// Whether the room of a process whose end was seen is free. Unix lets go
/// of a process's locks as it ends.
#[cfg(unix)]
fn freed_after_its_end(node: &Path) {
    assert_eq!(taken(node), 0);
}

/// Whether the room of a process whose end was seen is free. Windows lets
/// go of a dead process's locks after a delay of its own, which it does
/// not bound, so the room may free a little after the end is seen. This
/// waits a bounded time, only once the end was seen.
#[cfg(windows)]
// It waits on the clock, for the system's own delay.
#[allow(clippy::disallowed_methods)]
fn freed_after_its_end(node: &Path) {
    for _ in 0..500 {
        if taken(node) == 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(taken(node), 0);
}

#[test]
fn two_processes_race_for_the_last_room() {
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 64);
    let racers: Vec<_> = std::thread::scope(|s| {
        let handles: Vec<_> = ["alice", "bob"]
            .into_iter()
            .map(|account| {
                let node = &node;
                s.spawn(move || child(node, 64, account, 64))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(racers.iter().filter(|(_, took)| *took).count(), 1);
    for (mut racer, _) in racers {
        drop(racer.stdin.take());
        racer.wait().unwrap();
    }
    assert_eq!(taken(&node), 0);
}

/// The variable that makes [`own_memory_child`] start workers and count
/// its own memory, as `dir|linked`, the directory of its node's memory and
/// whether each worker listens on QUIC with a link open.
const OWN: &str = "NOXERVE_TEST_OWN_MEMORY_CHILD";

/// The workers started before the count, so that what a process makes once
/// for all its workers, such as the engine's first instance and the
/// executor's threads, is not counted as any worker's.
const WARM: u64 = 8;

/// The workers counted.
const COUNTED: u64 = 64;

/// In a process of its own, started by the test below, starts workers of a
/// component whose memory is one page, and says the process's own memory
/// before and after the counted ones. Linked, each worker listens on QUIC,
/// and opens a link to the one before it, whose listener takes it, so each
/// holds a listener and the two ends of one link. Run by the tests
/// themselves, it does nothing.
#[tokio::test]
async fn own_memory_child() {
    let Ok(spec) = std::env::var(OWN) else {
        return;
    };
    let (node, linked) = spec.split_once('|').unwrap();
    let linked = linked == "linked";
    NodeMemory::open(node, 1 << 20).unwrap();
    let process = Process::new(Path::new(node), "alice", 1);
    let mut workers = Vec::new();
    let mut links = Vec::new();
    for _ in 0..WARM {
        start(&process, linked, &mut workers, &mut links).await;
    }
    let before = own_memory();
    for _ in 0..COUNTED {
        start(&process, linked, &mut workers, &mut links).await;
    }
    let after = own_memory();
    println!("own memory {before} {after}");
    std::io::stdout().flush().unwrap();
}

/// Starts a worker in `process`, and, if `linked`, has it listen and link
/// to the worker before it.
async fn start(
    process: &Process,
    linked: bool,
    workers: &mut Vec<Hosted>,
    links: &mut Vec<Linked>,
) {
    let worker = process.start(HOST_MB + 1).await.unwrap();
    if linked {
        let next = Linked::of(&worker, links.last()).await;
        links.push(next);
    }
    workers.push(worker);
}

/// A worker that listens on QUIC, with the two ends of its link to the
/// worker before it.
struct Linked {
    listener: Box<dyn Listener>,
    _ends: Option<(Box<dyn Connection>, Box<dyn Connection>)>,
}

impl Linked {
    /// `worker` listening, and linked to the worker that listens at
    /// `before`, if there is one.
    async fn of(worker: &Hosted, before: Option<&Linked>) -> Self {
        let driver = &worker.mesh().driver;
        let listener = driver
            .listen(&"quic://127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let mut ends = None;
        if let Some(before) = before {
            let at = before.listener.local_addr();
            let (opened, taken) = tokio::join!(driver.dial(&at), before.listener.accept());
            ends = Some((opened.unwrap(), taken.unwrap()));
        }
        Linked {
            listener,
            _ends: ends,
        }
    }
}

/// The memory a process holds for itself and the system does not share
/// with another, in bytes, which on Linux is its anonymous memory in
/// residence.
#[cfg(target_os = "linux")]
fn own_memory() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("RssAnon:")).unwrap();
    let kib: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kib << 10
}

/// The memory a process holds, in bytes, which on macOS is its memory in
/// residence, as `ps` reads it.
#[cfg(all(unix, not(target_os = "linux")))]
fn own_memory() -> u64 {
    let id = std::process::id().to_string();
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &id])
        .output()
        .unwrap();
    let kib: u64 = String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    kib << 10
}

/// The memory a process holds for itself and the system does not share
/// with another, in bytes, which on Windows is its private memory
/// committed, as a job object's limit counts it and PowerShell reads it.
#[cfg(windows)]
fn own_memory() -> u64 {
    let id = std::process::id();
    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("(Get-Process -Id {id}).PrivateMemorySize64"),
        ])
        .output()
        .unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// What a host holds of its own for each worker, beside what its lease
/// counts, such as the store's own records, the worker's mesh, its driver
/// and its tasks, in bytes, counted in a process of its own, so no other
/// test's memory is in it. Linked, each worker listens on QUIC with a link
/// open.
fn own_memory_for_a_worker(linked: bool) -> u64 {
    let dir = tempfile::tempdir().unwrap();
    let spec = format!(
        "{}|{}",
        dir.path().join("node").display(),
        if linked { "linked" } else { "alone" }
    );
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "host::node::tests::own_memory_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(OWN, spec)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}");
    // The test harness writes the test's name on the same line first.
    let counts = said
        .lines()
        .find_map(|l| l.split_once("own memory ").map(|(_, c)| c.to_owned()))
        .unwrap_or_else(|| panic!("the child said nothing of its memory: {said}"));
    let counts: Vec<u64> = counts
        .split_whitespace()
        .map(|c| c.parse().unwrap())
        .collect();
    assert!(counts[1] >= counts[0], "the child's memory fell: {said}");
    let each = (counts[1] - counts[0]) / COUNTED;
    writeln!(
        std::io::stderr(),
        "the host's own memory for a worker{} on {}: {} KiB",
        if linked { " linked over QUIC" } else { "" },
        std::env::consts::OS,
        each >> 10
    )
    .unwrap();
    each
}

/// The host's own memory for each worker, which goes to the test's log
/// through the standard error, which the test harness does not take. Each
/// lease counts it as [`HOST_MB`] (docs/security.md gives the counts), and
/// this fails once a worker alone, or one that listens on QUIC with a link
/// open, passes that.
#[test]
fn the_hosts_own_memory_for_a_worker_is_counted() {
    for linked in [false, true] {
        let each = own_memory_for_a_worker(linked);
        assert!(each < HOST_MB << 20, "{} KiB", each >> 10);
    }
}

/// A start whose limit the process's job does not raise is refused, and
/// its lease goes, so it holds nothing.
#[test]
fn a_start_whose_limit_is_not_raised_holds_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 64);
    let alice = Tenancy::new(NodeMemory { dir: node.clone() }, "alice".into(), 1).unwrap();
    job::refuse_next();
    assert!(alice.take(manifest_mb(8), PEER).is_err());
    assert_eq!(held(&node), (0, Vec::new()));
    let _lease = alice.take(manifest_mb(8), PEER).unwrap();
    assert_eq!(taken(&node), 8);
}

/// The variable that makes [`job_child`] put its process in a job, as the
/// directory of its node's memory.
#[cfg(windows)]
const JOB: &str = "NOXERVE_TEST_JOB_CHILD";

/// The allowance of [`job_child`]'s job, in MiB, far more than the test
/// binary commits.
#[cfg(windows)]
const JOB_ALLOWANCE: u64 = 1024;

/// In a process of its own, started by the test below, puts the process
/// in a job, and says the job's limit as a lease is taken and dropped,
/// whether the system takes a limit below what the process commits, and
/// whether a commit past it then fails while the process runs on. Nothing
/// allocates while the limit is low. Run by the tests themselves, it does
/// nothing.
#[cfg(windows)]
#[test]
fn job_child() {
    let Ok(node) = std::env::var(JOB) else {
        return;
    };
    let memory = NodeMemory::open(&node, 1 << 20)
        .unwrap()
        .job(JOB_ALLOWANCE)
        .unwrap();
    let given = job::limit_now().unwrap();
    let alice = Tenancy::new(memory, "alice".into(), 1).unwrap();
    let lease = alice.take(manifest_mb(64), PEER).unwrap();
    let raised = job::limit_now().unwrap();
    drop(lease);
    let lowered = job::limit_now().unwrap();
    // A start whose limit is not raised counts nothing.
    job::refuse_next();
    let refused = alice.take(manifest_mb(64), PEER).is_err();
    let kept = (job::held(), job::limit_now().unwrap());
    let below = job::set_raw(1 << 20).is_ok();
    let failed = Vec::<u8>::new().try_reserve_exact(64 << 20).is_err();
    let back = job::set_raw(JOB_ALLOWANCE << 20).is_ok();
    let again = Vec::<u8>::new().try_reserve_exact(64 << 20).is_ok();
    println!(
        "job {given} {raised} {lowered} {refused} {} {} {below} {failed} {back} {again}",
        kept.0, kept.1
    );
    std::io::stdout().flush().unwrap();
}

/// A job's limit is the allowance beside what the process's leases hold,
/// raised as a lease is taken and lowered as it is dropped, and a start
/// whose limit is not raised counts nothing. The system takes a limit
/// below what the process commits, and a commit past it fails, while the
/// process runs on, and succeeds once the limit is back.
#[cfg(windows)]
#[test]
fn a_jobs_limit_follows_the_leases() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "host::node::tests::job_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(JOB, dir.path().join("node"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}");
    let told = said
        .lines()
        .find_map(|l| l.split_once("job ").map(|(_, c)| c.to_owned()))
        .unwrap_or_else(|| panic!("the child said nothing of its job: {said}"));
    let told: Vec<&str> = told.split_whitespace().collect();
    let mib = |mb: u64| (mb << 20).to_string();
    assert_eq!(
        told,
        [
            mib(JOB_ALLOWANCE).as_str(),
            mib(JOB_ALLOWANCE + 64).as_str(),
            mib(JOB_ALLOWANCE).as_str(),
            "true",
            "0",
            mib(JOB_ALLOWANCE).as_str(),
            "true",
            "true",
            "true",
            "true"
        ]
    );
}

/// A component whose `grow` grows its memory by [`GROW_PAGES`] pages, and
/// says what `memory.grow` gave, its old size in pages or -1.
#[cfg(windows)]
const GROWS: &str = r#"(component
  (core module $m
    (memory 1)
    (func (export "grow") (result i32) (memory.grow (i32.const 1024))))
  (core instance $i (instantiate $m))
  (func $grow (result s32) (canon lift (core func $i "grow")))
  (instance $grow (export "grow" (func $grow)))
  (export "test:node/grow@0.1.0" (instance $grow)))"#;

/// The pages that [`GROWS`] grows by, 64 MiB.
#[cfg(windows)]
const GROW_PAGES: u64 = 1024;

/// A service of [`GROWS`], whose workers get room for one growth and the
/// page they start with.
#[cfg(windows)]
fn grows() -> Manifest {
    let mb = (GROW_PAGES >> 4) + 1;
    let text = format!(
        "[service]\nid = \"org.example.grow\"\nname = \"Grow\"\nversion = \"0.1.0\"\n\
         world = \"test:node/service@0.1.0\"\nmin-level = 2\n\n[interfaces]\n\
         exports = [\"test:node/grow@0.1.0\"]\nimports = []\n\n[laws]\n\
         \"test:node/grow@0.1.0#grow\" = \"once\"\n\n[limits]\nmemory-mb = {mb}\n"
    );
    Manifest::parse(&text).unwrap()
}

/// The variable that makes [`grow_child`] start a worker in a job, as the
/// directory of its node's memory.
#[cfg(windows)]
const GROW: &str = "NOXERVE_TEST_GROW_CHILD";

/// In a process of its own, started by the test below, puts the process
/// in a job and starts a worker of [`GROWS`] through the host's own start.
/// It says the job's limit before, during and after the worker's life, and
/// what the guest's growth gave under a limit lowered to just above what
/// the process commits, and again with the limit back. Run by the tests
/// themselves, it does nothing.
#[cfg(windows)]
#[tokio::test]
async fn grow_child() {
    let Ok(node) = std::env::var(GROW) else {
        return;
    };
    NodeMemory::open(&node, 1 << 20).unwrap();
    let process = Process::new(Path::new(&node), "alice", 1);
    let level = grows().service.min_level;
    let wasm = wat::parse_str(GROWS).unwrap();
    let component = process.host.compile(&wasm, level).unwrap();
    NodeMemory::open(&node, 1 << 20)
        .unwrap()
        .job(JOB_ALLOWANCE)
        .unwrap();
    let before = job::limit_now().unwrap();
    let mut worker = process.start_of(&component, grows()).await.unwrap();
    let during = job::limit_now().unwrap();
    // Enough for the host's own allocations beside what the process
    // commits now, and less than the growth.
    job::set_raw(job::committed() + (8 << 20)).unwrap();
    let lowered = grow(&mut worker).await;
    job::set_raw(during).unwrap();
    let back = grow(&mut worker).await;
    drop(worker);
    let after = job::limit_now().unwrap();
    println!("grow {before} {during} {lowered} {back} {after}");
    std::io::stdout().flush().unwrap();
}

/// What the guest of `worker` got from its growth, the old size of its
/// memory in pages or -1, or how the call failed.
#[cfg(windows)]
async fn grow(worker: &mut Hosted) -> String {
    match worker
        .call("test:node/grow@0.1.0.grow", &[])
        .await
        .as_deref()
    {
        Ok([wasmtime::component::Val::S32(n)]) => n.to_string(),
        other => {
            let failed = format!("{other:?}");
            format!("failed:{}", failed.replace(' ', "_"))
        }
    }
}

/// A worker started through the host's own start raises its process's
/// job's limit by its lease while it lives, and lowers it after. A guest
/// whose growth the job refuses gets -1, neither a trap nor an end of the
/// process, and the growth refused leaves its budget whole, so the same
/// growth succeeds once the limit is back.
#[cfg(windows)]
#[test]
fn a_guest_past_its_jobs_limit_gets_no_memory_and_runs_on() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "host::node::tests::grow_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(GROW, dir.path().join("node"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}");
    let told = said
        .lines()
        .find_map(|l| l.split_once("grow ").map(|(_, c)| c.to_owned()))
        .unwrap_or_else(|| panic!("the child said nothing of its worker: {said}"));
    let told: Vec<&str> = told.split_whitespace().collect();
    let lease = NodeMemory::lease_mb(u32::try_from((GROW_PAGES >> 4) + 1).unwrap());
    let mib = |mb: u64| (mb << 20).to_string();
    assert_eq!(
        told,
        [
            mib(JOB_ALLOWANCE).as_str(),
            mib(JOB_ALLOWANCE + lease).as_str(),
            "-1",
            "1",
            mib(JOB_ALLOWANCE).as_str()
        ]
    );
}

#[test]
fn the_cap_and_the_weights_are_checked_when_given() {
    let dir = tempfile::tempdir().unwrap();
    let memory = NodeMemory::open(dir.path().join("node"), 128).unwrap();
    assert_eq!(memory.cap_mb().unwrap(), 128);
    // The cap is written once, so the same cap opens and another is refused.
    NodeMemory::open(dir.path().join("node"), 128).unwrap();
    assert!(NodeMemory::open(dir.path().join("node"), 96).is_err());
    assert!(Tenancy::new(memory.clone(), "alice".into(), 0).is_err());
    assert!(Tenancy::new(memory.clone(), "a".repeat(MAX_ACCOUNT + 1), 1).is_err());
    assert!(Tenancy::new(memory.clone(), String::new(), 1).is_err());
    #[cfg(unix)]
    {
        // A link where the directory would be is refused.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path().join("node"), &link).unwrap();
        assert!(NodeMemory::open(&link, 128).is_err());
    }
    // A job object is Windows's, and elsewhere it is refused. On Windows a
    // process of its own takes one (`a_jobs_limit_follows_the_leases`).
    #[cfg(not(windows))]
    assert!(memory.clone().job(64).is_err());
    // A cgroup's limit is the cap and the allowance beside it, and one
    // that would pass what memory.max takes is refused on every system.
    let cgroup = dir.path().join("cgroup");
    std::fs::create_dir(&cgroup).unwrap();
    assert!(memory.clone().cgroup(&cgroup, u64::MAX - 64).is_err());
    let given = memory.clone().cgroup(&cgroup, 32);
    if cfg!(target_os = "linux") {
        // A directory stands in for the cgroup, and the files the kernel
        // reads are written.
        given.unwrap();
        let max = std::fs::read_to_string(cgroup.join("memory.max")).unwrap();
        assert_eq!(max, format!("{}\n", 160u64 << 20));
        let procs = std::fs::read_to_string(cgroup.join("cgroup.procs")).unwrap();
        assert_eq!(procs, format!("{}\n", std::process::id()));
        // The allowance is the node's, written once as the cap is.
        memory.clone().cgroup(&cgroup, 32).unwrap();
        assert!(memory.cgroup(&cgroup, 64).is_err());
    } else {
        // Nothing is written where the system has no cgroups.
        assert!(given.is_err());
        assert!(!dir.path().join("node").join(ALLOWANCE).exists());
    }
}

#[test]
fn a_lease_number_that_would_overflow_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let node = fresh_node(&dir, 64);
    // A live lease with the last number.
    let last = File::create(node.join(lease_name(u64::MAX, 8))).unwrap();
    last.lock().unwrap();
    let alice = Tenancy::new(NodeMemory { dir: node }, "alice".into(), 1).unwrap();
    assert!(alice.take(manifest_mb(8), PEER).is_err());
}
