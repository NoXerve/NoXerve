//! A network for the workers of one test, with faults the test injects.
//!
//! Every worker listens on a Unix socket of its own and advertises the
//! address of a proxy in front of it, so every link to the worker passes
//! through the proxy. The connecting side of a Unix link sends its public
//! key in the clear before anything else (the link's handshake), so the
//! proxy knows which worker opened each connection, and the test can:
//!
//! - **partition** the workers into sides: connections between sides are
//!   cut at once and refused until [`Net::heal`];
//! - **sever** every open connection: frames in flight are lost, and the
//!   workers reconnect;
//! - **slow** a worker down: its traffic, both ways, waits before it is
//!   passed on, as if the worker or its link were overloaded.
//!
//! The faults are decided by the test, never by a clock: a test checks
//! what the workers decide, not how long they take.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noxerve_runtime::net::PeerKey;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::AbortHandle;

/// The connecting side's first bytes: the header `NXU1` and its public key.
const HELLO: usize = 4 + 32;

/// One worker's place on the net.
#[derive(Clone, Debug)]
pub struct Slot {
    /// Its index.
    pub index: usize,
    /// Its peer key's file.
    pub key_file: PathBuf,
    /// The address it advertises: its proxy's.
    pub advertised: String,
}

#[derive(Default)]
struct State {
    /// Each slot's side; slots on different sides cannot reach each other.
    side: Vec<u32>,
    /// The pairs of slots, smaller first, between which no new connection
    /// opens.
    refused: HashSet<(usize, usize)>,
    /// Each slot's current listening socket.
    upstream: Vec<Option<PathBuf>>,
    /// How long each slot's traffic waits, if it is slowed down.
    delay: Vec<Option<Duration>>,
    /// Public key to slot.
    keys: HashMap<[u8; 32], usize>,
    /// Open connections.
    open: Vec<Open>,
    /// How many times each slot listened anew.
    generation: Vec<u32>,
}

/// An open connection: from, to, the tasks that carry it, and the pieces
/// carried back to the side that connected.
type Open = (Option<usize>, usize, [AbortHandle; 2], Arc<AtomicUsize>);

impl State {
    fn blocked(&self, from: Option<usize>, to: usize) -> bool {
        from.is_some_and(|f| self.side[f] != self.side[to])
    }

    fn refuses(&self, from: Option<usize>, to: usize) -> bool {
        from.is_some_and(|f| self.refused.contains(&(f.min(to), f.max(to))))
    }
}

/// The test's network. Dropping it removes its sockets.
pub struct Net {
    dir: tempfile::TempDir,
    state: Arc<Mutex<State>>,
    /// Sends after each piece carried back to a side that connected.
    carried: Arc<tokio::sync::watch::Sender<u64>>,
    proxies: Mutex<Vec<AbortHandle>>,
}

impl Default for Net {
    fn default() -> Self {
        Self::new()
    }
}

impl Net {
    /// An empty network. Call it inside a Tokio runtime.
    pub fn new() -> Net {
        // Unix socket paths are short (104 bytes on macOS): a short root.
        let dir = tempfile::Builder::new()
            .prefix("nx")
            .tempdir_in(short_tmp())
            .expect("a temporary directory");
        Net {
            dir,
            state: Arc::default(),
            carried: Arc::new(tokio::sync::watch::Sender::new(0)),
            proxies: Mutex::default(),
        }
    }

    /// The directory the network keeps its sockets and keys in.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// Adds a slot: a peer key and a proxy that listens for it.
    pub fn add(&self) -> Slot {
        let mut st = self.state.lock().expect("net lock");
        let index = st.side.len();
        let key_file = self.dir.path().join(format!("{index}.key"));
        let key = PeerKey::load_or_generate(&key_file).expect("a peer key");
        st.keys.insert(key.public_key(), index);
        st.side.push(0);
        st.upstream.push(None);
        st.delay.push(None);
        st.generation.push(0);
        let path = self.dir.path().join(format!("{index}.s"));
        let listener = UnixListener::bind(&path).expect("the proxy's socket");
        let task = tokio::spawn(proxy(
            listener,
            index,
            self.state.clone(),
            self.carried.clone(),
        ));
        self.proxies
            .lock()
            .expect("proxies lock")
            .push(task.abort_handle());
        Slot {
            index,
            key_file,
            advertised: format!("unix://{}", path.display()),
        }
    }

    /// A new address for slot `index` to listen on; its proxy passes
    /// connections to it from now on.
    pub fn listen(&self, index: usize) -> String {
        let mut st = self.state.lock().expect("net lock");
        st.generation[index] += 1;
        let path = self
            .dir
            .path()
            .join(format!("{index}.{}.r", st.generation[index]));
        st.upstream[index] = Some(path.clone());
        format!("unix://{}", path.display())
    }

    /// Splits the slots into `sides`; a slot in none of them is on a side
    /// of its own. Connections between sides are cut now and refused until
    /// [`heal`](Self::heal).
    pub fn partition(&self, sides: &[&[usize]]) {
        let mut st = self.state.lock().expect("net lock");
        let n = st.side.len();
        for (i, s) in st.side.iter_mut().enumerate() {
            *s = (n + i) as u32;
        }
        for (k, side) in sides.iter().enumerate() {
            for &i in *side {
                st.side[i] = k as u32;
            }
        }
        cut(&mut st, |st, from, to| st.blocked(from, to));
    }

    /// Cuts slot `index` off from every other slot.
    pub fn isolate(&self, index: usize) {
        let others: Vec<usize> = (0..self.len()).filter(|&i| i != index).collect();
        self.partition(&[&others, &[index]]);
    }

    /// Which side each slot is on, to restore later with
    /// [`set_sides`](Self::set_sides).
    pub fn sides(&self) -> Vec<u32> {
        self.state.lock().expect("net lock").side.clone()
    }

    /// Puts the slots on `sides`, as [`sides`](Self::sides) returned them.
    pub fn set_sides(&self, sides: Vec<u32>) {
        let mut st = self.state.lock().expect("net lock");
        let n = st.side.len();
        st.side = sides;
        // Slots added since the snapshot stay on side 0.
        st.side.resize(n, 0);
        cut(&mut st, |st, from, to| st.blocked(from, to));
    }

    /// Refuses new connections between slots `a` and `b` until
    /// [`heal`](Self::heal); those open stay open.
    pub fn refuse(&self, a: usize, b: usize) {
        let mut st = self.state.lock().expect("net lock");
        st.refused.insert((a.min(b), a.max(b)));
    }

    /// Cuts the open connections between slots `a` and `b`.
    pub fn sever_between(&self, a: usize, b: usize) {
        let mut st = self.state.lock().expect("net lock");
        cut(&mut st, |_, from, to| {
            (from, to) == (Some(a), b) || (from, to) == (Some(b), a)
        });
    }

    /// Ends every partition, and refuses no connection any more.
    pub fn heal(&self) {
        let mut st = self.state.lock().expect("net lock");
        st.refused.clear();
        for s in st.side.iter_mut() {
            *s = 0;
        }
    }

    /// Cuts every open connection now. Frames in flight are lost; the
    /// workers connect again.
    pub fn sever(&self) {
        let mut st = self.state.lock().expect("net lock");
        cut(&mut st, |_, _, _| true);
    }

    /// Cuts the open connections of slot `index`.
    pub fn sever_slot(&self, index: usize) {
        let mut st = self.state.lock().expect("net lock");
        cut(&mut st, |_, from, to| from == Some(index) || to == index);
    }

    /// Makes slot `index`'s traffic wait `delay` in each direction before
    /// it is passed on, or ends that with `None`.
    pub fn slow(&self, index: usize, delay: Option<Duration>) {
        self.state.lock().expect("net lock").delay[index] = delay;
    }

    /// Waits until slots `a` and `b` have a link that is open: a connection
    /// between them on which the side that accepted it has said hello. That
    /// side sends nothing before the hello but the second message of the
    /// handshake, so a second piece carried back to the side that
    /// connected is its hello.
    pub async fn until_linked(&self, a: usize, b: usize) {
        let mut carried = self.carried.subscribe();
        loop {
            let linked = {
                let st = self.state.lock().expect("net lock");
                st.open.iter().any(|(from, to, tasks, back)| {
                    let ends = (*from == Some(a) && *to == b) || (*from == Some(b) && *to == a);
                    ends && !tasks[1].is_finished() && back.load(Ordering::Relaxed) >= 2
                })
            };
            if linked {
                return;
            }
            carried.changed().await.expect("the net is up");
        }
    }

    /// The number of slots.
    pub fn len(&self) -> usize {
        self.state.lock().expect("net lock").side.len()
    }

    /// Whether there are no slots.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        for p in self.proxies.lock().expect("proxies lock").drain(..) {
            p.abort();
        }
        let mut st = self.state.lock().expect("net lock");
        cut(&mut st, |_, _, _| true);
    }
}

fn short_tmp() -> PathBuf {
    let tmp = PathBuf::from("/tmp");
    if tmp.is_dir() {
        tmp
    } else {
        std::env::temp_dir()
    }
}

/// Cuts the open connections that `doomed` picks.
fn cut(st: &mut State, doomed: impl Fn(&State, Option<usize>, usize) -> bool) {
    let open = std::mem::take(&mut st.open);
    let (cut, kept): (Vec<_>, Vec<_>) = open
        .into_iter()
        .filter(|(_, _, tasks, _)| !tasks[0].is_finished() || !tasks[1].is_finished())
        .partition(|&(from, to, _, _)| doomed(st, from, to));
    for (_, _, tasks, _) in cut {
        for t in tasks {
            t.abort();
        }
    }
    st.open = kept;
}

/// Accepts connections for slot `to` and passes them on while the net
/// allows it.
async fn proxy(listener: UnixListener, to: usize, state: Arc<Mutex<State>>, carried: Carried) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        tokio::spawn(carry(stream, to, state.clone(), carried.clone()));
    }
}

/// Told of each piece carried back to a side that connected.
type Carried = Arc<tokio::sync::watch::Sender<u64>>;

async fn carry(mut inbound: UnixStream, to: usize, state: Arc<Mutex<State>>, carried: Carried) {
    let mut hello = [0u8; HELLO];
    if inbound.read_exact(&mut hello).await.is_err() {
        return;
    }
    let mut public = [0u8; 32];
    public.copy_from_slice(&hello[4..]);
    let (from, upstream) = {
        let st = state.lock().expect("net lock");
        let from = st.keys.get(&public).copied();
        if st.blocked(from, to) || st.refuses(from, to) {
            return;
        }
        (from, st.upstream[to].clone())
    };
    let Some(upstream) = upstream else { return };
    let Ok(mut outbound) = UnixStream::connect(&upstream).await else {
        return;
    };
    if outbound.write_all(&hello).await.is_err() {
        return;
    }
    let (in_r, in_w) = inbound.into_split();
    let (out_r, out_w) = outbound.into_split();
    let mut st = state.lock().expect("net lock");
    // The partition may have changed while this connection was set up.
    if st.blocked(from, to) || st.refuses(from, to) {
        return;
    }
    let delay = {
        let state = state.clone();
        move || {
            let st = state.lock().expect("net lock");
            from.and_then(|f| st.delay[f]).max(st.delay[to])
        }
    };
    let back = Arc::new(AtomicUsize::new(0));
    let counted = back.clone();
    let piece = move || {
        counted.fetch_add(1, Ordering::Relaxed);
        carried.send_modify(|n| *n += 1);
    };
    let up = tokio::spawn(pump(in_r, out_w, delay.clone(), || {}));
    let down = tokio::spawn(pump(out_r, in_w, delay, piece));
    st.open
        .push((from, to, [up.abort_handle(), down.abort_handle()], back));
}

/// Copies bytes from `r` to `w`, waiting `delay()` before each piece, and
/// calls `carried` after each.
async fn pump(
    mut r: tokio::net::unix::OwnedReadHalf,
    mut w: tokio::net::unix::OwnedWriteHalf,
    delay: impl Fn() -> Option<Duration>,
    carried: impl Fn(),
) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match r.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if let Some(d) = delay() {
            tokio::time::sleep(d).await;
        }
        if w.write_all(&buf[..n]).await.is_err() {
            return;
        }
        carried();
    }
}
