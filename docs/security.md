# Security

## Threat model

NoXerve assumes **nodes and workers may crash, restart, lose network or be slow, but are not malicious**. Every node and worker in a deployment is trusted to follow the protocol. This matches the goal (scalability and self-adoption, not trustless decentralization) and is what makes deterministic, predictable placement acceptable. Running mutually distrusting operators in one deployment is out of scope.

Inside that boundary:

- **Services are untrusted code.** They run sandboxed and get only the capabilities their manifest declares.
- **The network is untrusted.** All traffic between nodes is authenticated and encrypted.

## Between workers

- **Every worker has its own peer key**, a key pair generated for its process; its peer ID is derived from the public key. Peer keys identify workers, not users.
- **QUIC with mutual TLS 1.3** between nodes (quinn and rustls). Forward secrecy and authenticated encryption come from TLS 1.3.
- **Links without their own encryption** (plain TCP, serial, radio) will get it from the runtime library (planned): Noise, or EDHOC on constrained links. See [platform.md](platform.md). Shared-memory and Unix-socket links between workers on one node rely on the operating system's process isolation.
- **Admission.** Every worker and client presents a credential in its hello, and the program on the other side decides whether to admit it, on every link (see [protocol.md, section 9.7](protocol.md#97-admission-and-joining)). A newcomer joins through any reachable member; no member is a designated entry point. A worker that a member refuses is not admitted to that member's view. What a credential is (a shared secret, a signed token issued by an existing member) is the program's choice; issued credentials are planned.
- One connection per pair of workers that talk, with many streams on it.

## Inside a worker process

- **WebAssembly sandbox** (wasmtime), for hosted services. A hosted service has no access to the node except through the WIT interfaces its host links. A native worker is an ordinary process and is as trusted as the program it is.
- **Capabilities** from the manifest decide which interfaces work: which services it may call, which outside destinations it may reach, which fixed storage spaces it gets (never a path of its choosing), whether it may spawn processes. See [packages.md](packages.md).
- **Limits**: memory per worker from the manifest; CPU time by fuel or epoch interruption.
- **Outbound reach.** A destination of `public` means globally routable addresses only. The address is checked on every connection and again on every redirect, and the socket is pinned to the address that was checked.
- **Callables are capabilities.** Holding a callable is the permission to invoke it. A service can grant access to one function by handing out a callable, without granting access to the whole service.

## Programs outside the sandbox (planned)

- **Caller proof from the kernel.** A client that talks to a worker on the same node over a Unix socket is identified by the operating system (the peer credentials of the local socket), never by anything it sends or its environment.
- **Sandboxed by the operating system.** Native programs started through the kernel `exec` interface get only their declared files, devices, limits and outbound reach.

## Destructive calls (planned)

A call marked `destructive` in its service's call hints needs the user's answer, given outside the call itself (in the shell, or the AI tool's own confirmation), never a `confirm` flag that the caller sets.

## Known limits

- Placement is predictable from the group's placement seed. An attacker who controls a node can predict where keys and replicas will land. Defending against that needs verifiable randomness and Byzantine-tolerant agreement, which NoXerve does not attempt.
- An attacker who controls a node can read the traffic of every worker on it. Isolation between workers on the same node relies on separate processes and the sandbox, not on encryption.
- A service manager's daemon starts worker processes on its node and decides which services run in kernel mode. It is as trusted as the node's operator.
