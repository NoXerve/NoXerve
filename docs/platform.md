# Platform assumptions

This document lists what NoXerve needs from the node it runs on, and what it deliberately does not assume. The goal is a core (the NoXerve runtime inside every worker process) that can run wherever a worker can send a frame to a neighbour.

## What the core needs from below

| Need | Why | Notes |
|---|---|---|
| A clock | timeouts, probe intervals, leases | A local monotonic clock. Not a synchronized wall clock. |
| Randomness | probe targets, retry jitter, keys | A cryptographic source. |
| A task executor | run many calls and timers at once | Any async executor; threads are not required. |
| Frames to a neighbour | everything between workers | Send and receive bounded byte frames over some link. |
| Memory | everything | Bounded; no assumption of 64-bit pointers. |
| Storage | packages, `/data`, replicated state on disk | **Optional.** On a node without storage, workers keep state in memory and rely on their replicas. |

No operating system is assumed by the core.

## Links are drivers

Every transport is an optional **link driver**: QUIC, TCP, WebSocket, Unix sockets, shared memory, and later Bluetooth Low Energy, serial lines or LoRa. A worker's runtime uses the drivers it has, and two workers talk over any link they share. Since every worker is its own process, two workers on the same node also talk over a link: shared memory, pairwise between the two processes (no hub or daemon), with a Unix socket as the fallback.

A driver declares what it provides:

| Property | Meaning |
|---|---|
| reliable | frames are not lost |
| ordered | frames arrive in the order sent |
| max frame size | the largest frame it carries |
| encrypted | frames are authenticated and encrypted end to end |

The core adds only what is missing: framing, retries, fragmentation, and encryption (Noise, or EDHOC on constrained links).

```mermaid
flowchart TD
    core["NoXerve core<br/>membership, placement, state, calls"]
    adapt["link layer<br/>adds framing, retries, fragmentation,<br/>encryption only where a driver lacks them"]
    quic["QUIC<br/>reliable, ordered, encrypted"]
    tcp["TCP<br/>reliable, ordered"]
    shm["shared memory<br/>reliable, ordered, same node"]
    lora["LoRa (later)<br/>small frames, lossy"]
    core --> adapt
    adapt --> quic
    adapt --> tcp
    adapt --> shm
    adapt --> lora
```

For example, QUIC already provides everything, so the core adds nothing; over plain TCP the core adds framing and encryption; over LoRa it would add fragmentation, retries and encryption.

Settings name links explicitly. A node's settings list the links to listen on under `[links.<kind>]`, and `join` uses link-qualified addresses:

```toml
join = ["quic://192.168.1.10:43100"]

[links.quic]
listen = "[::]:43100"
```

IP addresses belong to the links that use IP, not to the core. Today only `[links.quic]` exists in the settings, and the QUIC driver itself is planned (milestone 2). Each worker has its own links; how the workers on one node divide listening addresses is not designed yet.

## Assumptions removed from the core

The core does not assume:

- **filesystem paths.** Services see fixed spaces (`/data`, `/cache`, `/assets`), and the runtime decides where they live, or whether they exist. See [packages.md](packages.md).
- **threads or processes.** Inside a worker process, work is tasks on an executor. On a hosted system each worker is one OS process, but the core does not create threads or processes itself; starting worker processes is the job of NoXerve's per-host service, NoxSystem (planned, see [architecture.md](architecture.md#noxsystem-planned)).
- **DNS.** Services are found by id through the runtime; peers are found by link address or through gossip.
- **a synchronized wall clock.** Ordering uses logical clocks and stamps; timeouts use a local monotonic clock.
- **64-bit pointers.**
- **an always-on connection.** A node that is cut off keeps working on what it has (static stability, see [zero-center.md](zero-center.md)).

## How NoXerve ships

**Supported now: hosted.** Each worker is an ordinary process on Linux, macOS or Windows. CI runs the tests on all three. Running one runtime and engine per worker costs memory; compiled components are cached on disk and shared between processes through the OS page cache.

**Future possibilities, not planned work:**

- an appliance OS image that boots straight into NoXerve;
- a unikernel build;
- bare-metal and embedded builds.

The node's own kernel handling interrupts, devices and scheduling is fine. So is the OS service manager (systemd, launchd) starting NoxSystem's process at boot. Both are local to one node, not a center of the network.

## Small devices

Two further node profiles are kept in mind but not designed: **Embedded**, a microcontroller as a node, running one small worker, and **Leaf**, a device that only offers or uses a service through a nearby node. Nothing in the core should rule them out, which is why the core assumes so little. There is no work planned on them yet.

## Where the code is today

The separation above is the target. The current crates use the Rust standard library and run hosted only. The settings use a filesystem path for `data-dir`. The pure crates ([placement](../crates/noxerve-placement/src/lib.rs), [replication](../crates/noxerve-replication/src/lib.rs), [datatype](../crates/noxerve-datatype/src/lib.rs)) do no I/O, which keeps them portable.
