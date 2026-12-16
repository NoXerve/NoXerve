# Security

## Threat model

The fault model is defined formally in [foundations.md, section 15](foundations.md#15-faults).

**Faults.** Processes fail by **crash**, stopping for good, or by **crash-recovery**, stopping and starting again from their durable state under a new incarnation, possibly with part or all of that state lost (**amnesia**). Links lose, delay, duplicate and reorder messages, and partitions happen. Quorums are majorities, so state held by a quorum keeps its laws while fewer than half of its replicas, at most 49.999% of them, are faulty at once. A replica that lost its state counts as faulty until it has recovered from a quorum.

**The bound is per key, never global.** It applies to each key's replica set on its own. No quorum spans the root cluster, so there is no global failure bound: a failure stops only the keys whose replica sets it puts over their bound, and a key none of whose replicas fail is not affected. While a key's replica set changes with the view, both the old and the new set must stay within the bound until the key's handover epoch.

**Correlated failure.** A cluster that fails, such as a machine, a rack or a building, fails every replica inside it at once. A key survives the loss of one cluster only if its replicas are spread over the branches of the hierarchy so that no cluster holds more than its bound (planned; today replica sets come from the ranking alone). A hold scoped to a cluster is lost with that cluster.

**Byzantine workers are detected and evicted, not masked** (planned). A Byzantine worker is an arbitrary process: it may send anything, but cannot sign with another process's key. Every replicated write, every quorum answer and every vote is a statement signed by the worker that makes it, so a worker can write only as itself. Two statements signed by one key that no correct worker would sign together, such as two values under one tag or two votes for different holders in one epoch, are a proof that any process can check from public keys alone. A process that holds a proof raises the root cluster's trust epoch with it: the key leaves the trust set, its credentials are revoked, and it drops out of every agreed view. Until then, a Byzantine worker can break the safety of what a quorum it belongs to decides, but only by signing the proof of it, and it can never forge another worker's writes. Masking, with quorums whose meets hold f + 1 of 3f + 1 replicas on distinct nodes, so that fewer than a third of an object's replicas may lie, applies only to state and holds for which a service declares `byzantine` (planned). State that merges needs no declaration: every entry is signed by its writer, and merge is a join. Membership is not a quorum and has no fault bound of its own; under `byzantine`, declaring a worker dead needs more than f confirmations, each signed by a different worker.

**Trust roots.** Issuer keys and publisher keys are the only objects every process of a root cluster trusts. They are planned as threshold keys, of which k of n key holders must sign, so fewer than k compromised key holders cannot sign. Running mutually distrusting operators in one root cluster is out of scope.

Inside that boundary:

- **Services are untrusted code.** They run sandboxed and get only the capabilities their manifest declares.
- **Links are untrusted.** All traffic between nodes is authenticated and encrypted.

## Between workers

- **Every worker has its own peer key**, a key pair generated for its process; its peer ID is derived from the public key. Peer keys identify workers, not users.
- **QUIC with mutual TLS 1.3** between nodes (quinn and rustls). Forward secrecy and authenticated encryption come from TLS 1.3. A connection carries one bidirectional stream, and its transport parameters let the peer open no other.
- **Proof before identity.** A link looks at who the peer is only once the handshake has proved that the peer holds its key (TLS 1.3's `CertificateVerify`, or the Unix link's signed challenge). The expected peer ID and the link's admission hook never act on a peer ID that was not proven.
- **Links without their own encryption** (plain TCP, serial, radio) will get it from the runtime library (planned): Noise, or EDHOC on constrained links. See [platform.md](platform.md). Shared-memory and Unix-socket links between workers on one node rely on the operating system's process isolation.
- **Admission.** Every worker and client presents a credential in its hello, and the program on the other side decides whether to admit it, on every link (see [protocol.md, section 9.7](protocol.md#97-admission-and-joining)). Admission is required: a worker does not start without an admission decision. Admitting every peer is an explicit choice (`admit_any`), meant for tests, examples and closed networks where reaching a worker is the permission. A newcomer joins through any reachable worker; no worker is a designated entry point. A worker that a worker refuses is not admitted to that worker's view. What a credential is (a shared secret, or an admission credential bound to the worker's peer ID, see below) is the program's choice; a worker that holds the root cluster's trust set checks an admission credential for the program, and `admit_credentials` admits exactly the peers whose admission credential passed.
- **Relayed links.** Two workers that cannot link directly talk through one or two workers that link to both. The ends run TLS 1.3 inside the relayed stream, with the same certificates and peer checks as the QUIC link, so a relay sees only routing fields and ciphertext: it cannot read a frame, and a byte it changes fails the receiver's record check. The opening end pins the other end's peer ID; the accepting end pins the peer ID the stream names as its source. Admission stays with the two ends, on the hello inside the session. See [protocol.md, sections 4.4 and 9.8](protocol.md#44-the-relayed-link).
- **Nothing a relay says is trusted.** Routing fields and the `via` lists that workers gossip only choose a path; they never stand in for the end-to-end checks. A stranger cannot use a relay at all: a worker opens and passes on streams only for admitted workers of its group, towards workers of its view, and the accepting end refuses a source outside its view before the session starts. Each worker caps the streams it passes on (256 in all, 32 from one link), and relays at most two hops deep.
- **Bounded relay buffers.** A relay grants credit for the bytes of each stream, so it holds at most a window for each direction of each stream it passes on, counting the bytes queued on its next link, and it accepts a stream only while both windows fit in its total (128 KiB and 64 MiB by default). Senders wait for credit; a sender that sends more than its credit loses the stream. An end holds at most a window it has not read. See [protocol.md, section 9.8](protocol.md#98-relayed-streams).
- One connection per pair of workers that talk, with many streams on it.

## Inside a worker process

- **WebAssembly sandbox** (wasmtime), for hosted services. A hosted service has no access to the node except through the WIT interfaces its host links. A program worker is an ordinary process and is as trusted as the program it is.
- **Capabilities** from the manifest decide which interfaces work: which services it may call, which outside destinations it may reach, which fixed storage spaces it gets (never a path of its choosing), whether it may spawn processes. See [packages.md](packages.md).
- **Limits**: memory per worker from the manifest; CPU time by fuel or periodic interruption.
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
- **Checked on every call.** A call presents its caller's credential, once per connection; the worker where the call enters the service's group checks it, then the function's access list (`[access]` in the manifest) or the root cluster's policy, before the function runs, and refuses with `denied`. A call it forwards carries the credential, which the worker that runs it checks again, so that every function knows who called. Calls without a credential run only functions open to anyone.
- **Admission by credential.** A worker that holds the trust set checks the admission credential in each hello, for the peer ID the link proved, and gives the result to the program's admission decision.
- **A service acts as its caller.** A kernel-mode service, such as a shell, presents its caller's credential, narrowed to the service it calls and to its own peer ID, never a credential of its own; a call it makes for no caller presents none.

The format and the check are specified in [protocol.md](protocol.md), section 14.

## Packages

- **Who published it.** A package's digest says what it contains; its signature says who published it. A publisher signs the digest (the BLAKE3 hash of the package's tar stream) with an Ed25519 key, in a signature file next to the package. A changed byte changes the digest, so the signature no longer matches.
- **Trusted publishers.** The root cluster's trust set has a package part, next to the credential issuers: publisher keys, whose signatures make a package trusted, and revocation keys, whose revocation lists a host accepts. Each role is its own list, so a key trusted in one role is not trusted in another. The trust set is the host's configuration, never something a package brings.
- **Fail closed.** A host with a package trust set installs and starts only packages that a trusted publisher signed and that are not revoked. An unsigned package, a signature that does not verify or names another package, an unknown publisher, and a revoked package or publisher are refused, and a trust set without publishers admits nothing. Allowing unsigned packages is an explicit choice, for development, and even then a signature a package carries must be valid.
- **Checked again before it runs.** A host checks an installed package again, with its current trust set and newest revocation list, before it starts a worker of it, so a revocation or a trust set change also covers packages installed earlier.
- **Revocation by epoch, never by date.** A revocation key signs a list of revoked package digests and keys, numbered by an epoch that only grows. A host accepts a list only if it is newer than the newest it holds, stores it before it acts on it, and refuses older ones, so a host never goes back to a list that revoked less. Nothing in a list expires: a host that cannot get a newer list keeps the newest it has and goes on installing and starting what that list admits, without waiting.
- **Leaked keys.** A leaked publisher key is revoked; its publisher signs its packages again with a new key, which signing allows without changing any package or digest. A leaked revocation key is removed from the trust set, and the lists it signed stop counting.

The formats and the checks are specified in [protocol.md](protocol.md#87-signatures), sections 8.7 to 8.9.

## Fuzzing

The code that reads bytes from peers, packages and callers is fuzzed with libFuzzer (`fuzz/`, cargo-fuzz): the frames between workers, NoxDataType payloads, membership messages between workers in memory, both sides of the Unix-link handshake, manifests, the tar stream of a package (nothing may be written or linked outside the destination), package signature files and revocation lists with their checks, and caller credentials with their check. The corpora start from the test vectors in `spec/vectors`. Every target runs each night in CI.

## Destructive calls (planned)

A call marked `destructive` in its service's call hints needs the user's answer, given outside the call itself (in the shell, or the AI tool's own confirmation), never a `confirm` flag that the caller sets.

## Known limits

- Placement is predictable from the group's seed. An attacker who controls a node can predict where keys and replicas will land, and so which keys a node it controls serves. Defending against that needs verifiable randomness, which NoXerve does not attempt; masking applies only to state declared `byzantine` (planned).
- A relay learns who talks to whom through it, and the sizes and timing of their traffic, though not its content. It can delay or drop a stream; the ends then fail over to the next relay, for calls whose law allows it.
- An attacker who controls a node can read the traffic of every worker on it. Isolation between workers on the same node relies on separate processes and the sandbox, not on encryption.
- A signature says who published a package, not that the package is safe; the sandbox and the manifest limit what it can do. A publisher in the trust set may sign a package with any service id, including another publisher's.
- Revocation reaches a host only when the host receives the list. Until then, the host admits what the newest list it holds admits.
- A service manager's daemon starts worker processes on its node and decides which services run in kernel mode. It is as trusted as the node's operator.
- A kernel-mode service sees every service its host's directory lists, and every function they export. What it may call is what its caller's credential and the callee's checks allow. A caller credential bound to the caller's own peer ID cannot be passed on by a kernel-mode service, whose worker presents it from another peer ID.
- The workers of a group trust each other: the worker where a call enters decides who may call, and the others check only that the credential is valid. A worker of the group could present a credential it was shown for a call its caller never made.
