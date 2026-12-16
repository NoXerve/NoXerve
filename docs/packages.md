# Packages

A NoXerve service ships as one file: `<id>-<version>.nox`, a zstd-compressed tar archive. Code: [`crates/noxerve-pkg`](../crates/noxerve-pkg/src/lib.rs).

## Layout

```text
manifest.toml    what the service is, what it may do, how it scales
service.wasm     the WebAssembly component (path configurable in the manifest)
assets/...       optional read-only files
```

The archive is a tar stream compressed with zstd (level 19). Packing is **reproducible**: entries are sorted, and timestamps, owners and permissions are normalized, so the same inputs always give the same bytes and the same BLAKE3 digest. Unpacking refuses any path that would escape the destination.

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

[interfaces]            # the API, declared; checked against the component
exports = ["example:hello/greet@0.1.0"]      # what clients and other services may import
imports = ["example:auth/verify@1.0.0"]      # other services it calls: also its permissions

[state.visitors]        # replicated state, opened in code by name
kind = "map"            # map | register (counter, set, lock, queue planned)
key = "room-id"         # optional placement key for related work

[needs]                 # what a node must offer to run a worker
features = ["gpu"]
at-least = { ram-mb = 4096 }

[storage]               # the only places it may keep files; none by default
data = { size-mb = 256 }   # /data: private to the worker, kept across restarts
cache = { size-mb = 512 }  # /cache: private, may be emptied at any time

[capabilities]          # all default to "denied"
network = ["api.example.com:443"] # outside destinations
process = false                   # spawn processes on the node (privileged)
admin = false                     # administration: install, describe, call anything (shells)

[workers]        # how far the service may grow; the runtime library decides how many run, and where
min = 1          # default 1
max = 8          # default unbounded
replicas = 3     # replicas per replicated record, default 3

[limits]
memory-mb = 64   # per worker, default 64
```

Unknown keys are rejected, so typos fail loudly.

A manifest never names a node. `[needs]` is matched against each node's profile (planned: the host offering the node states it). Placement only considers nodes that meet it; see [placement.md](placement.md#4-profiles-needs-weights-and-sites).

Planned: `[workers] placement` chooses between `"distributed"` (the default: workers anywhere, work placed by key) and `"per-node"` (one worker on every node whose profile meets `[needs]`), for services that wrap something that cannot be distributed, such as a GPU or a device. The manifest does not accept this key yet. See [architecture.md](architecture.md#distributed-protocol-local-edges).

### Storage: fixed places, not arbitrary paths

A service never names a path on the node. Its host mounts each declared space at a fixed path inside the sandbox, as a WASI preopen, and enforces its size; the rest of the node's filesystem does not exist for the service.

| Path | Declared by | Lifetime | Use |
|---|---|---|---|
| `/assets` | the package's `assets/` | the package version; read-only | templates, models, static UI files |
| `/data` | `[storage].data` | this worker on this node, across restarts and upgrades | indexes, local databases, anything rebuildable or replicated elsewhere |
| `/cache` | `[storage].cache` | until the node needs the space | downloads, temporary files |

On the node, the host keeps them under its own data directory (`<data-dir>/workers/<service-id>/<worker-id>/{data,cache}` with the runtime library's `worker_home`), never where a service asks.

Files are local to one node. When placement moves a worker, its `/data` does not follow, so data that must survive belongs in declared `[state]` or in a storage service (NoxFile). Uninstalling a service deletes its spaces.

### Interfaces are checked, not trusted

A WebAssembly component carries the WIT of everything it imports and exports. `cargo nox pack` reads it and refuses the package unless:

- the component exports the platform's `lifecycle` and `callables` (its world includes `noxerve:platform/service-worker`);
- its own exports are exactly `[interfaces].exports`;
- every interface it imports from another service is in `[interfaces].imports`;
- it imports `wasi:sockets` only with `[capabilities].network`.

`cargo nox inspect` prints the same lists, so what a package can do is visible before it is installed.

### Capabilities

Capabilities follow least privilege: declared up front, shown at install, denied when absent. A WebAssembly component cannot open sockets, read files or start processes unless its host hands it the means, so the manifest is enforced, not advisory.

`process` deserves a note. Running commands on a node is impossible inside the sandbox by design. A service that needs it must declare `process = true`, and the operator must approve it when a service manager installs it.

## Build tools

`cargo nox` is a Cargo subcommand for service authors (`cargo install --path crates/cargo-nox`). It builds and reads packages; it runs nothing:

```sh
cargo nox pack <dir> [-o <out-dir>]    # dir contains manifest.toml + component
cargo nox inspect <package>            # manifest, interfaces, files, blake3 digest
cargo nox place <key> --service <id> -w <workers> [-k <k>] [--seed <seed>]
                                       # which workers placement picks for a key
```

Installing a package is the job of a host: the runtime library's `PackageStore` checks and unpacks it, and a service manager decides where it runs.

## Why a .nox file (tar + zstd) and not OCI

A `.nox` file is an ordinary zstd-compressed tar, so `tar --zstd -xf hello-0.1.0.nox` opens it with standard tools. The format is simple, streamable, and needs no registry, which suits nodes that install packages from each other. Packages may also be published to OCI registries (the CNCF Wasm OCI artifact format), to reuse existing signing and distribution tooling. A `.nox` can be pushed as an OCI layer unchanged, so this can be added later without changing the format.

## Planned

- **Declarative install**: `deployment.toml` lists the services to run; `deployment.lock` pins each package by its BLAKE3 hash. Every change makes a new **generation**, and rolling back means returning to an earlier one. Every node converges on the current generation by itself; there is no control plane to apply it. Anyone can host packages: sources are plain URLs, folders or other nodes, and the hash makes the source irrelevant to trust. NoXerve defines these files and any service manager applies them, so they work with whichever manager a deployment runs. The service manager itself is installed, upgraded and rolled back this way; only its daemon's first start at boot comes from the operating system.
- **Signatures**: an ed25519 signature over the archive digest, checked on install.
- **Dependencies**: `[interfaces].imports` doubles as the dependency list; the installer will fetch a service that exports each missing interface.
- **Distribution between nodes**: a node installing a package fetches it from peers that already have it, located by placement on the package digest. Each node keeps a content-addressed package store.
