# Packages

A NoXerve service ships as one file: `<id>-<version>.nox`, a zstd-compressed tar archive. Code: [`crates/noxerve-pkg`](../crates/noxerve-pkg/src/lib.rs).

## Layout

```text
manifest.toml    what the service is, what it may do, how it scales
service.wasm     the WebAssembly component (path configurable in the manifest)
assets/...       optional read-only files
```

The archive is a tar stream compressed with zstd (level 19). Packing is **reproducible**: entries are sorted, and timestamps, owners and permissions are normalized, so the same inputs always give the same tar stream. The package's **digest** is the BLAKE3 hash of that tar stream, written `blake3:<hex>`: it names the package's contents, whatever compressed them, so every packer gives the same digest for the same inputs. Unpacking refuses any path that would escape the destination.

A publisher signs the digest; the signature is a small file next to the package, `<id>-<version>.nox.sig` (see [Signatures](#signatures-and-revocation)).

## manifest.toml

```toml
[service]
id = "org.noxerve.example.hello"       # reverse-DNS; letters, digits, . - _
name = "Hello"
version = "0.1.0"
description = "Echoes text, opens greeting sessions and hands out a callable greeter."
world = "example:hello/service@0.1.0"   # the service's own world; it includes
                                        # noxerve:platform/service-worker@0.1.0
component = "service.wasm"              # default
mode = "user"                           # default; "kernel" asks the host for kernel mode

[interfaces]            # the API, declared; checked against the component
exports = ["example:hello/greet@0.1.0"]      # what clients and other services may import
imports = ["example:auth/verify@1.0.0"]      # other services it calls: also its permissions

[laws]                  # what running each exported function twice does: one law each
"example:hello/greet@0.1.0#echo" = "read-only"                    # changes nothing
"example:hello/greet@0.1.0#greeter" = "idempotent"                # twice = once
"example:hello/greet@0.1.0#[method]session.greet" = "once"        # never repeated
"example:pay/billing@1.0.0#charge" = { law = "once", effect-key = "order-id" }

[access]                # optional: who may call, by caller credential; default: anyone
"*" = ["authenticated"]                                           # every other function
"example:hello/greet@0.1.0#echo" = ["anyone"]                     # with or without one
"example:pay/billing@1.0.0#charge" = ["group:billing"]            # or the root cluster's policy

[state.visitors]        # replicated state, opened in code by name
kind = "map"            # map | register | blob (counter, set, queue planned)
key = "room-id"         # optional placement key for related work (not for a blob)

[state.files]           # content-addressed blobs: files, media, snapshots
kind = "blob"
replicas = 3            # optional, blob only: workers that keep each blob; default [workers].replicas

[needs]                 # what a node must offer to run a worker
features = ["gpu"]
at-least = { ram-mb = 4096 }

[storage]               # the only places it may keep files; none by default
data = { size-mb = 256 }   # /data: private to the worker, kept across restarts
cache = { size-mb = 512 }  # /cache: private, may be emptied at any time

[capabilities]          # all default to "denied"
network = ["api.example.com:443"] # outside destinations
process = false                   # spawn processes on the node (privileged)

[workers]        # how far the service may grow; the runtime library decides how many run, and where
min = 1          # default 1
max = 8          # default unbounded
replicas = 3     # replicas per replicated record, default 3
placement = "distributed"   # default; or "per-node"

[limits]
memory-mb = 64   # per worker, default 64
```

Unknown keys are rejected, so typos fail loudly.

### Function laws

`[laws]` gives every function the component exports exactly one law, keyed by `interface#function` with the interface named as `[interfaces].exports` names it. A function the world exports directly is keyed by its name; resource functions by their Component Model names (`[constructor]session`, `[method]session.greet`).

| Law | Means | A call may be |
|---|---|---|
| `read-only` | changes nothing (implies `idempotent`) | retried, hedged, run concurrently |
| `idempotent` | running it twice has the effect of running it once | retried and hedged |
| `once` | must not run twice for one call | sent once, to one worker |
| `once` with an `effect-key` | must not run twice for one value of the key | retried and hedged: the callee runs it once per key |

An entry is the law, or a table `{ law = "...", effect-key = "..." }`. Only a `once` function names an `effect-key`, which must be one of its parameters: the value that names the call's effect, such as an order id. The callee's runtime library takes each key once, so callers may retry such a function ([sdk.md](sdk.md#declaring-laws)).

There is no default: a function without a law is refused, as are unknown laws and laws for functions the component does not export. The runtime library that hosts the service reads the laws from the package and retries or hedges a call only when the function's law allows it; nothing the caller sends overrides that. [sdk.md](sdk.md#declaring-laws) explains how a Rust service declares and uses them, and why they live here rather than in a file beside the WIT: the package carries the manifest, not the WIT sources, so the laws travel with the code they describe and are checked against the component in one place.

`[access]` says who may call each function, by the caller credential a call presents: `anyone`, `authenticated`, `group:<name>` or `subject:<name>`, keyed as `[laws]` is, with `*` for every function without an entry. A call that no entry admits runs only if the root cluster's policy allows it, and fails with `denied` otherwise; without `[access]`, every function is open to anyone. An entry for a function the component does not export is refused. See [sdk.md](sdk.md#who-may-call) and [protocol.md](protocol.md#149-credentials-on-calls).

A manifest never names a node. `[needs]` is matched against each node's profile (planned: the host offering the node states it). Placement only considers nodes that meet it; see [placement.md](placement.md#4-profiles-needs-weights-and-clusters).

`[workers] placement` chooses between `"distributed"` (the default: workers anywhere, work placed by key) and `"per-node"` (one worker on every node whose profile meets `[needs]`), for services that wrap something that cannot be distributed, such as a GPU or a device. A per-node service takes no `max`. See [architecture.md](architecture.md#distributed-protocol-local-edges).

### Storage: fixed places, not arbitrary paths

A service never names a path on the node. Its host mounts each declared space at a fixed path inside the sandbox, as a WASI preopen, and enforces its size; the rest of the node's filesystem does not exist for the service.

| Path | Declared by | Lifetime | Use |
|---|---|---|---|
| `/assets` | the package's `assets/` | the package version; read-only | templates, models, static UI files |
| `/data` | `[storage].data` | this worker on this node, across restarts and upgrades | indexes, local databases, anything rebuildable or replicated elsewhere |
| `/cache` | `[storage].cache` | until the node needs the space | downloads, temporary files |

On the node, the host keeps them under its own data directory (`<data-dir>/workers/<service-id>/<worker-id>/{data,cache}` with the runtime library's `worker_home`), never where a service asks. Each directory is private to the host's account: mode `0700` on Unix, an access list for that account alone on Windows.

#### What a space's size counts

`size-mb` is a hard limit, the same on every operating system and file system:

- **Each entry costs 4 KiB.** A file, a directory or a symbolic link counts 4 KiB for its name, besides its contents; the space's own top directory is free. A service cannot fill a node with empty files.
- **A file counts its length.** Its length, not the blocks the disk happens to use: a hole in a sparse file counts as written, so compression or sparse files never let a space hold more than its size.
- **Hard links are refused** (`not-permitted`), so no file is ever counted twice or in two spaces.
- **A removed file that is still open** counts until the last handle to it closes, because its bytes stay on the disk until then.
- **Renaming into another space** moves the whole entry, with everything under it, and must fit there.
- **What does not fit is refused, and changes nothing.** A write, an append, a size change or a rename past the size fails with `insufficient-space`; a truncation or a removal frees what it took. A space that is over its size, because its manifest shrank it, refuses growth and allows removal.
- **Restarts.** The host counts each space from its files when the worker starts, so a crash or an upgrade never loses track of what a space holds.
- **`/assets` is read-only:** every change fails with `read-only`.

Paths never lead out of a space: `..` past its top, an absolute path or an absolute symbolic link fails with `not-permitted`, and a relative symbolic link that leads outside it does too. The host resolves every path itself, one component at a time, under the space's directory. Nothing in these checks reads a clock.

Files are local to one node. When placement moves a worker, its `/data` does not follow, so data that must survive belongs in declared `[state]`, or in a replicated file space (planned): a declared space whose files every worker of the service shares, kept as a tree in a `log` with contents as `blob`s. Uninstalling a service deletes its spaces.

### Interfaces are checked, not trusted

A WebAssembly component carries the WIT of everything it imports and exports. `cargo noxerve pack` reads it and refuses the package unless:

- the component exports the platform's `lifecycle` and `callables` (its world includes `noxerve:platform/service-worker`, or `kernel-worker` in kernel mode), and no other platform interface;
- it imports platform interfaces of those two worlds only, and a kernel interface (`dynamic`, `manage`) only with `[service] mode = "kernel"`;
- its own exports are exactly `[interfaces].exports`;
- every interface it imports from another service is in `[interfaces].imports`;
- it imports `wasi:sockets` only with `[capabilities].network`;
- every function it exports has a law in `[laws]`, every law names a function it exports, and every `effect-key` names a parameter of its function. Each function without a law is named.
- every entry of `[access]` other than `*` names a function it exports.

`cargo noxerve inspect` prints the same lists, the mode, and the law of each function, marking the kernel interfaces it imports, so what a package can do is visible before it is installed. The runtime library's `PackageStore::install` makes the same checks.

### Kernel mode

A service such as a shell, a gateway or an AI tool reaches across services: it lists the root cluster's services, reads what each exports, calls any of their functions by name, and manages the deployment through its service manager. Those are the kernel interfaces `dynamic` and `manage`, in the `noxerve:platform/kernel-worker` world. A service that imports them includes that world, and declares it:

```toml
[service]
id = "org.example.console"
world = "example:console/console@0.1.0"   # includes noxerve:platform/kernel-worker@0.1.0
mode = "kernel"
```

The manifest only asks. The host program that runs the service grants kernel mode, or the service does not start; a service manager grants it to the services root granted it in the deployment. See [architecture.md](architecture.md#kernel-mode-and-user-mode) and [security.md](security.md).

### Capabilities

Capabilities follow least privilege: declared up front, shown at install, denied when absent. A WebAssembly component cannot open sockets, read files or start processes unless its host hands it the means, so the manifest is enforced, not advisory.

`process` deserves a note. Running commands on a node is impossible inside the sandbox by design. A service that needs it must declare `process = true`, and the operator must approve it when a service manager installs it.

## Signatures and revocation

A host knows who published a package, not only what it contains: a publisher signs the package's digest with an Ed25519 key, and a host admits only packages signed by a publisher it trusts. The format and the checks are in [protocol.md, sections 8.7 to 8.9](protocol.md#87-signatures).

**The signature is a separate file.** `cargo noxerve sign` writes `<id>-<version>.nox.sig`, 132 bytes, next to the package; whoever copies the package copies it too. Signing changes neither the package nor its digest, so a package is pinned by digest the same way before and after it is signed, and a publisher that changes keys signs its packages again without changing any digest. The `.nox` file stays a plain tar archive.

**The trust set.** The root cluster's trust set has a package part next to the credential issuers: `publishers`, the keys whose package signatures count, and `revokers`, the keys whose revocation lists count. A key is trusted only in the roles it is listed in, so an issuer key cannot sign packages and a publisher key cannot sign revocation lists, unless the trust set lists it there too. The trust set is the host's configuration; a package never brings its own.

**Install policy.** A host with a package trust set installs and starts only packages that a trusted publisher signed and that are not revoked, and refuses everything else: it fails closed. A development host chooses to allow unsigned packages explicitly; a signature that a package does carry must still be valid. The runtime library's `PackageStore` takes the policy (`InstallPolicy::Signed` with a `PackageTrust`, or `InstallPolicy::AllowUnsigned`), and checks it on `install` and again whenever it hands out an installed package (`get`, `find`, `list`), so a revocation or a change to the trust set also covers packages installed before it.

**Revocation.** A revocation key signs a list of revoked package digests and revoked keys. Lists are ordered by an **epoch**, a counter that grows with every list, never by dates: a host accepts a list only if its epoch is larger than the newest list it holds, stores it before it uses it, and refuses older lists, so it never goes back. Each list is complete and replaces the one before. A host that cannot get a newer list keeps checking against the newest one it has; nothing waits for a list, and no list expires. `PackageStore::accept_revocations` takes a list from wherever the host got it, and returns the installed packages it revokes, for the host to stop.

**Keys.** A key file is a PKCS#8 Ed25519 key in PEM form, as `cargo noxerve keygen` writes it; the trust set names keys by their 32-byte public keys, in hex. A leaked publisher key is revoked, and its packages signed again with a new one. A leaked revocation key is removed from the trust set, which also sets aside the lists it signed.

## Build tools

`cargo noxerve` is a Cargo subcommand for service authors (`cargo install --path crates/cargo-noxerve`). It builds and reads packages; it runs nothing:

```sh
cargo noxerve pack <dir> [-o <out-dir>] [--sign <key-file>]
                                       # dir contains manifest.toml + component
cargo noxerve inspect <package>            # manifest, interfaces, laws, files, digest, signer
cargo noxerve keygen <key-file>            # a new Ed25519 key; prints its public key
cargo noxerve sign <package> --key <key-file>
                                       # writes <package>.sig
cargo noxerve verify <package> --publisher <public-key>... [--revocations <list> --revoker <public-key>...]
                                       # checks the signature as a host does
cargo noxerve revoke --key <key-file> --epoch <n> [--package <digest>]... [--revoke-key <public-key>]... -o <list>
                                       # writes a signed revocation list
cargo noxerve place <key> --service <id> -w <workers> [-k <k>] [--seed <seed>]
                                       # which workers placement picks for a key
```

Installing a package is the job of a host: the runtime library's `PackageStore` checks its signature against the host's trust set, checks the package and unpacks it, and a service manager decides where it runs.

## Why a .nox file (tar + zstd) and not OCI

A `.nox` file is an ordinary zstd-compressed tar, so `tar --zstd -xf hello-0.1.0.nox` opens it with standard tools, and `zstd -dc hello-0.1.0.nox | b3sum` gives its digest. The format is simple, streamable, and needs no registry, which suits nodes that install packages from each other. Packages may also be published to OCI registries (the CNCF Wasm OCI artifact format), to reuse existing distribution tooling. A `.nox` can be pushed as an OCI layer unchanged, so this can be added later without changing the format.

## Planned

- **Declarative install**: `deployment.toml` lists the services to run; `deployment.lock` pins each package by its BLAKE3 hash. Every change makes a new **epoch** of the deployment, and rolling back applies an earlier epoch's content under a new epoch. Every node converges on the current epoch by itself; there is no control plane to apply it. Anyone can host packages: sources are plain URLs, folders or other nodes, and the digest and the signature make the source irrelevant to trust. NoXerve defines these files and any service manager applies them, so they work with whichever manager a deployment runs. The service manager itself is installed, upgraded and rolled back this way; only its daemon's first start at boot comes from the operating system.
- **Revocation lists between nodes**: hosts pass the newest revocation list they hold on to the hosts they share packages with.
- **Dependencies**: `[interfaces].imports` doubles as the dependency list; the installer will fetch a service that exports each missing interface.
- **Distribution between nodes**: a node installing a package fetches it from peers that already have it, located by placement on the package digest. Each node keeps a content-addressed package store.
