# Security

## Threat model

NoXerve assumes **machines may crash, restart, lose network or be slow, but are not malicious**. Every runtime in a deployment is trusted to follow the protocol. This matches the goal (scalability and self-adoption, not trustless decentralization) and is what makes deterministic, predictable placement and master rotation acceptable. Running mutually distrusting operators in one deployment is out of scope.

Inside that boundary:

- **Services are untrusted code.** They run sandboxed and get only the capabilities their manifest declares.
- **The network is untrusted.** All traffic between runtimes is authenticated and encrypted.

## Between runtimes

- **QUIC with mutual TLS 1.3** (planned: quinn + rustls). Each runtime has a key pair; its id is derived from the public key.
- **Joining** a deployment requires a credential issued by an existing member (the prototype had a "join new worker code" for this). A runtime that cannot present one is not admitted to any view.
- One connection per pair of runtimes, with many streams on it. Forward secrecy and authenticated encryption come from TLS 1.3.

### What this replaces

The prototype's `SecuredNode` used its own construction: RSA-2048 to send random bytes, SHA-256 of those bytes and the public key as the shared key, AES-256-CBC for messages, and a SHA-256 checksum for integrity. It had no forward secrecy and no standard authenticated encryption, and every logical connection repeated the RSA exchange. It is not carried over.

## Inside a runtime

- **WebAssembly sandbox** (wasmtime). A service has no access to the host except through the WIT interfaces.
- **Capabilities** from the manifest decide which interfaces work: which services it may call, which outside hosts it may reach, which fixed storage spaces it gets (never a host path of its choosing), whether it may spawn processes. See [packages.md](packages.md).
- **Limits**: memory per worker from the manifest; CPU time by fuel or epoch interruption.
- **Callables are capabilities.** Holding a callable is the permission to invoke it. A service can grant access to one function by handing out a callable, without granting access to the whole service.

## Known limits

- Placement and master schedules are predictable from the deployment seed. An attacker who controls a runtime can predict and target future masters. Defending against that needs verifiable randomness (as Algorand and DFINITY use) and Byzantine-tolerant agreement, which NoXerve does not attempt.
- A runtime that is a member can read the traffic of the services it hosts. Isolation between services on the same machine relies on the sandbox, not on encryption.
