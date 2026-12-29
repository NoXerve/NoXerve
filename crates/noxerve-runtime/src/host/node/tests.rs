//! Tests of the node's memory, through the host's own start of a worker
//! and of a new instance in place of one that ended, and through processes
//! of their own that hold leases and end.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::host::tests::spawn_compiled;
use crate::host::{Host, Hosted};
use noxerve_pkg::Manifest;
use wasmtime::component::Component;

/// A component with one memory of one page, which needs nothing built.
const COMPONENT: &str = "(component (core module $m (memory 1)) (core instance (instantiate $m)))";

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

    /// Starts a worker of `mb` MiB, through the host's own start.
    async fn start(&self, mb: u32) -> Result<Hosted, HostError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = self
            .roots
            .path()
            .join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
        std::fs::create_dir_all(&root).unwrap();
        spawn_compiled(&self.host, &root, &self.component, manifest(mb), None, None).await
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
    let lease = alice.take(128, PEER).unwrap();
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
    let past = match alice.take(128, PEER) {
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
    let Err(HostError::NoRoom(refused)) = alice.take(8, PEER) else {
        panic!("took room beside a lease it cannot read");
    };
    assert_eq!(refused.odd, vec![other.clone()]);
    assert!(node.join(&other).exists());
    // Its process ended, so it is gone like any lease whose lock is free.
    drop(lease);
    assert_eq!(held(&node), (0, Vec::new()));
    assert!(!node.join(&other).exists());
    alice.take(8, PEER).unwrap();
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
                        tenancy.take(64, PEER)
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
    let lease = tenancy.take(parts[3].parse().unwrap(), PEER);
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
    bob.take(64, PEER).unwrap();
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
    // A cgroup's limit below the cap is refused, on every system.
    let cgroup = dir.path().join("cgroup");
    std::fs::create_dir(&cgroup).unwrap();
    assert!(memory.clone().cgroup(&cgroup, 64).is_err());
    let given = memory.cgroup(&cgroup, 160);
    if cfg!(target_os = "linux") {
        // A directory stands in for the cgroup, and the files the kernel
        // reads are written.
        given.unwrap();
        let max = std::fs::read_to_string(cgroup.join("memory.max")).unwrap();
        assert_eq!(max, format!("{}\n", 160u64 << 20));
        let procs = std::fs::read_to_string(cgroup.join("cgroup.procs")).unwrap();
        assert_eq!(procs, format!("{}\n", std::process::id()));
    } else {
        assert!(given.is_err());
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
    assert!(alice.take(8, PEER).is_err());
}
