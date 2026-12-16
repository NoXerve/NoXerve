//! Round-trip latency and throughput of the link drivers, between two
//! processes on this machine.
//!
//! ```text
//! cargo bench -p noxerve-net --bench links [shm] [unix] [quic]
//! ```
//!
//! For each link, the benchmark listens, starts a copy of itself as the peer
//! process, and measures over the one connection:
//!
//! * round-trip latency: one frame there and the same frame back, p50 and
//!   p99 over many round trips;
//! * throughput: frames sent back to back in one direction for about a
//!   second, until the peer confirms it received them all.
//!
//! Each process runs a single-threaded tokio runtime.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use noxerve_net::{Connection, Link, LinkAddr, PeerKey, QuicLink};

/// Frame sizes measured.
const SIZES: [usize; 3] = [64, 4 << 10, 256 << 10];
/// The most time spent on round trips for one size.
const LATENCY_TIME: Duration = Duration::from_secs(2);
/// The most round trips for one size.
const LATENCY_ROUNDS: usize = 50_000;
/// How long frames are sent for the throughput of one size.
const THROUGHPUT_TIME: Duration = Duration::from_secs(1);
/// A control frame starts with a zero byte; data frames never do.
const SINK: &[u8] = b"\0sink";
const STOP: &[u8] = b"\0stop";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    if args.first().map(String::as_str) == Some("--peer") {
        runtime.block_on(peer(&args[1], args[2].parse().unwrap()));
        return;
    }
    let wanted: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| !a.starts_with("--"))
        .collect();
    println!("| Link | Frame | RTT p50 | RTT p99 | Throughput | Frames/s |");
    println!("|---|---|---|---|---|---|");
    for name in ["shm", "unix", "quic"] {
        if wanted.is_empty() || wanted.contains(&name) {
            runtime.block_on(bench(name));
        }
    }
}

fn key() -> Arc<PeerKey> {
    Arc::new(PeerKey::generate().unwrap())
}

fn link(name: &str) -> Box<dyn Link> {
    match name {
        #[cfg(unix)]
        "shm" => Box::new(noxerve_net::ShmLink::new(key())),
        #[cfg(unix)]
        "unix" => Box::new(noxerve_net::UnixLink::new(key())),
        "quic" => Box::new(QuicLink::new(&key()).unwrap()),
        other => panic!("no {other} link on this system"),
    }
}

/// The peer process: echoes frames, and on `SINK` counts them until
/// `STOP`, then answers with the count.
async fn peer(name: &str, addr: LinkAddr) {
    let conn = link(name).connect(&addr, None).await.unwrap();
    while let Some(frame) = conn.recv().await.unwrap() {
        if frame == SINK {
            let mut count = 0u64;
            while conn.recv().await.unwrap().unwrap() != STOP {
                count += 1;
            }
            conn.send(Bytes::from(count.to_be_bytes().to_vec()))
                .await
                .unwrap();
        } else {
            conn.send(frame).await.unwrap();
        }
    }
}

async fn bench(name: &str) {
    #[cfg(not(unix))]
    if name != "quic" {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let addr: LinkAddr = match name {
        "quic" => "quic://127.0.0.1:0".parse().unwrap(),
        "unix" => LinkAddr::unix(dir.path().join("bench.sock")),
        _ => LinkAddr::shm(dir.path().join("bench.sock")),
    };
    let link = link(name);
    let listener = link.listen(&addr).await.unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--peer", name, &listener.local_addr().to_string()])
        .spawn()
        .unwrap();
    let conn = listener.accept().await.unwrap();

    for size in SIZES {
        let frame = Bytes::from(vec![0x5a; size]);
        let (p50, p99) = latency(&*conn, &frame).await;
        let (bytes_per_s, frames_per_s) = throughput(&*conn, &frame).await;
        println!(
            "| {name} | {} | {} | {} | {:.0} MiB/s | {} |",
            human_size(size),
            human_time(p50),
            human_time(p99),
            bytes_per_s / (1 << 20) as f64,
            human_count(frames_per_s),
        );
    }
    conn.close().await;
    drop(conn);
    child.wait().unwrap();
}

async fn latency(conn: &dyn Connection, frame: &Bytes) -> (Duration, Duration) {
    for _ in 0..200 {
        conn.send(frame.clone()).await.unwrap();
        conn.recv().await.unwrap().unwrap();
    }
    let mut rounds = Vec::with_capacity(LATENCY_ROUNDS);
    let start = Instant::now();
    while rounds.len() < LATENCY_ROUNDS && start.elapsed() < LATENCY_TIME {
        let sent = Instant::now();
        conn.send(frame.clone()).await.unwrap();
        let echo = conn.recv().await.unwrap().unwrap();
        rounds.push(sent.elapsed());
        assert_eq!(echo.len(), frame.len());
    }
    rounds.sort();
    (rounds[rounds.len() / 2], rounds[rounds.len() * 99 / 100])
}

async fn throughput(conn: &dyn Connection, frame: &Bytes) -> (f64, f64) {
    conn.send(Bytes::from_static(SINK)).await.unwrap();
    let start = Instant::now();
    let mut count = 0usize;
    while start.elapsed() < THROUGHPUT_TIME {
        for _ in 0..16 {
            conn.send(frame.clone()).await.unwrap();
        }
        count += 16;
    }
    conn.send(Bytes::from_static(STOP)).await.unwrap();
    let received = conn.recv().await.unwrap().unwrap();
    let seconds = start.elapsed().as_secs_f64();
    assert_eq!(
        u64::from_be_bytes((*received).try_into().unwrap()),
        count as u64
    );
    (
        (count * frame.len()) as f64 / seconds,
        count as f64 / seconds,
    )
}

fn human_size(bytes: usize) -> String {
    if bytes >= 1 << 10 {
        format!("{} KiB", bytes >> 10)
    } else {
        format!("{bytes} B")
    }
}

fn human_time(d: Duration) -> String {
    let micros = d.as_secs_f64() * 1e6;
    if micros < 10.0 {
        format!("{micros:.1} µs")
    } else {
        format!("{micros:.0} µs")
    }
}

fn human_count(n: f64) -> String {
    if n >= 1e6 {
        format!("{:.2} M", n / 1e6)
    } else if n >= 1e3 {
        format!("{:.0} k", n / 1e3)
    } else {
        format!("{n:.0}")
    }
}
