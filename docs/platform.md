# Platform assumptions

Terms, boundaries, versions and owners are defined in [model.md](model.md).

This document lists what NoXerve needs from the host and the node it runs on, and what it deliberately does not assume. The goal is a library that works wherever a worker can send a frame to a neighbour.

## What crosses the host interface

NoXerve is WebAssembly, and it uses the operating system only through the imports its host gives it, since every call to the operating system belongs to the host (rule H2 in [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)). Each is an import the host grants to one component for one resource, such as a directory, a socket or a key, and nothing works without one. These imports are the outer wall below NoXerve's handles ([handles.md](handles.md#what-a-handle-is)). Each import is mechanism. The host carries out what NoXerve asks and decides nothing about it: who, when, where and how often are NoXerve's choices, made inside WebAssembly, where they are deterministic (D1).

| Import | What NoXerve uses it for | Notes |
|---|---|---|
| The network | frames to a neighbour, for everything between workers on different nodes and from clients | The host's link drivers, QUIC with its TLS among them, listen, dial, and send and receive bounded frames, on many threads ([below](#links-are-drivers)), and hand each worker's NoXerve its frames in batches, with credit on each link in each direction ([host-interface.md](host-interface.md#flow-control-and-bounds)). Each worker's own NoXerve sends and receives its own frames, and runs its own membership and links in its service's group, so nothing of a node is a choke point ([architecture.md](architecture.md#parallelism-on-a-node)). What the frames mean (hellos, admission, relays) is NoXerve's, and the bytes that arrive are parsed inside WebAssembly, or in the host by memory-safe code with no `unsafe` in the parser, fuzzed in CI (S1). Which peer a TLS handshake accepts is NoXerve's answer to the handshake's question, an event of the worker's loop ([host-interface.md](host-interface.md#how-each-case-is-served)). |
| The clock | ticks of the paces NoXerve declares, from which it counts its rounds and waits | A local monotonic clock, read only by the host, whose one timer for each worker gives a tick of each declared pace with the whole periods that passed ([host-interface.md](host-interface.md#how-each-case-is-served)). NoXerve reads no clock. Not a synchronized wall clock. |
| Entropy | new keys, and an incarnation without storage | A cryptographic source; every other choice is a draw by pedigree. |
| Keys | signing with peer keys, TLS, and verifying packages and the revocation list | Secret-key operations are the host's, as machine code: it keeps secret keys and gives NoXerve only references, in hardware where the node has it (H3); no import returns a secret key's bytes. Checking signatures and BLAKE3 digests over public data stays in WebAssembly, unless the `crypto-placement` benchmark shows a need for the host (H4). |
| Files | packages, storage spaces, replicated state on disk, compiled code, logs | Five roots, one for each class of the node's tree: `config`, `state`, `cache`, `logs` and `run`, each mapped by the host to the operating system's convention ([architecture.md](architecture.md#storage-spaces)). **Optional** for `map`, `log` and `blob` copies, which recover from their replicas. A worker that votes for a hold needs `state`, since without durable state it never votes. So does `register` state that must survive a restart of every replica of its key. The host writes whole files atomically under the roots and resolves paths beneath each space's directory; what a space may hold is NoXerve's to check. |
| Processes | the kernel interfaces `process` and `exec` (planned) | Only for components granted kernel mode ([architecture.md](architecture.md#kernel-mode-and-user-mode)). |
| Devices | per-node services that wrap a GPU, a disk or another device (planned) | Granted to the service that wraps the device, which others call like any service ([architecture.md](architecture.md#distributed-protocol-local-edges)). |

Two more things come from below without being imports. **Memory** is the virtual machine's, bounded, with no assumption of 64-bit pointers. What the workers of a node take together is held to the operator's cap through leases in a directory that the node's processes share. It needs a local file system whose locks the system lets go when a process ends, as Linux, macOS and Windows do, Windows after a short delay of its own, and a directory owned by the one account of the system that runs the node's workers. Linux's cgroups and Windows's job objects add the system's own limit ([users.md](users.md#the-nodes-memory)). **Running work** is the host's too. It runs each worker in its own WebAssembly VM instance on wasmtime, with NoXerve linked in, across as many processes and threads as it chooses. Workers share only files: NoXerve's compiled code in the code cache, the package store and the node's folders. WebAssembly threads stay off inside a component: what runs inside WebAssembly takes its order from its inputs, so a simulated host replays it, and parallelism comes from many workers ([architecture.md](architecture.md#parallelism-on-a-node)).

The design assumes no operating system (the code does, today; see [below](#where-the-code-is-today)), since NoXerve needs only a host that gives it these imports.

### The host interface

The **host interface** is the set of WIT imports NoXerve takes from the host, and the one export, `run`, through which the host starts each worker's one loop. Its design is owned by [host-interface.md](host-interface.md). A first draft, [`wit/host/host.wit`](../wit/host/host.wit) (`noxerve:host@0.1.0`, unstable), imports `clock`, `random`, `files`, `keys`, `link` and `log`, one function for each method of today's traits that crosses, and a test fails when the two drift apart. The table below is the design (planned).

| Interface | Functions | Today |
|---|---|---|
| `noxerve:host/worker`, exported by NoXerve | `run(start, stop)`, the worker's one loop, which returns a snapshot when the stop asks for a hand-over; NoXerve also exports `noxerve:platform`, to which the host forwards the service's calls | the driver's loop over the core |
| `noxerve:host/transport` | `attach(departures) -> arrivals`, two streams for every link of the worker, which carry frames, links closed, credit in each direction, and the TLS verifier's question about each peer with its answer | `Link`'s connections |
| `noxerve:host/address` | `listen`, `release`, `dial`, `cancel` and `relay`, each over a list, and a stream of how each dial ended | `Link`'s listening and dialing |
| `noxerve:host/pace` | `set`, `rest` and `clear` over lists, and a stream of ticks of the paces NoXerve declares, each tick with its elapsed periods | the pacer |
| `noxerve:host/store` | `append`, `truncate`, `replace` and `remove`, each synced, `read` by range and `read-dir`, under the worker's own folder, for NoXerve's own log and files | `Platform` storage |
| `noxerve:host/keys` and `random` | `sign` over a list and `public-key`, for the peer key the host made; `seed(len)` once at a start, from which NoXerve derives every secret it draws during that start | `Platform` randomness and `PeerKey` |
| `noxerve:host/log` and `instance` | a stream of log lines; the service's functions run by forwarding with a bound in fuel, their faults, and `renew` | `Engine` |
| `noxerve:host/workers` and `program`, kernel mode only | `spawn` and `stop` over lists, a stream of workers that ended or faulted, and the host program's signals to the starter | the host's start of a worker |

Two rules shape it:

- **Crossings are batched (C1).** Events go in and actions come out, with a fixed count of crossings for each completion and each kind of operation, never one per frame or per member. The costs harness is to count crossings for each call by key and hold them to its baseline.
- **State is in one place (M1).** NoXerve's state is in its own memory, or in host storage at keys NoXerve names. The host's memory holds only tables of resources, transport state and caches it can rebuild, so a recorded run replays exactly (D1) and NoXerve can be replaced without losing anything ([updates.md](updates.md)).

The host interface has versions, as the services' interfaces have API levels, and a NoXerve package names the lowest version of the host interface it needs ([packages.md](packages.md)).

### The host in the code

The host is to be the crate `noxerve-host` (planned): the virtual machine, the link drivers, storage, keys, the kernel interfaces, forwarding between stores, the cache of compiled code, staging and replacing NoXerve, and a test mode in which a simulated clock and simulated links run components under one seed. A file in it, `PLACEMENT.toml`, is to list every module of the host with the rule (H1 to H4) that keeps it out of WebAssembly, each H4 entry with its benchmark and the condition on which it is reviewed. A check in CI is to fail when a module is missing from that list, or when the host depends on a crate that holds protocol logic, such as membership, placement or replication (rule W1). The host is to stay small, with a size budget in CI (U1).

### Today's Rust traits

Today's code draws the same line inside each worker process: its driver acts only through four Rust traits ([architecture.md](architecture.md#the-deterministic-core)). In the one method each becomes part of the host interface above:

| Today's trait | Gives | In the one method |
|---|---|---|
| `Platform` | the clock, storage (whole files, written atomically), randomness for keys | `noxerve:host/store`, `random` and `pace` |
| `Link` | dialing and listening by address, connections that carry frames | `noxerve:host/transport` and `address`, over the link drivers below |
| `Engine` | runs the calls of a component (wasmtime) | `noxerve:host/instance` and, in kernel mode, `workers`, on the host's virtual machine, which runs NoXerve itself as well as the services |
| `Executor` | runs tasks, and work that blocks its thread (tokio) | the host's scheduling |

Turning these traits into the host interface is step 3 of the move ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)). The QUIC link and its TLS stay in the host as machine code, an H4 standard transport, so QUIC fixes follow the host's update track; in WebAssembly they would cost 3 to 9 times the CPU at bulk rates, allow ChaCha20-Poly1305 only, and carry QUIC's state in every replacement of NoXerve.

## Links are drivers

Every transport is an optional **link driver**: today QUIC, Unix sockets and shared memory, and later TCP, Bluetooth Low Energy, serial lines or LoRa. NoXerve uses the drivers its host gives it, and two workers talk over any link they share, or, when they share none, through a worker of their group that links to both (a relayed link, below). Workers in one process reach each other over the host's link driver for the same process, which copies each frame from one worker's store into the other's (planned, [host-interface.md](host-interface.md#how-each-case-is-served)). Two processes on one node, such as two programs, or two of the processes into which a host groups its workers ([security.md](security.md#process-groupings-the-programs-policy)), talk over a link: a Unix socket today, and shared memory (planned), pairwise between the two processes with nothing in between. In today's code, where every worker is its own process, workers on one node use these links too.

A driver declares what it provides:

| Property | Meaning |
|---|---|
| reliable | frames are not lost |
| ordered | frames arrive in the order sent |
| max frame size | the largest frame it carries |
| encrypted | frames are authenticated and encrypted end to end |
| authenticated | the connection proves the peer's peer ID |
| same node only | the link reaches only workers on the same node |

NoXerve adds only what is missing (planned): framing, retries, fragmentation, and encryption (Noise, or EDHOC on constrained links).

```mermaid
flowchart TD
    subgraph nx["NoXerve (WebAssembly)"]
        core["membership, placement, state, calls"]
        adapt["links layer<br/>adds framing, retries, fragmentation,<br/>encryption only where a driver lacks them"]
    end
    subgraph host["the host's network import (machine code)"]
        quic["QUIC<br/>reliable, ordered, encrypted"]
        tcp["TCP (planned)<br/>reliable, ordered"]
        shm["shared memory<br/>reliable, ordered, same node"]
        lora["LoRa (later)<br/>small frames, lossy"]
    end
    core --> adapt
    adapt --> quic
    adapt --> tcp
    adapt --> shm
    adapt --> lora
```

For example, QUIC already provides everything, so the library adds nothing; over plain TCP it would add framing and encryption; over LoRa, fragmentation, retries and encryption.

Addresses name their link explicitly. The program gives its host link-qualified addresses to listen on, such as `quic://[::]:43100` and `unix:///run/greeter.sock`, an address to advertise when the others must dial another one, such as `quic://[2001:db8::11]:43100`, and addresses to join through, such as `quic://192.168.1.10:43100` ([architecture.md](architecture.md#what-a-program-gives-the-host)).

IP addresses belong to the links that use IP, not to the protocol. In today's code each worker is its own process with its own links and addresses, which the program that starts it gives. How the workers of one host share the node's addresses is the open question above.

## Relayed links

Two workers of a group do not always share a link: one is behind a NAT, one is a small device on a serial or radio link to a single other worker, its hub, or a partition cuts some pairs and not others. NoXerve then reaches the worker through one or two workers that link to both, like a USB hub, but with failover: when a relay fails, the next one takes over.

- **What it needs from the links.** Nothing more than frames to a neighbour. A relay passes the bytes of a stream from one of its links to another; each hop may be a different driver: today QUIC or a Unix socket, and later, for example, a serial line from the relay to a device.
- **End to end.** The two ends run TLS 1.3 inside the stream, with the same self-signed Ed25519 certificates and peer checks as the QUIC link, so the result is encrypted and authenticated end to end whatever the hops provide. The relays see ciphertext and the routing fields only. Admission stays with the two ends.
- **Bounded buffers.** On each hop, the receiver of a stream's bytes grants the sender credit, a window at a time. A relay holds at most a window for each direction of each stream it passes on, and accepts a stream only while both windows fit in its total (128 KiB and 64 MiB by default, `WorkerBuilder::relay_limits` in today's code). A fast sender behind a slow hop waits for credit; a sender that ignores its credit loses the stream.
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

[`noxerve-net`](../crates/noxerve-net/src/lib.rs) has the driver interface and three drivers, tested on loopback: QUIC, Unix sockets and shared memory, and the end-to-end session of relayed links. Today's `noxerve-runtime` uses QUIC and Unix sockets between worker processes, for admission, membership, calls, callables and state ([protocol.md](protocol.md) section 9), and relays over them between workers that share no link; it does not use shared memory yet. In the one method these drivers are the host's network import. TCP, and NoXerve's own framing and encryption for links that lack them, are planned.

### The interface

- A **`Link`** is a driver. It declares its `LinkProperties` (the table above), can `listen(addr)`, and can `connect(addr, expected_peer)`.
- A **`Listener`** `accept()`s connections. Handshakes run in the background, so a slow or failing peer does not hold up others. `release()` stops it and closes the connections it accepted, and returns once its socket is closed, so the next listener can take the address. The QUIC driver closes its endpoint, which refuses each new connection at once, and closes the socket once every connection on it has ended as RFC 9000 has it end, not after a wait of its own, also if a handle of such a connection is still held. That connection sends and receives nothing more. A worker's `shutdown` releases each of its listeners before it returns, so the worker can start again on the same address. A dial to the worker follows one rule. While the worker leaves and releases its listeners, the dial is refused at once. Once the worker is gone, a QUIC dial gets no answer, since QUIC reads no refusal of the operating system for a UDP packet, and ends at the dialer's own deadline, or earlier on membership's verdict that the worker left, which ends a member's dial for it. A dial lives while someone waits for its outcome, so one that a caller with no member, or for another member, shares runs on for that caller. A Unix-socket dial to an address that nobody listens on fails at once. The QUIC driver dials from sockets of one family each, so none of its own sockets takes the port meanwhile. On macOS, a socket bound to `[::]` for both families can be given a port that a socket on an IPv4 address holds, and keep it after that socket is closed.
- A **`Connection`** carries frames both ways: `send(frame)`, `recv()` (which returns nothing once the peer has closed), `peer_id()` and `close()`. Frames arrive whole and in order. A frame above the link's maximum is refused: by the sender before anything is sent, and by the receiver before it reads the frame, after which the connection is unusable. The default maximum is 1 MiB.
- A **`RelaySession`** runs the session of a relayed link over a **`Carrier`**, anything that delivers chunks of bytes in order (NoXerve's relayed streams), and gives a `Connection` like any driver's: reliable, ordered, encrypted and authenticated end to end. A carrier with flow control holds back what it may not pass on yet, and the session waits for it (`ready`) before each frame.
- A **`LinkAddr`** is a link-qualified address: `quic://host:port` (IPv6 in brackets, as in `quic://[::1]:43100`), `unix:///absolute/path` or `shm:///absolute/path`.

Every connection is authenticated, whatever the driver: `peer_id()` is the ID the other side proved it holds the peer key for. Only once the peer has proved its key, in either direction, does the driver look at its ID: with `expected_peer`, `connect` fails unless the peer has that ID, and the driver asks an **admission hook** whether to accept it. The hook is a filter on peer IDs; NoXerve leaves it open and decides on the hello that follows, by whom its host was told to admit, which every worker must have.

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

In the design, this driver is part of the host, as machine code on many threads, and its TLS verifier's question about each peer reaches the worker's own NoXerve as an event of its loop, which holds the link until NoXerve admits or refuses the peer, so the decision stays NoXerve's (H2). Each worker's NoXerve keeps its own links in its service's group, as the protocol says, and the host carries their connections on many threads ([architecture.md](architecture.md#what-workers-on-a-node-share)).

### Unix sockets

The Unix-socket driver (Unix only) links two processes on the same node: today two worker processes, and in the one method two programs, or a program outside WebAssembly and a host, as the [`local`](../examples/local) example's clients do. Its properties: reliable, ordered, authenticated, same node only, not encrypted. It relies on the operating system's process isolation, as described in [security.md](security.md); the socket's directory should be private to the operating-system account the processes run under. Dropping a listener removes its socket file, and releasing it closes the socket before it returns.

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

The shared-memory driver (Unix only; tested on Linux and macOS) is the fast path between two processes on the same node. In the design it joins workers in the different processes into which a host groups them, so calls between workers in different processes of one node cross it ([architecture.md](architecture.md#processes-on-a-node)). Today it joins worker processes. Its properties are the Unix-socket driver's: reliable, ordered, authenticated, same node only, not encrypted. It implements the same `Link`, `Listener` and `Connection` interface, so it is a drop-in driver. Shared memory is pairwise: each connection has its own region, mapped by its two processes only. There is no hub or daemon on the node.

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

NoXerve is designed not to assume:

- **filesystem paths.** Services see fixed folders (`/data`, `/cache`, `/tmp`, `/assets`, `/spaces/<name>` and the read-only `/content/<kind>/<id>` of [content packages](content.md)), and the host maps the node's tree to the operating system's own directories. See [packages.md](packages.md#storage-fixed-places-not-arbitrary-paths).
- **threads or processes inside WebAssembly.** NoXerve is a library, never a process, and inside it work is tasks that the host runs. The program decides how many processes and threads run its workers; NoXerve starts no processes itself; starting workers is the job of a service manager, through its host ([architecture.md](architecture.md#starting-services-the-service-managers-job)), and a process only ever starts through the kernel-mode `process` and `exec` interfaces (planned).
- **DNS.** Services are found by id; peers are found by link address or through gossip.
- **a synchronized wall clock.** Ordering uses logical clocks and stamps; the pacer reads a local monotonic clock, and every wait ends on an event, except the waits that still count its ticks, which are known debt ([decisions.md](decisions.md#round-counts-being-removed)).
- **64-bit pointers.**
- **an always-on connection.** A node that is cut off keeps working on what it has (static stability, see [zero-center.md](zero-center.md)).

## How NoXerve ships

**The one method.** NoXerve ships as one signed WebAssembly package for each release ([packages.md](packages.md#noxerve-itself-as-a-package)), which the host verifies before loading (H3), compiles to machine code on the node and caches, so one build of NoXerve runs on every chip and system and updates without a new build of any program ([updates.md](updates.md)). The host is machine code built for each operating system and chip. It is small and changes rarely, because what changes often lives in WebAssembly (U1), and it has a track of its own, through the release channel of the program that embeds it: NoxSystem ships `noxsysd` as a signed package of its own, and an app updates through wherever it is installed from. A restart of the host reuses what exists: the node port, which two versions of a program share while one passes the role to the other, the durable state that the old process releases, and links that are dialled again while the old process drains. The move is staged in [roadmap.md](roadmap.md#the-move-to-the-webassembly-library).

**Built now: on an operating system.** Today's Rust code runs each worker as an ordinary process on Linux, macOS or Windows, and CI runs the tests on all three. How a host groups workers into processes is its own policy ([architecture.md](architecture.md#processes-on-a-node)).

**Planned through the hardening list:** a host without an operating system (principle 12; [hardening list](security.md#principles-not-yet-enforced)). NoXerve itself needs only a host that gives it its imports.

**Not planned:** an appliance OS image that boots straight into a program, and a unikernel build.

The node's own kernel handling interrupts, devices and scheduling is fine. So is the operating system's service manager (systemd, launchd) starting a NoXerve service manager's node program at boot. Both are local to one node, not a center of the network.

## Small devices

Two further kinds of node are kept in mind but not designed: **Embedded**, a microcontroller as a node, running one small worker, and **Leaf**, a device that only offers or uses a service through a nearby node. Nothing in the protocol should rule them out, which is why NoXerve is designed to assume so little, and a small device needs only a host whose virtual machine fits it. There is no work planned on them yet.

## Where the code is today

The separation above is the target. The current crates are Rust, use the standard library and tokio, and run on Linux, macOS and Windows only, as one library in each worker process. The pure crates ([placement](../crates/noxerve-placement/src/lib.rs), [replication](../crates/noxerve-replication/src/lib.rs), [datatype](../crates/noxerve-datatype/src/lib.rs)) do no I/O, which keeps them portable and ready to move into the WebAssembly library ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)). The link drivers in [`noxerve-net`](../crates/noxerve-net/src/lib.rs) run on tokio, the operating system's sockets and, between processes on one node, shared memory; the `Link`, `Listener` and `Connection` interface itself depends on neither.
