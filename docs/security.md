# Security

## Threat model

NoXerve assumes **machines may crash, restart, lose network or be slow, but are not malicious**. Every node in a deployment is trusted to follow the protocol. This matches the goal (scalability and self-adoption, not trustless decentralization) and is what makes deterministic, predictable placement acceptable. Running mutually distrusting operators in one deployment is out of scope.

Inside that boundary:

- **Services are untrusted code.** They run sandboxed and get only the capabilities their manifest declares.
- **The network is untrusted.** All traffic between machines is authenticated and encrypted.

## Between nodes

- **Every node has its own key pair**; its id is derived from the public key. Since each worker runs in its own node, each worker has its own identity.
- **QUIC with mutual TLS 1.3** between machines (planned: quinn + rustls). Forward secrecy and authenticated encryption come from TLS 1.3.
- **Links without their own encryption** (plain TCP, serial, radio) get it from the core: Noise, or EDHOC on constrained links. See [platform.md](platform.md). Shared-memory and Unix-socket links between nodes on one machine rely on the operating system's process isolation.
- **Joining** a deployment requires an admission credential issued by an existing member (the prototype had a "join new worker code" for this). A node presents it to any reachable peer; no peer is a designated entry point. A node that cannot present one is not admitted to any view.
- One connection per pair of nodes that talk, with many streams on it.

### What this replaces

The prototype's `SecuredNode` used its own construction: RSA-2048 to send random bytes, SHA-256 of those bytes and the public key as the shared key, AES-256-CBC for messages, and a SHA-256 checksum for integrity. It had no forward secrecy and no standard authenticated encryption, and every logical connection repeated the RSA exchange. It is not carried over.

## Inside a node

- **WebAssembly sandbox** (wasmtime). A service has no access to the host except through the WIT interfaces.
- **Capabilities** from the manifest decide which interfaces work: which services it may call, which outside hosts it may reach, which fixed storage spaces it gets (never a host path of its choosing), whether it may spawn processes. See [packages.md](packages.md).
- **Limits**: memory per worker from the manifest; CPU time by fuel or epoch interruption.
- **Callables are capabilities.** Holding a callable is the permission to invoke it. A service can grant access to one function by handing out a callable, without granting access to the whole service.

## Known limits

- Placement is predictable from the deployment seed. An attacker who controls a node can predict where keys and replicas will land. Defending against that needs verifiable randomness and Byzantine-tolerant agreement, which NoXerve does not attempt.
- A node that is a member can read the traffic of its own worker. Isolation between workers on the same machine relies on separate processes and the sandbox, not on encryption.
- NoxHost (planned) holds `[capabilities].process` and can start any node on its machine. It is as trusted as the machine's operator.
