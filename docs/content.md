# Content packages

Status: planned. None of this is built.

Terms, boundaries, versions and owners are defined in [model.md](model.md).

A **content package** is a signed `.nox` package with no component. It carries files that a service reads, such as the skills of a harness service, the asset packs of a game engine or the firmware images of a flashing service, and it is installed, versioned, signed, revoked, stored and removed the way a service's package is. This document owns the design. The package format it builds on is in [packages.md](packages.md), the blobs that hold its files in [replication.md](replication.md#blob-coordination-free), and the file spaces that show them to a service in [architecture.md](architecture.md#storage-spaces).

Everything here runs in the workers that read the content. Each worker's own NoXerve checks, fetches and mounts the packages its service accepts, and workers on a node share only files, here the node's chunk store. Nothing of it runs per node, no server holds the content, and no clock decides whether a package is current.

## The problem

Many services are engines for content that others write. A harness service runs skills that other people publish. A game server loads maps, meshes and sounds that artists ship on their own schedule. A flashing service writes firmware that a device vendor releases. In each case the content changes more often than the service, comes from other publishers than the service, and is often much larger than the service.

A service could fetch such files itself, from a URL, and keep them in `/data`. Then every such service would write its own download, its own signature check, its own storage, its own repair and its own update rule, each with its own bugs, and an operator would have one way to install services and a different way per service to install what they read. The package's own `assets/` folder does not fit either, since it changes only with the service's version and is signed by the service's publisher.

Content packages give all of these one mechanism. A publisher signs a content package as it signs a service. An operator names it in the deployment as it names a service. NoXerve checks it, keeps its files as content-addressed chunks, and shows each installed package to the services that accept its kind as a read-only folder. The service reads files and learns of changes through events, and never fetches, verifies or stores a package itself.

Content raises the stakes of an update system. A skill can steer what a harness does, and a firmware for the wrong board can brick a device that no update can then reach. So beyond the package rules every service already has, this design closes, without a clock, freeze, mix-and-match, wrong software, fast-forward, endless data and replay to the wrong device, the attacks that the TUF and Uptane papers name ([Trust](#trust)). It also gives a flashing service a sequence in which a device always keeps an image that boots ([Firmware](#firmware-for-a-flashing-service)).

## Who owns what

| Mechanism | Owner |
|---|---|
| the format, the manifest and the packer's checks | NoXerve, in `noxerve-pkg` and `cargo noxerve` |
| checking signatures, delegations, epoch heads, snapshots and revocation before anything is parsed | the host, in the one check it runs for every package (rules H3 and S1 in [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)) |
| parsing the manifest and the file tree, matching them to a consumer's declaration, asking the witnesses, passing heads and pause records to peers, which worker keeps which chunk, pins and collection | NoXerve, in each worker of the consuming group (rules S1, W1 and M1) |
| the bytes of chunks on a node | the node's chunk store, plain files under the node's `state` root, which each worker's NoXerve names and its host writes, with nothing that runs for the store |
| the folder a worker sees, and the switch between versions | NoXerve's `Spaces`, the one owner of a worker's file operations ([architecture.md](architecture.md#storage-spaces)) |
| which content packages are installed, for which services and which devices | the service manager, through the deployment; NoxSystem is one |
| what the files mean, and what to do with them, flashing included | the consuming service |
| signing epoch heads | the witness keys that the trust set names, wherever their holders keep them |

A service never fetches, verifies, pins or unpacks a content package, and the service manager never reads one's files.

## The package

A content package is the same reproducible zstd tar as a service's package, with the same digest and the same signature file ([packages.md](packages.md#layout)). Its manifest has a `[content]` table in place of `[service]`, and the package has no component, no interfaces, no laws and no state. The files are not inside the tar. The manifest names the root of a Merkle tree of file entries, and the tree and the files travel as content-addressed chunks beside the package.

The packer reads a folder of this shape.

```text
manifest.toml    what the content is: its id, version, release, kind, fields and fetch classes
files/...        the files, which the packer cuts into chunks
```

`cargo noxerve pack` cuts every file under `files/` into chunks ([Chunks](#chunks)), builds the file tree over them, and writes the tree's root and the total length into the manifest. It then writes three things. The first is `<id>-<version>.nox`, whose tar holds `manifest.toml` alone. The second, with `--sign`, is `<id>-<version>.nox.sig`, the usual 132 bytes. The third is the **chunk folder** `<id>-<version>.chunks/`, which holds every chunk and every object of the tree by its hash. Any folder, URL or node can serve the chunk folder, because each piece of it is checked against its hash and its signed length.

### The file tree

The file tree is a Merkle tree of directories and files. A **directory object** lists its entries in order of name, each with its name, whether it is a file or a directory, and the hash and length of the entry's object. A **file entry** gives the file's size, its fetch class, and its chunks in order, each as the hash and the length of its uncompressed bytes. Each object is named by the BLAKE3 hash of its bytes, and the **root** is the hash of the top directory object.

So one signature covers every byte. The signature names the digest of the tar, the tar holds the manifest, the manifest names the root and the total length, each directory object names the objects below it with their lengths, and each file entry names its chunks with theirs. A worker checks the signature over a few kilobytes before it fetches anything, fetches only the directory objects on the paths it opens, and checks each object and chunk when it arrives and again when it is read, so a service is only ever handed bytes that the publisher signed. The same packing gives the same root and the same chunks on every machine.

This one object, the signed manifest with its root, is at once what names the version, the anchor of every check, the base that deltas are taken against, the index that lazy fetch reads and the root that collection keeps.

### The manifest

```toml
[content]
id = "org.example.skills.review"     # reverse-DNS; lowercase letters, digits, . - _
name = "Code review"
version = "1.4.0"                    # for people; semantic version
release = 12                         # release counter; grows with every release of this id
description = "Reviews a change against the house rules."
kind = "skill"
kind-version = "1.2.0"               # the version of the skill format these files follow
root = "6f1c...e2"                   # written by the packer
length = 834698                      # every byte of the files; written by the packer
files = 3                            # written by the packer

[fetch]                              # fetch classes by path pattern; default "required"
"examples/**" = "background"

[fields]                             # defined by the kind; NoXerve reads none of it
triggers = ["review", "pull request"]
```

| Key | Required | Means |
|---|---|---|
| `[content] id` | yes | the package's reverse-DNS id, one path segment by the rule of [model.md](model.md#the-nodes-file-tree-design); it names the package's folder |
| `[content] name`, `description` | no | for people, as for a service |
| `[content] version` | yes | the package's semantic version, for people and for the version rules of [packages.md](packages.md#evolution) |
| `[content] release` | yes | the **release counter**, an integer that grows with every release of this id; rollback protection compares it, never the version |
| `[content] kind` | yes | the kind of content, one path segment such as `skill`, `asset-pack` or `firmware`; a service accepts content by kind |
| `[content] kind-version` | yes | the semantic version of the kind's format that the files follow, which a consumer's range is matched against |
| `[content] root`, `length`, `files` | yes, written by the packer | the hash of the file tree's root, the total length of the files, and their number |
| `[fetch]` | no | the fetch class of the files that each pattern matches, the first match winning; the packer writes each file's class into its entry ([Fetch classes](#fetch-classes)) |
| `[fields]` | no | a table whose keys and values the kind defines, such as the devices a firmware fits; NoXerve checks only that it is TOML and passes it to the consumer unread |

The signature covers the digest of the tar, and the tar holds exactly this manifest, so the signature covers the id, the kind, the version, the release counter, the fields that state a device fit, the root and the length together. A valid signature for one name, kind or device can then never pass for another.

Unknown keys are refused, as in every manifest. A manifest with `[content]` has no `[service]`, `[library]`, `component`, `[interfaces]`, `[laws]`, `[access]`, `[state]`, `[holds]`, `[needs]`, `[storage]`, `[capabilities]`, `[workers]` or `[limits]`, so nothing in it can ask for code to run or for anything to be granted. A path in the tree is a sequence of non-empty segments with no `.` or `..` segment, no NUL, and no two paths that differ only in case, so one package means one tree on every system. There are no symbolic links, hard links, permissions or executable bits.

**Versions.** A later release of an id has a larger `release`, and its `version` may not go down. `cargo noxerve pack --previous` refuses a release that removes or renames a file, or moves `kind-version` to another compatibility class, without a new major version. A change of `kind` is a different package, with its own id. A content package has no API level, since it calls nothing, and its `kind-version` plays that part between it and the services that read it. Keeping the release counter apart from the version lets a publisher roll back on purpose, by releasing an old version's files again under a new counter.

**Enforced by:** `cargo noxerve pack` and the package store's install check, which refuse a `[content]` manifest with any other table, a path that breaks the rule above, a release counter that does not grow, and a tree whose root or length does not match the manifest (planned).

## Trust

Content packages pass every check a service's package passes ([packages.md](packages.md#signatures-and-revocation), [protocol.md, sections 8.7 to 8.9](protocol.md#87-signatures)). A host checks the signature, the trust set and the revocation list over the raw bytes before NoXerve parses the manifest or anything is fetched, fails closed, and checks again before it mounts a package for a worker that starts. A development host may allow unsigned content as it allows unsigned services, by an explicit choice of the program.

Signatures, a revocation list and growing versions stop arbitrary installation and tampering with one package, but they leave five attacks open. A node with no clock cannot tell that it is being shown an old state (freeze). Nothing binds the set of versions that existed together (mix-and-match). A valid signature can be for the wrong name, kind or device (wrong software). A leaked key can sign a huge version that then blocks every honest one (fast-forward). And an object fetched before it is checked can be endless. The five rules below close them. Each reuses what NoXerve has where it can.

| Rule | Closes | Builds on | New |
|---|---|---|---|
| [Scoped delegations](#scoped-delegations) | wrong software, and how far a leaked key reaches | threshold keys, the trust set's roles, the planned limits on publishers | the delegation record and its scope by name and kind |
| [The epoch head](#the-epoch-head) | freeze, a stale revocation list | the revocation list's epoch and its rule of never going back; threshold keys | the head, its witnesses and the nonce-bound co-signature |
| [Per-publisher snapshots](#per-publisher-snapshots) | mix-and-match | the deployment lock, which pins digests | the snapshot and its counter |
| [Key-scoped revocation](#key-scoped-revocation) | fast-forward | the revocation list, which already revokes keys | revoking a key from a counter on, and resetting the floors it set |
| [Signed lengths and caps](#signed-lengths-and-caps) | endless data | the 132-byte signature, fetched first; the blob's 16 MiB item limit | a signed length on every reference, and caps on everything fetched before it is checked |

### Scoped delegations

The trust set names a **root key**, a [threshold key](packages.md#threshold-keys) that its holders keep offline. The root signs **delegation records**, each of which gives a set of publisher keys, with a threshold of its own, the right to sign one kind of content under some name prefixes, such as `skill` under `org.example.skills.`. A delegation does not pass its right on unless it says so. A host admits a content package only if its signer holds a delegation, through every link of the chain, for the package's kind and for a prefix of its id. A delegation is withdrawn by a new delegation record from the root without it.

So a key delegated for skills signs no firmware and no service, and a key that leaks can sign only within its prefixes. The same records are how the planned limits on publishers ([roadmap.md](roadmap.md#m3-declarative-install)) are to scope the service ids each publisher may sign, so services' packages and content packages share one mechanism. By default a service accepts a kind only from the publishers delegated for that kind. The trust set may also give one consuming service a narrower list of its own for a kind, such as a stricter set of firmware vendors for one flashing service, and neither a package nor a consumer's manifest can add a publisher. The root key itself rotates by a new root record, signed by the thresholds of both the old and the new root, and a host walks at most a fixed number of such records in one go.

**Enforced by:** the host's package check, extended to walk the delegation chain and to refuse a signer outside its scope, with test vectors for a key that signs outside its prefix and outside its kind (planned).

### The epoch head

Freeze cannot be stopped by expiry, since nothing in NoXerve reads a clock to decide, so freshness counts in epochs instead. An **epoch head** is a small record of fixed size that names the **trust epoch** `E`, the hash of the revocation list at `E`, and the Merkle root of every publisher's [snapshot](#per-publisher-snapshots) head at `E`. A **witness set**, named in the trust set by the root, signs it, `k` of its `n` keys together. A witness signs epoch `E` only if `E` is the previous epoch plus one and it holds every object the head names, so no head is accepted before it was widely seen.

- **Never back.** A host never accepts a head with a lower epoch than one it has verified, as it never accepts an older revocation list today. A new node gets its first head with its trust set, from the program that embeds the host, so it starts with a floor and not from nothing.
- **Gossip.** Each worker's NoXerve passes the highest head it holds to its peers (planned, as a new field under the next envelope version). A single honest contact is then enough to defeat freeze, and only a node cut off from every honest peer can be frozen, which no design can prevent.
- **Staleness in epochs.** A host's revocation list and snapshots are stale when they are older than those that the highest head it has seen names. A worker on a stale host fetches what that head names before it installs anything, and a policy may refuse to act at more than `Δ` epochs behind, never more than some number of seconds.
- **Nonce-bound co-signature.** Before a worker installs a content package, and before a flashing service starts a flash, the worker's NoXerve sends the witnesses a fresh nonce, drawn from its host's entropy, and needs `k` signatures over the current head and that nonce, which the host checks. Any `k` witnesses will do, so no one witness is a server that installs wait for. The answer proves that the head was current when the worker asked, with no clock involved.

This extends the existing rules. Today a host that cannot get a newer revocation list goes on with the newest it holds, and nothing waits for a list. That stays true for running what is installed. What changes is that installing content, and flashing, now wait for `k` witnesses to answer, and that a host which has seen a newer head no longer installs on an older list. A worker asks the witnesses again when an event says it may help, such as a newer head from a peer, a witness that enters the view or a link that opens, never on a timer, and no count of ticks decides whether to accept.

**Enforced by:** a Stateright model in `noxerve-check` of heads, gossip and nonce-bound co-signatures, with planted bugs such as a host that takes a lower epoch and a witness that signs a gap, and test vectors for the head (planned).

### Per-publisher snapshots

Each publisher signs a **snapshot** of what it stands behind, for each content id it may sign, which lists the releases it still offers, each with its version, release counter and manifest digest. A snapshot carries a **snapshot counter** that grows with every snapshot of that publisher. The epoch head commits to every publisher's newest snapshot, so a head names one set of releases that existed together. Splitting snapshots by publisher keeps each one small, whatever the number of publishers.

A deployment pins either an epoch head or the hash of its lock, which covers the digests of every package it resolved, and a host installs a set of content packages only if that pin admits all of them together. A host also keeps, for each id, the highest release counter that a valid snapshot has shown it, as its **floor**, and refuses a release below the lowest counter that the publisher's newest snapshot still offers. Dependencies, where a kind has them, are read only from signed manifests, never from index data that a peer supplies.

**Enforced by:** the host's install check, with test vectors for a set of releases that no head admitted together and for a release below the floor (planned).

### Key-scoped revocation

A leaked publisher key can sign a snapshot with a huge counter, after which every honest snapshot looks old. So a revocation list may revoke a key from a counter on, "key `K` is void for snapshot counters at least `C`", besides revoking a digest or a whole key as it does today. A host that accepts such an entry resets every floor that a snapshot of `K` at or above `C` set, back to the last value that a valid key signed. Revoking a whole key is the case `C = 0`. The list stays complete and ordered by its epoch, and is signed by a revocation key, as now; this is a planned new form of its entries.

**Enforced by:** a property test in which a leaked key fast-forwards a floor and a revocation from its counter restores it, named `a_scoped_revocation_resets_the_floors_its_key_set` (planned), and test vectors for the new entry.

### Signed lengths and caps

Every reference carries a signed length, so a worker knows how much to fetch before it fetches it. The manifest names the tree's total length, each directory object the length of each object below it, and each file entry the uncompressed length of each chunk. A worker stops reading any object at its signed length, and stops decompressing a chunk at its signed length too. Objects fetched before anything checks them have caps that the protocol fixes, among them the signature file, the epoch head, the chain of root records, a delegation record, a snapshot, the revocation list and the tar of a manifest. A chunk is at most 256 KiB once uncompressed, and a package has at most a fixed number of chunks and files.

**Enforced by:** the fuzzers of `fuzz/`, extended to every new record, and a test that a source which sends more than a signed length is cut off at it (planned).

## Chunks

A content package's chunks differ from those of a `blob` state object today ([replication.md](replication.md#blob-coordination-free)), in four ways. These are planned changes to the `blob` mechanism, kept beside its current form, never a second mechanism.

- **Boundaries by content.** The packer cuts each file with FastCDC, the Gear hash with normalised chunking, at a minimum, average and maximum of about 16, 64 and 256 KiB, starting again at the start of each file. Today a blob's chunks are 1 MiB each, so its chunk list need not give lengths and a chunk's offset follows from its index. With boundaries by content, an edit moves only the chunks around it, where a fixed 1 MiB grid would change every chunk after an insertion. So the file entry lists each chunk with its length, which costs about 16,000 entries per GB, and the chunk list of a `blob` gains a second form that lists lengths, hashed under its own context. A very large pack may choose an average up to 256 KiB without any change to the format.
- **Compression per chunk.** Each chunk is compressed with zstd on its own, after it is cut, and is stored and sent compressed. Its hash is over the uncompressed bytes, so two copies of the same bytes are one chunk whatever compressed them, and a receiver decompresses at most the chunk's signed length before it checks the hash. Today a blob's items are sent as they are. Publishers should not compress files before packing, since compressed inputs share no chunks.
- **Deltas as chunk sets.** Moving to a new release fetches only the chunks of its tree that the node does not already hold, from any package or version. No publisher builds a patch for each pair of versions, and a chunk that is missing is simply fetched. Prebuilt binary deltas are left out for now.
- **Bytes on the node, once.** The chunks of content live in the node's chunk store ([below](#one-chunk-store-per-node)), not in each worker's data directory.

What stays is everything that decides. Placement picks each file's replica set, workers pin, pull and repair as the `blob` protocol says, every chunk is checked on arrival and on every read, and a 64 KiB chunk travels as one piece on the link's bulk queue.

**Enforced by:** the blob tests, extended to chunk lists that give lengths and to compressed items, and a test that the packer gives the same root on every system for the same files (planned).

### One chunk store per node

Two services that accept the same pack, on the same node, keep its chunks once, and so do two versions of a skill that share chunks. The chunks of content sit in `state/store/chunks/`, in the node's tree beside the package store, rather than in each worker's data directory, where two consumers of one pack on a node would keep two copies.

Workers on a node already share files and nothing else ([architecture.md](architecture.md#what-workers-on-a-node-share)), so a shared store of plain files adds no process, no lock and no point that all workers pass through. It is the `Storage` under each worker's `BlobStore`, for content chunks, in place of the worker's private directory. Pins, replica sets and repair stay with each group's `blob` object, which still decides which worker must keep which chunk. Only where the bytes are changes.

- **Writing.** A worker's NoXerve checks a chunk against its hash and asks its host to write it as a whole file, atomically, at `state/store/chunks/<hash>`, as the host writes every file. A chunk's name is its hash, so two workers that write the same chunk at once write the same bytes, and either write is the result. No lock is needed.
- **Holding.** A worker that keeps a chunk holds a hard link to it in its own folder of the node's tree, through a link operation that the host's storage interface is to gain. The link count is the number of workers on the node that keep the chunk, kept by the file system itself.
- **Removing.** A worker that collects a chunk removes its own link, and removes the store's entry once the entry's link count is one. If another worker links the chunk at the same moment, the bytes survive under that link, and the entry is written again by the next worker to need it.
- **Reading.** Every read is checked against the chunk's hash, as every blob read is, so a damaged file in the store is found, dropped and fetched again.

**Enforced by:** a test with many workers on one node that write, link and collect the same chunks at once, in which no kept chunk is ever lost and none outlives its last link, named `the_node_chunk_store_keeps_exactly_what_some_worker_keeps` (planned).

## The consumer's declaration

A service that reads content declares each kind it accepts in its manifest, under `[accepts.<kind>]`, with the range of the kind's format versions that it reads.

```toml
[accepts.skill]
kind-versions = "^1"        # Cargo's requirement syntax; matched against each package's kind-version
replicas = 3                # optional; workers that keep each chunk, default [workers].replicas
```

| Key | Default | Means |
|---|---|---|
| `kind-versions` | required | the format versions it reads, as a semantic version requirement; a package outside it is not mounted for this service |
| `replicas` | `[workers].replicas` | how many workers of the group keep each chunk durably, as the `replicas` of a `blob` |

The declaration says what the service reads, never where it comes from, who publishes it or which node holds it. A service that declares `[accepts]` exports the platform's `content` interface ([below](#the-events-a-service-sees)), and the packer refuses one that does not, so no service can come to depend on polling its folders. Both the folder and the export are items of the API level that introduces them, and the packer refuses `[accepts]` in a package whose `min-level` is below it ([packages.md](packages.md#api-levels)).

**Enforced by:** `cargo noxerve pack`, which refuses `[accepts]` without the `content` export or below its level (planned).

## Fetch classes

Which files a worker must hold before a version appears is the publisher's to say, file by file, in the signed tree, since it changes how the service behaves. There are three classes.

| Class | Fetched | Before the switch |
|---|---|---|
| `required` (the default) | as soon as the package is installed | every chunk is on the node |
| `background` | right after the switch | no |
| `on-demand` | when a worker first opens the file | no |

A version becomes switchable on a node only once every chunk of its required files is in the node's chunk store, so a service never sees a required file it cannot read. A worker that opens or reads a background or on-demand file whose chunks are not yet on the node gets the error `would-block` at once, which means "not yet available", and the fetch starts. A read never hangs on the network, and never fails with an input or output error for a file that is only late. Once the file is on the node, NoXerve calls `content.fetched` ([below](#the-events-a-service-sees)), so the service learns it without polling. A service must not assume that a background or on-demand file is present.

**Enforced by:** a property test over `Spaces` in which no read of a required file ever waits and a read of an absent file fails at once with `would-block`, followed by one `fetched`, named `absent_files_read_as_not_yet_available` (planned).

## Install and removal

Installing a content package is a change to the deployment, like installing a service. The deployment names the package and its version, and the lock pins its digest ([packages.md](packages.md#planned)).

```toml
# deployment.toml (planned format)
[content."org.example.skills.review"]
version = "1.4.0"
for = ["org.example.harness"]     # optional; by default every service that accepts its kind
```

The deployment never names a node for content, and need not name a consuming service. By default a package reaches every service of the root cluster that accepts its kind, at a matching `kind-version`, and that trusts its publisher for that kind. `for` narrows that set and never widens it. The deployment names one version of a package id at a time, so a service sees at most one version of each package. Content meant for particular devices also names them ([Firmware](#firmware-for-a-flashing-service)).

**Convergence.** Each worker of a consuming group compares the content packages that the current epoch of the deployment names for its service with those it has mounted, and moves one step closer by itself, with no control plane, as the deployment's reconciliation does for workers ([foundations.md](foundations.md#17-behaviours-of-the-whole)). It compares again at each event that changes either side, such as a new epoch of the deployment, a chunk that arrives, a new epoch head or a change of the view, never on a timer. One step is one of the following, for one package.

1. **Check.** The 132-byte signature and the tar come from the package's sources, the same sources a deployment gives for any package (a URL, a folder or another node; which part fetches them is an [open question](#open-questions)). The worker's NoXerve asks the witnesses for a nonce-bound co-signature of the current epoch head, and the host checks the signature, the delegation, the snapshot, the revocation list and that co-signature ([Trust](#trust)). NoXerve then parses the manifest, inside WebAssembly, and checks it against the service's `[accepts]`. A refusal is reported in the service manager's status with its reason, and the step is not taken again until the deployment, the trust set or the epoch head changes.
2. **Fetch.** The worker fetches the directory objects of the tree and the chunks of its required files that its node lacks, from the group's replica sets and from the package's chunk folder, and the workers that placement picks for each chunk keep it, as a `blob`'s replica set does. A worker that fails midway leaves what it fetched in the node's chunk store for the next one.
3. **Root.** Every worker of the group records the package as a root while the deployment names it ([Collection](#collection)), and pins its chunks under that root.
4. **Mount.** Once the required files are on its node, the worker's `Spaces` mounts the package's folder ([below](#the-mount-and-the-switch)), NoXerve calls the service's `content.changed`, and the background files start to arrive.

**Removal** runs the same steps backwards. When the current epoch stops naming a package for a service, its folder goes from that service's mounts in one switch, and `content.changed` reports the set without it. Calls and open descriptors that still read the old folder go on reading it until they end. Its chunks are collected by the rule below. Uninstalling the consuming service drops its roots.

**Enforced by:** the homeostasis law of the deployment, with a test that the content mounted on every worker reaches what the current epoch names for its service and then changes nothing, under loss, crashes and a changing view, named `content_reconciliation_reaches_the_deployment` (planned).

## Collection

This rule is unverified, and needs a model check before it is built.

- **Roots for the whole group.** A chunk may be dropped only when no root anywhere in the group references it, where the roots are the packages that the deployment names for the group's service, read at a committed epoch of the deployment's replicated record, never one worker's view of it. A package being installed holds a root from the moment its check passes, so collection cannot race an install.
- **Kept for `G` epochs.** A package stays a root for the last `G` epochs of the deployment that named it, so a rollback, and a deployment still under way, find its chunks kept. With `G = 2` this keeps the current and the previous epoch, the same roots that keep a service's package in the node's store ([packages.md](packages.md#layout)). `G` is a count of deployment epochs, never ticks or seconds.
- **Repair follows the roots.** The `blob` repair of a group stops copying a chunk that no root references, so a dropped chunk is not brought back by a replica that has not yet heard of the drop.
- **Then the node.** A worker that may drop a chunk removes its link to it in the node's chunk store, and the chunk goes from the node with the last link ([above](#one-chunk-store-per-node)).

This replaces, for content, the grace period counted in ticks that a `blob` uses today, which the [hardening list](security.md#hardening-list) already marks to move to pin versions.

**Enforced by:** not yet enforced. A Stateright model in `noxerve-check` of roots, epochs, repair and collection across workers, with planted bugs such as a worker that drops a chunk on its own view and a repair that copies an unreferenced chunk, is planned before any of it is built.

## The mount and the switch

A worker sees each content package mounted for its service as a read-only folder.

```text
/content/<kind>/<id>/      one folder per package of that kind, holding its file tree
```

`/content` exists only for a service that declares `[accepts]`, and `/content/<kind>` only for a kind it declares. The folder is a file space like the others ([packages.md](packages.md#storage-fixed-places-not-arbitrary-paths)). A component reads it through `wasi:filesystem` and `std::fs`, every change fails with `read-only`, and its size counts against no space of the service. The SDK generates an accessor for each declared kind, as for the other spaces ([sdk.md](sdk.md#storage)).

Behind the folder is a backend of `Spaces` over the same `Backend` trait as the local, memory and replicated backends. Its tree is the signed file tree, and its files are read from the node's chunk store, each chunk checked against its hash. The bytes move between storage and the links in the host, at keys NoXerve names (rule M1), and never pass through the service's memory until it reads them. NoXerve checks the chunk hashes inside WebAssembly, as it checks every hash over public data, unless the `crypto-placement` benchmark shows a need to move them to the host (rule H4). On Linux such a move could read content through a composefs image over the chunk store with fs-verity required, so the kernel checks every page and identical files share the page cache, with each file's fs-verity digest in its signed entry.

**The switch is atomic.** When a version replaces another, `Spaces` replaces the tree behind `/content/<kind>/<id>/` in one step between two file operations, and only once the new version is switchable. Each call into a worker, the call that delivers an event included, resolves paths under `/content` in the set of trees that was mounted when the call began. A descriptor keeps the tree it was opened in until it is closed, and so does every file and folder opened through it. A worker therefore sees the old folder or the new one, never a mix. A call reads one version from start to end. A task that spans many calls, such as a match that loads its map over an hour, opens the package's folder once and opens every file through that descriptor, and keeps its version until it closes it. An old tree stays readable while any call or descriptor uses it, and stays a root for that worker until then.

**Enforced by:** a property test over `Spaces` with random calls, descriptors and switches, in which every read returns bytes of the version its call or descriptor began with, named `a_call_reads_one_version_of_a_package` (planned); and the blob tests, which check every chunk against its hash on arrival and on every read.

## The events a service sees

A service that accepts content exports the platform interface `content`, which NoXerve calls in the worker. It is planned at the API level that introduces content packages.

```wit
interface content {
    use types.{payload};

    record package {
        id: string,
        version: string,
        release: u64,
        kind-version: string,
        digest: string,       // blake3:<hex>
        publisher: string,    // the publisher key, hex
        fields: payload,      // the manifest's [fields], as a NoxDataType value
    }

    // the whole set of packages of this kind now mounted, after a change
    changed: func(kind: string, packages: list<package>);

    // files of a mounted package that are now on the node
    fetched: func(kind: string, id: string, digest: string, paths: list<string>);
}

// imported by a service that accepts content
interface content-check {
    enum refusal { revoked, paused, stale, unreachable }

    // a nonce-bound co-signature of the current head, the revocation list and the pause record
    fresh: func(digest: string) -> result<_, refusal>;
}
```

NoXerve calls `changed` once for each declared kind after the worker's `start`, with every package mounted, and again after every switch, new package or removal of that kind. Each call carries the whole set for its kind, never a difference, so a repeated call changes nothing and a worker that restarts learns everything from its first call. The call runs after the switch, so what it reads under `/content` is the set it names. NoXerve calls `fetched` when background or on-demand files of a mounted version have arrived on the node, naming the version by its digest so that a late call about a replaced version is recognised. A worker never polls its folders to learn of a change, and needs no timer to do so.

These events are calls from the worker's own NoXerve, so nothing about them travels between workers and nothing is lost in between. What must survive is the deployment, in the service manager's replicated state, and the chunks, in the group's replica sets. The events only report them, as rule S6 asks ([primitives.md](primitives.md#event)).

**Enforced by:** the WIT, through whose exports alone NoXerve enters a service (design principle 7); the packer's refusal of `[accepts]` without the export (planned); and a test that `changed` reports the mounted set after each switch and at start, named `content_events_report_the_mounted_set` (planned).

## Revocation and pauses

**Revocation.** A revocation list revokes a content package by its digest, its publisher's key, or that key from a counter on ([Key-scoped revocation](#key-scoped-revocation)). When a host accepts a list that revokes a mounted package, NoXerve removes the folder from new calls at once, makes every further read through a descriptor of it fail with `denied`, calls `changed` with the set without it, and drops its roots. A revoked package is never mounted again under that list or a later one that still revokes it.

**Pauses.** A **pause record** halts work that has not started yet, without revoking anything. It is a small signed record, complete like a revocation list, ordered by a counter of its own and signed by a pause key that the trust set names, which lists the package ids, digests or deployments that are paused. Workers pass the newest pause record to their peers as they pass epoch heads, and the witnesses' nonce-bound co-signature also names the newest pause record they hold, so a worker that asks before acting learns of a pause the moment one witness quorum has it. The platform refuses an install that a pause covers. A service that is about to act on content, such as a flasher about to write a device, calls `content-check.fresh` with the package's digest. Its NoXerve then asks the witnesses for a nonce-bound co-signature and answers `ok` only if the current head, the revocation list it names and the newest pause record all admit the package. A newer pause record without the entry ends the pause.

**Enforced by:** the host's install check and a test that a revocation takes a package out of every worker's mounts, named `a_revoked_package_is_unmounted` (planned); and test vectors for the pause record (planned).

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

The root delegates `skill` under `org.example.skills.` to a team's key. The team publishes `org.example.skills.review`, with every file `required` but its examples, and lists it in its snapshot. The operator adds the skill to the deployment. Every worker of the harness checks it, its node fetches the chunks it lacks, and each worker mounts `/content/skill/org.example.skills.review/` and gets `changed("skill", [...])` with the skill's `triggers` in `fields`. The harness reads `SKILL.md` when a request matches, and runs `tools/lint.wasm` in its own sandbox. When the team publishes 1.5.0 and the operator moves the deployment to it, a request that is under way finishes on 1.4.0, the next one reads 1.5.0, and the harness hears of the change from `changed`. Only the chunks that changed move, and a node that also runs a second harness keeps them once.

### Asset packs for a game engine

A game server service simulates the zones of a world, each zone on the workers that placement picks for its key. Its maps, meshes and sounds are asset packs of tens of gigabytes, which artists release apart from the server.

```toml
[accepts.asset-pack]
kind-versions = ">=2.1, <3"
```

```toml
# the pack's manifest
[content]
id = "org.example.world.northlands"
version = "7.2.0"
release = 31
kind = "asset-pack"
kind-version = "2.3.0"

[fetch]
"shared/**" = "required"
"zones/**" = "on-demand"

[fields]
engine = ">=4.0"
zones = ["fjord", "glacier", "harbour"]
```

Each chunk is kept by three workers of the game server's group, and the shared files are on every node with a worker before the pack appears. A worker that is to host the fjord zone opens its files, gets `would-block` for those not yet on its node, and starts the zone when `fetched` names them, so no node holds every zone unless it hosts every zone. A zone that starts opens the pack's folder once and loads through that descriptor, so a match keeps one version of the assets for its whole length, and a new version reaches the next match. Since chunks are cut by content, a release that edits one texture moves that texture's chunks only. The server checks `engine` itself, since NoXerve reads no field.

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

[holds.device]
scope = "machine"                 # one holder on each node, which flashes that node's devices

[state.flashes]
kind = "register"                 # the phase journal, keyed by (device, manifest digest)

[laws]
"example:flash/flasher@1.0.0#flash" = { law = "once", effect-key = "job" }
"example:flash/flasher@1.0.0#status" = "read-only"
```

The firmware kind defines these fields.

```toml
# a firmware's manifest
[content]
id = "com.acme.sensor.firmware"
version = "2.4.1"
release = 58
kind = "firmware"
kind-version = "1.0.0"

[fields]
compatible = ["acme-sensor-v2", "acme-sensor-v3"]   # exact hardware ids; no wildcards
security-version = 7                                # the anti-rollback value, apart from version and release
provides = { "fw.app" = "2.4.1" }
depends = { "bootloader.min" = "3" }

[fields.install]
strategy = "ab"                    # "ab", or "overwrite" for a device with one slot
max-boot-attempts = 3
confirm = ["app-running", "update-peer-reachable"]   # checks the device runs itself
```

| Field | Means |
|---|---|
| `compatible` | the hardware ids the image fits, matched exactly on the device |
| `security-version` | an integer that grows only with security fixes; the device's floor is compared with it, never with `version` or `release` |
| `provides`, `depends` | key-value statements of what the image gives and what the device must already run, such as a bootloader version or the exact digest a delta was taken against |
| `components` | for a device with several images, one entry per image with its slot, its file and what it requires of the others, so they update as one |
| `install.strategy` | whether the device has an inactive slot to write, or one slot that must be staged first |
| `install.max-boot-attempts` | how many tentative boots the device makes before it falls back |
| `install.confirm` | the checks the device runs on itself before it confirms the new image, none of which may need one particular server |

**Two-sided agreement.** For firmware the deployment names the devices, by their device ids, and its lock pins the manifest digest; a firmware deployment that names no device is refused. The package states the hardware it fits, signed with the rest of its manifest. The device runs the image only if both hold, and before and after a flash it returns a report signed with its own device key and bound to a nonce the flasher sent, naming the image it runs, its `security-version` floor and its slots. The deployment assigns and the package states fit, and needing both stops a valid image, or a valid assignment, from being replayed to another device.

**The flash's key.** `flash(job)` is `once`, with `job` as its effect key, and a job names the device and the manifest digest, never a version, so a release signed again under the same version cannot ride an approval already given. NoXerve takes each key once across retries, copies of the call and crashes ([protocol.md, section 9.11](protocol.md#911-effect-records)). The call itself only checks the job and writes it into the phase journal, `state.flashes`, as planned. The worker that holds its node's `device` hold then carries the job through the phases below, writing each phase into the journal before it starts the next, so a crash or a new holder resumes from the last phase written and never starts over. A retry of `flash` answers with the outcome already taken, and `status` reads the journal.

**The steps.** The flasher takes these steps for each job.

1. **Plan.** It asks the device for its signed report, and refuses unless the device's hardware id is in `compatible`, the device meets `depends`, `security-version` is at least the device's floor, the deployment names this device, no pause or revocation covers the package or the deployment, and the witnesses co-signed the current head for this flash.
2. **Verify.** The host already checked the manifest's signature, and each chunk of the image is checked as it is read, so the whole image is verified before the first byte is written.
3. **Write the inactive slot only,** never the slot the device runs. The journal records the last chunk written, so a resumed job goes on from there. A device with one slot is written only after the whole image is staged and verified.
4. **Read back.** The flasher reads the slot back and checks its digest against the signed file entry.
5. **Switch tentatively.** One write sets the new slot to boot with `max-boot-attempts` tries.
6. **Confirm on the device.** The device runs `confirm` on itself and marks the new slot good, with no server needed. If it cannot confirm within its tries, the bootloader falls back to the old slot by itself.
7. **Raise the floor,** only after confirmation, and only to the lowest `security-version` among the slots the device keeps bootable, so a working older image stays a way back until a security fix requires otherwise.
8. **Report.** The device's signed report, with the image it runs, goes to the flasher's state, and a failure halts the service manager's rollout of the firmware to further devices.

A rollback by an operator is an ordinary flash of an older release that still meets the floor. The previous slot stays as it is until the new image is confirmed, and nothing is fetched into it while the current one is unconfirmed.

**What the flasher never does.** It never writes bytes to a device before the whole image is verified, so no streaming into a slot from the network. It never makes confirmation depend on reaching a server, which would turn a network outage into a rollback across the fleet. And it never flashes a device that the deployment did not name.

## What this does not do

- **It runs no content.** The host never loads, links or starts a file of a content package; code is the consumer's to run in its own sandbox, or a service of its own ([above](#the-host-never-runs-content)).
- **It reads no meaning.** NoXerve knows a kind by its name and its format version only, and never reads `[fields]` or the files. Matching a firmware to a device, an asset pack to an engine or a skill to a request is the consuming service's work.
- **It names no node.** Neither a content package, nor a consumer's declaration, nor the deployment says where content is stored. Placement picks each chunk's replica set, and a node fetches what its workers need ([decisions.md](decisions.md#what-noxerve-does-not-build)).
- **It is not writable.** Content is published, never edited in place. Files that the workers of a service write and share belong in a replicated file space, and a folder that people keep in step with a node's directory is a declaration in the deployment, which a service manager applies through the kernel `sync` interface ([architecture.md](architecture.md#kernel-world-kernel-worker)); neither is a files service ([decisions.md](decisions.md#what-noxerve-does-not-build)).
- **It adds no registry and no clock.** Packages and chunk folders are plain files that any URL, folder or node can serve, freshness counts in epochs, and no record expires.
- **It builds no patches.** A delta is the chunks a node lacks. Binary deltas between two versions are left out.
- **It keeps no device logic.** Flashing, a device's own checks and recovering a device are the flashing service's.

## Open questions

- **The witnesses.** How many keys the witness set has, its threshold `k`, how often the trust epoch advances, and the staleness bound `Δ`. Also whether the witnesses sign the head as one threshold key, with FROST's two rounds, or as `k` separate keys, which suits a co-signature over a fresh nonce better, and who keeps witness keys online so that installs and flashes are not held up.
- **The new records together.** The delegation, epoch head, snapshot, key-scoped revocation and pause records count epochs where the TUF and Uptane papers use expiry dates. Each is built from proven parts, but they are not proven as a whole, and need a model check together.
- **Which part checks content.** Rule H3 places in the host the checks of code before it loads, and a content package holds no code. This design still checks content packages in the host, in the one check it runs for every package, so that one owner checks every signature, delegation and revocation. Checking them in NoXerve instead, by rule W1, would keep the walk of delegations, epoch heads and snapshots inside WebAssembly, at the cost of a second checker beside the host's.
- **Collection.** The rule of [Collection](#collection) is unverified, as said there, and `G` is open.
- **The path from outside sources.** Which part fetches the tar and the chunk folder from a URL or a folder outside the root cluster, each worker through its host's network capability or the service manager, and whether a single file that bundles a package, its signature and its chunk folder is needed for machines that install offline.
- **Hard links on every system.** The node's chunk store counts its holders by hard links. NTFS allows at most 1,024 links to a file, and some file systems none; a store on those needs a count of its own.
- **What dedup reveals.** A shared store lets a worker learn, from how fast a chunk arrives, whether another service on its node already holds it. Whether that matters for some kinds, and whether such a kind should keep its chunks apart.
- **Small devices.** A device that cannot check a whole image relies on its flasher to check it, and keeps only its device key, its counters and one signature and one hash check per install. Such devices trust the deployment more, so how much higher their deployment threshold should be.
- **A switch for the whole group.** Each worker switches on its own, so for a moment two workers of one group may serve two versions. Whether a service may ask for one switch for its whole group, at one epoch, as a group moves to a new API level together ([packages.md](packages.md#api-levels)).
- **A schema for a kind.** Whether a consumer may name a WIT record type for its kind's `[fields]`, checked at install, as typed state plans for state ([primitives.md](primitives.md#state)).
- **Names of kinds.** Kinds are short names such as `skill`, shared by every service that accepts them, and delegations scope them. Whether kinds need reverse-DNS names, so that two unrelated services cannot mean different things by one kind.
- **Limits.** Whether a consumer declares the most content of a kind it takes, as a space declares its size, and what happens to a package past it.
