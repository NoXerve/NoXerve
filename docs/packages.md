# Packages

A NoXerve service ships as one file: `<id>-<version>.nox.tar.zst`. Code: [`crates/noxerve-pkg`](../crates/noxerve-pkg/src/lib.rs).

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
description = "Echoes calls and hands out a callable greeter."
world = "noxerve:agent/service-worker@0.1.0"   # default
component = "service.wasm"                      # default

[capabilities]          # all default to "denied"
services = ["org.noxerve.log"]    # services this one may open sessions to
network = ["api.example.com:443"] # outside destinations
storage = true                    # private per-worker storage
process = false                   # spawn host processes (privileged)

[workers]
min = 1          # default 1
max = 8          # default unbounded
replicas = 3     # replicas per replicated record, default 3

[limits]
memory-mb = 64   # per worker, default 64
```

Unknown keys are rejected, so typos fail loudly.

### Capabilities

Capabilities follow least privilege: declared up front, shown at install, denied when absent. A WebAssembly component cannot open sockets, read files or start processes unless the runtime hands it the means, so the manifest is enforced, not advisory.

`process` deserves a note. The prototype's demo service, **NoxCommand**, ran shell commands on every worker (a small Ansible). That is impossible inside a sandbox by design. A service that needs it must declare `process = true`, and the operator must approve it at install time.

## Commands

```sh
noxerve pack <dir> [-o <out-dir>]    # dir contains manifest.toml + component
noxerve inspect <package>            # manifest, files, blake3 digest
```

## Why .tar.zst and not OCI

`.tar.zst` is simple, streamable, and needs no registry, which suits machines that install packages from each other. The prior-art survey recommends also publishing to OCI registries (the CNCF Wasm OCI artifact format) for existing signing and distribution tooling. A `.nox.tar.zst` can be pushed as an OCI layer unchanged, so this can be added later without changing the format.

## Planned

- **Signatures**: an ed25519 signature over the archive digest, checked on install.
- **Dependencies**: `[capabilities].services` doubles as the dependency list; the installer will fetch missing base services.
- **Distribution between runtimes**: a runtime installing a package fetches it from peers that already have it, located by placement on the package digest.
