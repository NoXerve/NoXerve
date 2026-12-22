# Security

## Threat model

The fault model is defined formally in [foundations.md, section 15](foundations.md#15-faults).

**Faults.** Processes fail by **crash**, stopping for good, or by **crash-recovery**, stopping and starting again from their durable state under a new incarnation, possibly with part or all of that state lost (**amnesia**). Links lose, delay, duplicate and reorder messages, and partitions happen. Quorums are majorities, so state held by a quorum keeps its laws while fewer than half of its replicas, at most 49.999% of them, are faulty at once. A replica that lost its state counts as faulty until it has recovered from a quorum.

**The bound is per key, never global.** It applies to each key's replica set on its own. No quorum spans the root cluster, so there is no global failure bound: a failure stops only the keys whose replica sets it puts over their bound, and a key none of whose replicas fail is not affected. While a key's replica set changes with the view, both the old and the new set must stay within the bound until the key's handover epoch.

**Correlated failure.** A cluster that fails, such as a machine, a rack or a building, fails every replica inside it at once. A key survives the loss of one cluster only if its replicas are spread over the branches of the hierarchy so that no cluster holds more than its bound (planned; today replica sets come from the ranking alone). A hold scoped to a cluster is lost with that cluster.

**Byzantine workers are detected and evicted, not masked** (planned). A Byzantine worker is an arbitrary process: it may send anything, but cannot sign with another process's key. Every replicated write, every quorum answer and every vote is a statement signed by the worker that makes it, so a worker can write only as itself. Two statements signed by one key that no correct worker would sign together, such as two values under one tag or two votes for different holders in one epoch, are a proof that any process can check from public keys alone. A process that holds a proof raises the root cluster's trust epoch with it: the key leaves the trust set, its credentials are revoked, and it drops out of every agreed view. Until then, a Byzantine worker can break the safety of what a quorum it belongs to decides, but only by signing the proof of it, and it can never forge another worker's writes. Masking, with quorums whose meets hold f + 1 of 3f + 1 replicas on distinct nodes, so that fewer than a third of an object's replicas may lie, applies only to state and holds for which a service declares `byzantine` (planned). State that merges needs no declaration: every entry is signed by its writer, and merge is a join. Membership is not a quorum and has no fault bound of its own; under `byzantine`, declaring a worker dead needs more than f confirmations, each signed by a different worker.

**Trust roots.** Issuer, publisher and revocation keys are the only objects every process of a root cluster trusts. Each may be a threshold key, which any k of its n key holders sign with (FROST, RFC 9591): up to k − 1 compromised key holders cannot sign, and up to n − k lost ones do not lose the key. Each trust root declares its own k and n in its key record; there is no global bound. Its signatures are ordinary Ed25519 signatures, so verifiers check them as they check a single key's. See [Threshold keys](#threshold-keys). Running mutually distrusting operators in one root cluster is out of scope.

Inside that boundary:

- **Services are untrusted code.** They run sandboxed and get only the capabilities their manifest declares.
- **Links are untrusted.** All traffic between nodes is authenticated and encrypted.

## Between workers

- **Every worker has its own peer key**, a key pair generated for its process; its peer ID is derived from the public key. Peer keys identify workers, not users.
- **QUIC with mutual TLS 1.3** between nodes (quinn and rustls). Forward secrecy and authenticated encryption come from TLS 1.3. A connection carries one bidirectional stream, and its transport parameters let the peer open no other.
- **Proof before identity.** A link looks at who the peer is only once the handshake has proved that the peer holds its key (TLS 1.3's `CertificateVerify`, or the Unix link's signed challenge). The expected peer ID and the link's admission hook never act on a peer ID that was not proven.
- **Links without their own encryption** (plain TCP, serial, radio) will get it from the runtime library (planned): Noise, or EDHOC on constrained links. See [platform.md](platform.md). Shared-memory and Unix-socket links between workers on one node rely on the operating system's process isolation. A worker's Unix socket has mode `0600` before it listens, so only the worker's account can connect to it (`only_this_account_can_connect`).
- **Admission.** Every worker and client presents a credential in its hello, and the program on the other side decides whether to admit it, on every link (see [protocol.md, section 9.7](protocol.md#97-admission-and-joining)). Admission is required: a worker does not start without an admission decision. Admitting every peer is an explicit choice (`admit_any`), meant for tests, examples and closed networks where reaching a worker is the permission. A newcomer joins through any reachable worker; no worker is a designated entry point. A worker that a worker refuses is not admitted to that worker's view. What a credential is (a shared secret, or an admission credential bound to the worker's peer ID, see below) is the program's choice; a worker that holds the root cluster's trust set checks an admission credential for the program, and `admit_credentials` admits exactly the peers whose admission credential passed.
- **Relayed links.** Two workers that cannot link directly talk through one or two workers that link to both. The ends run TLS 1.3 inside the relayed stream, with the same certificates and peer checks as the QUIC link, so a relay sees only routing fields and ciphertext: it cannot read a frame, and a byte it changes fails the receiver's record check. The opening end pins the other end's peer ID; the accepting end pins the peer ID the stream names as its source. Admission stays with the two ends, on the hello inside the session. See [protocol.md, sections 4.4 and 9.8](protocol.md#44-the-relayed-link).
- **Nothing a relay says is trusted.** Routing fields and the `via` lists that workers gossip only choose a path; they never stand in for the end-to-end checks. A stranger cannot use a relay at all: a worker opens and passes on streams only for admitted workers of its group, towards workers of its view, and the accepting end refuses a source outside its view before the session starts. Each worker caps the streams it passes on (256 in all, 32 from one link), and relays at most two hops deep.
- **Bounded relay buffers.** A relay grants credit for the bytes of each stream, so it holds at most a window for each direction of each stream it passes on, counting the bytes queued on its next link, and it accepts a stream only while both windows fit in its total (128 KiB and 64 MiB by default). Senders wait for credit; a sender that sends more than its credit loses the stream. An end holds at most a window it has not read. See [protocol.md, section 9.8](protocol.md#98-relayed-streams).
- One connection per pair of workers that talk, with many streams on it.

## Inside a worker process

- **WebAssembly sandbox** (wasmtime), for hosted services. A hosted service has no access to the node except through the WIT interfaces its host links. A program worker is an ordinary process and is as trusted as the program it is.
- **Capabilities** from the manifest decide which interfaces work: which services it may call, which outside destinations it may reach, which fixed storage spaces it gets (never a path of its choosing), whether it may spawn processes. See [packages.md](packages.md).
- **Storage spaces.** A hosted service's `wasi:filesystem` is the runtime library's own, not the operating system's. Every path is resolved under the space's directory, one component at a time and with symbolic links followed inside it (cap-std), so `..`, absolute paths and links never lead out; hard links are refused; `/assets` is read-only; and each space's size is enforced before a byte is written, failing with `insufficient-space`. The size counts lengths and entries, not disk blocks, so it holds the same on every file system, and the host recounts it from the files at each start. The directories are private to the host's account (mode `0700` on Unix, an access list for that account alone on Windows), as is the worker's directory with its peer key. See [packages.md](packages.md#storage-fixed-places-not-arbitrary-paths).
- **Limits**: memory per worker from the manifest; CPU time by fuel or periodic interruption.
- **One service per process.** A host runs the workers of one service only: the first whose component it compiles or starts. It refuses a component of any other service with an error that names both, so a process holds one service's code, peer keys and callers' credentials. Speculative execution can let a guest read memory of its process outside its sandbox; what it could reach that way belongs to its own service. Workers of one service may share a host. **Enforced by:** `HostError::OtherService`, tested by `a_host_runs_workers_of_one_service_only`.
- **Coarse clocks.** A guest's `wasi:clocks` read time in steps of 1 ms (`CLOCK_STEP`), the wall clock and the monotonic clock alike, and report 1 ms as their resolution. A cache hit and a cache miss differ by about 100 ns, so one reading cannot tell them apart, and a guest that times memory must repeat a measurement thousands of times for each bit; a service needs no finer time for its timeouts and logs. Guests get no threads and no shared memory, so they cannot build a finer clock from a counter that runs beside them. **Enforced by:** the host's clocks, tested by `a_guest_reads_time_in_steps`.
- **The engine's settings.** The host sets the wasmtime settings that keep a guest to its own memory explicitly, so that a change of wasmtime's defaults shows as a change of NoXerve's code: guard regions of 32 MiB before and after each linear memory (`memory_guard_size`, `guard_before_linear_memory`), traps by signal (`signals_based_traps`), and no threads or shared memory (`wasm_features` without `THREADS` and `SHARED_EVERYTHING_THREADS`, `shared_memory`). Cranelift's hardening of heap and table bounds checks against speculation, its settings `enable_heap_access_spectre_mitigation` and `enable_table_access_spectre_mitigation`, can be set only through an `unsafe` call, which the runtime library, free of `unsafe` code, does not make; it relies on wasmtime's defaults, under which both are on.
- **Outbound reach.** A destination of `public` means globally routable addresses only. The address is checked on every connection and again on every redirect, and the socket is pinned to the address that was checked.
- **Callables are capabilities.** Holding a callable is the permission to invoke it. A service can grant access to one function by handing out a callable, without granting access to the whole service.
- **Kernel mode is granted, never taken.** A hosted service reaches across services by name (`dynamic`) or manages the deployment (`manage`) only in kernel mode. Its package asks, with `[service] mode = "kernel"`; its host program grants it, for example because root granted it in the deployment. The runtime library checks both before the component starts and links the kernel interfaces only into a granted component, so another component that imports them cannot be instantiated; packing and installing refuse a package that imports them without asking. The check is on the component's import list, once, at no cost per call. See [protocol.md, section 8.5](protocol.md#85-the-component).
- **Kernel mode is not a way past other services.** A kernel-mode service calls another service as a peer outside that service's group: the callee's admission decides whether it is admitted, its functions run with their own checks, and the callee's laws decide whether a call is sent again. Sessions it opens stay on the worker that opened them, tied to its link.

## Programs outside the sandbox

- **Caller proof from the kernel.** A client that talks to a worker on the same node over a Unix socket is identified by the operating system, never by anything it sends or its environment. When the connection is set up, the worker reads the effective user id, the effective group id and the process id of the process at the other end from the kernel (`SO_PEERCRED` on Linux, `getpeereid` and `LOCAL_PEEREPID` on macOS). The program's admission decision sees them next to the credential and the detail, and the worker's functions see them on each call that client makes directly; a call forwarded to another worker does not carry them. See [protocol.md, section 9.7](protocol.md#97-admission-and-joining).
- **What it proves.** The identity is that of an account on the node: every process of the same user is the same identity, and the node's root can be anyone. A process id names a process only while it runs, so what a worker grants a local client (such as a hold, below) belongs to the connection, which the operating system closes when the process ends.
- **Holds lent through a worker.** A worker can lend a hold to a local client. The worker stays the candidate the voters see; it releases the hold as soon as the client's connection closes, and when the client asks nothing for a number of the worker's rounds. The client has the hold while the worker says so, and sends the epoch with its effects, so that a fenced sink refuses them once a newer epoch exists. See [protocol.md, section 9.5.1](protocol.md#951-holds-lent-to-local-clients-version-0-provisional).
- **Windows.** The runtime library has no Unix sockets on Windows, so it offers no local identity there, and a worker that would lend a hold fails to start. Named pipes would be needed.
- **Sandboxed by the operating system** (planned). Executables started through the kernel `exec` interface get only their declared files, devices, limits and outbound reach.

## Caller credentials

- **Who a caller is.** A caller (a person, a machine, an AI tool or a worker) presents a credential that a service issued, for example NoxIdentity. NoXerve defines the format and the check; the issuing service decides who the users are and publishes the policy.
- **Checked offline, with public keys.** A credential is a Biscuit token signed by an issuer key in the root cluster's trust set. The runtime library checks the signature, the revocations, the credential's restrictions and the policy locally, with no call to the issuer. Checkers hold public keys only, so no checker can issue credentials.
- **No clocks.** Nothing in the check reads a clock, so no clock skew can let a revoked credential through or refuse a valid one. A credential names the highest revocation epoch of the trust set it is valid at; raising the trust set's epoch, a counter that only grows, revokes every credential below it at once. A date in a credential is advisory and never checked.
- **Delegation only narrows.** Any bearer can add a block of restrictions offline: services and functions, actions, call hints, peers, a lower epoch. The check does not trust facts in added blocks, so a holder cannot add a group or raise the epoch.
- **Revocation.** The trust set lists revoked credential ids and revoked issuer keys, and carries the epoch; a runtime refuses a revoked credential as soon as its copy of the trust set has the change, and never goes back to a trust set of a lower epoch. Revoking a credential also revokes every credential derived from it.
- **Bearer credentials.** Whoever holds a credential can present it. A credential bound to peer IDs is accepted only from those peers; admission credentials are bound to the joining worker's peer ID.
- **Checked on every call.** A call presents its caller's credential, once per connection; the worker where the call enters the service's group checks it, then the function's access list (`[access]` in the manifest) or the root cluster's policy, before the function runs, and refuses with `denied`. A call it forwards carries the credential, which the worker that runs it checks again, so that every function knows who called. Calls without a credential run only functions open to anyone. Access fails closed: a worker runs no call before its access lists are set, from the manifest or its program, and never takes a missing list to mean anyone.
- **Admission by credential.** A worker that holds the trust set checks the admission credential in each hello, for the peer ID the link proved, and gives the result to the program's admission decision.
- **A service acts as its caller.** A kernel-mode service, such as a shell, presents its caller's credential, narrowed to the service it calls and to its own peer ID, never a credential of its own; only the copy for the service manager also allows the action `manage`; a credential that cannot be narrowed is refused, not passed on; a call it makes for no caller presents none.

The format and the check are specified in [protocol.md](protocol.md), section 14.

## Packages

- **Who published it.** A package's digest says what it contains; its signature says who published it. A publisher signs the digest (the BLAKE3 hash of the package's tar stream) with an Ed25519 key, in a signature file next to the package. A changed byte changes the digest, so the signature no longer matches.
- **Trusted publishers.** The root cluster's trust set has a package part, next to the credential issuers: publisher keys, whose signatures make a package trusted, and revocation keys, whose revocation lists a host accepts. Each role is its own list, so a key trusted in one role is not trusted in another. The trust set is the host's configuration, never something a package brings.
- **Fail closed.** A host with a package trust set installs and starts only packages that a trusted publisher signed and that are not revoked. An unsigned package, a signature that does not verify or names another package, an unknown publisher, and a revoked package or publisher are refused, and a trust set without publishers admits nothing. Allowing unsigned packages is an explicit choice, for development, and even then a signature a package carries must be valid.
- **Checked again before it runs.** A host checks an installed package again, with its current trust set and newest revocation list, before it starts a worker of it, so a revocation or a trust set change also covers packages installed earlier.
- **Revocation by epoch, never by date.** A revocation key signs a list of revoked package digests and keys, numbered by an epoch that only grows. A host accepts a list only if it is newer than the newest it holds, stores it before it acts on it, and refuses older ones, so a host never goes back to a list that revoked less. Nothing in a list expires: a host that cannot get a newer list keeps the newest it has and goes on installing and starting what that list admits, without waiting.
- **Leaked keys.** A leaked publisher key is revoked; its publisher signs its packages again with a new key, which signing allows without changing any package or digest. A leaked revocation key is removed from the trust set, and the lists it signed stop counting.

The formats and the checks are specified in [protocol.md](protocol.md#87-signatures), sections 8.7 to 8.9.

## Threshold keys

- **No single key.** An issuer, publisher or revocation key may be a threshold key: its secret exists only as `n` shares, one for each key holder, and any `k` of them sign together. Up to `k - 1` holders whose shares leak, or who sign whatever they are asked, cannot sign alone; up to `n - k` holders may be lost without losing the key. Each trust root declares its own `k` and `n`, and a single key is the case 1 of 1.
- **Nothing changes for verifiers.** The scheme is FROST(Ed25519, SHA-512), RFC 9591, implemented by the Zcash Foundation's `frost-ed25519`, which NCC Group audited. A signature it makes is an ordinary Ed25519 signature by the key, so packages, revocation lists and credentials signed by a threshold key are checked exactly as before, by the strict rules of protocol section 2.1, and a credential stays a Biscuit token with one root signature.
- **The declared threshold is the true one.** A key record names the key, `k`, `n` and each holder's public share, and is refused unless the shares lie on one polynomial of degree exactly `k - 1` whose value at 0 is the key. A record cannot claim more holders than it needs.
- **Key generation.** Distributed key generation leaves the whole secret with no one, ever. A trusted dealer, or the split of an existing key (which keeps its public key, so trust sets need not change), holds the secret until it erases it; the bound holds from then on.
- **Signing.** Each signing holder commits to fresh nonces; a coordinator, who learns nothing secret, gathers at least `k` commitments with the message into a request; each holder checks the request, sees what it signs (a package digest, a list's contents, a credential's Datalog), and signs its share. Aggregation checks every share and names each holder whose share is wrong, then checks the signature. A holder's tool removes its nonces before it signs, since nonces used twice give its share away.
- **Nonces are used once.** Before a holder's tool signs, it adds the commitment of its nonces to the share's log of used nonces (`<share>.used`, mode `0600`), refuses nonces whose commitment the log already holds, and removes the nonces file; the log, the removal and the directories that hold them are synced to disk before anything is signed. Nonces that come back, because a crash undid their removal or a backup restored them, are refused, whatever request a coordinator puts their commitment in. The log protects only while it is not rolled back with them: restoring a share's directory together with its log from a backup is still unsafe, so a holder never restores nonces, and never restores a log older than the share's last signature. **Enforced by:** `nonces_that_come_back_are_refused_after_a_restart`.
- **Secrets on disk.** Share files, nonces and the private packages of key generation are written with mode `0600`, and wiped from memory after use.

The formats are specified in [protocol.md, section 8.10](protocol.md#810-threshold-keys).

## Fuzzing

The code that reads bytes from peers, packages and callers is fuzzed with libFuzzer (`fuzz/`, cargo-fuzz): the frames between workers, NoxDataType payloads, membership messages between workers in memory, both sides of the Unix-link handshake, manifests, the tar stream of a package (nothing may be written or linked outside the destination), package signature files and revocation lists with their checks, caller credentials with their check, and every value of threshold keys: key records, shares, nonces, commitments, signing requests, signature shares, the packages and states of key generation, unsigned credentials and unsigned revocation lists. The corpora start from the test vectors in `spec/vectors`. Every target runs each night in CI.

## Destructive calls (planned)

A call marked `destructive` in its service's call hints needs the user's answer, given outside the call itself (in the shell, or the AI tool's own confirmation), never a `confirm` flag that the caller sets.

## Known limits

- Placement is predictable from the group's seed. An attacker who controls a node can predict where keys and replicas will land, and so which keys a node it controls serves. Defending against that needs verifiable randomness, which NoXerve does not attempt; masking applies only to state declared `byzantine` (planned).
- A relay learns who talks to whom through it, and the sizes and timing of their traffic, though not its content. It can delay or drop a stream; the ends then fail over to the next relay, for calls whose law allows it.
- An attacker who controls a node can read the traffic of every worker on it. Workers on the same node are kept apart by separate processes, since a host runs one service only, and by the sandbox, not by encryption.
- A hosted service shares its process with its own worker: speculative execution can let it read its worker's peer key and the credentials of its callers, beyond what its manifest grants. Coarse clocks make this slow, not impossible: a guest can still count its own instructions between two steps of the clock.
- A signature says who published a package, not that the package is safe; the sandbox and the manifest limit what it can do. A publisher in the trust set may sign a package with any service id, including another publisher's.
- **A second group can start while the first is silent.** A worker set to `found` starts a group only when no member of another can admit it or any worker it waits for, as far as their addresses answer ([protocol.md, section 9.7](protocol.md#97-admission-and-joining)). If every path to an existing group is silent while the founder decides (its members are down, or cut off from every joining worker for all the attempts that settle an address), the founder cannot tell it from no group, and starts a second one. The two do not merge when the members answer again. Nor can it tell when a joining worker that crashed comes back with a path that it did not have. Set `found` on the worker that can reach the most members, and give it the addresses of them all.
- **A joining worker is believed about its join.** Reports are not signed, and each worker passes on those of others. The peer that sends them has proved its key, and the receiver has admitted its hello as a worker of its group, before any report of it is read; a peer that is not admitted has no say. An admitted one that lies can name a start that does not exist, or leave its own report open, and so keep every worker that depends on it from founding or failing, for as long as its link is open. It can also claim that nobody can admit itself or another, under a larger number than the true report has, and so cause a founding next to a group that could have admitted the founder. It can do neither to a worker that does not depend on it, and it gives no one admission: each worker still admits every peer itself.
- Revocation reaches a host only when the host receives the list. Until then, the host admits what the newest list it holds admits.
- A service manager's daemon starts worker processes on its node and decides which services run in kernel mode. It is as trusted as the node's operator.
- A kernel-mode service sees every service its host's directory lists, and every function they export. What it may call is what its caller's credential and the callee's checks allow. A caller credential bound to the caller's own peer ID cannot be passed on by a kernel-mode service, whose worker presents it from another peer ID.
- The workers of a group trust each other: the worker where a call enters decides who may call, and the others check only that the credential is valid. A worker of the group could present a credential it was shown for a call its caller never made.

## Hardening list

Everything below bears on safety and is not yet enforced, or is planned. Each line names the task that closes it, in the [roadmap](roadmap.md); "Hardening" means the roadmap's [Hardening](roadmap.md#hardening) section. When a task is done, its line leaves this list, and the property it gives names its enforcer where it is stated.

### Faults and quorums

| Gap | What can go wrong today | Task |
|---|---|---|
| Byzantine workers are convicted but not evicted | A voter that signs two votes in one epoch is convicted by the proof it signed (`an_equivocating_voter_is_convicted`), but keeps its place in views and its credentials | Hardening: eviction |
| An epoch counter trusts the ballots and claims of its proposers | A prepare with the largest possible number blocks an epoch counter for good, since no later ballot can go above it. A false claim that passes the check of claims holds each other operation up for at most `√n + 1` polls, with `n` its ballot's number, but a worker can choose a large `n`, and claim again and again. The counter relies on its proposers keeping the rules | Hardening: eviction |
| No state can be declared `byzantine` | A replica that lies inside a quorum can break what that quorum decides, by signing the proof of it | Hardening: `byzantine` declarations |
| A hold voter whose data directory is present but lost its state votes from nothing | It may help grant an epoch it granted before, to a second holder | Hardening: hold voters that lost their state recover |
| Two sets for one key or one hold | A key first used on both sides of a partition, or a hold whose voter set is chosen from different views, can have two sets whose majorities do not meet ([protocol.md, section 13](protocol.md#13-open-questions), item 26) | Hardening: one set per key and per hold |
| Replica sets and voter sets never move | A key whose set has lost a majority for good waits forever; a hold whose voters have mostly left can no longer be granted (item 27) | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): zero time, replica sets; [M5](roadmap.md#m5-data-and-executables): moving a hold's voter set safely |
| Replica sets are not spread over the hierarchy | The failure of one cluster, such as a rack or a building, can take a majority of a key's replicas | [Later](roadmap.md#later): replica placement spread across the clusters |
| No signal that a worker with amnesia has caught up | An operator cannot tell when another replica may lose its state without breaking the bound ([runbook](runbook.md#amnesia-recovery)) | Hardening: a signal of catching up |
| Fences are not everywhere | `register` state and `log` compaction do not refuse an older hold epoch yet, so a former holder's writes still reach them | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): zero time, fences everywhere |
| Admission and hold parameters may differ between workers | Workers that decide differently about one peer, or run one hold with different parameters, are not detected (items 18 and 28) | Hardening: checks that workers decide alike |
| A stored `blob` item is checked only when it is read, sent or written again | Damage on a replica's disk that nobody reads goes unseen, and the blob is lost if its other copies go first | Hardening: stored items read back |
| A worker that lost its state no longer knows the `blob`s it pinned, and a replica does not ask about a pin again | Such a pin, or one whose last `unpin` was lost after the worker forgot it, stays on its replica with the blob for good | Hardening: bounded memory |
| A `SinkFence` keeps every effect id; effect records keep floors of workers that never return | Memory grows without bound (item 36) | Hardening: bounded memory |

### Zero time

| Gap | What can go wrong today | Task |
|---|---|---|
| Timers still bound some waits outside the state machines: link dials, the first answer to a join (5 seconds), the deadline a call carries on the wire, `drain(grace)`, and the host's 10 seconds for a component's calls | A pause or a slow clock ends such a wait early or late. None of them decides an epoch, a tag or a verdict; each can fail an operation that would have succeeded | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): zero time, calls; Hardening: the deterministic core |
| Operations that wait for a contended key ask again at intervals | A wait ends up to one interval later than it could, and a wait in which nothing changes still costs messages | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): zero time, calls; Hardening: the deterministic core |
| `blob` collection waits a grace period counted in ticks | Whether a blob that no pinner pins on a worker is still there depends on how many ticks passed, not on any count of pins or reads | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): zero time, blob collection by pin version |

### Trust, credentials and packages

| Gap | What can go wrong today | Task |
|---|---|---|
| How trust sets and policies reach each runtime is not specified | Two workers of a group that hold trust sets of different epochs disagree about a credential (item 22) | [M1](roadmap.md#m1-the-runtime-library): trust sets and policies that the identity service publishes |
| Publishers are unlimited | A trusted publisher can sign a package that claims another publisher's service id (item 12) | [M3](roadmap.md#m3-declarative-install): limits on publishers |
| Revocation lists reach a host only as it is given them | A host admits what the newest list it holds admits until it receives a newer one | [M3](roadmap.md#m3-declarative-install): revocation lists passed on between hosts |
| The bounds on evaluating a credential are the reference library's | A credential near them passes on one runtime and fails on another (item 24) | Hardening: bounds fixed by the protocol |
| Records have no access labels | A caller allowed to call a function sees every record that function returns | [M5](roadmap.md#m5-data-and-executables): access labels on records |
| Calls are not marked `destructive` | A shell or an AI tool cannot ask its user before a destructive call | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): a `destructive` flag |

### Links and the wire

| Gap | What can go wrong today | Task |
|---|---|---|
| Links without encryption of their own (TCP, serial, radio) have no link driver yet | None today; such a driver must add encryption before it is offered | [Later](roadmap.md#later): more link drivers, with encryption added by the runtime library |
| A relayed link checks 63 bits of the accepting end's peer ID | A worker that gossips another's record with a peer ID of its own needs a key that agrees with the target's in 63 bits (item 30) | Hardening: the whole peer ID |
| A worker that leaves waits for each client link to take its frames, and membership gives no verdict on a client | A client that stops without dying and leaves its link full holds the leave until it reads again or its link closes | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): zero time, calls, which closes a link after a count of missed answers |
| `quic://` addresses accept DNS names | A resolver decides which process a link reaches, though the handshake still proves the peer's key (item 16) | Hardening: link addresses without DNS names |
| The decoder is lenient, the envelope's version is compared but not negotiated, membership frames are the reference crate's serde form, and the frame size is not negotiated | Two receivers can read one payload differently; an unknown field cannot be skipped (items 1, 5 and 17) | Hardening: protocol version 1 |

### Services and their rules

| Gap | What can go wrong today | Task |
|---|---|---|
| Executables are not sandboxed by the operating system | The kernel `exec` interface does not exist yet, so nothing starts executables for services | [M5](roadmap.md#m5-data-and-executables): the kernel `exec` interface |
| `health` and `drain` are not required exports | A cutover cannot tell when a new version is ready or an old one is done | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): lifecycle exports |
| Majority cutover is not built or tested | Nothing checks that an update keeps a majority of every quorum answering, so updating is not yet without downtime | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): a majority-cutover test on the simulator |
| Routing is not fenced by a serving epoch | During an update, new calls can reach workers of either version | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): routing fenced by the serving epoch |
| Rules S4 (no singletons) and S6 (any worker may vanish) are checked by review | A service that assumes it is alone, or that a worker survives, passes every check | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): chaos tests for services |
| A function's declared law is trusted | A function declared `idempotent` that is not is retried as if it were (rule S8) | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): service primitives that ask for laws; Hardening: the checks checked |

### Mixing rungs

| Gap | What can go wrong today | Task |
|---|---|---|
| The runtime library names no premise on a `map` write (M3) | A worker that read the newest value of a register, but merged less of a map than the writers before it, writes news of that value under one key that every other replica drops, with no error and no watch event; services write the news of each value under a key of its own | Hardening: premises in the runtime library |
| Nothing checks that the premises named for one key come from one register (M3) | Premises from two registers rank a key's writes in an order the service did not mean | Hardening: premises in the runtime library |
| Reads are not labelled with their rung (M1, M2, M4 to M7) | A value read at a weaker rung can reach a sink that needs a stronger one, and an act-once on a weak trigger can fire on a predicate that does not stay true under merge | Hardening: labels in the SDK |
| A quorum write fed by merge reads does not carry what those reads saw (M8) | Its value can become visible at replicas that have not merged the writes it was made from | Hardening: merge reads carried into quorum writes |

### Principles not yet enforced

The [design principles](README.md#design-principles) each name their enforcer. The parts below have none yet.

| Principle | Not yet enforced | Task |
|---|---|---|
| 2. Parallel by default | Restraint (G11) is tested for repetition (G3, G12) and for the SDK's refusals, not for every reordering and regrouping | Hardening: the checks checked |
| 3 and 11. No special node; no failure of a minority blocks a key | The protocol has no role for a coordinator, and the protocol checks run without any one process, but no test runs every scenario of a service with any worker removed | [M4](roadmap.md#m4-no-planned-downtime-updatesmd): chaos tests for services |
| 6. No DNS | `quic://` link addresses accept DNS names | Hardening: link addresses without DNS names |
| 8. Build an ecosystem | Installing by declaration does not exist | [M3](roadmap.md#m3-declarative-install): `deployment.toml` |
| 9. Light enough for small computers | Nothing runs on a small node in CI | [M5](roadmap.md#m5-data-and-executables): platforms |
| 10. One worker per process | The runtime library runs several workers of one service in one process, as its own tests do; workers of different services never share one | Hardening: one worker per process |
| 12. Platform independence | The driver's interfaces run whole workers on tokio and in a simulation; the engine is not yet behind one, and no build without an operating system is checked | Hardening: the deterministic core |
| 13. Use published mechanisms | Review only, against the [decision checklist](decisions.md#the-decision-checklist) | none: a method, not a property |
| 15. A protocol and a library, no program | Nothing checks that the workspace builds no program of NoXerve's own | Hardening: a CI check |
| 16. Shallow nesting, deep modules | Nothing counts the [depth](foundations.md#depth-and-span) of a call, so no limit holds the layers of a hot path; instructions, messages and syncs are held | Hardening: a depth limit on the hot paths, with the SDK restructured |
| 17. Each kind of guarantee in its own mathematics | The laws of [adaptation](foundations.md#correctness-data-and-adaptation) are checked for gossip, failure detection and balancing, but not for scaling: nothing checks that the worker count converges within its bound, never oscillates and overshoots by a bounded amount | [M2](roadmap.md#m2-many-nodes): scaling |
| Minimal coordination ([foundations.md](foundations.md#the-principle-stated-formally), clause 4) | Checked for queries by the label laws of R13; elsewhere by review, against question 2 of the [decision checklist](decisions.md#the-decision-checklist) | none: review |
