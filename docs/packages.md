# Packages

Terms, boundaries, versions and owners are defined in [model.md](model.md).

A NoXerve service ships as one file, `<id>-<version>.nox`, a zstd-compressed tar archive. Code: [`crates/noxerve-pkg`](../crates/noxerve-pkg/src/lib.rs). NoXerve itself ships as a signed package too, under the same rules ([NoXerve itself as a package](#noxerve-itself-as-a-package)), and so does content that services read, such as skills, asset packs and firmware, as a package with no component ([content.md](content.md), planned).

## Layout

```text
manifest.toml    what the service is, what it may do, how it scales
service.wasm     the WebAssembly component (path configurable in the manifest)
assets/...       optional read-only files
```

The archive is a tar stream compressed with zstd (level 19). Packing is **reproducible**: entries are sorted, and timestamps, owners and permissions are normalized, so the same inputs always give the same tar stream. The package's **digest** is the BLAKE3 hash of that tar stream, written `blake3:<hex>`: it names the package's contents, whatever compressed them, so every packer gives the same digest for the same inputs. Unpacking refuses any path that would escape the destination.

A publisher signs the digest; the signature is a small file next to the package, `<id>-<version>.nox.sig` (see [Signatures](#signatures-and-revocation)).

**The package store (planned).** A node keeps every package it holds, NoXerve's own included, once, by digest, under `state/store/blake3/<digest>/`: the package, its signature and its unpacked files, read-only and never changed. A worker runs its package straight from the store, so nothing is copied out. For NoXerve itself, two small pointers, `current` and `previous`, name the version the node runs and the one before it, and moving them is an atomic rename; this pair of a store and a pointer is the node's checkout ([NoXerve itself as a package](#noxerve-itself-as-a-package); the whole tree is in [model.md](model.md#the-nodes-file-tree-design)). What the store keeps is decided by roots: the current and previous versions of NoXerve, the packages of the current and previous deployment, and packages installed but not yet applied. Today's package store names packages by digest too, under the host's data directory.

## manifest.toml

```toml
[service]
id = "org.noxerve.example.hello"       # reverse-DNS; lowercase letters, digits, . - _
name = "Hello"
version = "0.1.0"
description = "Echoes text, opens greeting sessions and hands out a callable greeter."
world = "example:hello/service@0.1.0"   # the service's own world; it includes
                                        # noxerve:platform/service-worker@0.1.0
component = "service.wasm"              # default
mode = "user"                           # default; "kernel" asks the host for kernel mode
min-level = 1                           # default; the oldest API level it runs at
target-level = 1                        # defaults to min-level; the API level it was built and tested for

[interfaces]            # the API, declared; checked against the component
exports = ["example:hello/greet@0.1.0"]      # what clients and other services may import
imports = ["example:auth/verify@1.0.0"]      # other services it calls: also its permissions

[laws]                  # what running each exported function twice does: one law each
"example:hello/greet@0.1.0#echo" = "read-only"                    # changes nothing
"example:hello/greet@0.1.0#greeter" = "idempotent"                # twice = once
"example:hello/greet@0.1.0#[method]session.greet" = "once"        # never repeated
"example:pay/billing@1.0.0#charge" = { law = "once", effect-key = "order-id" }

[combiners.longest]     # optional: a function that combines two values, with its laws
combine = "example:hello/greet@0.1.0#longest"                     # read-only, (a: T, b: T) -> T
laws = ["associative", "commutative", "idempotent"]               # checked when packing
nondeterministic = false   # default; true when its bits may differ with the order of its parts

[unchecked]             # optional: the law checks packing leaves out, each with its reason
"example:hello/greet@0.1.0#greeter" = "each call mints a new callable; two are as good as one"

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

[holds.scheduler]       # a hold: at most one holder per epoch, opened in code by name
scope = "group"         # default; or "machine": one hold for each node
assign = "contend"      # default: workers acquire it; or "runtime": NoXerve assigns it

[needs]                 # what a node must offer to run a worker
features = ["gpu"]
at-least = { ram-mb = 4096 }

[storage]               # the only places it may keep files; none by default
data = { size-mb = 256 }   # /data: private to the worker, kept across restarts
cache = { size-mb = 512 }  # /cache: private, may be emptied at any time

[capabilities]          # all default to "denied"
network = ["api.example.com:443"] # outside destinations (planned: today a component gets no sockets)
process = false                   # planned: spawn processes on the node (privileged)

[workers]        # how far the service may grow; NoXerve is to decide how many run (planned)
min = 1          # default 1
max = 8          # default unbounded
replicas = 3     # replicas per replicated record, 1 to 64, default 3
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

An entry is the law, or a table `{ law = "...", effect-key = "..." }`. Only a `once` function names an `effect-key`, which must be one of its parameters: the value that names the call's effect, such as an order id. The callee's NoXerve takes each key once, so callers may retry such a function ([sdk.md](sdk.md#declaring-laws)).

There is no default: a function without a law is refused, as are unknown laws and laws for functions the component does not export. NoXerve, on the node that runs the service, reads the laws from the package and retries or hedges a call only when the function's law allows it; nothing the caller sends overrides that. [sdk.md](sdk.md#declaring-laws) explains how a Rust service declares and uses them, and why they live here rather than in a file beside the WIT: the package carries the manifest, not the WIT sources, so the laws travel with the code they describe and are checked against the component in one place.

### Combiners

`[combiners.<name>]` declares a combiner, a function the component exports that takes two values of one type and gives one of that type, with its law `read-only` in `[laws]`, and the laws it keeps of `associative`, `commutative` and `idempotent`. A combiner with all three is a merge, and one with neither order law is combined in a fixed order, by key or by worker rank. `nondeterministic = true` says that its results may differ in their bits with the order of its parts, as a sum of floats does. A combiner that names a function the component does not export, one of another shape, or one whose law is not `read-only` is refused.

`cargo noxerve pack` checks the laws of every exported function that reads or is idempotent, and of every combiner, on the component, and refuses one that breaks a law, with the inputs that break it ([sdk-next.md](sdk-next.md#law-checks-at-pack-time)). It refuses as well when a law cannot be checked, as for a resource's function, a result that holds a new callable, or a call that never ends. `[unchecked]` is the one escape. It takes a function, keyed as `[laws]` keys it, or `combiners.<name>`, with the written reason why its laws are not checked, and the package keeps it, so `cargo noxerve inspect` and every host show it. An entry without a reason, or one that names a `once` function or nothing the component exports, is refused.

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
| `/tmp` | (planned) | emptied at every start of the worker | scratch files |
| `/spaces/<name>` | a named space (planned) | like `/data` | a space of its own size, local to the worker like `/data` |
| `/content/<kind>/<id>` | `[accepts.<kind>]` (planned) | the content package's version in the deployment; read-only | skills, asset packs, firmware, installed apart from the service ([content.md](content.md)) |

These are the only folders a service ever sees, and each exists only if its manifest declares it; the SDK reaches them through accessors generated from the manifest ([sdk.md](sdk.md#storage)). Today `/assets`, `/data` and `/cache` are built.

On the node, the host keeps them under its own data directory (`<data-dir>/workers/<service-id>/<worker-id>/{data,cache}` with `worker_home` in today's Rust code), never where a service asks. Each directory is private to the host's operating-system account, with mode `0700` on Unix and an access list for that account alone on Windows.

**The node's tree (planned).** A worker's fixed folders sit in the node's file tree, one tree per node in five classes, which [model.md](model.md#the-nodes-file-tree-design) lays out; a worker's replicated state is NoXerve's there and never visible to the service. Every name that becomes part of a path there, such as a service id, a worker id or a space's name, is one path segment of lowercase letters, digits, `.`, `-` and `_` that means one file on every system, and a space may not be named `data`. [`crates/noxerve-layout`](../crates/noxerve-layout/src/lib.rs) computes the tree's paths.

#### What a space's size counts

`size-mb` is a hard limit, the same on every operating system and file system:

- **Each entry costs 4 KiB.** A file, a directory or a symbolic link counts 4 KiB for its name, besides its contents; the space's own top directory is free. A service cannot fill a node with empty files.
- **A file counts its length.** Its length, not the blocks the disk happens to use: a hole in a sparse file counts as written, so compression or sparse files never let a space hold more than its size.
- **Hard links are refused** (`not-permitted`), so no file is ever counted twice or in two spaces.
- **A removed file that is still open** counts until the last descriptor of it closes, because its bytes stay on the disk until then.
- **Renaming into another space** moves the whole entry, with everything under it, and must fit there.
- **What does not fit is refused, and changes nothing.** A write, an append, a size change or a rename past the size fails with `insufficient-space`; a truncation or a removal frees what it took. A space that is over its size, because its manifest shrank it, refuses growth and allows removal.
- **Restarts.** The host counts each space from its files when the worker starts, so a crash or an upgrade never loses track of what a space holds.
- **`/assets` is read-only:** every change fails with `read-only`.

Paths never lead out of a space: `..` past its top, an absolute path or an absolute symbolic link fails with `not-permitted`, and a relative symbolic link that leads outside it does too. The host resolves every path itself, one component at a time, under the space's directory. Nothing in these checks reads a clock.

Files are local to one node. When placement moves a worker, its `/data` does not follow, so data that must survive belongs in declared `[state]`. Files that many workers share are not a space. NoXerve's core has no shared writable filesystem, and a folder of shared data is a `map` from names to blob handles ([handles.md](handles.md#files)). Uninstalling a service deletes its spaces.

### Interfaces are checked, not trusted

A WebAssembly component carries the WIT of everything it imports and exports. `cargo noxerve pack` reads it and refuses the package unless:

- the component exports the platform's `lifecycle` and `callables` (its world includes `noxerve:platform/service-worker`, or `kernel-worker` in kernel mode), and no other platform interface, but for the planned `content` export of a service that declares `[accepts]` ([content.md](content.md#the-events-a-service-sees));
- it imports platform interfaces of those two worlds only, but for the planned `content-check` of a service that declares `[accepts]` ([content.md](content.md#the-events-a-service-sees)), and a kernel interface (`dynamic`, `manage`) only with `[service] mode = "kernel"`;
- its own exports are exactly `[interfaces].exports`;
- every interface it imports from another service is in `[interfaces].imports`;
- it imports `wasi:sockets` only with `[capabilities].network`;
- every function it exports has a law in `[laws]`, every law names a function it exports, and every `effect-key` names a parameter of its function. Each function without a law is named.
- every entry of `[access]` other than `*` names a function it exports;
- every platform interface it imports or exports is of an API level no higher than `[service] min-level`. Level L is `noxerve:platform@1.L`, and today's `noxerve:platform@0.1.0` is level 1. A node refuses to install or load a package whose `min-level` is above the newest level it serves. The four version numbers (protocol version, API level, NoXerve's release, a service's version) are each a type of their own in [`crates/noxerve-version`](../crates/noxerve-version/src/lib.rs).

`cargo noxerve inspect` prints the same lists, the mode, and the law of each function, marking the kernel interfaces it imports, so what a package can do is visible before it is installed. `PackageStore::install`, in today's Rust code, makes the same checks.

### Kernel mode

A service such as a shell, a gateway or an AI tool reaches across services: it lists the root cluster's services, reads what each exports, calls any of their functions by name, and manages its user's deployment through its service manager. Those are the kernel interfaces `dynamic` and `manage`, in the `noxerve:platform/kernel-worker` world. A service that imports them includes that world, and declares it:

```toml
[service]
id = "org.example.console"
world = "example:console/console@0.1.0"   # includes noxerve:platform/kernel-worker@0.1.0
mode = "kernel"
```

The manifest only asks. The host program that runs the service grants kernel mode, or the service does not start; a service manager grants it to the installations whose user's deployment granted it, within what the cluster record allows that user ([users.md](users.md#how-it-bounds-the-users-records)). See [architecture.md](architecture.md#kernel-mode-and-user-mode) and [security.md](security.md).

### Host grants

What a manifest asks the host for, in `[capabilities]` and `[storage]`, is the imports the host grants when a worker starts, the outer wall below NoXerve's handles ([handles.md](handles.md#what-a-handle-is)). They follow least privilege: declared up front, shown at install, denied when absent. A WebAssembly component cannot open sockets, read files or start processes unless its host hands it the means, so the manifest is enforced, not advisory. Today the host hands no component a socket or a process, whatever `network` and `process` say. Outbound reach and the `process` interface are planned.

`process` deserves a note. Running commands on a node is impossible inside the sandbox by design. A service that needs it is to declare `process = true`, and the operator to approve it when a service manager installs it (planned: nothing reads `process` yet).

## Signatures and revocation

A host knows who published a package, not only what it contains: a publisher signs the package's digest with an Ed25519 key, and a host admits only packages signed by a publisher it trusts. The format and the checks are in [protocol.md, sections 8.7 to 8.9](protocol.md#87-signatures).

**The signature is a separate file.** `cargo noxerve sign` writes `<id>-<version>.nox.sig`, 132 bytes, next to the package; whoever copies the package copies it too. Signing changes neither the package nor its digest, so a package is pinned by digest the same way before and after it is signed, and a publisher that changes keys signs its packages again without changing any digest. The `.nox` file stays a plain tar archive.

**The trust set.** The root cluster's trust set has a package part next to the credential issuers: `publishers`, the keys whose package signatures count, and `revokers`, the keys whose revocation lists count. Either may be a [threshold key](#threshold-keys). A key is trusted only in the roles it is listed in, so an issuer key cannot sign packages and a publisher key cannot sign revocation lists, unless the trust set lists it there too. The trust set is the host's configuration; a package never brings its own.

**Install policy.** A host with a package trust set installs and starts only packages that a trusted publisher signed and that are not revoked, and refuses everything else: it fails closed. A development host chooses to allow unsigned packages explicitly; a signature that a package does carry must still be valid. `PackageStore`, in today's Rust code, takes the policy (`InstallPolicy::Signed` with a `PackageTrust`, or `InstallPolicy::AllowUnsigned`), and checks it on `install` and again whenever it hands out an installed package (`get`, `find`, `list`), so a revocation or a change to the trust set also covers packages installed before it.

**Revocation.** A revocation key signs a list of revoked package digests and revoked keys. Lists are ordered by an **epoch**, a counter that grows with every list, never by dates. A host accepts a list only if its epoch is larger than the newest list it holds, stores it before it uses it, and refuses older lists, so it never goes back. Each list is complete and replaces the one before. A host that cannot get a newer list keeps checking against the newest one it has; running and restarting what is installed never waits for a list, and no list expires. Installing content in a cluster that names witnesses waits for their co-signature of the user's deployment epoch instead (planned, [content.md](content.md#witnesses-and-the-authority-head)). `PackageStore::accept_revocations` takes a list from wherever the host got it, and returns the installed packages it revokes, for the host to stop.

**Keys.** A key file is a PKCS#8 Ed25519 key in PEM form, as `cargo noxerve keygen` writes it; the trust set names keys by their 32-byte public keys, in hex. A leaked publisher key is revoked, and its packages signed again with a new one. A leaked revocation key is removed from the trust set, which also sets aside the lists it signed.

## Threshold keys

A publisher key, a revocation key or a credential issuer key need not be one key in one place. A **threshold key** is shared by `n` key holders, of whom any `k` sign together and fewer than `k` cannot: a holder whose share leaks, or who signs whatever it is asked, cannot sign alone while fewer than `k` do so, and the key survives the loss of up to `n - k` holders. The scheme is FROST (RFC 9591); its signatures are ordinary Ed25519 signatures, so a host checks a threshold-signed package, list or credential exactly as it checks one signed by a single key. Each key declares its own `k` and `n`: choose them for that key, from how many holders may leak and how many may be away, never from a global rule. The format is in [protocol.md, section 8.10](protocol.md#810-threshold-keys).

**What a host learns** is the **key record**, `key.record`: the public key, `k`, `n` and each holder's public share. A record is refused unless its shares make a key with exactly the `k` it declares. The trust set lists the key in its role, with its `k` and `n`; `cargo noxerve verify` takes the record wherever it takes a public key, and shows `signed by <key> (2 of 3)`.

**Making a key.** By a trusted dealer, who writes the record and one share file per holder, to be handed to each holder alone and then deleted: `threshold deal`. From an existing key file, which keeps its public key, so that a trust set and the signatures already made stay valid: `threshold split`, after which the key file is destroyed. Or, with no dealer at all, by distributed key generation, three steps that each holder runs on its own machine, passing files between them:

```sh
cargo noxerve threshold dkg-start --holder 1 -k 2 -n 3 --state h1.state -o round1-1
# every holder sends its round1-<i> to every other holder
cargo noxerve threshold dkg-shares --state h1.state --round1 round1-1 --round1 round1-2 --round1 round1-3 \
    --next-state h1.state2 -o out/
# holder 1 sends out/round2-1-to-<j> to holder j alone
cargo noxerve threshold dkg-finish --state h1.state2 --round1 round1-1 --round1 round1-2 --round1 round1-3 \
    --round2 round2-2-to-1 --round2 round2-3-to-1 --share holder-1.share --record key.record
```

Each holder prints the record's fingerprint, and the holders compare them: equal fingerprints mean one key.

**Signing.** Two rounds, gathered by a **coordinator**, who can be anyone, since nothing it sees is secret:

```sh
# 1. each signing holder
cargo noxerve threshold commit --share holder-1.share --nonces h1.nonces -o h1.commitment
# 2. the coordinator, with at least k commitments
cargo noxerve threshold request --record key.record --package hello-0.1.0.nox \
    --commitment h1.commitment --commitment h3.commitment -o sign.request
# 3. each holder of the request: shows what it signs, then signs
cargo noxerve threshold sign --share holder-1.share --nonces h1.nonces --request sign.request -o h1.sigshare
# 4. the coordinator: writes hello-0.1.0.nox.sig
cargo noxerve threshold aggregate --record key.record --request sign.request --package hello-0.1.0.nox \
    --signature-share h1.sigshare --signature-share h3.sigshare
```

Instead of `--package`, a request and its aggregation take `--revocations`, a list that `revoke --signer <key.record>` wrote without its signature, or `--credential`, a credential that `credential prepare --issuer <key.record>` wrote without its issuer's signature; `aggregate -o` then writes the signed list or the credential. Nonces are used once: `sign` deletes the nonces file before it signs, and a new signature starts again at `commit`. `aggregate` names each holder whose share is wrong. `threshold show` reads a key record, a share, a commitment, a request or a signature share. Share files, nonces, the states of key generation and its round 2 packages are secret, and are written readable by their owner alone.

## Evolution

During an update, the previous version and the new one run side by side, so the new version must accept every call the previous one accepted, give only results its callers can read, keep the promises of its laws, and read its state (rule S7 of the [contract](contract.md)). `cargo noxerve pack --previous <previous.nox>` checks this, and refuses to pack a version that breaks it without the version step the change needs; `cargo noxerve inspect <package> --previous <previous.nox>` shows the same check for two packages.

**What may change.** A later version may:

- add functions, and interfaces;
- add an `option` field to a record that callers send (a field they leave out is `none`);
- add a case to a variant, an enum or flags that callers send, or remove one from those it returns;
- promise more in a law: `once` to `idempotent` to `read-only`, or give a `once` function an effect key;
- declare more state.

Everything else breaks some caller: removing or renaming a function, a parameter or an interface; changing a parameter's or a result's type, including widening an integer; adding a field that is not an `option`; adding a case to what callers receive; weakening a law, or changing or dropping a `once` function's effect key; removing state or changing its kind or key. A change to a type used both ways, in parameters and results, must be safe both ways.

**The relation.** Formally, a type `a` fits a type `b` when the decoder of `b` accepts every value of `a` and reads it the same; a function evolves to another when its parameters fit the new ones, the new result fits its own, and the new law promises at least as much; a package evolves to another when every interface and every state does. Each relation is reflexive and transitive, so a chain of versions that each may follow the one before may also follow the first. The rules are in [protocol.md, section 8.11](protocol.md#811-evolution).

**Versions.** Versions are semantic versions, grouped into compatibility classes as Cargo groups them: `1.x` is one class, `0.3.x` is one, and each `0.0.z` is its own.

| Change | The version must | Example from 1.2.0 | Example from 0.3.0 |
|---|---|---|---|
| same: callers see no difference | not go down | 1.2.0, 1.2.1 | 0.3.0, 0.3.1 |
| compatible: something added | gain a feature version (minor; patch below 1.0.0) | 1.3.0 | 0.3.1 |
| breaking | change class | 2.0.0 | 0.4.0 |

The rule applies to `service.version`, against every change in the package, and to the version of each exported interface, against that interface's own change. An interface without a version takes the service's. So a breaking change to `example:x/api@1.3.0` needs both a new major version of the service and a new interface version, such as `example:x/api@2.0.0`. To change something incompatibly without breaking anyone, change it in two steps: add the new form beside the old in one version, and remove the old in a later major version, once no caller uses it.

```text
$ cargo noxerve pack . -o dist --previous dist/org.example.x-1.2.0.nox
error: the package may not follow the previous version:
  - org.example.x: a breaking change needs a new major version, and 1.2.0 to 1.3.0 is a new feature version
```

## Build tools

`cargo noxerve` is a Cargo subcommand for service authors (`cargo install --path crates/cargo-noxerve`). It builds and reads packages. Only `pack` runs the component, on a worker of its own that admits no peer, to check the laws it declares ([sdk-next.md](sdk-next.md#law-checks-at-pack-time)):

```sh
cargo noxerve pack <dir> [-o <out-dir>] [--sign <key-file>] [--previous <package>]
                                       # dir contains manifest.toml + component; checks the laws it declares;
                                       # --previous checks evolution
cargo noxerve inspect <package> [--previous <package>]
                                       # manifest, interfaces, laws, files, digest, signer; what changed
cargo noxerve keygen <key-file>            # a new Ed25519 key; prints its public key
cargo noxerve sign <package> --key <key-file>
                                       # writes <package>.sig
cargo noxerve verify <package> --publisher <key>... [--revocations <list> --revoker <key>...]
                                       # checks the signature as a host does; a key is hex or a key record
cargo noxerve revoke (--key <key-file> | --signer <key>) --epoch <n> [--package <digest>]... [--revoke-key <public-key>]... -o <list>
                                       # writes a signed revocation list, or one for a threshold key to sign
cargo noxerve threshold deal -k <k> -n <n> -o <dir>
cargo noxerve threshold split <key-file> -k <k> -n <n> -o <dir>
                                       # a threshold key by a dealer: key.record and holder-<i>.share
cargo noxerve threshold dkg-start | dkg-shares | dkg-finish ...
                                       # a threshold key by distributed key generation
cargo noxerve threshold commit | request | sign | aggregate ...
                                       # the signing rounds of a threshold key
cargo noxerve threshold show <file>        # reads a record, share, commitment, request or signature share
cargo noxerve credential prepare --issuer <key> --subject <s> [--group <g>]... --epoch <n> -o <file>
                                       # a credential for a threshold issuer key to sign
cargo noxerve place <key> --service <id> -w <workers> [-k <k>] [--seed <seed>]
                                       # which workers placement picks for a key
cargo noxerve graph <package-or-dir>... [-o <out-dir>] [--text]
                                       # the architecture of each service, and the calls between them
```

Installing a package is the job of a host and of NoXerve. The host checks the package's signature against its trust set before any of the package's code is loaded, because that check is part of the root of trust (rule H3 in [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)). NoXerve reads the manifest and unpacks the package, since untrusted bytes are parsed only inside WebAssembly (rule S1), and a service manager decides where the service runs. Today `PackageStore`, in the Rust code, does all of it.

### Architecture graphs

`cargo noxerve graph` draws the architecture of services from their packages and from nothing else, so a graph changes only when its package does. It takes packages, or service directories as `pack` takes them, and writes `<id>-<version>.svg` into the folder `-o` names for each service. Given several, it also writes `system.svg`, the calls between them. With `--text` it prints the same graphs as nested lists instead. The same packages give the same bytes, in whatever order they are given, and the drawing needs no program but `cargo noxerve`. It refuses a service whose id and version do not make a plain file name, of letters, digits, `.`, `_`, `+` and `-`, and two services that would write one file.

A graph runs no law checks and checks no signature, so it shows each law as the package declares it, whether or not `pack` would accept it, and a package's graph says nothing about who signed it.

A service's graph has six parts, each read from one place.

| Part | Read from |
|---|---|
| Who may call it | `[access]`, for each exported function with its interface, from the function's own entry, else from the `"*"` entry, else `anyone` |
| What it exports | the component's exports outside the platform, with the law of each function, from `[laws]` or from the laws its code declares, and the laws `[unchecked]` leaves out of the checks |
| The service | `[service]`, `[workers]` and `[limits]`, and the platform interfaces the component exports |
| The features of NoXerve and WASI it imports | the component's imports of `noxerve:platform`, each with the functions it imports of it, or `types only` for an interface it imports for its types alone, and of `wasi:`, one card for each package with the versions it imports and the number of functions it imports of each interface |
| What its manifest declares | `[state]` with the kind and key of each object, `[holds]`, `[storage]` and the package's assets, `[needs]`, `[capabilities]` and `[combiners]` |
| The services it calls | the interfaces of other services the component imports, which `[interfaces].imports` declares, each with the functions it calls, or `types only`, and the services given that export it, and in kernel mode what `dynamic` and `manage` reach |

A component imports only what its code calls, so its imports are the features it uses, those of the SDK included. The functions of each import are read from the type of that import in the component, not from the WIT it was built from, so an interface a service both imports and exports, as one that wraps another does, shows only the functions it calls, and a service is never shown as calling itself. An import named by `implements` counts as the interface it implements, so two such imports of one interface show as one, with the functions of both. The SDK's `State` is `state`, its holds are `hold`, its typed calls and callables are `call`, its logging is `log`, and `my_id` and `peers` are `group`.

In the system graph each service is a node, one layer below the deepest service that calls it, and each call is an edge labelled by the interfaces it goes through. An interface imported for its types alone is no call, and has no edge. An interface that no package given exports, any service that `dynamic` reaches by its id, and the service manager that `manage` reaches are dashed nodes of their own. A call that closes a cycle is dashed, and goes up. A call that skips a layer goes around the cards, to the right of them all.

A graph shows only what packages declare. A kernel-mode service names the services it reaches through `dynamic` at run time, so its graph shows that it may reach any service, and not which. `manage` reaches the service that exports `noxerve:platform/manage`, which no package may export, so the service manager is a node of its own and never one of the packages given.

Below is the graph of [`examples/hello`](../examples/hello). CI draws it again from the component it builds, and fails unless `imgs/graphs` holds exactly the graphs drawn, byte for byte ([`.github/graphs.sh`](../.github/graphs.sh)). The step runs on Linux in the check job of `ci.yml`, so on each pull request and push to master that changes a file outside `docs/`, the Markdown files and `imgs/`, or any file in `imgs/graphs`, in the nightly run, and in a run on demand that holds the check job and whose `packages` is empty or names `cargo-noxerve` or `noxerve-pkg`.

<p align="center"><img src="../imgs/graphs/org.noxerve.example.hello-0.1.0.svg" alt="The architecture of the hello example, drawn by cargo noxerve graph. At the top, who may call it, anyone. Below, the interface it exports, example:hello/greet@0.1.0, with the law of each function. Then the service's own card, with its mode, API level, workers and memory. At the bottom, the features of NoXerve and WASI its component imports, with the functions it imports of each, and what its manifest declares, the replicated map visitors and the holds leader and turn."/></p>

## NoXerve itself as a package

NoXerve, the WebAssembly library that each service on a node links like a shared library, ships as a signed package under the same rules as a service. The design is planned, as step 10 of the [roadmap](roadmap.md#the-move-to-the-webassembly-library):

- **The format.** A NoXerve package is an ordinary `.nox` with a `[library]` section in place of `[service]`. Its manifest names its version, the API levels it exports, the host interfaces it needs, the range of envelope versions it speaks and the WebAssembly features it uses. It is built reproducibly, so anyone can rebuild it and compare digests.
- **Signatures and revocation.** A [threshold key](#threshold-keys), k of n, of a new `libraries` role in the trust set, separate from `publishers`, signs its digest, and the same signed revocation list, ordered by epoch, can revoke it by digest or by key.
- **Checked before it runs.** The host checks the digest, the signature, the revocation list and the role over the raw bytes before anything unpacks the package or loads any of its code (rules H3 and S1), and fails closed: a node never runs a NoXerve that the `libraries` role did not sign.
- **Compiled once on the node, linked into each service.** The host compiles NoXerve to machine code ahead of time and caches it, so a node pays for compiling only when NoXerve changes. Each service links it when it loads and shares the compiled code through the code cache, while every worker runs in its own WebAssembly VM instance, with NoXerve linked in, in its own sandbox.
- **Kept in the store, with a current and a previous version.** NoXerve's package sits in the node's package store by digest, like every other package (below), and two small pointers name the current and the previous version. At boot the host loads the current one, and the previous one if that fails to start, so a node starts without reaching anyone.
- **Updated as a package,** without planned downtime ([updates.md](updates.md#updating-noxerve-itself)).

### API levels

NoXerve is versioned by **API level**, and the level is the version of its WIT package (planned, step 1 of the [roadmap](roadmap.md#the-move-to-the-webassembly-library)):

- **A level is a WIT version.** Level L is `noxerve:platform@1.L.0`. Every item of the platform carries `@since(version = 1.L.0)`, the level that introduced it, and an item still being designed carries `@unstable(feature = …)` until a later level takes it in. Today's level 1 is `noxerve:platform@0.1.0`, in `wit/`; the first release of the WebAssembly library ships it as `1.1.0`. Level 2 is `noxerve:platform@1.2.0`, in `wit/level-2/`. It uses level 1's types and interfaces, adds `values` and `call`, and exports an async `lifecycle`. A release that changes no API keeps its level.
- **A level's text may change until the level is published, and only then** (decided by the owner on 2026-12-29). Until a level is published, its interfaces and the types they share are still being designed, and a change to them breaks no deployed service. Level 2 may still change this way. Level 1 is published, since components built for it already link it. So level 1's `error` keeps its cases, and level 2's `call` has a `failure` of its own, with `cancelled`, `refused`, `cycle` and `read-only`.
- **A published version never changes** (decided by the owner on 2026-12-29). The text of a published version of a WIT package stays as it was published, comments included. Any change makes a new version, which is a new level or one not yet published, and a node keeps serving the old version, through an adapter onto the new one, for as long as it serves that version's level. A version is published once a line of `.github/wit-published.txt` records its file and the SHA-256 of its text. A version is entered there as soon as components built outside this repository link it, and at its level's first release at the latest. The WASI versions that the host serves are entered as WASI published them. The list only grows, and `.github/wit-frozen.sh` fails when a listed file's text differs from its record.
- **Level 1 broke this rule once.** On 2026-12-25 its `hold` gained the refusal `gives-way` in place, so a component built before then that calls `try-acquire` no longer links and must be rebuilt. The text with `gives-way` is level 1's published text.
- **A service declares two levels** in its manifest, `min-level` and `target-level`:

  ```toml
  [service]
  min-level = 14       # the oldest level it runs at
  target-level = 16    # the level whose behaviour it was built and tested for
  ```

  `target-level` defaults to `min-level`, and upgrading the SDK never changes it by itself.
- **The packer checks `min-level`.** `cargo noxerve pack` reads the component's imports and the manifest's declarations, and refuses a package that calls an item above `min-level` without a guard, or declares something newer than `min-level`, naming the item. It also refuses a package that imports anything above `target-level`. The SDK refuses the same code at compile time ([sdk.md](sdk.md#api-levels-in-code)).
- **The level follows the group, not the node.** Each service group runs at one effective level between `min-level` and `target-level`, held in the group's serving record. A fenced write raises it once every node that hosts the group supports the new level, so every worker gives the same answer to a guard at one epoch, even in the middle of a rolling update of NoXerve. Placement keeps the group's workers on nodes that can serve its level ([placement.md](placement.md#4-profiles-needs-weights-and-clusters)).
- **Format changes are one-way.** A level that changes a format on disk or in replicated state cannot be undone once a group has used it, so a group's level can be lowered again only down to the last format change.
- **The wire is versioned apart.** The envelope version of the protocol is not an API level; a hello carries a range of envelope versions, negotiated for each link ([protocol.md](protocol.md#91-the-envelope)).

Most of this is planned. Built today are the two keys, the packer's refusal of a platform import above `min-level`, the list of published WIT versions with its check in CI, and a node's refusal to install or load a package whose `min-level` is above the newest level it serves. A node serves levels 1 and 2. It links level 2's interfaces, and enables the component model's async calls, only for a package whose `min-level` is 2 or more, and refuses at load a component of a lower `min-level` that imports or exports them. NoXerve's logic is Rust code compiled into each program that embeds it, and signatures, revocation and threshold keys are built for services' packages only.

## Why a .nox file (tar + zstd) and not OCI

A `.nox` file is an ordinary zstd-compressed tar, so `tar --zstd -xf hello-0.1.0.nox` opens it with standard tools, and `zstd -dc hello-0.1.0.nox | b3sum` gives its digest. The format is simple, streamable, and needs no registry, which suits nodes that install packages from each other. Packages may also be published to OCI registries (the CNCF Wasm OCI artifact format), to reuse existing distribution tooling. A `.nox` can be pushed as an OCI layer unchanged, so this can be added later without changing the format.

## Planned

- **Declarative install**: `deployment.toml` lists the services to run; `deployment.lock` pins each package by its BLAKE3 hash. Each user has a deployment of their own, signed by that user, and every change makes a new **epoch** of that user's deployment alone, so no user's change waits for or rolls back another's; rolling back applies an earlier epoch's content under a new epoch. The administrators keep a cluster record beside them, for accounts, budgets, nodes and shared services ([users.md](users.md#deployments-one-per-user)). Every node converges on the current epoch by itself; there is no control plane to apply it. Anyone can host packages: sources are plain URLs, folders or other nodes, and the digest and the signature make the source irrelevant to trust. NoXerve defines these files and any service manager applies them, so they work with whichever manager a deployment runs. The service manager itself is installed, upgraded and rolled back this way; only its daemon's first start at boot comes from the operating system.
- **Interfaces a publisher allows.** A publisher's signature may carry a list of the kernel interfaces that reach beyond a compartment, such as `privilege`, `process`, `exec`, `introspect` and `resources`, which the package may hold, and then covers the package's digest together with that list. A publisher lists one only for code that keeps the interface's power from whoever possesses a handle to it. A host grants such an interface to a package only if its signed list names it or k of n owners allowed it in the account entry, and checks this before the component starts ([users.md](users.md#the-general-rule)).
- **Revocation lists between nodes**: hosts pass the newest revocation list they hold on to the hosts they share packages with.
- **Dependencies**: `[interfaces].imports` doubles as the dependency list; the installer will fetch a service that exports each missing interface.
- **Distribution between nodes**: a node installing a package fetches it from peers that already have it, located by placement on the package digest. Each node keeps a content-addressed package store.
- **Content packages**, signed packages with no component, whose files are blobs, installed through the deployment and mounted read-only for the services that accept their kind ([content.md](content.md)).
