# Content packages

Status: planned. None of this is built.

Terms, boundaries, versions and owners are defined in [model.md](model.md).

A **content package** is a signed `.nox` package with no component. It carries files that a service reads, such as the skills of a harness service, the asset packs of a game engine or the firmware images of a flashing service, and it is installed, versioned, signed, revoked, stored and removed the way a service's package is. This document owns the design. The package format it builds on is in [packages.md](packages.md), the blobs that hold its files in [replication.md](replication.md#blob-coordination-free), and the file spaces that show them to a service in [architecture.md](architecture.md#storage-spaces).

## The problem

Many services are engines for content that others write. A harness service runs skills that other people publish. A game server loads maps, meshes and sounds that artists ship on their own schedule. A flashing service writes firmware that a device vendor releases. In each case the content changes more often than the service, comes from other publishers than the service, and is often much larger than the service.

A service could fetch such files itself, from a URL, and keep them in `/data`. Then every such service would write its own download, its own signature check, its own storage, its own repair and its own update rule, each with its own bugs, and an operator would have one way to install services and a different way per service to install what they read. The package's own `assets/` folder does not fit either, since it changes only with the service's version and is signed by the service's publisher.

Content packages give all of these one mechanism. A publisher signs a content package as it signs a service. An operator names it in the deployment as it names a service. NoXerve checks it, keeps its files as blobs, and shows each installed package to the services that accept its kind as a read-only folder. The service reads files and learns of changes through events, and never fetches, verifies or stores a package itself.

## Who owns what

| Mechanism | Owner |
|---|---|
| the format, the manifest and the packer's checks | NoXerve, in `noxerve-pkg` and `cargo noxerve` |
| checking signatures and revocation before anything is read | the host (rule H3 in [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)), as for every package |
| parsing the manifest, matching it to a consumer's declaration, storing its files as blobs, pins and collection | NoXerve, in each worker of the consuming group (rules S1, W1 and M1) |
| the folder a worker sees, and the switch between versions | NoXerve's `Spaces`, the one owner of a worker's file operations ([architecture.md](architecture.md#storage-spaces)) |
| which content packages are installed, and for which services | the service manager, through the deployment; NoxSystem is one |
| what the files mean, and what to do with them | the consuming service |

A service never fetches, verifies, pins or unpacks a content package, and the service manager never reads one's files.

## The package

A content package is the same reproducible zstd tar as a service's package, with the same digest and the same signature file ([packages.md](packages.md#layout)). Its manifest has a `[content]` table in place of `[service]`, and the package has no component, no interfaces, no laws and no state. Its files are not inside the tar. The manifest lists each file with its size and its blob id, and the files travel as blobs beside the package.

The packer reads a folder of this shape.

```text
manifest.toml    what the content is: its id, version, kind and fields
files/...        the files, which the packer cuts into blobs
```

`cargo noxerve pack` cuts every file under `files/` into chunks by the rule of a `blob`, 1 MiB chunks and a chunk list hashed with BLAKE3 ([replication.md](replication.md#blob-coordination-free)), and writes the size and the blob id of each file into the manifest's `[files]` table. It then writes three things. The first is `<id>-<version>.nox`, whose tar holds `manifest.toml` alone. The second, with `--sign`, is `<id>-<version>.nox.sig`, the usual 132 bytes. The third is the **chunk folder** `<id>-<version>.chunks/`, which holds every chunk list and every chunk by its hash, as a blob replica stores them. Any folder, URL or node can serve the chunk folder, because each piece of it is checked against its hash.

So one signature covers every byte. The signature names the digest of the tar, the tar holds the manifest, the manifest names the blob id of each file, a blob id is the hash of its chunk list, and the chunk list names the hash of each chunk. A worker checks the signature over a few kilobytes before it fetches any file, and checks each chunk when it arrives and again when it is read, so a service is only ever handed bytes that the publisher signed. The same packing gives the same digest and the same blob ids on every machine, and a file that two versions share is the same blob in both, so a new version that changes a few files costs only those files.

```toml
[content]
id = "org.example.skills.review"     # reverse-DNS; lowercase letters, digits, . - _
name = "Code review"
version = "1.4.0"
description = "Reviews a change against the house rules."
kind = "skill"
kind-version = "1.2.0"               # the version of the skill format these files follow

[files]                              # written by the packer
"SKILL.md" = { size = 4120, blob = "6f1c...e2" }
"rules/house.md" = { size = 18233, blob = "a90b...41" }
"tools/lint.wasm" = { size = 812345, blob = "3d77...0c" }

[fields]                             # defined by the kind; NoXerve reads none of it
triggers = ["review", "pull request"]
```

| Key | Required | Means |
|---|---|---|
| `[content] id` | yes | the package's reverse-DNS id, one path segment by the rule of [model.md](model.md#the-nodes-file-tree-design); it names the package's folder |
| `[content] name`, `description` | no | for people, as for a service |
| `[content] version` | yes | the package's semantic version, under the version rules of [packages.md](packages.md#evolution) |
| `[content] kind` | yes | the kind of content, one path segment such as `skill`, `asset-pack` or `firmware`; a service accepts content by kind |
| `[content] kind-version` | yes | the semantic version of the kind's format that the files follow, which a consumer's range is matched against |
| `[files]` | yes, at least one entry | each file's path, relative to the package's folder, with its `size` in bytes and its `blob` id in hexadecimal; the packer writes it |
| `[fields]` | no | a table whose keys and values the kind defines, such as the devices a firmware fits; NoXerve checks only that it is TOML and passes it to the consumer unread |

Unknown keys are refused, as in every manifest. A manifest with `[content]` has no `[service]`, `[library]`, `component`, `[interfaces]`, `[laws]`, `[access]`, `[state]`, `[holds]`, `[needs]`, `[storage]`, `[capabilities]`, `[workers]` or `[limits]`, so nothing in it can ask for code to run or for anything to be granted. A path in `[files]` is a sequence of non-empty segments with no `.` or `..` segment, no `/` at either end, no NUL, and no two paths that differ only in case, so one package means one tree on every system. There are no symbolic links, hard links, permissions or executable bits.

**Versions.** The package's `version` follows the rules every package follows. A later version may not go down, and `cargo noxerve pack --previous` refuses a version that removes or renames a file, or moves `kind-version` to another compatibility class, without a new major version. A change of `kind` is a different package, with its own id. A content package has no API level, since it calls nothing, and its `kind-version` plays that part between it and the services that read it.

## The consumer's declaration

A service that reads content declares each kind it accepts in its manifest, under `[accepts.<kind>]`, with the range of the kind's format versions that it reads.

```toml
[accepts.skill]
kind-versions = "^1"        # Cargo's requirement syntax; matched against each package's kind-version
fetch = "on-read"           # default; or "on-install"
replicas = 3                # optional; workers that keep each file, default [workers].replicas
```

| Key | Default | Means |
|---|---|---|
| `kind-versions` | required | the format versions it reads, as a semantic version requirement; a package outside it is not mounted for this service |
| `fetch` | `"on-read"` | `"on-read"` fetches a chunk the first time a worker reads it; `"on-install"` has every worker hold every file of a package before its folder appears |
| `replicas` | `[workers].replicas` | how many workers of the group keep each file, as the `replicas` of a `blob` |

The declaration says what the service reads, never where it comes from, who publishes it or which node holds it. A service that declares `[accepts]` exports the platform's `content` interface ([below](#the-events-a-service-sees)), and the packer refuses one that does not, so no service can come to depend on polling its folders. Both the folder and the export are items of the API level that introduces them, and the packer refuses `[accepts]` in a package whose `min-level` is below it ([packages.md](packages.md#api-levels)).

**Enforced by:** `cargo noxerve pack` and the package store's install check, which refuse a `[content]` manifest with any other table, a path that breaks the rule above, `[files]` entries whose blobs the packer cannot find, and `[accepts]` without the `content` export or below its level (planned).

## Install and removal

Installing a content package is a change to the deployment, like installing a service. The deployment names the package and its version, and the lock pins its digest ([packages.md](packages.md#planned)).

```toml
# deployment.toml (planned format)
[content."org.example.skills.review"]
version = "1.4.0"
for = ["org.example.harness"]     # optional; by default every service that accepts its kind
```

The deployment never names a node for content, and need not name a consuming service. By default a package reaches every service of the root cluster that accepts its kind, at a matching `kind-version`, and that trusts its publisher for that kind ([Trust and revocation](#trust-and-revocation)). `for` narrows that set and never widens it. The deployment names one version of a package id at a time, so a service sees at most one version of each package.

**Convergence.** Each worker of a consuming group compares the content packages that the current epoch of the deployment names for its service with those it has mounted, and moves one step closer by itself, with no control plane, as the deployment's reconciliation does for workers ([foundations.md](foundations.md#17-behaviours-of-the-whole)). One step is one of the following, for one package.

1. **Check.** The 132-byte signature and the tar come from the package's sources, the same sources a deployment gives for any package (a URL, a folder or another node; which part fetches them is an [open question](#open-questions)). The host runs the check of [protocol.md, section 8.8](protocol.md#88-trust-set-and-install-policy) over the raw bytes with the role for the package's kind. NoXerve then parses the manifest, inside WebAssembly, and checks it against the service's `[accepts]`. A refusal is reported in the service manager's status with its reason, and the step is not taken again until the deployment, the trust set or the revocation list changes.
2. **Import.** The worker that placement ranks first for the package's digest, among the group's workers, imports its files. It reads each chunk list and chunk from the sources' chunk folder, checks it against the signed manifest, and stores it as a blob in the group's blob object `noxerve:content`, a name that no service can declare since a declared name has no `:`, as `noxerve:effects` is kept for effect records ([protocol.md, section 9.11](protocol.md#911-effect-records)). The blob's replica set then pulls it as for any blob, and repairs it the same way. If that worker fails or leaves, the next one in the ranking takes the import over, and the chunks already stored count for it.
3. **Pin.** Every worker of the group pins each file of every package that the current or the previous epoch of the deployment names for its service, under one pinner per package digest, so a rollback finds its files kept. These are the roots that keep a service's package in the node's store too ([packages.md](packages.md#layout)).
4. **Mount.** The worker's `Spaces` mounts the package's folder ([below](#the-mount-and-the-switch)), with `fetch = "on-install"` only once the worker holds every chunk of it, and NoXerve calls the service's `content.changed` ([below](#the-events-a-service-sees)).

**Removal** runs the same steps backwards. When the current epoch stops naming a package for a service, its folder goes from that service's mounts in one switch, and `content.changed` reports the set without it. Calls and open descriptors that still read the old folder go on reading it until they end. Once neither the current nor the previous epoch names the package, every worker unpins its files, and the blob object collects them as it collects any unpinned blob, after its grace period, keeping every chunk that another kept blob still uses ([replication.md](replication.md#running-blobs-between-workers)). Uninstalling the consuming service drops the whole object.

**Where the bytes are.** Chunks are kept durably by the replica set of each file only, so a 40 GB asset pack is not on every node. With `fetch = "on-read"`, a worker that reads a file fetches the chunks it reads, roughly in order, from the replica set and from whoever else holds them, and keeps them for the grace period as a cache, as any blob read does. A worker that never reads a file never fetches it.

**Enforced by:** the homeostasis law of the deployment, with a test that the content mounted on every worker reaches what the current epoch names for its service and then changes nothing, under loss, crashes and a changing view, named `content_reconciliation_reaches_the_deployment` (planned); and the blob law tests, which already check that a pinned blob is never collected and that an unpinned one is ([replication.md](replication.md#blob-coordination-free)).

## The mount and the switch

A worker sees each content package mounted for its service as a read-only folder.

```text
/content/<kind>/<id>/      one folder per package of that kind, holding the files of [files]
```

`/content` exists only for a service that declares `[accepts]`, and `/content/<kind>` only for a kind it declares. The folder is a file space like the others ([packages.md](packages.md#storage-fixed-places-not-arbitrary-paths)). A component reads it through `wasi:filesystem` and `std::fs`, every change fails with `read-only`, and its size counts against no space of the service. The SDK generates an accessor for each declared kind, as for the other spaces ([sdk.md](sdk.md#storage)).

Behind the folder is a backend of `Spaces` over the same `Backend` trait as the local, memory and replicated backends. Its tree is the signed `[files]` table, and its files are blob reads, so a read of a chunk the worker lacks waits for the chunk, and a read of a chunk that no source can give fails with `unavailable` once each source has answered, as a blob read fails ([replication.md](replication.md#running-blobs-between-workers)). No wait is a duration. The bytes move between storage and the links in the host, at keys NoXerve names (rule M1), and never pass through the service's memory until it reads them.

**The switch is atomic.** When a version replaces another, `Spaces` replaces the tree behind `/content/<kind>/<id>/` in one step between two file operations. Each call into a worker, the call that delivers an event included, resolves paths under `/content` in the set of trees that was mounted when the call began. A descriptor keeps the tree it was opened in until it is closed, and so does every file and folder opened through it. A worker therefore sees the old folder or the new one, never a mix. A call reads one version from start to end. A task that spans many calls, such as a match that loads its map over an hour, opens the package's folder once and opens every file through that descriptor, and keeps its version until it closes it. An old tree stays readable while any call or descriptor uses it, and its files stay pinned for that worker as a read pins a blob.

**Enforced by:** a property test over `Spaces` with random calls, descriptors and switches, in which every read returns bytes of the version its call or descriptor began with, named `a_call_reads_one_version_of_a_package` (planned); and the blob tests, which check every chunk against its hash on arrival and on every read.

## The events a service sees

A service that accepts content exports the platform interface `content`, which NoXerve calls in the worker. It is planned at the API level that introduces content packages.

```wit
interface content {
    use types.{payload};

    record package {
        id: string,
        version: string,
        kind-version: string,
        digest: string,       // blake3:<hex>
        publisher: string,    // the publisher key, hex
        fields: payload,      // the manifest's [fields], as a NoxDataType value
    }

    // the whole set of packages of this kind now mounted, after a change
    changed: func(kind: string, packages: list<package>);
}
```

NoXerve calls `changed` once for each declared kind after the worker's `start`, with every package mounted, and again after every switch, new package or removal of that kind. Each call carries the whole set for its kind, never a difference, so a repeated call changes nothing and a worker that restarts learns everything from its first call. The call runs after the switch, so what it reads under `/content` is the set it names. A worker never polls its folders to learn of a change, and needs no timer to do so.

The event is a call from the worker's own NoXerve, so nothing about it travels between workers and nothing is lost in between. What must survive is the deployment, in the service manager's replicated state, and the files, in the blob object. The event only reports them, as rule S6 asks ([primitives.md](primitives.md#event)).

**Enforced by:** the WIT, through whose exports alone NoXerve enters a service (design principle 7); the packer's refusal of `[accepts]` without the export (planned); and a test that `changed` reports the mounted set after each switch and at start, named `content_events_report_the_mounted_set` (planned).

## Trust and revocation

Content packages are checked by the rules of every package ([packages.md](packages.md#signatures-and-revocation), [protocol.md, sections 8.7 to 8.9](protocol.md#87-signatures)). A host checks the signature, the trust set and the newest revocation list over the raw bytes before NoXerve parses the manifest or any file is fetched, fails closed, and checks again before it mounts a package for a worker that starts. A development host may allow unsigned content as it allows unsigned services, by an explicit choice of the program.

**A role per kind.** The package trust set gets a part for content, next to `publishers` and `revokers`, which lists for each kind the publisher keys whose content of that kind counts. A key trusted to sign services signs no content, and a key trusted for `skill` signs no `firmware`, unless the trust set lists it there too, as it keeps every role apart today. By default a service accepts a kind only from the publishers that the trust set lists for that kind. The trust set may also give one consuming service a list of its own for a kind, which replaces the default for that service and no other, such as a stricter set of firmware vendors for one flashing service. The trust set is the host's configuration, as for services, so neither a content package nor a consuming service's manifest can add a publisher. A threshold key may hold any of these roles ([packages.md](packages.md#threshold-keys)).

**Revocation.** A revocation list revokes a content package by its digest, or its publisher by key, with no change to the list's format. When a host accepts a list that revokes a mounted package, NoXerve removes the folder from new calls at once, makes every further read through a descriptor of it fail with `denied`, calls `changed` with the set without it, and unpins its files. A revoked package is never mounted again under that list or a later one that still revokes it. A host that cannot get a newer list goes on with the newest it holds, and nothing waits for one.

**Enforced by:** the host's package check, which already runs at install and before a worker starts ([security.md](security.md#packages)), extended to content packages and their roles (planned); and a test that a revocation takes a package out of every worker's mounts, named `a_revoked_package_is_unmounted` (planned).

## The host never runs content

Content is data. The host never loads a file of a content package as a component, never links it, and never passes it to the kernel `exec` interface, which refuses a file under `/content`. A content package has no component and nothing in its manifest that a host grants, so installing one gives nobody a capability.

Code that belongs to a piece of content takes one of two forms.

- **A component the consumer runs in its own sandbox.** A skill may carry a WebAssembly tool, such as `tools/lint.wasm`. The harness service runs it inside its own component, with an interpreter compiled into the harness, in its own memory and limits, and gives it only what the harness chooses to. The tool can do no more than the harness could do itself, and the host sees only the harness.
- **A separate service.** Code that needs its own workers, state or capabilities is a service of its own, with its own package, manifest, publisher and grants. The content names the interface it needs in its `[fields]`, and the deployment installs a service that exports it.

**Enforced by:** the manifest checks above, which leave a content package with nothing to load, and a test that the host's `exec` refuses a path under `/content` (planned with `exec`).

## Worked examples

### Skills for a harness service

A harness service runs AI models with skills. A skill is a folder with a `SKILL.md`, some reference files and, sometimes, a small WebAssembly tool. The harness declares the kind.

```toml
[service]
id = "org.example.harness"
version = "3.0.0"

[accepts.skill]
kind-versions = "^1"
```

A team publishes `org.example.skills.review` with its own key, which the trust set lists for `skill`. The operator adds the skill to the deployment. Every worker of the harness checks it, the first-ranked worker imports its files, and each worker mounts `/content/skill/org.example.skills.review/` and gets `changed("skill", [...])` with the skill's `triggers` in `fields`. The harness reads `SKILL.md` when a request matches, and runs `tools/lint.wasm` in its own sandbox. When the team publishes 1.5.0 and the operator moves the deployment to it, a request that is under way finishes on 1.4.0, the next one reads 1.5.0, and the harness hears of the change from `changed`. Since unchanged files are the same blobs, only the changed files move.

### Asset packs for a game engine

A game server service simulates the zones of a world, each zone on the workers that placement picks for its key. Its maps, meshes and sounds are asset packs of tens of gigabytes, which artists release apart from the server.

```toml
[accepts.asset-pack]
kind-versions = ">=2.1, <3"
fetch = "on-read"
```

```toml
# the pack's manifest
[content]
id = "org.example.world.northlands"
version = "7.2.0"
kind = "asset-pack"
kind-version = "2.3.0"

[fields]
engine = ">=4.0"
zones = ["fjord", "glacier", "harbour"]
```

Each file is kept by three workers of the game server's group. A worker that hosts the fjord zone reads only the fjord's files, and fetches only their chunks, so no node holds the whole pack unless it reads it. A zone that starts opens the pack's folder once and loads through that descriptor, so a match keeps one version of the assets for its whole length, and a new version reaches the next match. The server checks `engine` itself, since NoXerve reads no field.

### Firmware for a flashing service

A flashing service writes firmware to devices attached to the nodes. It wraps a device, so it is a per-node service ([architecture.md](architecture.md#distributed-protocol-local-edges)), granted the device by its host (planned, [platform.md](platform.md#what-crosses-the-host-interface)).

```toml
[service]
id = "org.example.flasher"
version = "1.0.0"

[workers]
placement = "per-node"

[needs]
features = ["acme-programmer"]

[accepts.firmware]
kind-versions = "^1"
fetch = "on-install"

[laws]
"example:flash/flasher@1.0.0#flash" = { law = "once", effect-key = "job" }
"example:flash/flasher@1.0.0#status" = "read-only"
```

```toml
# a firmware's manifest
[content]
id = "com.acme.sensor.firmware"
version = "2.4.1"
kind = "firmware"
kind-version = "1.0.0"

[files]
"sensor.bin" = { size = 393216, blob = "c4e1...9a" }

[fields]
fits = ["acme-sensor-v2", "acme-sensor-v3"]
```

The trust set lists Acme's threshold key for `firmware`, and for this one flashing service no other key. `fetch = "on-install"` has every flasher hold the whole image before it appears, so a flash never waits on the network halfway.

**Flashing once.** Flashing is the flashing service's own effect, and the platform does none of it. `flash(job)` takes a `job` record that names the device and the firmware's id and version, and is `once` with `job` as its effect key, so NoXerve takes each (device, firmware version) once across retries, copies of the call and crashes of the worker ([protocol.md, section 9.11](protocol.md#911-effect-records)). A caller may retry freely, and a retry of a flash that finished answers with its outcome without touching the device. A worker that crashes in the middle leaves the record `failed`, saying the effect may or may not have taken place, and nothing flashes the device again under that key. Recovering such a device is a deliberate new request, with a key of its own. Since a key is kept only while its record is, the service also reads the version the device reports before it writes, and does nothing when the device already runs the version asked for.

**Checked before any byte reaches a device.** The flasher reads `sensor.bin` from `/content/firmware/com.acme.sensor.firmware/`, which shows only what the host's signature check admitted, and every byte it reads was checked against its chunk's hash on the way. It checks that the device's model is in `fits`, reads the whole image into its memory, and only then writes the first byte to the device. A revocation that arrives after that point does not stop a flash under way, and stops every flash that has not yet read its image.

## What this does not do

- **It runs no content.** The host never loads, links or starts a file of a content package; code is the consumer's to run in its own sandbox, or a service of its own ([above](#the-host-never-runs-content)).
- **It reads no meaning.** NoXerve knows a kind by its name and its format version only, and never reads `[fields]` or the files. Matching a firmware to a device, an asset pack to an engine or a skill to a request is the consuming service's work.
- **It names no node.** Neither a content package, nor a consumer's declaration, nor the deployment says where content is stored. Placement picks each file's replica set, and a worker fetches what it reads ([decisions.md](decisions.md#what-noxerve-does-not-build)).
- **It is not writable.** Content is published, never edited in place. Files that the workers of a service write and share belong in a replicated file space, and a folder that people keep in step with a node's directory is the deployment's `sync` binding; neither is a files service ([decisions.md](decisions.md#what-noxerve-does-not-build)).
- **It adds no registry.** Packages and chunk folders are plain files that any URL, folder or node can serve, and the digest and the signature make the source irrelevant to trust.
- **It has no dependencies between content packages,** and no deltas between versions beyond the chunks two versions share.
- **It keeps no device logic.** Flashing, a device's own checks and recovering a device are the flashing service's.

## Open questions

- **Sharing chunks between groups.** Each consuming service keeps its own `noxerve:content` object, so two services that accept the same pack, on the same nodes, keep its chunks twice. Whether the node's package store should hold content chunks once for every group on the node, and how pins from two groups would combine there, is open.
- **The path from outside sources.** Which part fetches the tar and the chunk folder from a URL or a folder outside the root cluster, the importing worker's host or the service manager, and whether a single file that bundles the package, its signature and its chunk folder is needed for machines that install offline.
- **Pins of a worker that is gone for good.** A worker that dies without unpinning leaves its pins on the replicas. This is a question about every blob, and content packages inherit its answer.
- **A switch for the whole group.** Each worker switches on its own, so for a moment two workers of one group may serve two versions. Whether a service may ask for one switch for its whole group, at one epoch, as a group moves to a new API level together ([packages.md](packages.md#api-levels)), is open.
- **A schema for a kind.** Whether a consumer may name a WIT record type for its kind's `[fields]`, checked at install, as typed state plans for state ([primitives.md](primitives.md#state)).
- **Names of kinds.** Kinds are short names such as `skill`, shared by every service that accepts them. Whether kinds need reverse-DNS names, so that two unrelated services cannot mean different things by one kind, is open.
- **Large file lists.** A pack of many thousands of files makes a large manifest, which every worker reads before it mounts anything. The file list could become a blob of its own, named by the manifest.
- **Limits.** Whether a consumer declares the most content of a kind it takes, as a space declares its size, and what happens to a package past it.
- **Collection by time.** Unpinned files are collected after the blob's grace period, counted in ticks, until blob collection moves to pin versions ([security.md](security.md#hardening-list)).
