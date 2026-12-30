# The host interface

Terms, boundaries, versions and owners are defined in [model.md](model.md).

Status: planned, and decided by the owner on 2026-12-29, with the choices listed under [Decided](#decided). None of this is built. The draft [`wit/host/host.wit`](../wit/host/host.wit) (`noxerve:host@0.1.0`) stays as it is until the migration below adds `noxerve:host@0.2.0` beside it.

The **host interface** is everything that crosses between NoXerve, the WebAssembly library linked into every worker, and the host, the thin machine code that runs it. It is built on the async functions, streams and futures of WASI 0.3, and this document owns its design.

## The rule

**Each worker's NoXerve runs one loop, which waits on the completions of the host's typed streams and async functions, takes every completion that is ready, steps its core once over all of them, and hands the host everything that step produced in one write; nothing in the interface reads a clock, polls for readiness, or carries a frame's meaning.**

- **One loop per worker.** NoXerve exports one async function, `run`, which the host calls once for each start of a worker. It returns when the worker stops. The core is stepped only by the tasks of NoXerve's own component, one at a time.
- **Completions, never polling for readiness.** Everything the host gives NoXerve arrives as the completion of a stream read or of an async function, in the worker's one set of waitables. There is no pollable and no wake-up the host must guess at.
- **Typed streams, one per concern.** Frames, dial outcomes, ticks and faults each have a stream of their own with element types of their own. No channel carries untyped messages.
- **Batches by completion.** After a wait returns, the loop takes every other completion that is ready, and only then steps. A stream read returns everything the host holds for it, up to the reader's buffer. Nothing waits to fill a batch, so batching costs no latency and needs no timer.
- **Three layers, kept apart.** Call meaning is NoXerve's and never crosses. Transport moves opaque frames on links. Addressing says where a link goes and how a dial ended. Each is a separate interface, and none reads the others' data.

## Why this shape

- **Crossings.** A crossing is paid once for each completion, not once for each frame, file or member, so under load the crossings of each call fall as the completions fill (rule C1).
- **Depth.** A service's call crosses the SDK, the platform boundary, one module of NoXerve and the host interface, and waits for at most one task before its frame leaves ([Depth and span](foundations.md#depth-and-span)).
- **Batching without a moment.** The host never chooses when NoXerve acts, which would be a NoXerve decision (rule H2), and no batch waits on a timer.
- **One shape for every case.** Calls, replicated state, paces, files, sockets, admission, faults and the starts of workers all cross as streams or async functions over lists, under the same rules of credit, bounds and counting.

## The interface

### Two stores, forwarded by the host

Each worker has two stores, one for the service's component and one for NoXerve's, each with its own memory and limits (rule S2). They share nothing. The host forwards every call between them, copying the values out of one store and into the other and tagging each call with the calling service, never from an argument ([architecture.md](architecture.md#how-services-reach-noxerve)).

- **Into NoXerve.** The service imports `noxerve:platform`, and NoXerve's component exports it. The host serves the service's imports by forwarding each call to NoXerve's exports.
- **Into the service.** NoXerve runs a function of its service through `instance.call`, which the host forwards to the service's export, with a bound in fuel for that task ([Faults of the service](#how-each-case-is-served)).
- **Counted apart.** A forward is a **platform crossing**, measured on its own. Where a forward is also a call of a `noxerve:host` import, as `instance.call` is, it counts among the host crossings below too.
- **Never on each other's thread.** A forward is async on both sides, and the host never runs one store's task on a thread that the other store waits on, so a service task that spins holds only its own store. Fuel alone would not be enough, since a task may run long before its fuel ends.

### One loop per worker

The host verifies and compiles both components, makes both stores, and calls NoXerve's `run`. `run` takes the worker's start, which holds the worker's peer key by reference, the snapshot of a live swap if there is one, and a future through which the host asks the worker to stop. The loop creates the writable ends of its departures and its log lines, and passes their readable ends to the host, which answers with the readable ends of the arrivals, the dial outcomes, the ticks and the faults. It then waits on one set that holds every pending read, every async call still running and the stop future.

When a wait returns, the loop polls the set until nothing more is ready, gives the core every completion as one batch of inputs, and steps it once. It then hands the outputs to the host, all departures in one write, the file changes in one `append` once none is in flight, and new paces in one `set`, and reads again from each stream that completed.

A service's call forwarded into NoXerve runs as a task of NoXerve's component, beside the loop and never at the same moment. It steps the core with its request, and writes the departures itself when no write is in flight. Otherwise they ride the write that follows the one in flight. So a frame waits for at most one task, the loop, before it leaves.

### The layers

| Layer | What it holds | Its interface |
|---|---|---|
| Call meaning | frames of the protocol, hellos, admission, calls and replies, state frames, relays, routing, retries, deadlines, encoding | none, since it stays inside NoXerve, parsed only in WebAssembly (rule S1) |
| Transport | links that carry opaque frames both ways, credit in each direction, their ends, the proven peer of each | `transport` |
| Addressing | link-qualified addresses, listening, dialing and its outcomes, relayed links | `address` |

The host never reads a frame. It reads only its own framing on the wire and the handshake of each link, as [platform.md](platform.md#links-are-drivers) describes for each driver.

### What crosses

The interfaces of `noxerve:host@0.2.0`, as proposed.

| Interface | Direction | Shape | What it gives |
|---|---|---|---|
| `worker`, exported by NoXerve | host to NoXerve | `run(start, stop) -> result` | the worker's one loop; a snapshot out when the stop asks for a hand-over |
| `noxerve:platform`, exported by NoXerve | service to NoXerve, forwarded by the host | the platform's own functions | the service's calls into NoXerve, tagged with the caller |
| `transport` | both | `attach(departures) -> arrivals`, two streams | frames out and in on every link of the worker; links proven, admitted, refused, closed or aborted; credit in each direction |
| `address` | both | `listen` and `release`, async over lists; `dial`, `cancel` and `relay` over lists; `outcomes() -> stream` | where links come from, and how each dial ended |
| `pace` | both | `set`, `rest` and `clear` over lists, each with a result; `ticks() -> stream` | the worker's one timer, over every pace it declares |
| `store` | NoXerve to host | `append`, `truncate`, `replace`, `remove`, `read` by range and `read-dir`, async; `lock` | NoXerve's own log and files under the worker's own folder |
| `keys` | NoXerve to host | `sign` over a list of messages; `public-key` | the worker's peer key, which the host made and keeps (rule H3) |
| `random` | NoXerve to host | `seed(len)`, once at a start | the entropy from which NoXerve derives every secret it draws during that start, its incarnation among them |
| `log` | NoXerve to host | `attach(lines)`, one stream | log lines, as NoXerve formed them |
| `instance` | both | `call(export, args, fuel)`, async; `faults() -> stream`; `renew()`, async | the service's functions, run by forwarding, their faults, and a new instance of the service's component in the same room |
| `workers`, kernel mode only | both | `spawn` over a list, async; `stop` over a list; `events() -> stream` | starting and stopping workers on the node |
| `program`, kernel mode only, for the service manager's installation alone | NoXerve to host | `healthy()`, `confirmed()` | the host program's signals to the starter (planned) |

A sketch of the shapes that carry the traffic, in WIT. The names are proposals, and the types the sketch leaves out keep their meaning from `host.wit` 0.1.

```wit
package noxerve:host@0.2.0;

interface transport {
    use types.{link-id, peer-id, local-peer, link-error};

    /// What NoXerve hands the host, in one write per step.
    variant departure {
        frame(outgoing),
        admit(link-id),
        refuse(link-id),
        grant(grant),
        carry(outgoing),
        close(link-id),
        abort(link-id),
    }

    /// What the host hands NoXerve, as much as is ready per read.
    variant arrival {
        proven(proven),
        frame(incoming),
        credit(grant),
        carried(incoming),
        closed(closed),
        waiting(grant),
        turned-away(u32),
    }

    record outgoing { link: link-id, bytes: list<u8> }
    record incoming { link: link-id, bytes: list<u8> }
    record grant { link: link-id, bytes: u32 }
    record proven { link: link-id, peer: peer-id, local: option<local-peer> }
    record closed { link: link-id, why: option<link-error> }

    attach: func(departures: stream<departure>) -> stream<arrival>;
    keying: func(link: link-id, label: list<u8>) -> result<list<u8>, link-error>;
}

interface address {
    use types.{link-id, peer-id, link-addr, link-error};

    record dial { id: u64, addr: link-addr, expected: option<peer-id> }
    record relay { id: u64, carrier: link-id, expected: peer-id }
    variant outcome {
        reached(tuple<u64, link-id>),
        unreached(tuple<u64, link-error>),
        cancelled(u64),
    }

    listen: async func(addrs: list<link-addr>) -> list<result<link-addr, link-error>>;
    release: async func(addrs: list<link-addr>);
    dial: func(dials: list<dial>);
    relay: func(relays: list<relay>);
    cancel: func(ids: list<u64>);
    outcomes: func() -> stream<outcome>;
}

interface pace {
    use types.{error};

    record period { id: u32, ns: u64 }
    record tick { id: u32, elapsed: u32 }

    set: func(paces: list<period>) -> list<result<_, error>>;
    rest: func(ids: list<u32>);
    clear: func(ids: list<u32>);
    ticks: func() -> stream<tick>;
}

interface store {
    use types.{error};

    append: async func(log: string, bytes: list<u8>) -> result<_, error>;
    truncate: async func(log: string, len: u64) -> result<_, error>;
    remove: async func(path: string) -> result<_, error>;
    replace: async func(path: string, bytes: list<u8>) -> result<_, error>;
    read: async func(path: string, offset: u64, len: u32) -> result<option<list<u8>>, error>;
    read-dir: async func(path: string) -> result<list<string>, error>;
}

interface worker {
    use types.{error};
    use keys.{key};

    record start { key: key, snapshot: option<list<u8>>, from: option<string> }
    enum stop-kind { leave, restart, hand-over }

    run: async func(start: start, stop: future<stop-kind>) -> result<option<list<u8>>, error>;
}

world noxerve {
    import transport;
    import address;
    import pace;
    import store;
    import keys;
    import random;
    import log;
    import instance;
    export worker;
}

world noxerve-kernel {
    include noxerve;
    import workers;
    import program;
}
```

`link-id` is a number the host gives each link of the worker, an index and a generation, so that a number never names a later link. Every departure names its link by that number.

## How each case is served

**Calls.** A call by key leaves the caller's service through the SDK, and the host forwards it into NoXerve, where the `calls` machine chooses the worker and gives one `frame` departure, written at once. On the callee, the frame arrives with whatever else arrived on the worker's links, the core steps, and NoXerve runs the function through `instance.call`, which the host forwards to the service. The reply goes back the same way.

```mermaid
sequenceDiagram
    participant S as caller's service
    participant N as caller's NoXerve
    participant H as host
    participant M as callee's NoXerve
    participant T as callee's service
    S->>H: call by key, through the SDK
    H->>N: forwarded, tagged with the caller
    N->>H: one write of departures, this frame among them
    H->>M: one read of arrivals, this frame among them
    M->>H: instance.call
    H->>T: forwarded to the export
    T-->>M: its result, forwarded back
    M->>H: one write of departures, the reply among them
    H->>N: one read of arrivals, the reply among them
    N-->>S: the result, forwarded back
```

**Workers in one process.** They reach each other over a link driver of the host for the same process, same node only, with an address scheme of its own, which copies the frames from one worker's departures into the other's arrivals ([architecture.md](architecture.md#how-a-call-travels)). So every frame between workers crosses one transport, under one rule of credit and counting, with no path that skips it.

**Replicated state and the store.** NoXerve's durable state is a log of its own in the worker's folder, with snapshots and bulk files beside it. The host gives only plain operations on files. `append` writes bytes after the log's end, `truncate` cuts the log to a length, `replace` writes a whole file atomically, `remove` deletes one, and `read` and `read-dir` read back. `append`, `truncate`, `replace` and `remove` each sync before they complete, and a sync is a full flush to the device on every system, macOS included.

- **A batch is the unit.** Everything a step changes goes into one batch and one `append`. NoXerve frames the batch with its length, the log's epoch, the sequence number of its first record and a checksum over the whole batch, so a batch applies whole or not at all, with no journal in the host and no reliance on the order of writes across files.
- **One in flight.** A worker has at most one `append` in flight. What later steps change waits in NoXerve's memory and goes in the next `append`, so syncs per change fall under load by the same rule that batches frames.
- **Recovery.** At its start, before its first `append`, NoXerve reads the log and replays batches while each is whole and is the next one expected, in epoch and sequence. It stops at the first that is not, and cuts the log there with `truncate`. A batch that fails its checksum at the log's end is a torn tail, and is cut. A bad batch followed by a valid one is corruption, not a torn tail, and the worker then recovers as a replica that lost its state ([replication.md](replication.md#epoch-counter-leaderless-quorum)). The epoch and the sequence also keep a block left from an earlier file from being replayed after a `replace`.
- **Order between files.** A record that names a bulk file is appended only after that file's `replace` completes. A snapshot names the epoch and sequence the log goes on from, and its `replace` completes before the log is cut. The log is never cut or replaced while an `append` is in flight.
- **Bulk values.** Blob chunks and other bulk values are files written with `replace` at paths NoXerve names (rule M1), and read by range, so none has to fit in the worker's memory at once.
- **The durable watermark.** Every output carries the sequence of the newest change it reads, and leaves only once the synced sequence reaches it. That holds for frames of every kind, replies, watch updates, gossip of state and read replies, for results forwarded to the worker's own service, for `program` signals, and for outputs that depend on a bulk file, through the record that names the file. An object's revision and its outbox go in one batch ([sdk-next.md](sdk-next.md#objects-one-live-copy-per-key)), so both are saved in one step, as the planned judging of calls by what their callers saw requires. It is a rule of the core, which holds each output until the completion of the `append` that carries its sequence arrives as an input. **Enforced by:** `no_output_leaves_before_its_change_is_synced` (planned), which crashes simulated hosts between each write and each sync, with two planted bugs that it must find, a reply let go before its `append` completes, and a read of the worker's own service answered from a change not yet synced.

**Paces.** NoXerve keeps one host pace for each distinct period it needs, declared by an id and the period, and counts each object's periods itself from those ticks, so many objects of one period cost one pace. The host keeps one timer for the worker, due at the earliest of its paces. NoXerve passes periods, which are declarations, and receives counts, never an instant, so it reads no clock.

- **Ticks.** Each tick names its pace and carries `elapsed`, the whole periods since that pace's last tick, at least 1. Paces due together arrive in one read. A host that falls behind says so in one tick, never in a burst, and a pace that its account's share slows adds the periods it skipped to its next tick.
- **Who uses `elapsed`.** Every tick carries it, but membership's heartbeat and every count of rounds step at most one round for each tick, whatever `elapsed` says. Only an object's declared pace steps by `elapsed`.
- **Bounds.** `elapsed` saturates at its largest value. A period below 1 ms is refused, as is a `set` past the worker's count of distinct periods, and each `set` answers with its result, so a refused pace is visible. A worker whose `set` for an object's period is refused does not take that object's hold.
- **Rest and clear.** A pace that rests stops ticking and keeps its count, so a `set` after `rest` resumes and its next tick carries every period since the last one. A `set` after `clear` starts fresh, and its first tick counts from that `set`, as a new holder of an object counts from its own raise.
- **Which paces.** Membership's heartbeat is one pace. Today's pacer of 10 ms is another while round counts remain ([decisions.md](decisions.md#round-counts-being-removed)), and goes with them. An object's declared pace, whether a rate or the ceiling of a counting trigger, is one more. No wait of NoXerve ends on a tick beyond the rhythms it already keeps, so the interface adds no timeout.

**Sockets.** NoXerve's links are the transport above, with the drivers of [platform.md](platform.md#links-are-drivers). A service that its manifest allows to reach the outside network gets `wasi:sockets` from the host, as WASI 0.3 streams, counted against its worker's account. NoXerve is not on that path, and the host decides nothing there but the grant.

**Admission.** The TLS verifier asks the worker's own NoXerve whether to accept each peer, as [platform.md](platform.md#quic) has it, and the question is the `proven` arrival, and the answer is `admit` or `refuse`, while the host holds the link with no frame in either direction. A link gets credit, in either direction, only after `admit`. Links that wait for an answer are bounded by count, and the host turns away a new handshake past the bound at once, never one that already waits, and counts it in a `turned-away` arrival.

**Relayed links.** The end-to-end TLS session of a relayed link runs in the host, which keeps the worker's key, over a carrier that NoXerve feeds. NoXerve asks for it with `address.relay`, naming the link of its first hop and the peer it expects, and the host answers with a link id in `reached`. NoXerve then passes the session's ciphertext between the hops' frames and the host, as `carry` departures and `carried` arrivals, and once the handshake proves the peer the host gives `proven`, as for any link. Frames on the relayed link then cross like any other, under the link's own credit, and the ciphertext NoXerve passes in with `carry` counts against the relayed link's inbound grant. The credit of each hop is the relay stream's, which NoXerve keeps by the protocol ([platform.md](platform.md#relayed-links)).

**The node's memory.** Where the node's memory is held to a cap, a worker's room is a lease that the host takes when it starts the worker and keeps while the worker lives, shared out by weight as [users.md](users.md#fair-shares) shares room. The lease counts the worker's `memory-mb` and every bound the host keeps for it ([below](#flow-control-and-bounds)). Starting a worker is `workers.spawn`, granted to the service manager in kernel mode, so a start refused for room is an outcome of `spawn` that names why. The policy of what to stop or move is the service manager's.

**Faults of the service.** The service's store is not NoXerve's, so a trap in the service leaves NoXerve running. Each `instance.call` carries a bound in fuel for its task, which the host enforces in the service's store. A task past its bound traps, deterministically, and since the two stores never share a waiting thread, no task of the service can stall NoXerve's loop meanwhile. The fault arrives on the `faults` stream, NoXerve answers the calls in flight, and asks for `renew`, which makes a new instance of the service's component in the room the worker holds, and points the host's forwarding at it in both directions ([sdk-next.md](sdk-next.md#many-calls-at-once-in-one-worker)).

**The log.** NoXerve writes log lines only while no write of lines is in flight. Lines made meanwhile wait in a bounded buffer, and past it NoXerve drops the newest and writes one line that says how many it dropped, so a slow sink never holds back the loop.

## Flow control and bounds

Credit counts whole frames, in each direction, on every link, relayed links included. Fairness is kept for each link, and the accounts whose calls share one link rely on the fair order of the worker that sends them ([users.md](users.md#fair-order-on-a-worker)).

- **Outbound, small.** The host takes a frame for a link while it holds less than 16 KiB unsent on that link, counting bytes the transport has sent and the peer not yet acknowledged as unsent, and while the worker's unsent bytes in all stay below its pool. So a link holds at most 16 KiB and one largest frame unsent, and the worker at most its pool and one largest frame. The rest waits in NoXerve's own queues, by band, so its order of bands decides what goes next, and a heartbeat waits behind at most 16 KiB and one frame on its link.
- **Inbound, granted by NoXerve.** The host reads a link's next frame only when the link's grant covers the frame's whole length. When it does not, the host reports that length in a `waiting` arrival, so NoXerve can grant it, with no change to the wire. The host sets each link's receive window in the transport from its grant, so a peer cannot push more into the host than NoXerve granted. NoXerve shares the worker's intake between links by the same rule of shares as its queue, so it can hold one link back without closing it. **Enforced by:** `a_flooding_link_takes_no_more_than_its_share_of_the_intake` (planned), with a link and an account that flood.
- **A reserve for the protocol band.** Every admitted link keeps a reserved grant that NoXerve never withholds, refilled after every frame that fits it, and NoXerve keeps its frames of the protocol band, heartbeats, votes and answers, within that size. So a link held back still carries liveness. A larger frame waits for a grant by share, which NoXerve gives every link in turn and never withholds for ever.
- **No departure stream blocks.** The host always keeps a read waiting on the departures stream and takes every departure within credit, so a write completes at once and one slow link never holds back another.

Every table and buffer the host keeps for a worker has a fixed bound, derived from the worker's `memory-mb` and counted in its lease, the transport's state of each link included. Proposed bounds for M MiB, with F the largest frame (1 MiB by default), to be measured before they are fixed.

| Bound | Proposed size | Past it |
|---|---|---|
| links waiting for admission | 4 + M ÷ 16, each with a fixed size for its handshake | the newest handshake is turned away at once and counted |
| links | 4 × M, each with a fixed size S for its transport's state, measured | a dial ends `unreached` with the limit named, and a new handshake is turned away |
| outbound pool | M ÷ 16 MiB, at least 2 F, held to at most the pool and one more F | the host takes no frame until the pool drains |
| intake | M ÷ 16 MiB, at least 2 F, plus a reserve of 4 KiB for each link | none, since NoXerve grants no more |
| distinct periods of paces | 16 + M ÷ 4 | the `set` answers `busy` |

The lease of a worker is its `memory-mb` with these added, the handshakes, S for each link, the pool and one F, the intake and the paces, so the node's cap holds the host's room for each worker too, and a start that cannot fit them is refused as any start is.

## Parallelism

Every stream, timer and table above belongs to one worker. The host serves them from as many threads as it chooses, and no worker's completions wait for another's, so the interface adds no shared queue and no choke point on a node ([architecture.md](architecture.md#parallelism-on-a-node)). The one gate that a node's starts share is the lease of the node's memory, which only a start takes, never a call, a tick or a renewal.

## Starting from two slots, updating by signed packages

A host program is started from one of two slots by a fixed starter (planned, in a design of its own), and NoXerve starts from one of its own two slots, `current` and `previous` ([updates.md](updates.md#updating-noxerve-itself)). The interface keeps both simple.

- **One entry point, found by name.** The host calls one export, `worker.run`, at the version of `noxerve:host` that the NoXerve package names. A host program needs nothing else from NoXerve to start it.
- **Versions in a window.** A NoXerve package names the lowest version of the host interface it needs, and a host program package the versions it serves. "Each NoXerve release runs on the host interfaces of the two releases before it" counts NoXerve releases. Release N runs on every host interface version that release N − 2 or later needs, so a host program that served release N − 2 still runs release N. A host program on trial therefore still serves the NoXerve in both of NoXerve's slots, and a NoXerve on trial still runs on the host program in either slot.
- **Nothing to lose in a restart.** NoXerve's state is in its own memory or its own files (rule M1), and the host keeps only tables of links, paces, leases and locks it can rebuild. A restart of the host program, from either slot, restarts every worker at a later incarnation.
- **Health is the platform's alone.** The host program's healthy and confirmed records for the starter come from the service manager's worker, through `program` in kernel mode. It signals `healthy` once it has attached its streams, listened, and its membership runs, which is when the starter's design asks for that record, and `confirmed` once its node is good for the version by the acknowledgements of its peers, as [updates.md](updates.md#updating-noxerve-itself) counts a node good. A start of the host program or of a staged NoXerve counts against its slot only by those signals, never because a worker of one account fails or a service traps. A start that hangs before `healthy` is not counted, since nothing without a clock can tell it from a slow one, but a start that ends before its signal is, as the starter counts every end of a start that did not write the record it needs. `program` is granted to the service manager's installation alone.
- **Signed before it runs.** The host verifies a package's signatures and digest over the raw bytes before it compiles anything (rule H3), NoXerve's own at boot and a service's in `workers.spawn`, so the interface needs no function that verifies a package.

### Live swap

When the host resolves the stop future with `hand-over`, the old release quiets and `run` returns a snapshot, which the new release takes in its start. Links, paces, files and leases stay with the host, so link ids and pace ids keep their meaning across the swap.

- **Arrivals not yet read.** The host keeps them in the worker's intake, and gives them to the new release's first read. A read that completed belongs to the old release's state, and so to the snapshot.
- **An `append` in flight.** Quieting waits for its completion, an event, before the snapshot is taken, and the departures that waited on it go out first.
- **Open dials and relays.** They go on in the host. Their outcomes go to the new release's outcome stream, and their ids are in the snapshot.
- **Links waiting for admission.** At the new release's `attach`, the host gives a `proven` arrival again for every link not yet admitted or refused.
- **Paces.** The host keeps each pace, resting or not, with its count, and the new release's first tick of each carries the periods since that pace's last tick.
- **The service's calls.** The host points its forwarding at the new release's exports. A forwarded call still waiting at the swap is given to the new release again with its request id and caller, and NoXerve joins it to the request the snapshot lists under that id.
- **Calls into the service.** An `instance.call` in flight at the swap goes on in the service's store, is listed in the snapshot, and its result goes to the new release.

## Measurements before code

Every measure is a count, never a time, so CI holds it to a limit on every change ([foundations.md](foundations.md#how-performance-is-checked)).

**How crossings are counted.** A host crossing is one transfer of control from NoXerve's code to the host's, which is a call of a `noxerve:host` import, or a built-in of the component model, such as a stream read or write, a wait, a poll, or a future read. A write or a read that completes at once counts once. One that blocks counts its own call, and its completion comes with a wait or a poll, which counts once however many completions it brings. Building the streams at a start counts as the start's, never a call's. A platform crossing is one forward by the host between the service's store and NoXerve's, counted once each way.

Host crossings of one worker for each kind of operation, with nothing else in flight. Each completion is followed by one poll that finds nothing more, which is the price of the drain. A write completes at once, since the host always keeps a read waiting on it.

| Operation, on one worker | Host crossings | Steps |
|---|---|---|
| A call, its caller | 4 | write the frame; wait, poll and read for the reply |
| A call, its callee | 7 | wait, poll and read for the frame; `instance.call`; wait and poll for the service's result; write the reply |
| A call forwarded by the worker that received it | 4 | wait, poll and read; write |
| A replica's store of a write | 7 | wait, poll and read; append; wait and poll for it; write the answer |
| A replica's read | 4 | wait, poll and read; write the answer |
| A hold's vote | 8 | wait, poll and read; sign, if `sign` is synchronous, or 10 with a wait and a poll if it is not; append; wait and poll for it; write |
| A tick | 3, or 4 when it sends | wait, poll and read; write what it sends, if anything |

| Measure | Definition | Proposed limit | Enforced by |
|---|---|---|---|
| Host crossings per operation | the counts above, for calls by key and to any worker, `register` reads and writes, `map` writes, holds and ticks | the table above | the `crossings` measure of the costs harness ([benchmarks.md](benchmarks.md#cost-on-a-node)), held in [`counts.json`](../crates/noxerve-bench/counts.json) by `bench-costs` |
| Platform crossings per call | forwards between the service's store and NoXerve's | 2 on the caller, its call and its result, and 2 on the callee | `bench-costs` |
| Crossings under load | host crossings per call, with 1, 16 and 256 calls in flight on one worker | the share of each call falls as more calls arrive with one wait and its drain, and never rises with the members of the group | `bench-costs`, with a declared growth ([benchmarks.md](benchmarks.md#declared-growths)) |
| Elements per completion | frames, ticks and file results that one completion carries, at the loads above | a baseline, no limit | `bench-costs` |
| Bytes copied | bytes copied for each payload byte, outside the transport's own | 2 for each forward between stores, out of one and into the other, with 1 as the goal where the host copies memory to memory; 1 for each host crossing that carries the payload | `bench-costs`, by a count the host and the simulated host keep |
| Depth | modules from a service's call to the write that hands its frame to the host | 4, the SDK, the platform boundary, one module of NoXerve and the host interface; today `register-read`, `register-write` and `map-write` are at 5 | `hot_paths_are_shallow`, with [`deep-paths.txt`](../.github/deep-paths.txt) and its CI step, which lets the list only shrink |
| Waits | tasks a call waits for before its frame leaves | 1, the worker's loop | `hot_paths_are_shallow` |
| An idle worker | host crossings of a worker in a round with no calls | 3 for each pace that is due, and 4 when it sends, with membership's the only pace once round counts are gone | the idle rows of `bench-costs` ([benchmarks.md](benchmarks.md#what-an-idle-worker-costs)) and `idle-wakes` |
| Syncs per `append` | sync calls for one batch | 1 | `bench-costs`, which counts syncs today |
| Instructions per crossing | instructions of a write of 1 and of 64 departures, a read of as many arrivals, a wait, a poll and a forward | 5% above the baseline | `noxerve-bench` and [`baseline.json`](../crates/noxerve-bench/baseline.json), the cost of a crossing of [roadmap.md](roadmap.md#the-move-to-the-webassembly-library), step 4 |
| The host's bytes for a worker | bytes the host holds for one worker | the bounds above | `a_worker_holds_no_more_than_its_bounds_in_the_host` (planned) |

Each limit is proposed, and each measure is taken first on today's driver in machine code, where a crossing is a call across the driver's interfaces. These checks come with the WIT of 0.2 (planned), beside the map of `host_wit.rs`, which already fails when the driver and the WIT drift apart.

- `the_host_world_reads_no_clock`, which fails on any function, type or import in `noxerve:host` that gives an instant, a wait for a time, or a pollable;
- `the_host_world_has_one_export`, which fails on any export of NoXerve's world other than `worker.run` and the platform interfaces;
- `a_slow_link_holds_back_no_other`, which fills one link's credit and checks that frames on another still leave;
- `a_late_host_gives_one_tick_with_its_elapsed_periods`, which holds the simulated host's timer back and checks for one tick with `elapsed` above 1, and that membership steps one round for it;
- `no_output_leaves_before_its_change_is_synced` and `a_flooding_link_takes_no_more_than_its_share_of_the_intake`, above.

**Replay.** A recorded run of one worker holds every completion its loop took and every forward between its two stores, the service's platform calls among them, in order, so a simulated host that gives them back replays the worker exactly (rule D1).

## Migration

The steps follow the move to the WebAssembly library ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)). The old path stays until each new one passes.

1. **These docs.** platform.md's table of interfaces and its trait table, two sentences of architecture.md and the docs index point here, `host.wit`'s comments say what 0.2 keeps, folds into a stream or drops, and the decided lines that the owner's decisions change say so. No WIT definition changes.
2. **One loop in today's driver** (roadmap step 3). The driver of `noxerve-runtime` takes completions and gives batches, still as machine code. Its `Link` becomes the two streams with credit in each direction, its pacer one pace, and its storage a log with one `append` in flight. The seeded world serves the same streams. Every measure above is taken here first.
3. **The WIT of 0.2 beside 0.1.** `wit/host/host.wit` gains `noxerve:host@0.2.0` as sketched, `host_wit.rs` maps the driver to it, and the checks above start. `clock`, `files` and `link` of 0.1 go once nothing maps to them.
4. **The measures of roadmap step 4,** the cost of a crossing among them, before the WebAssembly build.
5. **NoXerve as WebAssembly** (roadmap step 8). The host serves the world `noxerve`, forwards between the two stores, and calls `run`, and the simulator serves the same world.
6. **Slots and live swap** (roadmap steps 10 and 11), through `run`'s start, its stop future and `program`.

What changes in each file in step 1, by its lines at this change's base.

| File | Lines | Change |
|---|---|---|
| [platform.md](platform.md) | 13 | the network row, where the host hands each worker's NoXerve its frames in batches, with credit in each direction |
| [platform.md](platform.md) | 14 | the clock row, where the host's timer gives ticks of declared paces and NoXerve reads no clock |
| [platform.md](platform.md) | 27 | the paragraph on the host interface, which points here |
| [platform.md](platform.md) | 29 to 37 | the table of interfaces, replaced by this design's |
| [platform.md](platform.md) | 56 to 58 | the trait table's last column, naming this design's interfaces |
| [`host.wit`](../wit/host/host.wit) | 1 to 38 | the package's comment, which points here |
| [`host.wit`](../wit/host/host.wit) | 57 to 59, 78 to 80, 88 to 90, 122 and 123, 143 to 146, 252 and 253, 262 | each interface's comment, with what 0.2 keeps, folds into a stream or drops |
| [architecture.md](architecture.md) | 114 and 505 | the host interface's design is owned here, a loop over completions |
| [README.md](README.md) | 5 and 14 | five version numbers, and a row for this document after platform.md's |
| [platform.md](platform.md) | 13, 41 and 170 | the TLS verifier's question as an event, and rule C1 as a fixed count of crossings for each completion and each kind of operation |
| [platform.md](platform.md) | 65 | workers in one process, over the host's link driver for the same process |
| [decisions.md](decisions.md) | 74, 88 and 94 | rule H1's forwarding, which covers the link driver for one process; rule C1's count; the TLS verifier's question as an event |
| [roadmap.md](roadmap.md) | 67 and 84 | the TLS verifier's question as an event, and five version numbers |
| [architecture.md](architecture.md) | 595, 598, 676 and 682 | routing by calls in flight, rounds and heartbeats, and workers in one process over the link driver |
| [placement.md](placement.md) | 70 | routing by calls in flight, rounds and heartbeats |
| [protocol.md](protocol.md) | 562 | the cost of the two choices, in the caller's own rounds |
| [model.md](model.md) | 30 and after 37 | five version numbers, keeping the old anchor, and the host interface's row |
| [updates.md](updates.md) | 63 | five version numbers |
| [the repository's README](../README.md) | 294 | five version numbers |

## The decision checklist

1. **Tier.** Neither. The host interface is the boundary under NoXerve, below every runtime primitive, and adds none. The core's step is the composite of [foundations.md, section 16](foundations.md#16-state-machines-and-drivers), unchanged, with one rule added to it, that an output leaves only once the changes it reads are synced.
2. **Rung.** Computed, rung 1. Nothing in the interface coordinates. Each worker's streams are its own.
3. **Logical time.** NoXerve imports no clock. A tick carries a count of periods, every wait of the loop ends on a completion, and the interface adds no timeout and no rhythm beyond the paces NoXerve declares.
4. **One owner per mechanism.** The host owns links, timers, files, keys, leases, forwarding between stores and the starts of workers, as mechanism (rules H1 and H2). NoXerve owns every decision over them, which peer, which moment, which pace, which retry, which link to hold back. This document owns the interface between them.
5. **Laws and tests.** The determinism law of state machines holds across it, since a recorded run replays one worker exactly (rule D1). The checks are those under [Measurements before code](#measurements-before-code).
6. **Declare what, never who or where.** NoXerve declares paces by period, links by address and files by path. No function of the host chooses a peer, a worker, a moment or how often to act.
7. **Depth and span.** A hot path keeps four modules, as today's limit has it, and at most one wait. Each kind of operation has its count of host crossings, which falls for each call as the load grows.

## What this design does not build

- **A clock in NoXerve.** A tick carries periods, never an instant. A clock would let a decision depend on when a worker ran.
- **A host that chooses the moment of a batch.** A batch is whatever is ready when a wait returns. A host that waited to fill one would decide a moment for NoXerve and add a timer.
- **A journal in the host.** All or nothing comes from NoXerve's own batches and checksums, and the host only appends, truncates, replaces, removes and syncs.
- **Round-trip times from the host.** Routing learns load and delay from what NoXerve counts itself ([protocol.md, section 6.9](protocol.md#69-choosing-by-load)).
- **Call meaning in the host.** The host never reads a frame, so nothing about calls, state or membership can change in the host without a new NoXerve release (rule U1).

## Decided

The owner decided each of these on 2026-12-29, as this document states them.

1. **Two stores, forwarded.** Rule S2 is kept. The host forwards every call between a worker's two stores and tags it with the caller, a forward is a platform crossing with a goal of one copy and a limit of two until measured, the stores never block each other's thread, and each `instance.call` carries a bound in fuel for its task.
2. **No clock for routing.** The host gives no round-trip time, and routing weighs workers by calls in flight, the rounds a call took and how fresh each heartbeat is ([protocol.md, section 6.9](protocol.md#69-choosing-by-load)).
3. **The TLS verifier's question is an event,** the `proven` arrival answered by `admit` or `refuse` before any frame, with links waiting for an answer bounded by count and credit given only after `admit`.
4. **`elapsed` and rounds.** Every tick carries `elapsed`, membership and every count of rounds step at most one round for each tick, only objects' declared paces step by `elapsed`, and NoXerve keeps one host pace for each distinct period.
5. **NoXerve's own log,** of checksummed batches with an epoch and a running sequence, one `append` in flight, recovery that cuts at the first batch out of order, the order between files above, and the durable watermark for every output.
6. **The host's bounds for each worker,** the five of [Flow control and bounds](#flow-control-and-bounds), derived from `memory-mb` and counted in the lease. The rule of the node's memory in users.md (`users.md#the-nodes-memory`) counts in each lease `memory-mb` and a fixed 1 MiB that stands in for the host's state for the worker, measured on each system and checked by `the_hosts_own_memory_for_a_worker_is_counted`. Counting the five bounds in the lease is to replace that stand-in when they land, S for each link among them.
7. **A link driver for workers in one process,** same node only, with an address scheme of its own.
8. **The host interface's own version,** `noxerve:host@0.x` until NoXerve is built as WebAssembly, then `1.H.0` with `@since` on each item, a window counted in NoXerve releases, and a row of its own among the [five version numbers](model.md#five-version-numbers-each-with-one-owner).
9. **Health for the starter** comes only from the service manager's worker through `program`, a start that hangs before `healthy` is not counted, and a start that ends before it is.
10. **What C1 counts.** A fixed count of crossings for each completion and each kind of operation, the table of [Measurements before code](#measurements-before-code), never one per frame or per member, with one stream per concern.
