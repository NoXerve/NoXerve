# Platform assumptions

This document lists what the runtime library needs from the node and the program it runs in, and what it deliberately does not assume. The goal is a library that works wherever a worker can send a frame to a neighbour.

## What the runtime library needs from below

| Need | Why | Notes |
|---|---|---|
| A clock | the pacer: the one source of ticks from which the runtime library counts its rounds and waits | A local monotonic clock, read only by the driver ([architecture.md](architecture.md#the-deterministic-core)). Not a synchronized wall clock. |
| Randomness | peer keys, and an incarnation without storage | A cryptographic source, read only by the driver; every other choice is a draw by pedigree. |
| A task executor | run many calls and timers at once | Any async executor; threads are not required. |
| Frames to a neighbour | everything between workers | Send and receive bounded byte frames over some link. |
| Memory | everything | Bounded; no assumption of 64-bit pointers. |
| Storage | packages, `/data`, replicated state on disk | **Optional** for `map`, `log` and `blob` copies, which recover from their replicas. A worker that votes for a hold needs it, since without a data directory it never votes. So does `register` state that must survive a restart of every replica of its key. |

The design assumes no operating system (the code does, today; see [below](#where-the-code-is-today)).

## Links are drivers

Every transport is an optional **link driver**: today QUIC, Unix sockets and shared memory, and later TCP, Bluetooth Low Energy, serial lines or LoRa. The runtime library uses the drivers it has, and two workers talk over any link they share, or, when they share none, through a worker of their group that links to both (a relayed link, below). Since every worker is its own process, two workers on the same node also talk over a link: a Unix socket today, and shared memory (planned), pairwise between the two processes with nothing in between.

A driver declares what it provides:

| Property | Meaning |
|---|---|
| reliable | frames are not lost |
| ordered | frames arrive in the order sent |
| max frame size | the largest frame it carries |
| encrypted | frames are authenticated and encrypted end to end |
| authenticated | the connection proves the peer's peer ID |
| same node only | the link reaches only workers on the same node |

The runtime library adds only what is missing (planned): framing, retries, fragmentation, and encryption (Noise, or EDHOC on constrained links).

```mermaid
flowchart TD
    core["NoXerve runtime library<br/>membership, placement, state, calls"]
    adapt["links layer<br/>adds framing, retries, fragmentation,<br/>encryption only where a driver lacks them"]
    quic["QUIC<br/>reliable, ordered, encrypted"]
    tcp["TCP (planned)<br/>reliable, ordered"]
    shm["shared memory<br/>reliable, ordered, same node"]
    lora["LoRa (later)<br/>small frames, lossy"]
    core --> adapt
    adapt --> quic
    adapt --> tcp
    adapt --> shm
    adapt --> lora
```

For example, QUIC already provides everything, so the library adds nothing; over plain TCP it would add framing and encryption; over LoRa, fragmentation, retries and encryption.

Addresses name their link explicitly. The program gives the runtime library link-qualified addresses to listen on and to join through:

```rust
Worker::builder("org.example.greeter")
    .admit(admit)
    .listen("quic://[::]:43100")
    .advertise("quic://[2001:db8::11]:43100")
    .listen("unix:///run/greeter.sock")
    .join("quic://192.168.1.10:43100")
```

IP addresses belong to the links that use IP, not to the protocol. Each worker has its own links and addresses; on a node with several workers, the program that starts them (a service manager's daemon) gives each its own.

## Relayed links

Two workers of a group do not always share a link: one is behind a NAT, one is a small device on a serial or radio link to a single other worker, its hub, or a partition cuts some pairs and not others. The runtime library then reaches the worker through one or two workers that link to both, like a USB hub, but with failover: when a relay fails, the next one takes over.

- **What it needs from the links.** Nothing more than frames to a neighbour. A relay passes the bytes of a stream from one of its links to another; each hop may be a different driver: today QUIC or a Unix socket, and later, for example, a serial line from the relay to a device.
- **End to end.** The two ends run TLS 1.3 inside the stream, with the same self-signed Ed25519 certificates and peer checks as the QUIC link, so the result is encrypted and authenticated end to end whatever the hops provide. The relays see ciphertext and the routing fields only. Admission stays with the two ends.
- **Bounded buffers.** On each hop, the receiver of a stream's bytes grants the sender credit, a window at a time. A relay holds at most a window for each direction of each stream it passes on, and accepts a stream only while both windows fit in its total (128 KiB and 64 MiB by default, `WorkerBuilder::relay_limits`). A fast sender behind a slow hop waits for credit; a sender that ignores its credit loses the stream.
- **Choosing a relay.** Each worker lists in its membership metadata up to three workers that hold a direct link to it, and up to eight if it dialled all of its links, as a worker that accepts none does. A worker that cannot link to another orders candidate relays by a rendezvous score keyed by the destination: the listed ones it links to first, then the workers it links to that a listed link joins to them, then its other links, and only then the listed ones it would dial: no dial comes before a path it holds ([placement.md, "Relays"](placement.md#relays)). Whenever a listed path exists, the first stream takes one; an attempt opens at most three streams and dials at most six workers. At most two relays sit on a path.
- **Invisible to services.** A service names a function, a key or a worker of its group, never a path. Calls, callables, sessions, state and membership use a relayed link as they use a direct one.

```mermaid
sequenceDiagram
    participant A as worker A (QUIC only)
    participant H as worker H, the hub (QUIC and a serial line, planned)
    participant D as worker D (a serial line only, planned)
    Note over A,D: A has no link to D; D lists H in its metadata
    A->>H: relay-open to D, hops 2 (on the QUIC link)
    H->>D: relay-open to D, hops 1 (on the serial link)
    D-->>H: relay-opened
    H-->>A: relay-opened
    A->>D: (through H) TLS 1.3 handshake, both certificates checked
    A->>D: (through H) hello, admission, then calls
    D-->>A: (through H) replies
```

The frames and rules are in [protocol.md](protocol.md), sections 4.4 and 9.8.

## Link drivers in the code

[`noxerve-net`](../crates/noxerve-net/src/lib.rs) has the driver interface and three drivers, tested on loopback: QUIC, Unix sockets and shared memory, and the end-to-end session of relayed links. The runtime library uses QUIC and Unix sockets between worker processes, for admission, membership, calls, callables and state ([protocol.md](protocol.md) section 9), and relays over them between workers that share no link; it does not use shared memory yet. TCP, and the library's own framing and encryption for links that lack them, are planned.

### The interface

- A **`Link`** is a driver. It declares its `LinkProperties` (the table above), can `listen(addr)`, and can `connect(addr, expected_peer)`.
- A **`Listener`** `accept()`s connections. Handshakes run in the background, so a slow or failing peer does not hold up others.
- A **`Connection`** carries frames both ways: `send(frame)`, `recv()` (which returns nothing once the peer has closed), `peer_id()` and `close()`. Frames arrive whole and in order. A frame above the link's maximum is refused: by the sender before anything is sent, and by the receiver before it reads the frame, after which the connection is unusable. The default maximum is 1 MiB.
- A **`RelaySession`** runs the session of a relayed link over a **`Carrier`**, anything that delivers chunks of bytes in order (the runtime library's relayed streams), and gives a `Connection` like any driver's: reliable, ordered, encrypted and authenticated end to end. A carrier with flow control holds back what it may not pass on yet, and the session waits for it (`ready`) before each frame.
- A **`LinkAddr`** is a link-qualified address: `quic://host:port` (IPv6 in brackets, as in `quic://[::1]:43100`), `unix:///absolute/path` or `shm:///absolute/path`.

Every connection is authenticated, whatever the driver: `peer_id()` is the ID the other side proved it holds the peer key for. Only once the peer has proved its key, in either direction, does the driver look at its ID: with `expected_peer`, `connect` fails unless the peer has that ID, and the driver asks an **admission hook** whether to accept it. The hook is a filter on peer IDs; the runtime library leaves it open and decides on the hello that follows, with the program's admission decision, which every worker must have.

### Peer keys and peer IDs

A worker's peer key is an Ed25519 key pair. Its peer ID is the BLAKE3 hash of the 32 bytes of the public key, written as 64 lowercase hexadecimal digits. The key is stored as a PEM-encoded PKCS#8 file (`-----BEGIN PRIVATE KEY-----`, readable with `openssl pkey`); on Unix the file's permissions are `0600`. `PeerKey` generates, saves and loads it.

### QUIC

The QUIC driver uses quinn and rustls, with TLS 1.3 only. Each side presents a self-signed certificate made from its peer key. There is no certificate authority: both sides' verifiers accept any well-formed, self-signed Ed25519 certificate, check its signature, and derive the peer ID from its public key, so the certificate only carries the key. TLS 1.3 proves that the peer holds the private key, and gives forward secrecy and authenticated encryption. This is mutual TLS with the peer ID pinned when the caller names one.

A connection uses one bidirectional QUIC stream, and the transport parameters allow no other: the accepting side lets the connecting side open that one stream, and neither side may open a unidirectional one. Each side first writes a 4-byte stream header; then every frame is a 4-byte big-endian length followed by the frame. The connecting side waits for the accepting side's header, so `connect` returns only once the accepting side has authenticated and admitted it. A side that refuses its peer closes the connection with application error code 2.

```mermaid
sequenceDiagram
    participant C as connecting worker
    participant A as accepting worker
    C->>A: QUIC + TLS 1.3 handshake, both present self-signed Ed25519 certificates and prove their keys
    Note over C: once the handshake has completed: derives A's peer ID,<br/>compares it with the expected peer, asks admission
    Note over A: once the handshake has completed: derives C's peer ID,<br/>asks admission
    C->>A: opens the frame stream, writes the stream header
    A->>C: writes the stream header
    Note over C,A: connected: length-prefixed frames both ways
```

The driver uses rustls with the *ring* crypto provider, which builds on every platform CI runs. It has no post-quantum key exchange; moving to a provider with one changes one function.

### Unix sockets

The Unix-socket driver (Unix only) links two workers on the same node. Its properties: reliable, ordered, authenticated, same node only, not encrypted. It relies on the operating system's process isolation, as described in [security.md](security.md); the socket's directory should be private to the workers' account. Dropping a listener removes its socket file.

A socket proves nothing about the process at the other end, so the two sides prove their peer keys with a signed challenge before any frame:

```mermaid
sequenceDiagram
    participant C as connecting worker
    participant A as accepting worker
    C->>A: header, C's public key, random challenge c
    A->>C: header, A's public key, random challenge a, A's signature
    Note over C: checks A's signature, derives A's peer ID,<br/>compares it with the expected peer, asks admission
    C->>A: C's signature
    Note over A: checks C's signature, derives C's peer ID, asks admission
    A->>C: admitted (or not)
    Note over C,A: connected: length-prefixed frames both ways
```

Each signature covers a label naming the signer's role, both challenges and both public keys. Fresh challenges keep an old handshake from being replayed, and the role label keeps one side's signature from being reused as the other's. After the handshake, frames use the same 4-byte length prefix as on QUIC.

### Shared memory

The shared-memory driver (Unix only; tested on Linux and macOS) is the fast path between two worker processes on the same node. Its properties are the Unix-socket driver's: reliable, ordered, authenticated, same node only, not encrypted. It implements the same `Link`, `Listener` and `Connection` interface, so it is a drop-in driver. Shared memory is pairwise: each connection has its own region, mapped by its two processes only. There is no hub or daemon on the node.

An address `shm:///path` names a Unix socket. A connection starts there with the Unix-socket driver's signed-challenge handshake (under its own header), so `peer_id()` is authenticated and the admission hook decides, as on that driver. Then the accepting side creates the region and passes it over the socket:

```mermaid
sequenceDiagram
    participant C as connecting worker
    participant A as accepting worker
    Note over C,A: signed-challenge handshake on the Unix socket,<br/>as on the Unix-socket link
    C->>A: capacity of the ring C sends on
    Note over A: creates the region holding both rings,<br/>and a socket pair for the second doorbell
    A->>C: both ring capacities, with the region's file<br/>and one end of the socket pair attached (SCM_RIGHTS)
    Note over C: checks the capacities and the file, maps the region
    C->>A: ready
    Note over C,A: connected: frames through the two rings,<br/>wake-ups on the two sockets
```

The region is an anonymous file: on Linux a memfd, sealed so that its size cannot change; on macOS a POSIX shared memory object, opened under a random name with mode `0600` and unlinked at once, whose size cannot change once set. Neither has a name another process could open. The receiving side checks the file's size (and on Linux its seals) before mapping it, so a mapped byte can never fault.

The region holds two single-producer, single-consumer rings, one per direction. A frame in a ring is a 4-byte length and the frame's bytes; both may wrap around the end of the ring. Each ring has a `head` and a `tail`, atomic byte counters on cache lines of their own: the producer writes a frame after `tail` and then advances `tail`, the consumer copies the frame out and then advances `head`, so each byte belongs to one side at a time. A frame is copied twice, into the ring and out of it, as through a socket, but without a system call. The `unsafe` code that maps the region and copies bytes in and out of it is one small module; every offset it uses is masked with the capacity it validated, and every value it reads from the region is checked before use, so a misbehaving peer can break the connection, not the process.

Each side chooses the capacity of the ring it sends on (2 MiB by default, a power of two between 4 KiB and 1 GiB), and its `max_frame_size` is at most that capacity less 4 bytes, so every frame it agrees to send fits. As on the other links, a larger frame is refused by the sender, and a frame above the receiver's own maximum is refused by the receiver before it reads it.

**Wake-ups.** A side that finds its ring empty (or full, when sending) spins on it for up to 50 µs, yielding to the executor between bursts. Then it sets a waiting flag in the region, checks the ring once more, and sleeps reading a socket. The other side checks that flag after each frame it writes or frees, and only when it was set writes one byte to the socket. So frames cost no system call while both sides keep up, and a sleeping side is woken by one byte per batch. There are two doorbells, so that sending and receiving never read each other's bytes: the handshake socket says "a frame is in your ring", and the socket pair says "there is room in your ring". Sockets rather than a futex or an eventfd: they plug into the async executor on Linux and macOS alike, need no thread blocked in the kernel, and tell when the peer is gone.

**A peer that dies** closes its sockets, whatever the cause. The sleeping side wakes on end of file: `recv` returns the frames still in the ring, then `Ok(None)`, and a `send` waiting for room fails with `Closed`. `close` shuts down the sending half of the handshake socket, which the peer's `recv` sees the same way.

**Benchmarks.** `cargo bench -p noxerve-net --bench links` measures the three drivers between two processes on one machine: the round-trip time of one frame there and back (p50 and p99), and the throughput of frames sent back to back in one direction for one second. Each process runs a single-threaded tokio runtime. The figures below are the medians of five runs on an Apple M3 (4 performance and 4 efficiency cores, 16 GB) with macOS 27.2, Rust 1.97, run under `nice -n 15` while other builds were running (load average 5 to 10); single runs varied by up to four times, so read them as orders of magnitude.

| Link | Frame | RTT p50 | RTT p99 | Throughput | Frames per second |
|---|---|---|---|---|---|
| shared memory | 64 B | 0.3 µs | 15 µs | 358 MiB/s | 5.9 M |
| shared memory | 4 KiB | 1.0 µs | 17 µs | 11,800 MiB/s | 3.0 M |
| shared memory | 256 KiB | 39 µs | 87 µs | 25,600 MiB/s | 102 k |
| Unix socket | 64 B | 6.5 µs | 14 µs | 71 MiB/s | 1.2 M |
| Unix socket | 4 KiB | 7.3 µs | 16 µs | 2,290 MiB/s | 587 k |
| Unix socket | 256 KiB | 412 µs | 766 µs | 1,270 MiB/s | 5.1 k |
| QUIC, loopback | 64 B | 222 µs | 380 µs | 7 MiB/s | 120 k |
| QUIC, loopback | 4 KiB | 712 µs | 1.5 ms | 11 MiB/s | 2.8 k |
| QUIC, loopback | 256 KiB | 40 ms | 55 ms | 11 MiB/s | 44 |

The shared-memory link is clearly the fastest. Its median round trip is 7 to 20 times shorter than the Unix socket's, and its throughput 5 to 20 times higher. While both sides poll, a frame crosses as one copy in and one copy out, with no system call and no scheduler wake-up. Its p99 is where a side had stopped polling and was woken through the socket. A Unix socket costs a system call per frame on each side, and on macOS its buffer is 8 KiB, so a 256 KiB frame crosses in about 32 wake-ups each way. QUIC adds encryption, user-space acknowledgements and pacing timers; its numbers here are a reference for the same interface, not a tuned QUIC setup.

## Assumptions the design avoids

The runtime library is designed not to assume:

- **filesystem paths.** Hosted services see fixed spaces (`/data`, `/cache`, `/assets`), and the host decides where they live, or whether they exist. See [packages.md](packages.md).
- **threads or processes.** Inside a worker process, work is tasks on an executor. On an operating system each worker is one process, but the runtime library starts no processes itself; starting worker processes is the job of a service manager's daemon (see [architecture.md](architecture.md#starting-services-the-service-managers-job)).
- **DNS.** Services are found by id; peers are found by link address or through gossip.
- **a synchronized wall clock.** Ordering uses logical clocks and stamps; the pacer reads a local monotonic clock, and every wait is a count of its ticks.
- **64-bit pointers.**
- **an always-on connection.** A node that is cut off keeps working on what it has (static stability, see [zero-center.md](zero-center.md)).

## How NoXerve ships

**Supported now: on an operating system.** Each worker is an ordinary process on Linux, macOS or Windows. CI runs the tests on all three. What one process per worker costs is in [architecture.md](architecture.md#why-one-worker-per-process).

**Planned through the hardening list:** a build of the runtime library without an operating system (principle 12; [hardening list](security.md#principles-not-yet-enforced)).

**Not planned:** an appliance OS image that boots straight into a program that embeds the runtime library, and a unikernel build.

The node's own kernel handling interrupts, devices and scheduling is fine. So is the operating system's service manager (systemd, launchd) starting a NoXerve service manager's daemon at boot. Both are local to one node, not a center of the network.

## Small devices

Two further kinds of node are kept in mind but not designed: **Embedded**, a microcontroller as a node, running one small worker, and **Leaf**, a device that only offers or uses a service through a nearby node. Nothing in the protocol should rule them out, which is why the runtime library is designed to assume so little. There is no work planned on them yet.

## Where the code is today

The separation above is the target. The current crates use the Rust standard library and tokio, and run on Linux, macOS and Windows only. The pure crates ([placement](../crates/noxerve-placement/src/lib.rs), [replication](../crates/noxerve-replication/src/lib.rs), [datatype](../crates/noxerve-datatype/src/lib.rs)) do no I/O, which keeps them portable. The link drivers in [`noxerve-net`](../crates/noxerve-net/src/lib.rs) run on tokio, the operating system's sockets and, between processes on one node, shared memory; the `Link`, `Listener` and `Connection` interface itself depends on neither.
