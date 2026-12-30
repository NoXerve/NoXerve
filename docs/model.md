# The model

This page owns the words the other documents use for NoXerve's parts, the two boundaries between them, the version numbers, who owns each mechanism, and the files of a node. The other documents link here rather than define these again. What is built today and what is planned is said where it differs; the steps of the move are in [roadmap.md](roadmap.md#the-move-to-the-webassembly-library).

## One meaning per word

| Word | Meaning |
|---|---|
| **Service** | A signed `.nox` package: its code, a WebAssembly component, plus its declarations (interfaces, laws, state, needs) in its manifest ([packages.md](packages.md)). |
| **Content package** | A signed `.nox` package with no component, holding files of a declared kind, such as skills or firmware, which services that accept the kind read as a folder (planned, [content.md](content.md)). |
| **Worker** | One running copy of a service, in its own WebAssembly VM instance with NoXerve linked in. It has its own memory, limits, peer key and view. |
| **Group** | All the workers of one service. Membership, holds and replication live here, run by each worker's own NoXerve. |
| **Node** | One machine, with one operating system and one shared file tree. Nothing of NoXerve runs per node: what the workers on a node share is files only. |
| **Host** | The thin part of machine code inside a process: wasmtime, plus the network (QUIC and TLS), files, the clock and secret keys, which it gives NoXerve through its imports. It holds no policy. |
| **Program** | A process that embeds NoXerve, the WebAssembly VM and the host. NoxSystem's node program is one; any app can be another. |
| **Client** | NoXerve and the WebAssembly VM, calling workers and serving nothing. Every client language loads the same client component through a WebAssembly runtime of its own. |
| **Account** | A user, a person with an identity, or a machine account, a program acting as a delegated sub-account of its parent user. Many users share one root cluster, and every installation, group and piece of state belongs to one user's compartment or to the cluster ([users.md](users.md)). |

"NoXerve" names the protocol and the WebAssembly library that implements it, never the host. NoXerve is never a process, and nothing of it runs on its own. "Instance" is not a noun of its own here: a running copy of a service is a worker, and the VM's container for it is its WebAssembly VM instance. The full glossary is [concepts.md](concepts.md).

## Two boundaries, both WIT

| Boundary | WIT | Who checks it |
|---|---|---|
| a service and NoXerve | `noxerve:platform@1.L`, the API level the service declares | the packer, against the component's imports, and the host when it links a worker |
| NoXerve and the host | the `noxerve:host` world | the host is exactly what implements this world, and nothing else |

**Today.** The service boundary is the WIT in [`wit/noxerve.wit`](../wit/noxerve.wit), at version `0.1.0`; the first release of the WebAssembly library ships `1.1.0`, level 1 ([packages.md](packages.md#api-levels)). The host boundary is a Rust trait in today's code, the driver's interfaces ([platform.md](platform.md#todays-rust-traits)), and the `noxerve:host` world is drafted in [`wit/host/host.wit`](../wit/host/host.wit), unstable at `0.1.0`, with a test that fails when it and the driver's interfaces drift apart.

<a id="four-version-numbers-each-with-one-owner"></a>

## Five version numbers, each with one owner

| Number | Names | Checked or rolled out | Where |
|---|---|---|---|
| **Protocol version** | the bytes on the wire | a range in the hello, negotiated for each link | [protocol.md](protocol.md) |
| **API level** | `noxerve:platform@1.L`, what a service may import | at pack, and when a worker loads; a group runs at one level between its services' `min-level` and `target-level` | [packages.md](packages.md#api-levels) |
| **NoXerve release** | a signed package of NoXerve | rolled out by NoxSystem | [updates.md](updates.md#updating-noxerve-itself) |
| **Service version** | a service's `.nox` | rolled out by the same cutover as a NoXerve release | [updates.md](updates.md) |
| **Host interface version** | `noxerve:host`, what NoXerve imports from the host (planned) | a NoXerve package names the lowest it needs and a host program package the versions it serves; each NoXerve release runs on every version that the release two before it needed | [host-interface.md](host-interface.md#starting-from-two-slots-updating-by-signed-packages) |

Each number moves on its own. A NoXerve release may add an API level, and states the range of protocol versions it speaks; a service version declares the API levels it needs.

## One owner per mechanism

| Owner | Mechanisms |
|---|---|
| **NoXerve** | calls, retries, deadlines, encoding, membership, holds, replication, placement, handles ([handles.md](handles.md)); credits, fair shares, compartments and the checks that keep accounts apart ([users.md](users.md)) |
| **The host** | sockets and QUIC and TLS, files, the clock, keys, wasmtime |
| **NoxSystem** | what runs where, updates, how workers are grouped into processes, grants such as kernel mode; each user's deployment, the cluster record and the audit logs ([users.md](users.md)) |
| **An identity service** | accounts' credentials and their floors (planned); NoxIdentity is one |
| **A service** | its own logic, the laws it declares, and whom it gives handles to its own objects |

A mechanism in two rows is a bug. Which peer a link accepts is NoXerve's decision, made in the worker's own NoXerve; the host only carries the handshake. NoxSystem is one service manager; another program that embeds NoXerve takes its row for itself.

## The node's file tree (design)

One tree per node, in five classes, which the host maps to the operating system's conventions and gives NoXerve through its imports, so that NoXerve lays the tree out the same way everywhere:

| Class | Holds | May be deleted |
|---|---|---|
| `config` | the program's node file, the trust set, admission secrets and credentials; written by people | no |
| `state` | the package store, NoXerve's generations, every worker's keys, replicated state and spaces | never in part |
| `cache` | compiled code, each worker's `/cache` and `/tmp`, partial fetches | yes, at any time |
| `logs` | the node's and each worker's logs, crash reports | yes, at any time |
| `run` | locks, process ids and control sockets | yes, when no worker runs |

- **The store.** Every package, NoXerve's own included, sits once in `state/store/blake3/<digest>/`, immutable. NoXerve's releases are numbered generations, and `state/platform/current` and `state/platform/previous` name the one to load and the one to fall back to; a node boots from `current` without asking anyone, and from `previous` if that fails. The chunks of content packages are not in the store, since each worker keeps those it holds in its own folders, as a `blob`'s chunks are kept (planned, [content.md](content.md#chunks-in-each-workers-own-storage)).
- **Each worker's folders.** Everything of one worker sits under `accounts/<account-id>/services/<installation>/<worker-id>/` (planned with [users.md](users.md)) in each class, except its control socket, and under `accounts/_cluster/` or `accounts/_public/` for the reserved compartments, so two users' installations of one service never share a folder; a machine account has no folder of its own ([users.md](users.md#names-carry-the-account)). Its replicated state is NoXerve's and never seen by the service.
- **Control sockets.** A worker's control socket is `run/control/<24 hex>`, named by 24 hexadecimal digits of a BLAKE3 hash of its compartment, its installation and its worker id, so that its path fits the 103 bytes a Unix socket allows whatever the ids' lengths. A path that would still be longer is refused.
- **Names in paths.** Every name that becomes part of a path (a service id, a worker id, a digest, a space's name) is one path segment of lowercase letters, digits, `.`, `-` and `_`. It does not end in `.` or a space, and it is no Windows device name such as `nul` or `com1.txt`, so it means one file on every system, including those where case does not count. A space may not be named `data`, in any case, since that folder backs `/data`. A worker id has at most 251 bytes, so that its log, `<worker-id>.log`, is still one segment.
- **What a worker sees.** Fixed folders only, each when its manifest declares it, through accessors the SDK generates, namely `/data`, `/cache`, `/tmp`, `/assets`, `/spaces/<name>` and the read-only `/content/<kind>/<id>` of the content packages it accepts ([packages.md](packages.md#storage-fixed-places-not-arbitrary-paths), [content.md](content.md)).
- **On each operating system.** The host maps the five classes to the system's places for configuration, state, caches, logs and runtime files: on Linux the directories that systemd gives a service (such as `/etc/noxerve`, `/var/lib/noxerve` and `/var/cache/noxerve`) or the XDG directories for a user; on macOS `Application Support`, `Caches` and `Logs` under `org.noxerve`; on Windows folders under `ProgramData`, or under the user's local application data. A root taken from the environment must be an absolute path.

**Today.** [`crates/noxerve-layout`](../crates/noxerve-layout/src/lib.rs) computes every path of this tree, and the SDK re-exports its guest view. Packages are already stored by digest, but each program keeps its files under the data folder it is given, with no classes, generations or `current` and `previous` pointers; a service sees its declared storage spaces ([architecture.md](architecture.md#storage-spaces)).

## Design consequences (planned)

- **Cost is counted per worker.** Idle memory, idle traffic and start time each have a budget for one worker ([benchmarks.md](benchmarks.md)).
- **Traffic grows with nodes, not workers.** The host batches the frames that its workers send to the same peer node, without reading them, so the packets between two nodes do not multiply with the workers on them.
- **A NoXerve update is a rolling restart of workers,** the same cutover as a service update. Mixed NoXerve releases in one group are normal, and the group's API level keeps them in step ([updates.md](updates.md)).
- **Workers on one node fail together.** Placement spreads the replicas of each key by node and by site, and failure suspicion may count the deaths of workers on one node as one event ([placement.md](placement.md)).
- **One process per service by default.** A program runs many workers of one service in one process, on many threads; NoxSystem may group them otherwise, but never puts workers of two compartments in one process ([security.md](security.md#process-groupings-the-programs-policy)).
- **A `.nox` never contains NoXerve.** It imports the platform at its API level, and NoXerve is linked when a worker loads.
