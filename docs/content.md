# Content packages

Status: planned. None of this is built.

Terms, boundaries, versions and owners are defined in [model.md](model.md).

A **content package** is a signed `.nox` package with no component. It carries files that a service reads, such as the skills of a harness service, the asset packs of a game engine or the firmware images of a flashing service, and it is installed, versioned, signed, revoked, stored and removed the way a service's package is. This document owns the design. The package format it builds on is in [packages.md](packages.md), the blobs that hold its files in [replication.md](replication.md#blob-coordination-free), and the file spaces that show them to a service in [architecture.md](architecture.md#storage-spaces).

Everything here runs in the workers that read the content. Each worker's own NoXerve checks, fetches and mounts the packages its service accepts, and each worker keeps the chunks it reads in its own folders, so workers share no writable files. A mounted package is a read-only folder backed by blobs. Nothing of it runs per node, no server holds the content, and no clock decides whether a package is current.

Many users share one root cluster, so every content package installed belongs to one user, and its files are kept, served and counted for that user alone unless its publisher signed it as public ([Users and storage domains](#users-and-storage-domains)).

## The problem

Many services are engines for content that others write. A harness service runs skills that other people publish. A game server loads maps, meshes and sounds that artists ship on their own schedule. A flashing service writes firmware that a device vendor releases. In each case the content changes more often than the service, comes from other publishers than the service, and is often much larger than the service.

A service could fetch such files itself, from a URL, and keep them in `/data`. Then every such service would write its own download, its own signature check, its own storage, its own repair and its own update rule, each with its own bugs, and a user would have one way to install services and a different way per service to install what they read. The package's own `assets/` folder does not fit either, since it changes only with the service's version and is signed by the service's publisher.

Content packages give all of these one mechanism. A publisher signs a content package as it signs a service. A user names it in their deployment as they name a service. NoXerve checks it, keeps its files as content-addressed chunks, and shows each installed package to the services that accept its kind as a read-only folder. The service reads files and learns of changes through events, and never fetches, verifies or stores a package itself.

Content raises the stakes of an update system. A skill can steer what a harness does, and a firmware for the wrong board can brick a device that no update can then reach. So beyond the package rules every service already has, this design keeps a node from being held on an old state, from being given releases that never existed together, from taking a valid signature for the wrong name, kind or device, from being locked out by a leaked key that signs a huge counter, from reading endless data, and from replaying a valid image to the wrong device, all without a clock ([Trust](#trust)). It also gives a flashing service a sequence in which a device always keeps an image that boots ([Firmware](#firmware-for-a-flashing-service)).

## Who owns what

| Mechanism | Owner |
|---|---|
| the format, the manifest and the packer's checks | NoXerve, in `noxerve-pkg` and `cargo noxerve` |
| the signature, the trust set and the revocation list, over the raw bytes, before anything is parsed | the host, in the one check it runs for every package (rules H3 and S1 in [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)) |
| delegations, authority heads, snapshots, floors, key-scoped revocation, pauses and co-signatures | NoXerve, inside WebAssembly, in each worker of the consuming group (rule W1) |
| parsing the manifest and the file tree, matching them to a consumer's declaration, storage domains and credits, which worker keeps which chunk, pins and collection | NoXerve, in each worker of the consuming group (rules S1, W1 and M1) |
| the bytes of chunks on a node | each worker's own folders, under its service's `blob` object, at keys its NoXerve names and that its host writes; no other worker writes them |
| the folder a worker sees, and the switch between versions | NoXerve's `Spaces`, the one owner of a worker's file operations ([architecture.md](architecture.md#storage-spaces)) |
| which content packages are installed, by which user, for which services and which devices | the service manager, through each user's deployment; NoxSystem is one |
| what the files mean, and what to do with them, flashing included | the consuming service |
| co-signing authority heads, snapshots and users' deployment epochs as witnesses | the witness keys that the trust set names, if it names any |

A service never fetches, verifies, pins or unpacks a content package, and the service manager never reads one's files.

## The package

A content package is the same reproducible zstd tar as a service's package, with the same digest ([packages.md](packages.md#layout)). Its manifest has a `[content]` table in place of `[service]`, and the package has no component, no interfaces, no laws and no state. The files are not inside the tar. The manifest names the root of a Merkle tree of file entries, and the tree and the files travel as content-addressed chunks beside the package.

The packer reads a folder of this shape.

```text
manifest.toml    what the content is: its id, version, release, kind, fields and fetch classes
files/...        the files, which the packer cuts into chunks
```

`cargo noxerve pack` cuts every file under `files/` into chunks ([Chunks](#chunks)), builds the file tree over them, and writes the tree's root, the root object's length and the total length into the manifest. It then writes three things. The first is `<id>-<version>.nox`, whose tar holds `manifest.toml` alone. The second, with `--sign`, is `<id>-<version>.nox.sig`, the usual 132 bytes, signed under a context of its own for content ([Trust](#trust)). The third is the **chunk folder** `<id>-<version>.chunks/`, which holds every chunk and every object of the tree by its hash. Any folder, URL or node can serve the chunk folder of a public package, because each piece of it is checked against its hash and its signed length. A private package's chunk folder is its owner's to keep where only the owner's installs read it.

### The file tree

The file tree is a Merkle tree of directories and files. A **directory object** lists its entries in order of name, each with its name, whether it is a file or a directory, and the hash and length of the entry's object. A **file entry** gives the file's size, its fetch class, and its chunks in order, each as the hash and the length of its uncompressed bytes. Each object is named by the BLAKE3 hash of its bytes, derived with the context `noxerve 2026 content tree`, so that no object of a tree can pass for a chunk or for a blob's chunk list. The **root** is the hash of the top directory object. A chunk's hash is the BLAKE3 hash of its uncompressed bytes, as a `blob`'s chunk hash is.

So one signature covers every byte. The signature names the digest of the tar, the tar holds the manifest, the manifest names the root, the root object's length and the total length, each directory object names the objects below it with their lengths, and each file entry names its chunks with theirs. A worker checks the signature over a few kilobytes before it fetches anything, fetches only the directory objects on the paths it opens, and checks each object and chunk when it arrives and again when it is read, so a service is only ever handed bytes that the publisher signed. The same packing gives the same root and the same chunks on every machine.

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
public = false                       # default; true lets every user's install share its chunks
root = "6f1c...e2"                   # written by the packer
root-length = 412                    # the root object's length; written by the packer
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
| `[content] public` | no, default `false` | whether the publisher offers the package to every user, so that its chunks keep one key for all of them ([Users and storage domains](#users-and-storage-domains)) |
| `[content] root`, `root-length`, `length`, `files` | yes, written by the packer | the hash of the file tree's root, the length of the root object, the total length of the files, and their number |
| `[fetch]` | no | the fetch class of the files that each pattern matches, the first match winning; the packer writes each file's class into its entry ([Fetch classes](#fetch-classes)) |
| `[fields]` | no | a table whose keys and values the kind defines, such as the devices a firmware fits; NoXerve checks only that it is TOML and passes it to the consumer unread |

The signature covers the digest of the tar, and the tar holds exactly this manifest, so the signature covers the id, the kind, the version, the release counter, whether the package is public, the fields that state a device fit, the root and the lengths together. A valid signature for one name, kind or device can then never pass for another.

Unknown keys are refused, as in every manifest. A manifest with `[content]` has no `[service]`, `[library]`, `component`, `[interfaces]`, `[laws]`, `[access]`, `[state]`, `[holds]`, `[needs]`, `[storage]`, `[capabilities]`, `[workers]` or `[limits]`, so nothing in it can ask for code to run or for anything to be granted. A path in the tree is a sequence of non-empty segments with no `.` or `..` segment, no NUL, and no two paths that differ only in case, so one package means one tree on every system. There are no symbolic links, hard links, permissions or executable bits.

**Versions.** A later release of an id has a larger `release`, and its `version` may not go down. `cargo noxerve pack --previous` refuses a release that removes or renames a file, or moves `kind-version` to another compatibility class, without a new major version. A change of `kind` is a different package, with its own id. A content package has no API level, since it calls nothing, and its `kind-version` plays that part between it and the services that read it. Keeping the release counter apart from the version lets a publisher roll back on purpose, by releasing an old version's files again under a new counter ([the floor](#snapshots-and-the-floor)).

**Enforced by:** `cargo noxerve pack`, which refuses a `[content]` manifest with any other table and a path that breaks the rule above, and, with `--previous`, a release counter that does not grow; and NoXerve's install check, which refuses the same manifests and a tree whose root or lengths do not match the manifest, and which takes any release the current snapshot lists, an older one included (planned).

## Trust

The check is split in two, by the rule that places code outside WebAssembly only when it must be there.

- **The host's check.** The host checks the signature, the trust set and the revocation list over the raw bytes of the tar and its signature file, as it does for every package, and fails closed ([packages.md](packages.md#signatures-and-revocation), [protocol.md, sections 8.7 to 8.9](protocol.md#87-signatures)). It parses no TOML and reads no manifest. A content package's signature is made under a signing context of its own, and the host admits a package under that context only if a key of the trust set's `content-publishers` role signed it, and a service's package only if a key of `publishers` did. So a key trusted for skills can never sign a service, a service's key can never sign content, and the host never loads content as code. The host applies the entries of a revocation list that name a digest or a whole key, as today, and leaves the entries that revoke a key from a counter on to NoXerve, since it reads no counter. It checks again before it mounts a package for a worker that starts. A development host may allow unsigned content as it allows unsigned services, by an explicit choice of the program.
- **NoXerve's check.** Everything past that is NoXerve's, inside WebAssembly, in each worker that installs or mounts the package. It checks that a delegation covers the signer for the package's kind and id, the publisher's snapshot and the floor of the id, the key-scoped entries of the revocation list, the pause record, and the witnesses' co-signature of the user's deployment epoch. A package that the host admitted and that NoXerve refuses is never mounted.

Signatures, a revocation list and growing versions stop arbitrary installation and tampering with one package, but they leave five attacks open. A node with no clock cannot tell that it is being shown an old state (freeze). Nothing binds the set of releases that existed together (mix-and-match). A valid signature can be for the wrong name, kind or device (wrong software). A leaked key can sign a huge counter that then blocks every honest release (fast-forward). And an object fetched before it is checked can be endless. The rules below close them. Each reuses what NoXerve has where it can.

| Rule | Closes | Builds on | New |
|---|---|---|---|
| [Scoped delegations](#scoped-delegations) | wrong software, and how far a leaked key reaches | threshold keys, the trust set's roles, the planned limits on publishers | the `content-publishers` role, the delegation key and the delegation set |
| [Witnesses and the authority head](#witnesses-and-the-authority-head) | freeze, a stale revocation list, a replayed delegation | the revocation list's epoch and its rule of never going back; eviction on a proof | the authority head, its witnesses and the co-signature of a user's deployment epoch |
| [Snapshots and the floor](#snapshots-and-the-floor) | mix-and-match, and going back to an older release | the deployment lock, which pins digests | the snapshot, its counter and the floor |
| [Key-scoped revocation](#key-scoped-revocation) | fast-forward | the revocation list, which already revokes keys | revoking a key past a pinned snapshot |
| [Signed lengths and caps](#signed-lengths-and-caps) | endless data | the 132-byte signature, fetched first; the blob's 16 MiB item limit | a signed length on every reference, and caps on everything fetched before it is checked |

The trust set gains four roles for content, each a [threshold key](packages.md#threshold-keys) or a single key like every trust root, but for the witnesses, which are always separate keys ([below](#witnesses-and-the-authority-head)). `content-publishers` lists the keys that may sign content packages, `delegators` names the **delegation key** that scopes them, `witnesses` names the **witness set**, if the cluster has one, and `pausers` names the **pause key**. Like every role, each is trusted only where it is listed.

### Scoped delegations

The delegation key's holders keep it offline. It signs the **delegation set**, a complete list of delegations ordered by a **delegation counter** that grows with every set, as a revocation list is ordered by its epoch. Each delegation gives one or more keys of the `content-publishers` role the right to sign one kind of content under some name prefixes, such as `skill` under `org.example.skills.`. A delegation names only keys of that role and passes nothing on, so the host's role check and the delegation set agree on every key. A key may hold several delegations, which overlap freely. Its rights are their union, and NoXerve admits a content package if any delegation of the newest set it holds covers the package's kind and a prefix of its id. A key that no delegation names signs nothing that NoXerve admits. A delegation is withdrawn by a newer set without it. A worker never takes a set with a lower counter than one it holds, and the authority head names the hash of the current set ([below](#witnesses-and-the-authority-head)), so replaying an old set, or one record of it, cannot bring a withdrawn key back.

So a key delegated for skills signs no firmware and no service, and a key that leaks can sign only within its prefixes. The same records are how the planned limits on publishers ([roadmap.md](roadmap.md#m3-declarative-install)) are to scope the service ids each publisher may sign. By default a service accepts a kind only from the keys delegated for that kind. The trust set may also give one consuming service a narrower list of its own for a kind, such as a stricter set of firmware vendors for one flashing service, and neither a package nor a consumer's manifest can add a key. The delegation key itself rotates as any trust root does, through the trust set.

**Enforced by:** the host's role check, with a test that a `content-publishers` key cannot sign a service and a `publishers` key cannot sign content; and NoXerve's install check, which refuses a signer that no delegation covers or a set older than one it holds, with test vectors for a key that signs outside its prefix, outside its kind, and under a replayed set (planned).

### Witnesses and the authority head

Freeze cannot be stopped by expiry, since nothing in NoXerve reads a clock to decide, so freshness counts in counters instead. A cluster may name a witness set in its trust set, or none. With witnesses it is defended against freeze as below. Without them it runs in gossip mode, which defends less, as its paragraph says.

**The authority head.** An **authority head** is a small record of fixed size that names its **head counter** `h` and the hashes of the revocation list, the delegation set and the pause record current at `h`. These change rarely, and no publisher's release and no user's deployment passes through the head, so neither publishers nor users wait for one another and no single sequence orders their changes. Any witness proposes the next head when it holds an authority record newer than its last head names. The witness set signs a head with `k` of its `n` keys, each witness with a key of its own, never one threshold key, so that every signature names the witness that made it.

- **One head per counter.** A witness signs head `h` only if `h` is the last head counter it signed plus one and it holds every record the head names. It signs at most one head of each counter, and co-signs only against the newest head it has signed. Two heads of one counter signed by one witness key are a proof against that witness, and evict it as any proof does ([foundations.md](foundations.md#17-behaviours-of-the-whole)).
- **What the bound gives.** The trust set refuses a witness set unless `2k > n`. Two heads of one counter that both gather `k` signatures then share at least `2k − n` witnesses, each of which signed both and is proved to have lied. So while fewer than `2k − n` witnesses lie, no two heads of one counter both verify, and when that many or more lie together, two heads can both verify, but every witness in their overlap is caught and evicted by the first worker that sees both. Liveness needs `k` witnesses that answer, so up to `n − k` may be lost or silent.
- **Never back.** A worker never accepts a head with a lower counter than one it has verified, as a host never accepts an older revocation list. A new node gets its first head with its trust set, from the program that embeds the host, so it starts with a floor and not from nothing.
- **Gossip.** Each worker's NoXerve passes the highest head it holds, and the newest snapshot of each publisher it holds, to its peers (planned, as a new field under the next envelope version). A single honest contact is then enough to show a worker that it is behind.

**Snapshots are witnessed one by one.** Each publisher's snapshot ([below](#snapshots-and-the-floor)) is a sequence of its own, and the witnesses co-sign each one, `k` of them, under the same rule of at most one per counter. A witness refuses to co-sign a snapshot whose counter is not above the newest it has co-signed for that publisher and id. So a publisher's release needs that publisher's snapshot and nothing of any other publisher's.

**The co-signature of a deployment epoch.** Each user has a deployment record of their own, signed and versioned by that user (see users.md). When a user commits an epoch of their deployment that adds or changes content, the commit asks the witnesses to co-sign the hash of that epoch, together with the head and the snapshot of each publisher the epoch uses. The hash of a new epoch has never been signed before, so it serves as the fresh value that proves the head and snapshots were current when the epoch was committed. A witness co-signs each user's epochs on their own, in any order across users, so one user's commit never waits on another's and no round trip to the witnesses sits in a chain that users share. The co-signature is stored with the epoch, and every worker verifies it when it reads the epoch, so there is one co-signature per committed epoch of one user, never one per worker or per package.

**What waits, and what never does.** With witnesses, committing a user's deployment epoch that adds or changes content waits for `k` of them to answer, within the deadline of the call that commits, and fails with `unreachable` when that deadline passes. Nothing else waits on witnesses. A worker that mounts a package installed at a committed epoch needs only that epoch's co-signature, which it verifies with no message, so running content, restarting a worker, and starting a new or replacement worker never wait for a witness and never need the newest head. A newer head bears only on new installs, at a later epoch, and a revocation reaches installed content through the revocation list, as below. So an outage of more than `n − k` witnesses stops new content installs, and the flashes they would assign, and nothing else, until enough witnesses answer again. The commit is tried again when an event says it may help, such as an answer from a witness or a link to one that opens, never on a timer.

**Gossip mode.** A cluster whose trust set names no witnesses has no authority heads and no co-signatures. Each worker then takes as current the newest snapshot, revocation list, delegation set and pause record that it has received by gossip and verified, each signed by a valid key of its role, so an install accepts the newest release it has heard of. The highest counter a worker has heard of is the highest among records it has verified itself, computed again after every revocation, never a number that a peer only names, so no peer can push a worker out of range by naming `2^64 − 1`. A worker refuses new installs while the records it holds are more than `Δ` counters behind that highest. Gossip mode defends less against freeze than witnesses do. An attacker who controls every link of a worker can pin it on old records, and it then installs an old release with no way to know, where a witness quorum would refuse to co-sign. It is meant for clusters that trust their links and peers enough to take that risk.

**Enforced by:** a Stateright model in `noxerve-check` of heads, snapshots, gossip and the co-signatures of users' deployment epochs, with planted bugs such as a worker that takes a lower head, a witness that signs a gap, a witness that signs two heads of one counter, a witness set with `2k ≤ n`, and a new worker that waits for a witness; and test vectors for the head and the co-signature (planned).

### Snapshots and the floor

Each publisher signs a **snapshot** of what it stands behind, for each content id it may sign, which lists the releases it still offers, each with its version, release counter and manifest digest. A snapshot carries a **snapshot counter** that grows with every snapshot of that publisher for that id, also across a change of the publisher's key. A publisher's newest snapshot that a valid key signed, and that the witnesses co-signed where the cluster has them, is its **current snapshot**.

**One floor rule.** The **floor** of an id is the lowest release counter that the current snapshot still offers for it, and a new install, at a new epoch of a user's deployment, takes a release only if the current snapshot lists it. So a user may roll back to any release the current snapshot still lists, and the install check allows it. The floor is computed from the current snapshot, never kept as a running maximum, so it moves only when the current snapshot does. A publisher that forbids going back to a release drops it from its next snapshot, and rolls back past its own floor only by releasing old files again under a new, larger counter.

**Releases a snapshot drops.** A snapshot governs new installs, never what is installed. A release that a newer snapshot drops stays mounted wherever a user's committed epoch names it, and new and replacement workers of that epoch mount it too, so a group is never split between workers that mount it and workers that do not. It goes when that user's deployment moves to an epoch without it. Only a revocation takes an installed release away ([Revocation and pauses](#revocation-and-pauses)).

A deployment's lock pins the digest of every package it resolved, and its co-signature names the snapshots it used, so a worker installs a set of content packages only if those snapshots list all of them together. Dependencies, where a kind has them, are read only from signed manifests, never from index data that a peer supplies.

**Enforced by:** NoXerve's install check, with test vectors for a set of releases that no snapshot listed together, for a release below the floor, for a rollback to a release still listed, and for a release that the current snapshot dropped, which installs nowhere new and stays mounted where it was (planned).

### Key-scoped revocation

A leaked publisher key can sign a snapshot or a release with a huge counter, even `2^64 − 1`, after which every honest one looks old. So a revocation list may revoke a key past a point, besides revoking a digest or a whole key as it does today. Such an entry names the key `K`, the hash and counter of `K`'s last valid snapshot for an id, and a release counter `R`. From then on the only snapshot of `K` that a worker accepts for that id is the pinned one, and the only releases of `K` it accepts are those the pinned snapshot lists below `R`. Every other snapshot or release `K` signed, at any counter, is void. NoXerve applies the entry, in every mode. In gossip mode, too, no snapshot of `K` other than the pinned one, and no release at or above `R`, is ever taken, whatever a peer sends.

- **The floor afterwards.** A worker computes the current snapshot and the floor again from what is left, so the floor returns to what the pinned snapshot sets. It never goes below the release that each user's deployment last installed for that id, since that release was admitted when it was installed. A release that a void snapshot dropped stays dropped, since withdrawing a release only narrows what installs.
- **Every snapshot dropped.** Revoking a whole key, or pinning no snapshot, leaves the id with no current snapshot. Nothing of that id installs anew until a valid key's snapshot arrives, and what each user installed stays mounted as above.
- **The honest publisher.** The publisher signs its next snapshot with a new key of the `content-publishers` role, delegated in a newer set, and gives it the counter after the pinned one, never a counter above the leaked one, so no leaked counter can block an id for good.
- **Witnesses.** A witness that accepts such an entry drops its record of the snapshot counters it co-signed for that publisher and id above the pinned one, so that it can co-sign the honest snapshot at the next counter.

The list stays complete and ordered by its epoch, and is signed by a revocation key, as now. The new entry comes with a new format version of the list. A host or a worker that meets a version it does not know takes no newer list and refuses new installs until it is updated, and keeps running what is installed.

**Enforced by:** a property test in which a leaked key fast-forwards both counters to their largest value and signs low counters too, and a revocation past a pinned snapshot restores the floor, keeps each user's installed release, and lets the next honest snapshot in, in both modes, named `a_scoped_revocation_resets_the_floors_its_key_set` (planned), and test vectors for the new entry and the list's format version.

### Signed lengths and caps

Every reference carries a signed length, so a worker knows how much to fetch before it fetches it. The manifest names the root object's length and the total length, each directory object the length of each object below it, and each file entry the uncompressed length of each chunk. A worker stops reading any object at its signed length. A chunk is sent compressed, as exactly one zstd frame, with no skippable frames and no dictionary, whose declared content size is the chunk's signed length. A worker reads at most zstd's compression bound for that length before the frame must end, and stops decompressing at the signed length, so neither the compressed nor the decompressed bytes of a chunk can run past what its signer stated. Objects fetched before anything checks them have caps that the protocol fixes, among them the signature file, the authority head, a snapshot, the delegation set, the revocation list, the pause record and the tar of a manifest. A chunk is at most 256 KiB once uncompressed, and a package has at most a fixed number of chunks and files.

**Enforced by:** the fuzzers of `fuzz/`, extended to every new record and to chunk frames, and tests that a source which sends more than a signed length or the compression bound, or a skippable frame, is cut off (planned).

## Users and storage domains

Every content package installed belongs to one user, the user whose deployment names it (see users.md for users, owners and their deployments). Many users share one root cluster, and none can read, fill or learn about another's content through it.

- **Who it reaches.** By default a package reaches the services of its owner that accept its kind. `for` narrows that set, and a package reaches another user's service only if that user names it in their own deployment.
- **Storage domains.** A chunk and a tree object are stored and asked for by their **chunk key**, the BLAKE3 hash, derived with the context `noxerve 2026 content key`, of a tag byte, the domain and the object's hash. The domain of a private package, the default, is its owning user, with the tag byte 0, and the domain of a package that its publisher signed with `public = true` is the public domain, with the tag byte 1, so no user's name can ever give the public domain's keys. Directory objects carry their domain, as chunks do. So a private package's objects have keys that no other user's install shares, and only signed public packages have keys that every user's installs share. The name of the domain is to follow users.md.
- **No dedup across private domains.** Two users who install the same private package keep two copies, and a chunk that one user's package shares with another user's private package is stored twice. Dedup happens within one domain of one worker only, so no user can learn, from how fast a chunk arrives or whether a worker already holds it, what another user has installed. A content package's manifest is kept for each user that installs it, never once for all users in the node's package store, so the store does not reveal it either.
- **Serving.** A worker answers a request for an object only from a worker of its own user whose group holds a package with that object as a root ([Collection](#collection)). A public package's objects are served by the requesting user's own workers, or by a public mirror that administrators publish (see users.md), never by another user's workers. A refusal is answered exactly as absence is, so a request learns nothing from being refused. Knowing an object's hash, or its chunk key, is never enough to read it.
- **Credits.** The bytes of a user's chunks count against the credits that the user's budget hands each of their workers, the mechanism of users.md, never against a count for the whole node. A worker that would need more chunks than its credits allow refuses the install step, with the reason in the service manager's status.

**Enforced by:** a test in which two users install the same private package and share no chunk key, and a worker answers a request from another user's worker exactly as it answers for an object it lacks, named `a_private_chunk_is_served_only_to_its_domain` (planned); and the credit tests of users.md, extended to chunks (planned).

## Chunks

A content package's chunks differ from those of a `blob` state object today ([replication.md](replication.md#blob-coordination-free)), in four ways. These are planned changes to the `blob` mechanism, kept beside its current form, never a second mechanism.

- **Boundaries by content.** The packer cuts each file where a rolling hash of the last few dozen bytes meets a mask, with a stricter mask before the average size and a looser one after it, so that chunk sizes cluster near the average. The minimum, average and maximum are 16, 64 and 256 KiB, and cutting starts again at the start of each file. Today a blob's chunks are 1 MiB each, so its chunk list need not give lengths and a chunk's offset follows from its index. With boundaries by content, an edit moves only the chunks around it, where a fixed 1 MiB grid would change every chunk after an insertion. So the file entry lists each chunk with its length, which costs about 16,000 entries per GB, and the chunk list of a `blob` gains a second form that lists lengths, hashed under its own context. A very large pack may choose an average up to 128 KiB, still within the 256 KiB cap, without any change to the format.
- **Compression per chunk.** Each chunk is compressed with zstd on its own, after it is cut, and is stored and sent compressed ([Signed lengths and caps](#signed-lengths-and-caps)). Its hash is over the uncompressed bytes, so two copies of the same bytes are one chunk within a domain whatever compressed them. Today a blob's items are sent as they are. Publishers should not compress files before packing, since compressed inputs share no chunks.
- **Deltas as chunk sets.** Moving to a new release fetches only the chunks of its tree that the worker does not already hold in the same domain, from any package or version. No publisher builds a patch for each pair of versions, and a chunk that is missing is simply fetched. Prebuilt binary deltas are left out for now.
- **Bytes in each worker, once per domain.** A worker keeps each chunk it holds once, by its chunk key, however many of its packages and versions use it ([below](#chunks-in-each-workers-own-storage)).

What stays is everything that decides. **Placement picks each chunk's replica set** among the workers of the consuming group, on the chunk's key, with the group's `replicas` from its declaration. That is the one placement rule for content, for every chunk of every file. Workers pin, pull and repair as the `blob` protocol says, every chunk is checked on arrival and on every read, and a 64 KiB chunk travels as one piece on the link's bulk queue.

**Enforced by:** the blob tests, extended to chunk lists that give lengths and to compressed items, and a test that the packer gives the same root on every system for the same files (planned).

### Chunks in each worker's own storage

The chunks a worker holds sit in its own folders, under its service's `blob` object, as a `blob`'s chunks sit today, and only that worker writes them. Workers on a node share no writable files, so no store, lock or link is shared between them, and a worker that crashes leaves nothing that another worker must clean up. Within one worker, two packages or two versions of one domain that share a chunk keep it once, since a chunk is stored by its chunk key. Two workers on one node that both mount a package each keep its required chunks, which costs disk for every worker that reads it and keeps every worker's files its own.

- **Writing.** A worker's NoXerve checks a chunk against its hash and asks its host to write it as a whole file, atomically, at a key in the worker's own folder that NoXerve names (rule M1).
- **Holding.** A worker keeps a chunk while its service's group holds a package with that chunk as a root and placement puts the chunk on this worker, or while a mounted version of this worker needs it ([Collection](#collection)).
- **Removing.** A worker removes a chunk from its own folder once it no longer holds it by that rule, and touches no other worker's files.
- **Reading.** Every read is checked against the chunk's hash, as every blob read is, so a damaged file is found, dropped and fetched again.

**Enforced by:** the blob tests, which keep each worker's chunks in its own folder and check every chunk on arrival and on every read, extended to the roots of content packages (planned).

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
| `required` (the default) | as soon as the package is installed | every chunk is in the worker's storage |
| `background` | right after the switch | no |
| `on-demand` | when a worker first opens the file | no |

A version becomes switchable for a worker only once every chunk of its required files is in that worker's own storage, so a service never sees a required file it cannot read. A worker that opens or reads a background or on-demand file whose chunks the worker does not yet hold gets the error `would-block` at once, which means "not yet available", and the fetch starts. A read never hangs on the network, and never fails with an input or output error for a file that is only late. Once the worker holds the file, NoXerve calls `content.fetched` ([below](#the-events-a-service-sees)), so the service learns it without polling. A service must not assume that a background or on-demand file is present.

**Enforced by:** a property test over `Spaces` in which no read of a required file ever waits and a read of an absent file fails at once with `would-block`, followed by one `fetched`, named `absent_files_read_as_not_yet_available` (planned).

## Install and removal

Installing a content package is a change to a user's deployment, like installing a service. The deployment names the package and its version, and the lock pins its digest ([packages.md](packages.md#planned)).

```toml
# deployment.toml (planned format)
[content."org.example.skills.review"]
version = "1.4.0"
for = ["org.example.harness"]     # optional; by default every service of its owner that accepts its kind
```

The deployment never names a node for content, and need not name a consuming service. The user whose deployment names the package owns it ([Users and storage domains](#users-and-storage-domains)). By default it reaches every service of that user that accepts its kind, at a matching `kind-version`, and that trusts its publisher for that kind. `for` narrows that set and never widens it, and a package reaches another user's service only through that user's own entry. The deployment names one version of a package id at a time, so a service sees at most one version of each package. Content meant for particular devices also names them ([Firmware](#firmware-for-a-flashing-service)).

**Convergence.** Each worker of a consuming group compares the content packages that the current committed epoch of its user's deployment names for its service with those it has mounted, and moves one step closer by itself, with no control plane, as the deployment's reconciliation does for workers ([foundations.md](foundations.md#17-behaviours-of-the-whole)). It compares again at each event that changes either side, such as a new committed epoch of that deployment, a chunk that arrives, a newer head, snapshot or revocation list, or a change of the view, never on a timer. One step is one of the following, for one package.

1. **Check.** The 132-byte signature and the tar come from the package's sources, the same sources a deployment gives for any package (a URL, a folder or another node; which part fetches them is an [open question](#open-questions)). The host checks the signature, the trust set and the revocation list. NoXerve then checks the delegation, the key-scoped entries of the revocation list, and the co-signature of the user's deployment epoch, which the epoch carries, so no worker asks the witnesses itself. For a package that the epoch newly installs it also checks the snapshot, the floor and the pause record, and for one installed at that epoch already it needs nothing newer than the epoch's co-signature ([Trust](#trust)). It parses the manifest, inside WebAssembly, checks it against the service's `[accepts]`, and checks that the required chunks fit the worker's credits. A refusal is reported in the service manager's status with its reason, and the step is not taken again until the user's deployment, the trust set, the authority head or the worker's credits change.
2. **Fetch.** The worker fetches the directory objects of the tree and the chunks of its required files that it lacks, from the group's replica sets and from the package's chunk folder, and the workers that placement picks for each chunk keep it, as a `blob`'s replica set does. A worker that fails midway keeps what it fetched in its own folders, and goes on from there when it starts again.
3. **Root.** The package is a root of the group while a committed epoch of the user's deployment names it ([Collection](#collection)), and each worker pins the chunks it holds under that root.
4. **Mount.** Once it holds the required files, the worker's `Spaces` mounts the package's folder ([below](#the-mount-and-the-switch)), NoXerve calls the service's `content.changed`, and the background files start to arrive.

**Removal** runs the same steps backwards. When the current epoch stops naming a package for a service, its folder goes from that service's mounts in one switch, and `content.changed` reports the set without it. Calls and open descriptors that still read the old folder go on reading it until they end. Its chunks are collected by the rule below. Uninstalling the consuming service drops its roots.

**Enforced by:** the homeostasis law of the deployment, with a test that the content mounted on each worker of a group reaches what the current committed epoch of its user's deployment names for its service and then changes nothing, under loss, crashes and a changing view, named `content_reconciliation_reaches_the_deployment` (planned).

## Collection

This rule is unverified, and needs a model check before it is built.

- **Roots for the whole group.** A chunk may be dropped only when no root anywhere in the group references it, where the roots are the packages that the committed epochs of the user's deployment name for the group's service, never one worker's view of it. A package is a root only once a committed epoch names it, and a worker fetches nothing for a package before that, so collection cannot race an install.
- **Kept for `G` epochs.** A package stays a root for the last `G` epochs of its user's deployment that named it, so a rollback, and a deployment still under way, find its chunks kept. With `G = 2` this keeps the current and the previous epoch, the same roots that keep a service's package in the node's store ([packages.md](packages.md#layout)). `G` counts that user's epochs, never another user's, and never ticks or seconds.
- **Repair follows the roots.** The `blob` repair of a group stops copying a chunk that no root references, so a dropped chunk is not brought back by a replica that has not yet heard of the drop.
- **Then the worker.** A worker that may drop a chunk, and whose mounted versions no longer need it, removes it from its own folder ([above](#chunks-in-each-workers-own-storage)).

This replaces, for content, the grace period counted in ticks that a `blob` uses today, which the [hardening list](security.md#hardening-list) already marks to move to pin versions.

**Enforced by:** not yet enforced. A Stateright model in `noxerve-check` of roots, epochs, repair and collection across workers, with planted bugs such as a worker that drops a chunk on its own view and a repair that copies an unreferenced chunk, is planned before any of it is built.

## The mount and the switch

A worker sees each content package mounted for its service as a read-only folder.

```text
/content/<kind>/<id>/      one folder per package of that kind, holding its file tree
```

`/content` exists only for a service that declares `[accepts]`, and `/content/<kind>` only for a kind it declares. The folder is a file space like the others ([packages.md](packages.md#storage-fixed-places-not-arbitrary-paths)). A component reads it through `wasi:filesystem` and `std::fs`, every change fails with `read-only`, and its size counts against no space of the service. The SDK generates an accessor for each declared kind, as for the other spaces ([sdk.md](sdk.md#storage)).

Behind the folder is a backend of `Spaces` over the same `Backend` trait as the local and memory backends, read-only, with no file that another worker writes. Its tree is the signed file tree, and its files are read from the chunks in the worker's own storage, each chunk decompressed and checked against its hash. The bytes move between storage and the links in the host, at keys NoXerve names (rule M1), and never pass through the service's memory until it reads them. NoXerve checks the chunk hashes inside WebAssembly, as it checks every hash over public data, unless the `crypto-placement` benchmark shows a need to move them to the host (rule H4). On Linux such a move could read content through a composefs image over the worker's chunks with fs-verity required, so the kernel checks every page, with each file's fs-verity digest in its signed entry.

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

    // files of a mounted package that the worker now holds
    fetched: func(kind: string, id: string, digest: string, paths: list<string>);
}

// imported by a service that accepts content
interface content-check {
    enum refusal { revoked, paused, stale, unassigned }

    // whether the user's current deployment epoch, its co-signature and the newest records admit the package; no message
    fresh: func(digest: string) -> result<_, refusal>;
}
```

NoXerve calls `changed` once for each declared kind after the worker's `start`, with every package mounted, and again after every switch, new package or removal of that kind. Each call carries the whole set for its kind, never a difference, so a repeated call changes nothing and a worker that restarts learns everything from its first call. The call runs after the switch, so what it reads under `/content` is the set it names. NoXerve calls `fetched` when background or on-demand files of a mounted version have arrived in the worker's storage, naming the version by its digest so that a late call about a replaced version is recognised. A worker never polls its folders to learn of a change, and needs no timer to do so.

These events are calls from the worker's own NoXerve, so nothing about them travels between workers and nothing is lost in between. What must survive is each user's deployment, in its replicated record, and the chunks, in the group's replica sets. The events only report them, as rule S6 asks ([primitives.md](primitives.md#event)).

**Enforced by:** the WIT, through whose exports alone NoXerve enters a service (design principle 7); the packer's refusal of `[accepts]` without the export (planned); and a test that `changed` reports the mounted set after each switch and at start, named `content_events_report_the_mounted_set` (planned).

## Revocation and pauses

**Revocation.** A revocation list revokes a content package by its digest, its publisher's key, or that key from a counter on ([Key-scoped revocation](#key-scoped-revocation)). When a host accepts a list that revokes a mounted package, NoXerve removes the folder from new calls at once, makes every further read through a descriptor of it fail with `denied`, calls `changed` with the set without it, and drops its roots. A revoked package is never mounted again under that list or a later one that still revokes it.

**Pauses.** A **pause record** halts work that has not started yet, without revoking anything. It is a small signed record, complete like a revocation list, ordered by a counter of its own and signed by a pause key that the trust set names, which lists the package ids, digests or deployments that are paused. Workers pass the newest pause record to their peers as they pass authority heads, and every authority head names the pause record current at its counter, so a worker that holds a head learns of every pause before it. NoXerve refuses an install that a pause covers. A service that is about to act on content, such as a flasher about to write a device, calls `content-check.fresh` with the package's digest. Its NoXerve answers at once from what the worker holds, with no message. It answers `ok` only if the current committed epoch of the user's deployment names the package, that epoch's co-signature verifies where the cluster has witnesses, and the newest revocation list and pause record the worker holds admit the package and the deployment. Without witnesses, it also refuses while the worker's records are more than `Δ` counters behind, as gossip mode does. A newer pause record without the entry ends the pause.

**Enforced by:** the host's check, NoXerve's install check and a test that a revocation takes a package out of every worker's mounts, named `a_revoked_package_is_unmounted` (planned); and test vectors for the pause record (planned).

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

The delegation key delegates `skill` under `org.example.skills.` to a team's key. The team publishes `org.example.skills.review`, with every file `required` but its examples, and lists it in its snapshot. The user who runs the harness adds the skill to their deployment. Every worker of the harness checks it, the chunks it lacks are fetched, and each worker mounts `/content/skill/org.example.skills.review/` and gets `changed("skill", [...])` with the skill's `triggers` in `fields`. The harness reads `SKILL.md` when a request matches, and runs `tools/lint.wasm` in its own sandbox. When the team publishes 1.5.0 and the user moves the deployment to it, a request that is under way finishes on 1.4.0, the next one reads 1.5.0, and the harness hears of the change from `changed`. Only the chunks that changed move.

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

Each chunk is kept by three workers of the game server's group, and the shared files are on every node with a worker before the pack appears. A worker that is to host the fjord zone opens its files, gets `would-block` for those it does not hold yet, and starts the zone when `fetched` names them, so no worker holds every zone unless it hosts every zone. A zone that starts opens the pack's folder once and loads through that descriptor, so a match keeps one version of the assets for its whole length, and a new version reaches the next match. Since chunks are cut by content, a release that edits one texture moves that texture's chunks only. The server checks `engine` itself, since NoXerve reads no field.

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
kind = "register"                 # the phase journal, keyed by job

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
| `security-version` | an integer that grows only with security fixes; the device's security floor is compared with it, never with `version` or `release` |
| `provides`, `depends` | key-value statements of what the image gives and what the device must already run, such as a bootloader version or the exact digest a delta was taken against |
| `components` | for a device with several images, one entry per image with its slot, its file and what it requires of the others, so they update as one |
| `install.strategy` | whether the device has an inactive slot to write, or one slot that must be staged first |
| `install.max-boot-attempts` | how many tentative boots the device makes before it falls back |
| `install.confirm` | the checks the device runs on itself before it confirms the new image, none of which may need one particular server |

**Two-sided agreement.** For firmware the deployment names the devices, by their device ids, and its lock pins the manifest digest; a firmware deployment that names no device is refused. The package states the hardware it fits, signed with the rest of its manifest. The device runs the image only if both hold, and before and after a flash it returns a report signed with its own device key and bound to a nonce the flasher sent, naming the image it runs, its security floor and its slots. The deployment assigns and the package states fit, and needing both stops a valid image, or a valid assignment, from being replayed to another device.

**The flash's key.** `flash(job)` is `once`, with `job` as its effect key. A job names the device, the manifest digest and the epoch of the user's deployment that assigned the flash, never a version, so a release signed again under the same version cannot ride an approval already given, and flashing A, rolling back to B and flashing A again are three jobs. NoXerve takes each key once across retries, copies of the call and crashes ([protocol.md, section 9.11](protocol.md#911-effect-records)). The call itself only checks the job and writes it into the phase journal, `state.flashes`, as planned. The worker that holds its node's `device` hold then carries the job through the phases below, writing each phase into the journal before it starts the next, so a crash or a new holder resumes from the last phase written and never starts over. A retry of `flash` answers with the outcome already taken, and `status` reads the journal. The flasher removes a job's journal entry once the device's signed report shows the job's outcome and the user's deployment is `G` epochs past the job's ([Collection](#collection)), so the journal holds the jobs under way and the recent ones only. The effect record of the job's key is NoXerve's, and is kept and collected as section 9.11 of the protocol says, never by the service. Since a job may outlive its effect record, Plan below refuses any job that is not the device's current assignment.

**The steps.** The flasher takes these steps for each job.

1. **Plan.** It asks the device for its signed report, and refuses unless the job's epoch is the device's current assignment, the latest committed epoch of the user's deployment that assigns firmware to this device, the device's hardware id is in `compatible`, the device meets `depends`, `security-version` is at least the device's security floor, no pause or revocation covers the package or the deployment, and `content-check.fresh` answers `ok` for the package. So an old job cannot be replayed, even after its records are gone.
2. **Verify.** The host already checked the manifest's signature, and each chunk of the image is checked as it is read, so the whole image is verified before the first byte is written.
3. **Write the inactive slot only,** never the slot the device runs. The journal records the last chunk written, so a resumed job goes on from there. A device with one slot is written only after the whole image is staged and verified.
4. **Read back.** The flasher reads the slot back and checks its digest against the signed file entry.
5. **Switch tentatively.** One write sets the new slot to boot with `max-boot-attempts` tries.
6. **Confirm on the device.** The device runs `confirm` on itself and marks the new slot good, with no server needed. If it cannot confirm within its tries, the bootloader falls back to the old slot by itself.
7. **Raise the security floor,** only after confirmation, and only to the lowest `security-version` among the slots the device keeps bootable, so a working older image stays a way back until a security fix requires otherwise.
8. **Report.** The device's signed report, with the image it runs, goes to the flasher's state, and a failure halts the service manager's rollout of the firmware to further devices.

A job that resumes at any phase before the tentative switch first checks again that it is the device's current assignment and calls `content-check.fresh` again, and stops if either fails. A rollback by a user is an ordinary flash, under a new job, of an older release that the publisher's current snapshot still lists and whose `security-version` still meets the device's security floor. The previous slot stays as it is until the new image is confirmed, and nothing is fetched into it while the current one is unconfirmed.

**What the flasher never does.** It never writes bytes to a device before the whole image is verified, so no streaming into a slot from the network. It never makes confirmation depend on reaching a server, which would turn a network outage into a rollback across the fleet. And it never flashes a device that the deployment did not name.

## What this does not do

- **It runs no content.** The host never loads, links or starts a file of a content package; code is the consumer's to run in its own sandbox, or a service of its own ([above](#the-host-never-runs-content)).
- **It reads no meaning.** NoXerve knows a kind by its name and its format version only, and never reads `[fields]` or the files. Matching a firmware to a device, an asset pack to an engine or a skill to a request is the consuming service's work.
- **It names no node.** Neither a content package, nor a consumer's declaration, nor the deployment says where content is stored. Placement picks each chunk's replica set, and a node fetches what its workers need ([decisions.md](decisions.md#what-noxerve-does-not-build)).
- **It is not writable.** Content is published, never edited in place. Data that the workers of a service write and share belongs in its replicated state, which it declares, never in a shared writable folder, and NoXerve builds no files service ([decisions.md](decisions.md#what-noxerve-does-not-build)).
- **It adds no registry and no clock.** Packages and chunk folders are plain files that any URL, folder or node can serve, freshness counts in epochs, and no record expires. Witnesses are a quorum of keys, any `k` of which will do, never one server.
- **It builds no patches.** A delta is the chunks a worker lacks. Binary deltas between two versions are left out.
- **It keeps no device logic.** Flashing, a device's own checks and recovering a device are the flashing service's.

## Open questions

- **The witnesses.** How many keys a witness set has and its threshold `k`, within `2k > n`, how often the head counter advances, the bound `Δ` of gossip mode, and who keeps witness keys online so that installs are not held up.
- **The new records together.** The delegation set, the authority head, witnessed snapshots, key-scoped revocation, the co-signature of a user's deployment epoch and the pause record count epochs and counters where expiry dates would do it with a clock. Each is built from proven parts, but they are not proven as a whole, and need a model check together.
- **Collection.** The rule of [Collection](#collection) is unverified, as said there, and `G` is open.
- **Lazy fetch and collection.** On-demand files leave parts of a tree that no worker has fetched, while collection decides by roots, which name whole trees. Whether collection must fetch every directory object of a rooted tree to know which chunks it keeps, or whether roots can name chunks that no worker holds yet.
- **The cost of a read.** Every read decompresses its chunk and hashes it again. Whether a worker may keep a checked, decompressed chunk in memory for later reads within one call, and what that cache costs against the worker's memory limit.
- **The journal of a flash.** Recording the last chunk written costs one journal write per 64 KiB chunk, which for a large image is many writes of replicated state. Whether to record progress every so many chunks instead, at the cost of writing some chunks again after a crash.
- **Device keys.** How a device's key is enrolled, and by whom, so that its signed reports can be trusted from its first flash, and how a device that loses its key is enrolled again.
- **The path from outside sources.** Which part fetches the tar and the chunk folder from a URL or a folder outside the root cluster, each worker through its host's network capability or the service manager, and whether a single file that bundles a package, its signature and its chunk folder is needed for machines that install offline.
- **Small devices.** A device that cannot check a whole image relies on its flasher to check it, and keeps only its device key, its counters and one signature and one hash check per install. Such devices trust the deployment more, so how much higher their deployment threshold should be.
- **A switch for the whole group.** Each worker switches on its own, so for a moment two workers of one group may serve two versions. Whether a service may ask for one switch for its whole group, at one epoch, as a group moves to a new API level together ([packages.md](packages.md#api-levels)).
- **A schema for a kind.** Whether a consumer may name a WIT record type for its kind's `[fields]`, checked at install, as typed state plans for state ([primitives.md](primitives.md#state)).
- **Names of kinds.** Kinds are short names such as `skill`, shared by every service that accepts them, and delegations scope them. Whether kinds need reverse-DNS names, so that two unrelated services cannot mean different things by one kind.
- **Limits per consumer.** Besides each worker's credits, whether a consumer declares the most content of a kind it takes, as a space declares its size, and what happens to a package past it.
