# Content packages

Status: planned. None of this is built. The choices this design makes are listed under [Decisions](#decisions), each proposed, for the owner to decide.

Terms, boundaries, versions and owners are defined in [model.md](model.md).

A **content package** is a signed `.nox` package with no component. It carries files that a service reads, such as the skills of a harness service, the asset packs of a game engine or the firmware images of a flashing service, and it is installed, versioned, signed, revoked, stored and removed the way a service's package is. This document owns the design. The package format it builds on is in [packages.md](packages.md), the blobs that hold its files in [replication.md](replication.md#blob-coordination-free), and the file spaces that show them to a service in [architecture.md](architecture.md#storage-spaces).

Everything here runs in the workers that read the content. Each worker's own NoXerve checks, fetches and mounts the packages its service accepts, and each worker keeps the chunks it reads in its own folders, so workers share no writable files. A mounted package is a read-only folder backed by blobs. Nothing of it runs per node, no server holds the content, and no clock decides whether a package is current.

Many users share one root cluster, so every content package installed has one owning account, the user whose deployment names it, or the cluster for a shared service. Unless its publisher signed it as public, it lies in that account's compartment, and its files are kept and served there alone. Either way it is paid for by one pin of each installation that reads it, and a worker reads it only through a handle of kind `content` ([Accounts, compartments and handles](#accounts-compartments-and-handles)). Accounts, compartments, deployments, credits, administrators and owners are [users.md](users.md)'s, and handles are [handles.md](handles.md)'s; this document uses them and defines none of them again.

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
| parsing the manifest and the file tree, matching them to a consumer's declaration, compartments, store ids and charges, the `content` handles, which worker keeps which chunk, pins and collection | NoXerve, in each worker of the consuming group (rules S1, W1 and M1) |
| the bytes of chunks on a node | each worker's own folders, under its service's `blob` object, at keys its NoXerve names and that its host writes; no other worker writes them |
| the folder a worker sees, and the switch between versions | NoXerve's `Spaces`, the one owner of a worker's file operations ([architecture.md](architecture.md#storage-spaces)) |
| which content packages are installed, by which account, for which installations and which devices | the service manager, through each user's deployment, and through the cluster record for a shared service ([users.md](users.md#deployments-one-per-user)); NoxSystem is one |
| the content roles of the trust set, `content-publishers`, `delegators`, `witnesses` and `pausers` | the owners, k of n, as for every part of the trust set ([users.md](users.md#what-an-administrator-cannot-do)) |
| what the files mean, and what to do with them, flashing included | the consuming service |
| co-signing authority heads, snapshots and users' deployment epochs as witnesses | the witness keys that the trust set names, if it names any |

A service never fetches, verifies, pins or unpacks a content package, and the service manager never reads one's files.

## Decisions

Each item below is **proposed**, for the owner to decide. None is decided yet.

1. **A role of their own for content publishers.** Content packages are signed under a signing context of their own, by keys of the trust set's `content-publishers` role only, and the host admits a service's package only from a key of `publishers`, so no key signs both ([Trust](#trust)).
2. **Witnesses are optional, and the user names each epoch's cover.** A cluster may name a witness set, or run in gossip mode without one. With witnesses, a co-signature covers the content set of the epoch it signs, its triples of package digest, installation and device. Each epoch names its cover inside the content its user signs, either `fresh` or an earlier fresh epoch committed on the same deployment's chain, and an epoch with no triple names none. An epoch must say `fresh` exactly when it names a triple that the epoch before it did not, unless it is a rollback to the content section of an epoch kept within `G`, whose cover is fixed by that target. When the user signs any epoch but a rollback, they sign in the same act the rollback to the epoch before it, which the automatic rollback of a service's version commits, and `G` is at least 2. Every reader checks an epoch against its cover directly, and one step back for that rule. The snapshot, the floor and the pause record bind only the triples that a fresh epoch adds, at its own head, in gossip mode too with an added triple in place of a fresh epoch, and every other triple only by cover containment and the revocation list, so a rollback may bring back a release dropped or paused since, never a revoked one. Running, restarting and starting workers never wait for a witness, and neither does a rollback ([Witnesses and the authority head](#witnesses-and-the-authority-head)).
3. **The bound `2k > n`.** The trust set refuses a witness set of `n` keys with threshold `k` unless `2k > n`, so two heads of one counter that both verify convict every witness in their overlap.
4. **A scoped revocation pins the last valid snapshot and a release counter `R`.** A revocation list may revoke a key past a point, naming the key's last valid snapshot for an id and a release counter `R`. The floor then comes from that snapshot alone, and an installed release of the key that it does not list below `R` is revoked as a revoked digest is ([Key-scoped revocation](#key-scoped-revocation)).
5. **Chunks in each worker's own storage, each copy paid by one record.** Each worker keeps the chunks it holds in its own folders, as a `blob`'s chunks are kept, and no store, lock or link on a node is shared between workers ([Chunks in each worker's own storage](#chunks-in-each-workers-own-storage)). Payment follows users.md's rule for shared stored data, caller pays, with one sentence added there for copies held to mount, and every copy has exactly one payer record that stores what it charged and returns exactly that. An installed package is one pin of the consuming installation's ledger. The write of epoch `e`, made by one walking worker as a compare-and-set on the ledger's last-charged cell for a last charged epoch `l` below `e`, charges `R_e × size(kept after e) − R_l × size(kept after l)`, with `R_e` and `R_l` the declared `replicas` at the two epochs, so pins, unpins and a change of `R` are one formula, the install commits with that write, an epoch that a later one overtook never installs, and nothing waits on an earlier epoch's walk. A negative charge stays in the cell as credit owed, which workers take a step at a time. Each start that mounts the package first writes a copy record into its own row of the ledger, a third part of the row beside what came in and what was reserved, by a compare-and-set on that row, which charges one copy of every required object at its signed length, as the manifest fixes, and returns exactly that amount when the start drops the copy, after the tree's last call or descriptor. At a death, users.md's claimer takes the row's copy records with the row in the compare-and-set that closes it, so exactly one of the start and the claimer returns each, once. A start whose copy cannot be paid writes no record and does not mount, its status shows `quota` and travels in membership, placement picks it for no copy, and the starts already mounted go on. No holder count, shared counter or compare-and-set on a total exists, so nothing can make credit, and the price is that for each mounted package a ledger may pay up to `R` copies beyond the larger of `R` and the number of holders, and a chunk that two mounted packages share is paid once for each record that holds it. Only copies of background and on-demand chunks beyond `R`, made for demand, are the cluster's ([Who pays](#who-pays)).
6. **One owner and one handle by users.md's and handles.md's rules.** An installed content package is one object of the account whose record names it, kept in that account's compartment, or in `public` for a package signed as public, under store ids, pinned by each installation that reads it, and reached only through a handle of kind `content` that the worker's own NoXerve issues, revoked by the rule of revocation ([Accounts, compartments and handles](#accounts-compartments-and-handles)).
7. **Terms follow users.md and handles.md.** What earlier drafts called a storage domain is a compartment, a chunk key is a store id, a public mirror is a shared service, and the user who installs content is its owning account. The pause record names packages only, never an account.
8. **The `content` row of handles.md.** That row says that a `content` handle points to an installed content package, allows reads, has no coordinating operation, and is distributed from any node that holds the package by its digest. This design differs in three of those cells. Its target is one object of the owning account, pinned by each installation that reads it. Pinning and unpinning are coordinating, though only NoXerve does them, at a committed epoch, never through the handle. It is served only by the workers of the installations that pin it, or by a shared service for a public package, by store id in its compartment and for a valid handle ([How it is reached](#how-it-is-reached)). The proposal is that the whole row say so. handles.md is decided, so the row stays as it is until the owner decides.
9. **Witnesses learn nothing of what users install.** A co-signature covers only an epoch's hash and a head counter, so a witness learns that an account committed an epoch, and when, never what it names. The head names a Merkle root of the current snapshots, and the committing service manager stores inclusion proofs beside the epoch, built from the head's whole list of leaves. Workers pass snapshots only to the workers of their own account's installations ([Witnesses and the authority head](#witnesses-and-the-authority-head)).
10. **The cover closes users.md's gap in the epoch format.** users.md's epoch names its account, its number and two digests, and has no place for what covers its content. With the cover and a rollback's target inside the content the user signs, the co-signature, head and proofs stored beside the epoch where each verifies on its own, every digest stored there only a cache that readers compute again from kept content, and an epoch's content digest a hash over its sections' digests, so that the section kept before a cover verifies against the digest the cover names for the epoch before it, the epoch format needs no new field, and users.md says in one sentence how its content digest is made ([The co-signature of a deployment epoch](#witnesses-and-the-authority-head)).

## The package

A content package is the same reproducible zstd tar as a service's package, with the same digest ([packages.md](packages.md#layout)). Its manifest has a `[content]` table in place of `[service]`, and the package has no component, no interfaces, no laws and no state. The files are not inside the tar. The manifest names the root of a Merkle tree of file entries, and the tree and the files travel as content-addressed chunks beside the package.

The packer reads a folder of this shape.

```text
manifest.toml    what the content is, with its id, version, release, kind, fields and fetch classes
files/...        the files, which the packer cuts into chunks
```

`cargo noxerve pack` cuts every file under `files/` into chunks ([Chunks](#chunks)), builds the file tree over them, and writes the tree's root, the root object's length, the tree's length and number of objects, the total length and the number of files into the manifest. It then writes three things. The first is `<id>-<version>.nox`, whose tar holds `manifest.toml` alone. The second, with `--sign`, is `<id>-<version>.nox.sig`, the usual 132 bytes, signed under a context of its own for content ([Trust](#trust)). The third is the **chunk folder** `<id>-<version>.chunks/`, which holds every chunk and every object of the tree by its hash. Any folder, URL or node can serve the chunk folder of a public package, because each piece of it is checked against its hash and its signed length. A private package's chunk folder is its owner's to keep where only the owner's installs read it.

### The file tree

The file tree is a Merkle tree of directories and files. A **directory object** lists its entries in order of name, each with its name, whether it is a file or a directory, and the hash and length of the entry's object. A **file entry** gives the file's size, its fetch class, and its chunks in order, each as the hash and the length of its uncompressed bytes. Each object is named by the BLAKE3 hash of its bytes, derived with the context `noxerve 2026 content tree`, so that no tree object can pass for a chunk or for a blob's chunk list. Directory objects and file entries are together the **tree objects**. The **root** is the hash of the top directory object. A chunk's hash is the BLAKE3 hash of its uncompressed bytes, as a `blob`'s chunk hash is.

So one signature covers every byte. The signature names the digest of the tar, the tar holds the manifest, the manifest names the root, the root object's length, the length and number of the tree's objects, the total length and the number of files, each directory object names the objects below it with their lengths, and each file entry names its chunks with theirs. A worker checks the signature over a few kilobytes before it fetches anything. One worker of each consuming installation walks the whole tree once, when the package is installed ([Who pays](#who-pays)), and every worker that mounts the package then holds all its tree objects, which are small beside the chunks and bounded by `tree-length`. Each object and chunk is checked when it arrives and again when it is read, so a service is only ever handed bytes that the publisher signed. The same packing gives the same root and the same chunks on every machine.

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
public = false                       # default; true puts it in the public compartment, one store id for every account
root = "6f1c...e2"                   # written by the packer
root-length = 412                    # the root object's length; written by the packer
tree-length = 1290                   # every byte of the distinct tree objects; written by the packer
objects = 19                         # distinct tree objects and chunks; written by the packer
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
| `[content] public` | no, default `false` | whether the publisher offers the package to every user, so that it lies in the `public` compartment and its objects keep one store id for every account ([Accounts, compartments and handles](#accounts-compartments-and-handles)) |
| `[content] root`, `root-length`, `tree-length`, `objects`, `length`, `files` | yes, written by the packer | the hash of the file tree's root, the length of the root object, the total length of the distinct tree objects, the number of distinct tree objects and chunks, the total length of the files counted once for each path, and the number of paths that are files |
| `[fetch]` | no | the fetch class of the files that each pattern matches, the first match winning; the packer writes each file's class into its entry ([Fetch classes](#fetch-classes)) |
| `[fields]` | no | a table whose keys and values the kind defines, such as the devices a firmware fits; NoXerve checks only that it is TOML and passes it to the consumer unread |

The signature covers the digest of the tar, and the tar holds exactly this manifest, so the signature covers the id, the kind, the version, the release counter, whether the package is public, the fields that state a device fit, the root and the lengths together. A valid signature for one name, kind or device can then never pass for another.

Unknown keys are refused, as in every manifest. A manifest with `[content]` has no `[service]`, `[library]`, `component`, `[interfaces]`, `[laws]`, `[access]`, `[state]`, `[holds]`, `[needs]`, `[storage]`, `[capabilities]`, `[workers]` or `[limits]`, so nothing in it can ask for code to run or for anything to be granted. A path in the tree is a sequence of non-empty segments with no `.` or `..` segment, no NUL, and no two paths that differ only in case, so one package means one tree on every system. There are no symbolic links, hard links, permissions or executable bits.

**The walk.** The worker that walks a tree visits each distinct object once, by its hash, and keeps for each the number of paths that reach it, so a subtree that several paths share is fetched and checked once and still counted for every path. It refuses the package unless the walk ends with the distinct tree objects' lengths summing to `tree-length`, the distinct objects numbering `objects`, the file sizes, each counted for each of its paths, summing to `length`, the paths that are files numbering `files`, and each file's size equal to the sum of its chunks' lengths. Every count and sum is checked arithmetic, so an overflow refuses the package, and the walk stops and refuses it as soon as the paths that are files pass `files`, however many paths a shared subtree would multiply into. A tree deeper than a fixed number of levels, or a directory object with more than a fixed number of entries, both constants of the protocol, is refused when it is met, so a walk is bounded before it starts by `tree-length`, `objects` and those two caps.

**Versions.** A later release of an id has a larger `release`, and its `version` may not go down. `cargo noxerve pack --previous` refuses a release that removes or renames a file, or moves `kind-version` to another compatibility class, without a new major version. A change of `kind` is a different package, with its own id. A content package has no API level, since it calls nothing, and its `kind-version` plays that part between it and the services that read it. Keeping the release counter apart from the version lets a publisher roll back on purpose, by releasing an old version's files again under a new counter ([the floor](#snapshots-and-the-floor)).

**Enforced by:** `cargo noxerve pack`, which refuses a `[content]` manifest with any other table and a path that breaks the rule above, and, with `--previous`, a release counter that does not grow; and NoXerve's install check, which refuses the same manifests and a tree whose root, lengths or counts do not match the manifest by the walk above, or that breaks the caps on depth and entries, and which takes any release the current snapshot lists, an older one included (planned).

## Trust

The check is split in two, by the rule that places code outside WebAssembly only when it must be there.

- **The host's check.** The host checks the signature, the trust set and the revocation list over the raw bytes of the tar and its signature file, as it does for every package, and fails closed ([packages.md](packages.md#signatures-and-revocation), [protocol.md, sections 8.7 to 8.9](protocol.md#87-signatures)). It parses no TOML and reads no manifest. A content package's signature is made under a signing context of its own, and the host admits a package under that context only if a key of the trust set's `content-publishers` role signed it, and a service's package only if a key of `publishers` did. So a key trusted for skills can never sign a service, a service's key can never sign content, and the host never loads content as code. The host applies the entries of a revocation list that name a digest or a whole key, as today, and leaves the entries that revoke a key from a counter on to NoXerve, since it reads no counter. It checks again before it mounts a package for a worker that starts. A development host may allow unsigned content as it allows unsigned services, by an explicit choice of the program.
- **NoXerve's check.** Everything past that is NoXerve's, inside WebAssembly, in each worker that installs or mounts the package. It checks that a delegation covers the signer for the package's kind and id, the key-scoped entries of the revocation list, and the cover that the user's deployment epoch names, whose co-signature verifies by itself. The publisher's snapshot, the floor of the id and the pause record bind only the triples that the cover added, checked against the head of its co-signature, and every other triple only by the cover's containing it and by the revocation list. A package that the host admitted and that NoXerve refuses is never mounted.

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

**The authority head.** An **authority head** is a small record of fixed size that names its **head counter** `h`, the hashes of the revocation list, the delegation set and the pause record current at `h`, and the **snapshot root**, the root of a Merkle tree with one leaf for each publisher and content id, in their order, which holds the hash and counter of that publisher's current snapshot for that id. Any witness proposes the next head when it holds a record or a co-signed snapshot newer than its last head names, so a publisher waits only for the next head, never for another publisher, and no user's deployment passes through the head. The witness set signs a head with `k` of its `n` keys, each witness with a key of its own, never one threshold key, so that every signature names the witness that made it.

- **One head per counter.** A witness signs head `h` only if `h` is the last head counter it signed plus one and it holds every record the head names. It signs at most one head of each counter, and co-signs only against the newest head it has signed. Two heads of one counter signed by one witness key are a proof against that witness, and evict it as any proof does ([foundations.md](foundations.md#17-behaviours-of-the-whole)).
- **What the bound gives.** The trust set refuses a witness set unless `2k > n`. Two heads of one counter that both gather `k` signatures then share at least `2k − n` witnesses, each of which signed both and is proved to have lied. So while fewer than `2k − n` witnesses lie, no two heads of one counter both verify, and when that many or more lie together, two heads can both verify, but every witness in their overlap is caught and evicted by the first worker that sees both. Liveness needs `k` witnesses that answer, so up to `n − k` may be lost or silent.
- **Never back.** A worker never accepts a head with a lower counter than one it has verified, as a host never accepts an older revocation list. A new node gets its first head with its trust set, from the program that embeds the host, so it starts with a floor and not from nothing.
- **Gossip.** Each worker's NoXerve passes the highest head it holds, the revocation list, the delegation set and the pause record to its peers, and the newest snapshot of each publisher and id it holds only to the workers of its own account's installations, since the snapshots a worker holds tell what its account installed (planned, as a new field under the next envelope version). A single honest contact is then enough to show a worker that it is behind.

**Snapshots are witnessed one by one.** Each publisher's snapshot ([below](#snapshots-and-the-floor)) is a sequence of its own, and the witnesses co-sign each one, `k` of them, under the same rule of at most one per counter. A witness refuses to co-sign a snapshot whose counter is not above the newest it has co-signed for that publisher and id. So a publisher's release needs that publisher's snapshot and nothing of any other publisher's. The next head's snapshot root names it, and from then on it is the current snapshot at that head.

**The co-signature of a deployment epoch.** Each user has a deployment of their own, a hash chain of epochs signed by that user, and the cluster record has an entry of its own for each shared service ([users.md](users.md#deployments-one-per-user)). The rule is the same for both, so it is stated for a user's deployment. An epoch's **content set** is the set of triples it names, each a package digest, an installation and a device, or no device for content that names none, and its **content section** is the part of its content that lists them. A **co-signature** is the signatures of `k` witnesses over two things only, the hash of one epoch and a head counter `h`. A witness co-signs at the newest head it has signed, so `h` proves which head was current when the epoch was committed, and the hash of a new epoch has never been signed before, so it is the fresh value. A witness learns that an account committed an epoch, and when, never what the epoch names.

**The cover.** Every epoch names its **cover** inside its own content, which the user signs. The cover is either `fresh`, for an epoch that takes a co-signature of its own, or the number and hash of an earlier epoch committed on the same deployment's chain that took one, and a cover is always an epoch that says `fresh`. An epoch that names no triple needs no cover and names none, and this wins over every rule below, so an epoch that removes the last triple names no cover.

- **When an epoch is fresh.** An epoch says `fresh` exactly when it names a triple that the epoch before it did not, with one exception. A **rollback** is an epoch whose content section is that of an epoch kept within `G` ([Collection](#collection)), its **target**. It names the number of its target, and its cover is fixed by the target with no choice, the target itself if the target says `fresh`, and the target's cover otherwise. An epoch that removes triples or changes none names the cover of the epoch before it, or that epoch itself if it says `fresh`. So an epoch that adds a triple asks the witnesses, and a rollback never does, whatever content packages it brings back.
- **The rollback is signed ahead.** When a user signs an epoch `n`, other than a rollback, they sign in the same act the rollback that follows it and goes back to the epoch before it. A rollback has no rollback of its own. Its content is fixed by its target, so there is nothing to choose, and the service manager writes it beside the epoch. Its target is two epochs before it, so `G` is at least 2. The automatic rollback of a service's version ([updates.md](updates.md#majority-cutover), step 7) commits that epoch, signed by the user, so it needs no key held for the user and no new signer, and never waits for a witness. It commits only while `n` is current, by the chain's compare-and-set, so it can never undo a later epoch, and the service manager may commit it at any time while `n` is current ([known limits](security.md#known-limits)).
- **What a fresh epoch carries.** The user's commit carries the snapshot that its lock was resolved against for each publisher and id whose triple it adds. The service manager checks each against the leaves of the head it gets co-signed, fetching the head's whole list of leaves once for each head, so the fetch tells a witness nothing of what it is for. Beside a fresh epoch the register stores the co-signature, the head `h` that `k` witnesses signed, and each snapshot's inclusion proof against that head's snapshot root, and beside each epoch the digest of its content section, which is only a cache of what its kept content gives. The co-signature, the head and the proofs verify on their own, and every reader computes a digest it relies on from the content itself, so a service manager that forges any of them is caught by the first worker that reads it. They are written in the epoch's own compare-and-set and charged with it to the user's budget. A co-signature gathered for an epoch whose compare-and-set lost is never stored, and the commit that starts again from the newer epoch asks for its own if it needs one.
- **What every reader checks.** Every worker, new or old, and the service manager check each epoch they read against its cover directly, with no message and no trust in whoever stored it. The cover's co-signature must verify over the cover's hash and its `h`, and the cover must be an epoch that the user signed and that was committed on this deployment's chain. A cover older than the kept epochs is attested only by the user's signature on the epoch that names it, by number and hash. Its content is kept while any kept epoch names it as cover, together with the content section of the epoch just before it and that epoch's other fields and section digests. An epoch's content digest is a hash over the digests of its sections, so that kept section, with its siblings' digests, gives the digest of the epoch before the cover, and every reader checks it against the digest that the cover names for the epoch before it. So every reader computes what the cover added and requires, for each triple it added, the snapshot and its proof against the cover's head. This epoch's triples must lie within the cover's. Then one step back, the epoch must say `fresh` if it names a triple that the epoch before it did not, unless it is a rollback whose content section equals that of its target, computed from the target's own kept content, and whose cover is the one its target fixes. So no one but the user decides which co-signature covers an epoch, and nothing is believed because the service manager wrote it.
- **What binds which triple.** The snapshot, the floor and the pause record bind only the triples that a fresh epoch adds, checked against the head of its own co-signature. Every other triple, one that an epoch carries from the epoch before or that a rollback brings back, is bound only by its cover's containing it and by the revocation list, so a new worker at a later epoch never refuses a carried triple. A rollback may bring back a release that a later snapshot dropped or that a later pause covers, but never a revoked one, since every mount checks the revocation list ([Revocation and pauses](#revocation-and-pauses)). A pause stops the installs and mounts of what a fresh epoch adds and is no recall, and `content-check.fresh` always reads the newest pause record. Revocation is the recall.
- **What a co-signature proves, and what it does not.** It proves that its head was current when its epoch was committed. A co-signature whose head named a snapshot that was later voided still covers its epochs. Whether a covered package may be mounted is decided at every mount by the revocation list alone.
- **Fair to every user.** A witness co-signs each user's epochs on their own, in any order across users, so one user's commit never waits on another's and no round trip to the witnesses sits in a chain that users share. The asks are made by the service manager's workers while they serve that user's commit, so they carry the user as their originating account and count under that user in the fair order of every worker that serves them ([users.md](users.md#fair-order-on-a-worker)), and a user who commits often delays only their own commits.
- **No new field in users.md's epoch.** The cover and the target are part of the content that the user signs, the co-signature, the head and the proofs stored beside the epoch verify on their own, and the digests stored there are caches that every reader computes again from kept content, so users.md's epoch, which names its account, its number and two digests, needs no field of its own for content.

**What waits, and what never does.** With witnesses, committing an epoch that says `fresh` waits for `k` of them to answer, within the deadline of the call that commits, and fails with `unreachable` when that deadline passes. Nothing else waits on witnesses. A worker that mounts a package needs only the epoch's cover, which it checks with no message, so running content, restarting a worker, and starting a new or replacement worker never wait for a witness and never need the newest head. A newer head bears only on epochs that say `fresh`, and a revocation reaches installed content through the revocation list, as below. So an outage of more than `n − k` witnesses stops epochs that add content, and the flashes they would assign, and nothing else, until enough witnesses answer again. A rollback writes an earlier content of the record under a new epoch ([users.md](users.md#a-users-deployment)), and never waits, as above. The commit of an epoch that says `fresh` is tried again when an event says it may help, such as an answer from a witness or a link to one that opens, never on a timer.

**Gossip mode.** A cluster whose trust set names no witnesses has no authority heads and no co-signatures, and its epochs name no cover. The rule of what binds is the same, with an epoch that names a triple the epoch before it did not, other than a rollback, in the place of a fresh epoch. Each worker then takes as current the newest snapshot, revocation list, delegation set and pause record that it has received by gossip and verified, each signed by a valid key of its role, so an install accepts the newest release it has heard of. The highest counter a worker has heard of is the highest among records it has verified itself, computed again after every revocation, never a number that a peer only names, so no peer can push a worker out of range by naming `2^64 − 1`. A worker refuses new installs while the records it holds are more than `Δ` counters behind that highest. Snapshots pass only between the workers of one account's installations, so in gossip mode an account's freshness rests on its own workers and on the sources its deployment names. Gossip mode defends less against freeze than witnesses do. An attacker who controls every link of a worker can pin it on old records, and it then installs an old release with no way to know, where a witness quorum would refuse to co-sign. It is meant for clusters that trust their links and peers enough to take that risk.

**Enforced by:** a Stateright model in `noxerve-check` of heads, snapshots, gossip and the covers of users' deployment epochs, with planted bugs such as a worker that takes a lower head, a witness that signs a gap, a witness that signs two heads of one counter, a witness set with `2k ≤ n`, a new worker that waits for a witness, an epoch that adds a triple and names a cover, a rollback that names the cover of an epoch past `G`, and a service manager that stores a forged co-signature or head beside an epoch; and test vectors for the head and the co-signature (planned).

### Snapshots and the floor

Each publisher signs a **snapshot** of what it stands behind, for each content id it may sign, which lists the releases it still offers, each with its version, release counter and manifest digest. A snapshot carries a **snapshot counter** that grows with every snapshot of that publisher for that id, also across a change of the publisher's key. A publisher's newest snapshot that a valid key signed, and that the witnesses co-signed where the cluster has them, is its **current snapshot**; with witnesses, the current snapshot at a head is the one its snapshot root names.

**One floor rule.** The **floor** of an id is the lowest release counter that the current snapshot still offers for it, and a triple that a fresh epoch adds takes a release only if the snapshot current at that epoch's own co-signature's head lists it, or in gossip mode, where an epoch that adds a triple and is no rollback stands for a fresh one, the newest snapshot the worker holds. So a user may move back to any release that snapshot still lists, and the install check allows it. The floor binds no other triple, so a triple carried from the epoch before is never refused at a later epoch, and a rollback may bring back a release that a later snapshot dropped or a later pause covers, never a revoked one ([Witnesses and the authority head](#witnesses-and-the-authority-head)). The floor is computed from the current snapshot, never kept as a running maximum, so it moves only when the current snapshot does. A publisher that forbids going back to a release drops it from its next snapshot, and rolls back past its own floor only by releasing old files again under a new, larger counter.

**Releases a snapshot drops.** A snapshot governs new installs, never what is installed. A release that a newer snapshot drops stays mounted wherever a user's committed epoch names it, and new and replacement workers of that epoch mount it too, so a group is never split between workers that mount it and workers that do not. It goes when that user's deployment moves to an epoch without it. Only a revocation takes an installed release away ([Revocation and pauses](#revocation-and-pauses)).

A deployment's lock pins the digest of every package it resolved. The user's commit of a fresh epoch carries the snapshots its lock was resolved against, the service manager only checks them against the leaves of the co-signed head, and the register stores each with its inclusion proof beside the epoch, so a worker installs a set of content packages only if those snapshots, current at that head, list all of them together. Dependencies, where a kind has them, are read only from signed manifests, never from index data that a peer supplies.

**Enforced by:** NoXerve's install check, with test vectors for a set of releases that no snapshot listed together, for a release below the floor, for a rollback to a release still listed, and for a release that the current snapshot dropped, which installs nowhere new and stays mounted where it was (planned).

### Key-scoped revocation

A leaked publisher key can sign a snapshot or a release with a huge counter, even `2^64 − 1`, after which every honest one looks old. So a revocation list may revoke a key past a point, besides revoking a digest or a whole key as it does today. Such an entry names the key `K`, the hash and counter of `K`'s last valid snapshot for an id, and a release counter `R`. From then on the only snapshot of `K` that a worker accepts for that id is the pinned one, and the only releases of `K` it accepts are those the pinned snapshot lists below `R`. Every other snapshot or release `K` signed, at any counter, is void. NoXerve applies the entry, in every mode. In gossip mode, too, no snapshot of `K` other than the pinned one, and no release at or above `R`, is ever taken, whatever a peer sends.

- **The floor afterwards.** A worker computes the current snapshot and the floor again from what is left, so the floor comes from the pinned snapshot alone, as it always comes from the current snapshot alone. In every head after the entry, the leaf for that publisher and id is the pinned snapshot, until a valid key's next snapshot replaces it. A release that must stay out is revoked by its digest, or left out by the choice of `R`.
- **Installed releases.** A release of `K` that the pinned snapshot does not list below `R` is revoked, as a revoked digest is, wherever it is installed ([Revocation and pauses](#revocation-and-pauses)). A release that it lists below `R` stays installed and mounted.
- **Every snapshot dropped.** Revoking a whole key, or pinning no snapshot, voids every release of `K`, so each installed one is revoked as above, and nothing of that id installs anew until a valid key's snapshot arrives.
- **The honest publisher.** The publisher signs its next snapshot with a new key of the `content-publishers` role, delegated in a newer set, and gives it the counter after the pinned one, never a counter above the leaked one, so no leaked counter can block an id for good.
- **Witnesses.** A witness that accepts such an entry drops its record of the snapshot counters it co-signed for that publisher and id above the pinned one, so that it can co-sign the honest snapshot at the next counter.

The list stays complete and ordered by its epoch, and is signed by a revocation key, as now. The new entry comes with a new format version of the list. A host or a worker that meets a version it does not know takes no newer list and refuses new installs until it is updated, and keeps running what is installed.

**Enforced by:** a property test in which a leaked key fast-forwards both counters to their largest value and signs low counters too, and a revocation past a pinned snapshot sets the floor from the pinned snapshot alone, unmounts every installed release of the key that the pinned snapshot does not list below `R`, keeps mounted those it lists, and lets the next honest snapshot in, in both modes, named `a_scoped_revocation_keeps_only_valid_releases_mounted` (planned), and test vectors for the new entry and the list's format version.

### Signed lengths and caps

Every reference carries a signed length, so a worker knows how much to fetch before it fetches it. The manifest names the root object's length, the length and number of the tree's objects, and the total length, each directory object the length of each object below it, and each file entry the uncompressed length of each chunk. A worker stops reading any object at its signed length. A chunk is sent compressed, as exactly one zstd frame, with no skippable frames and no dictionary, whose declared content size is the chunk's signed length. A worker reads at most zstd's compression bound for that length before the frame must end, and stops decompressing at the signed length, so neither the compressed nor the decompressed bytes of a chunk can run past what its signer stated. Objects fetched before anything checks them have caps that the protocol fixes, among them the signature file, the authority head, a snapshot, the delegation set, the revocation list, the pause record and the tar of a manifest. A chunk is at most 256 KiB once uncompressed, a tree has at most a fixed depth and a directory object at most a fixed number of entries, and a package has at most a fixed number of chunks and files. A walk stops at the signed `tree-length` and `objects`, so no tree can make a worker fetch more than its manifest stated.

**Enforced by:** the fuzzers of `fuzz/`, extended to every new record and to chunk frames, and tests that a source which sends more than a signed length or the compression bound, or a skippable frame, is cut off, and that a tree whose counts or sizes differ from its manifest, or that breaks a cap, is refused at the walk, named `a_walk_refuses_a_tree_that_differs_from_its_manifest` (planned).

## Accounts, compartments and handles

Every content package installed is an object, with one owning account and one owning service ([users.md](users.md#the-owning-account)), and a worker uses it only through a handle ([handles.md](handles.md)). The rules below are those two documents' rules applied to it. Content adds no rule of its own for who owns, who pays, who reads or what revokes.

### Who owns it

- **One object, pinned by each installation that reads it.** An installed content package is one object of its owning account, the account whose record names it, which is the user whose deployment names the package and the installations it reaches, or the cluster for a shared service. Each installation it reaches pins it with its own ledger and keeps its copies among its own workers, in their service's `blob` object, so the consuming service is the owning service of the copies it keeps. One object pinned by two ledgers is paid for in full by each, as users.md says ([Shared stored data](users.md#shared-stored-data)).
- **Who it reaches.** By default a package reaches the installations of its owning account's deployment that accept its kind, and `for` narrows that set. It is never mounted for another account's installation. Another account that wants it names it in its own deployment, which makes a second object in that account's own compartment.
- **Compartments and store ids.** The manifest, the tree objects and the chunks of a private package lie in its owning account's compartment. Each is stored and asked for by its **store id**, the BLAKE3 hash, under a key derived from the context `noxerve 2026 compartment store`, of the compartment's encoding followed by the object's hash, encoded as users.md lays out ([Domain separation](users.md#domain-separation)). A package that its publisher signed with `public = true` lies in the `public` compartment, which users.md keeps for bytes that their publisher signed as public, so its store ids are the same for every account. No user's compartment encodes like `public`, whatever the user's id or label. The chunks a worker keeps sit in that worker's own folders, under `accounts/<account-id>/services/<installation>/<worker-id>/` ([model.md](model.md#the-nodes-file-tree-design)), whichever compartment they lie in.
- **No dedup across compartments.** Two users who install the same private package keep two copies, and a chunk that one user's package shares with another user's private package is stored twice. Dedup happens within one compartment of one worker only, so no user can learn, from how fast a chunk arrives or whether a worker already holds it, what another user has installed. A node keeps a private package's manifest once for each compartment that installs it, and a public one once for the node, as for any package ([users.md](users.md#caches-and-dedup-per-compartment)).
- **A gap in users.md.** The cluster record's entry for a shared service holds an installation and its kernel grants, and no content packages. A shared service that accepts content needs them listed in its entry, changed by an administrator within the packages that trusted content publishers signed, as the rest of the entry is. That list is planned with content packages.

### Who pays

Content is paid for by users.md's rule for shared stored data, with no rule of its own ([Shared stored data](users.md#shared-stored-data)). The copies a payer asks for are its own to pay, and only replicas added for demand are the cluster's. Every copy has exactly one payer record, which stores the charge it made and returns exactly that, so no count of holders, no shared counter and no compare-and-set on a total is needed, and nothing can make credit.

- **One pin for each installation.** An installed package is kept by one **pin** of the consuming installation's credit ledger, which belongs to its owning account. The pin is a named record of that ledger, for the package's digest, numbered by the epoch at which its install committed, so replaying it changes nothing. It is the root of the package in that installation ([Collection](#collection)), and it is unpinned when the package stops being a root.
- **What the ledger pays.** The ledger pays the full logical size of every distinct object its pins keep alive, each at its signed uncompressed length, for `R` copies, the `replicas` that the consumer's `[accepts.<kind>]` declares, by the epoch's write below. The ledger pays each object once for those copies, however many of its own pins reach it, so a chunk that two packages of the installation, or two versions it keeps as roots, share is paid once, and it pays the same whether another ledger pins the object or not. The manifest, the tree objects and the chunks of required files, the **required objects**, are also held by every worker that mounts the package, and each such copy is paid by a copy record in that start's own row, as below. A version that is kept as a root but that no worker mounts is paid for at `R` copies alone.
- **Copies for demand are the cluster's.** A worker that reads a background or on-demand file keeps its chunks in its own folder. Those copies beyond `R` are replicas added for demand, the cluster's cache, and no ledger pays for them. They are bounded by the installation's workers, whose number and memory the account entry bounds ([users.md](users.md#how-it-bounds-the-users-records)), and a worker drops such a copy once its mounted versions no longer need it.
- **The walk.** Before anything is charged, one worker, the one that the group's ranking puts first for the epoch, walks the tree of every package that the epoch adds for the installation ([The manifest](#the-manifest)). It keeps the tree objects it fetches in its own folder as copies for reading until the charge is written. If it dies, its death verdict is the event, and the next worker of the ranking starts the walk again from the root, skipping the fetch only of objects it holds itself, with no timeout and no wait on a clock. If a change of view lets two workers walk for one epoch, both make the same compare-and-set on the last charged epoch, the first commits, and the other changes nothing and gives back to its own worker the credit it set aside for the write.
- **One charge for each epoch, against the last charged.** When the walk is done, the walking worker writes the epoch's pins and their charge as one write to the ledger's **last-charged cell** ([users.md](users.md#credits)), which holds the last charged epoch `l`, the `replicas` `R_l` at `l`, and any credit owed. The write of epoch `e` is a compare-and-set on that cell for an `l` below `e`, and charges `R_e × size(kept after e) − R_l × size(kept after l)`, where the size of what the ledger's pins keep counts each distinct object once at its signed length. So adding and removing packages and changing `R` are one formula, a repeat of the write, or a takeover of the walk, changes nothing, as users.md charges every write once ([How credit comes back](users.md#how-credit-comes-back)), and a write for an epoch at or below `l` is refused as stale. An epoch whose write a later epoch's write overtook never installs and pins nothing, since a package is a root only once its install commits ([Collection](#collection)). So nothing waits on an earlier epoch's walk, and a removal or a rollback, which charges nothing or less, commits at once. The walker acts on the reply to its own write, or on a watch on the cell, never on a timer. A positive charge is paid first from the credit owed in the cell and then from the walker's own credits. A negative charge stays in the cell as credit owed, and workers take it into their rows by compare-and-set on the cell, a step at a time, as they take from the mint register, so a death loses at most a step. The write touches no start's copy records. Credit comes back only by this write, by the one rule for every charge, and never when the objects are collected.
- **Each mounting start pays for its copy.** Before a start of a worker fetches the required objects of a package to mount it, it writes a **copy record** into its own row of the ledger ([users.md](users.md#credits)), a cell of the row's key and the row's third part beside what came in and what was reserved, by one compare-and-set on the row. The start may then reserve only what came in, less what it reserved and less its copy records. The record is keyed by the package's digest, and charges one copy of every required object at its signed length, an amount that the manifest fixes, and stores it. The start returns exactly that amount when it drops the copy, after the last call or descriptor that reads the tree ends, whether it unmounts, is drained or sees the epoch move on before it mounted, by one compare-and-set on its row that removes the record, which frees its amount. If it dies, the claimer of users.md, the worker that its group ranks first for the dead start, takes the row's copy records with the row in the compare-and-set that closes it ([A worker that dies holding credits](users.md#a-worker-that-dies-holding-credits)), so exactly one of the start and the claimer returns each record, and a closed row refuses a late write. So every copy that a start holds to mount is paid before it mounts, for a service that runs on every node, a scale-up and the surge of an update alike, with no bound fixed ahead. A start whose copy cannot be paid asks for credit as users.md says, writes no record, fetches nothing and does not mount, and its status shows `quota`. It keeps the version it has mounted, if any, and the starts already mounted are not touched. Its `quota` status travels in membership, so every worker places alike, and placement picks no worker in `quota` as one of the `R` copies of a chunk. Credit that comes to it is the event that tries the write again.
- **The price of no serial point.** A start pays for each package it mounts by a record of its own, so a chunk that two packages it mounts share is paid once for each record that holds it, and a worker that is one of the `R` copies of a required chunk and also mounts the package keeps the chunk once but pays for it twice. So for each mounted package a ledger pays `R` plus the number of its mounting starts for a required object, at most `R` copies more than the larger of the two. That is the price of charging with no count that every start must update in turn, and the owner decides it with decision 5.
- **The install commits with its charge.** The install of a package into an installation commits with the epoch's write. Before it commits, no worker stores a chunk of the package for the ledger and none switches its mount to it. A walking worker that cannot cover the charge asks for credit as users.md says ([How credits move](users.md#how-credits-move)), and if that does not cover it, the install does not commit, and the service manager's status shows `quota`. The mount never switches, so every open and read under `/content` goes on in the version that is mounted, and nothing fails in the middle of a match. Credit that comes to the walking worker, by an offer, a mint or a return, is the event that tries the write again. A pin already paid is never dropped to make room. A user who wants more content raises the installation's allotment by a new epoch of their deployment, within their budget.
- **Links.** Chunks travel in the bulk band, which a worker and a link share between accounts by the weights of the accounts whose chunks the frames carry ([Bands](users.md#bands)), so one user's large install slows another's only down to that user's share.

### How it is reached

- **A handle of kind `content`.** Each worker of a consuming installation holds one handle of kind `content` ([handles.md](handles.md#the-kinds)) for each package that its record's newest committed epoch names for its installation, with the right to read. Its own NoXerve issues it, the first of the [four ways](handles.md#what-a-handle-is) a worker gains a handle, since the object is its own service's, and the rule of the kind is that the epoch names the package and the service's `[accepts]` takes its kind. It acts for the installation's owning account. The folder `/content/<kind>/<id>/` is how `Spaces` shows that handle, and the SDK holds it, so a service's author never sees it ([handles.md](handles.md#what-a-service-author-sees)).
- **A hash grants nothing.** A worker serves a tree object or a chunk to another worker only for a use under a valid `content` handle to a package whose tree holds that object, checked by the rule of revocation as every use is ([handles.md](handles.md#one-owner-for-each-piece-of-data-shared-by-handle)). The workers of the consuming group hold such handles by issue, and any other worker only if one was passed to it, which never changes the account it acts for ([handles.md](handles.md#passing-and-narrowing)). A use of a handle that was never valid, or a request for an object outside the handle's package, gets the answer of absence, the same as a request for an object the worker lacks ([users.md](users.md#refusal-looks-like-absence)). So knowing an object's hash or its store id is never enough to read it.
- **Public packages.** The objects of a public package are served by the workers of the owning account's own installations, from the publisher's chunk folder, or by a shared service that the administrators publish to serve public content, owned by the cluster and reached through its interface like any shared service ([users.md](users.md#calls-between-accounts)). That service keeps what its own entry names, so whether it holds an object tells nothing of any user. Another user's workers never serve them.

### What revokes it, and who reads it

- **One rule of revocation.** A handle to an installed package is refused only by the rule of revocation of [handles.md](handles.md#the-rule-of-revocation). The package's object is removed, which raises its floor so that every handle to it fails with `denied` and the reason `revoked`, in two cases. One is a revocation list that revokes the package ([Revocation and pauses](#revocation-and-pauses)). The other is collection, once no root, call or descriptor uses it ([Collection](#collection)). An epoch that stops naming a package takes its folder out of the mounts and leaves the object until collection, so calls and descriptors that began before go on reading it until they end. A suspended account's handles are refused through its credential floor, as all its handles are, and an erased account's chunks go with its compartment ([users.md](users.md#erasure)).
- **Administrators.** An administrator cannot install, remove or revoke a content package in a user's deployment, since only that user signs its epochs, and cannot add a content publisher, a delegation, a witness or a pause key, since the trust set is the owners'. They can suspend the account, set its budget to nothing or stop its services, as for any account ([users.md](users.md#what-an-administrator-cannot-do)). Their view of usage shows one total of stored bytes and credits for each account, its content included, never split by package, so it never tells which packages an account installed.
- **Reads of a user's content.** Which packages a user installed, and the files of a private package, are that user's data. Anyone but that user, an administrator included, reads them only with an approval that k of n owners sign or with the user's consent, used once and recorded in the user's audit log before the read, by the handles that users.md places in front of the `content` handle ([Reading a user's data](users.md#reading-a-users-data)). The files of a public package are public and anyone may fetch them from the publisher's chunk folder, but whether a user installed one is still that user's data.
- **Whoever runs a node** can read the chunks kept on it, private ones included, which is the [known limit](security.md#known-limits) that users.md also states.
- **Whoever runs a source** outside the cluster, such as the publisher's server, learns which packages and chunks are fetched from it, and when, which is a second [known limit](security.md#known-limits).

**Enforced by:** the tests of users.md for compartments, store ids, charges and reads, `two_users_storing_the_same_bytes_share_no_store_id`, `a_ledger_pays_once_for_an_object_its_pins_keep_twice`, `a_payer_pays_once_for_chunks_its_versions_share`, `replicas_for_demand_are_charged_to_no_ledger`, `every_mounting_workers_required_copy_is_paid`, `an_unpaid_copy_is_never_mounted`, `a_start_returns_exactly_what_it_charged`, `a_dead_starts_copy_is_returned_once`, `an_epoch_is_charged_once_against_the_last_charged`, `an_overtaken_epoch_never_installs`, `the_charge_ends_at_the_unpin` and `a_read_of_a_users_data_needs_an_approval_or_a_consent`, run over content chunks and packages (planned); a test in which a worker answers a request for a chunk from a worker with no valid `content` handle exactly as it answers for a chunk it lacks, named `a_private_chunk_is_served_only_for_a_content_handle` (planned); and a test that every handle to a revoked package fails with `revoked` while a package that an epoch stopped naming stays readable to the calls that began before, named `content_is_revoked_only_by_the_rule_of_revocation` (planned).

## Chunks

A content package's chunks differ from those of a `blob` state object today ([replication.md](replication.md#blob-coordination-free)), in four ways. These are planned changes to the `blob` mechanism, kept beside its current form, never a second mechanism.

- **Boundaries by content.** The packer cuts each file where a rolling hash of the last few dozen bytes meets a mask, with a stricter mask before the average size and a looser one after it, so that chunk sizes cluster near the average. The minimum, average and maximum are 16, 64 and 256 KiB, and cutting starts again at the start of each file. Today a blob's chunks are 1 MiB each, so its chunk list need not give lengths and a chunk's offset follows from its index. With boundaries by content, an edit moves only the chunks around it, where a fixed 1 MiB grid would change every chunk after an insertion. So the file entry lists each chunk with its length, which costs about 16,000 entries per GB, and the chunk list of a `blob` gains a second form that lists lengths, hashed under its own context. A very large pack may choose an average up to 128 KiB, still within the 256 KiB cap, without any change to the format.
- **Compression per chunk.** Each chunk is compressed with zstd on its own, after it is cut, and is stored and sent compressed ([Signed lengths and caps](#signed-lengths-and-caps)). Its hash is over the uncompressed bytes, so two copies of the same bytes are one chunk within a compartment whatever compressed them. Today a blob's items are sent as they are. Publishers should not compress files before packing, since compressed inputs share no chunks.
- **Deltas as chunk sets.** Moving to a new release fetches only the chunks of its tree that the worker does not already hold in the same compartment, from any package or version. No publisher builds a patch for each pair of versions, and a chunk that is missing is simply fetched. Prebuilt binary deltas are left out for now.
- **Bytes in each worker, once per compartment.** A worker keeps each chunk it holds once, by its store id, however many of its packages and versions use it ([below](#chunks-in-each-workers-own-storage)).

What stays is everything that decides. **Placement picks each chunk's replica set** among the workers of the consuming group, on the chunk's store id, with the group's `replicas` from its declaration. That is the one placement rule for content, for every chunk of every file. Workers pin, pull and repair as the `blob` protocol says, every chunk is checked on arrival and on every read, and a 64 KiB chunk travels as one piece on the link's bulk queue.

**Enforced by:** the blob tests, extended to chunk lists that give lengths and to compressed items, and a test that the packer gives the same root on every system for the same files (planned).

### Chunks in each worker's own storage

The chunks a worker holds sit in its own folders, under its service's `blob` object, as a `blob`'s chunks sit today, and only that worker writes them. Workers on a node share no writable files, so no store, lock or link is shared between them, and a worker that crashes leaves nothing that another worker must clean up. Within one worker, two packages or two versions of one compartment that share a chunk keep it once, since a chunk is stored by its store id. Two workers on one node that both mount a package each keep its required chunks, which keeps every worker's files its own, and the ledger pays for each such copy ([Who pays](#who-pays)).

- **Writing.** A worker's NoXerve checks a chunk against its hash and asks its host to write it as a whole file, atomically, at a key in the worker's own folder that NoXerve names (rule M1).
- **Holding.** A worker keeps a chunk while its service's group holds a package with that chunk as a root and placement puts the chunk on this worker, or while a mounted version of this worker needs it ([Collection](#collection)).
- **Removing.** A worker removes a chunk from its own folder once it no longer holds it by that rule, and touches no other worker's files. What the ledger pays ends at the unpin, not at this removal ([Who pays](#who-pays)).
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
for = ["org.example.harness"]     # optional; installations of this deployment, by default each one that accepts its kind
```

The deployment never names a node for content, and need not name a consuming service. The user whose deployment names the package is its owning account ([Accounts, compartments and handles](#accounts-compartments-and-handles)). By default it reaches every installation of that deployment that accepts its kind, at a matching `kind-version`, and that trusts its publisher for that kind. `for` names installations of the same deployment, narrows that set and never widens it, and a package reaches another user's installation only through that user's own entry. The deployment names one version of a package id at a time, so a service sees at most one version of each package. Content meant for particular devices also names them ([Firmware](#firmware-for-a-flashing-service)).

**Convergence.** Each worker of a consuming group compares the content packages that the current committed epoch of its user's deployment names for its service with those it has mounted, and moves one step closer by itself, with no control plane, as the deployment's reconciliation does for workers ([foundations.md](foundations.md#17-behaviours-of-the-whole)). It compares again at each event that changes either side, such as a new committed epoch of that deployment, a chunk that arrives, a newer head, snapshot or revocation list, or a change of the view, never on a timer. One step is one of the following, for one package.

1. **Check.** The 132-byte signature and the tar come from the package's sources, the same sources a deployment gives for any package (a URL, a folder or another node; which part fetches them is an [open question](#open-questions)). The host checks the signature, the trust set and the revocation list. NoXerve then checks the delegation, the key-scoped entries of the revocation list, and the epoch's cover, whose co-signature the register stores beside it, so no worker asks the witnesses itself. The snapshot with its inclusion proof, the floor and the pause record bind only the triples that the cover added, checked against the head of the cover's own co-signature, whether the epoch is fresh or names an earlier cover. Every other triple is bound only by the cover's containing it and by the revocation list, so nothing newer is needed and a carried triple is never refused, with the revocation list as the guard at every mount ([Trust](#trust)). It parses the manifest, inside WebAssembly, and checks it against the service's `[accepts]`. A refusal is reported in the service manager's status with its reason, and the step is not taken again until the user's deployment, the trust set or the authority head change.
2. **Walk.** Once a committed epoch names the package for the installation, the worker that the group's ranking puts first for the epoch walks its tree, with those of the other packages the epoch adds, checks it against the manifest, and finds the objects new to the installation's ledger ([Who pays](#who-pays)).
3. **Pin.** The walking worker writes the epoch's pins and their charge in one write. The install commits with it, and the package becomes a root of the group ([Collection](#collection)). A charge that cannot be covered leaves the install uncommitted, with `quota` in the status, until credit comes.
4. **Fetch.** The worker first writes the copy record that pays for its own copy of the required objects ([Who pays](#who-pays)), and a worker whose copy cannot be paid stops here, with `quota` in its status. It then fetches the tree objects and the chunks of its required files that it lacks, from the group's replica sets and from the package's chunk folder, and the workers that placement picks for each chunk keep it, as a `blob`'s replica set does. A worker that fails midway keeps what it fetched in its own folders, and goes on from there when it starts again.
5. **Mount.** Once it holds the required files, the worker's `Spaces` mounts the package's folder ([below](#the-mount-and-the-switch)), NoXerve calls the service's `content.changed`, and the background files start to arrive.

**Removal** runs the same steps backwards. When the current epoch stops naming a package for a service, its folder goes from that service's mounts in one switch, and `content.changed` reports the set without it. Calls and open descriptors that still read the old folder go on reading it until they end. Its chunks are collected by the rule below. Uninstalling the consuming service drops its roots, which unpins them.

**Enforced by:** the homeostasis law of the deployment, with a test that the content mounted on each worker of a group reaches what the current committed epoch of its user's deployment names for its service and then changes nothing, under loss, crashes and a changing view, named `content_reconciliation_reaches_the_deployment` (planned).

## Collection

This rule is unverified, and needs a model check before it is built.

- **Roots for the whole group.** The roots are the installation's pins ([Who pays](#who-pays)), so whether a chunk may be dropped follows from the pins alone, never from how long ago one ended. A chunk may be dropped only when no root anywhere in the group references it, where the roots are the packages that the committed epochs of the user's deployment name for the group's service, never one worker's view of it. A package is a root only once its install commits, and before that no worker stores any tree object or chunk of it for the ledger, only the walking worker's copies for reading, so collection cannot race an install.
- **Kept for `G` epochs.** An epoch is **kept within `G`** of a later epoch when it is one of the `G` epochs of the same deployment just before that one, and `G` is at least 2. The register keeps the current epoch and the `G` before it, with their content, the rollback signed ahead beside the current one, and for every epoch that one of them names as its cover, that cover's content, co-signature, head and proofs and the content section of the epoch just before it, with that epoch's other fields and section digests, which readers check against the digest that the cover names for the epoch before it. So no cover goes before the epochs that name it, and what is kept beside the `G + 1` kept epochs is at most `2(G + 1)` content sections, a cover and the section before it for each. A package stays a root for the last `G` epochs of its user's deployment that named it, so a rollback, and a deployment still under way, find its chunks kept. With `G = 2` this keeps the current and the previous epoch, the same roots that keep a service's package in the node's store ([packages.md](packages.md#layout)). `G` counts that user's epochs, never another user's, and never ticks or seconds.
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

**The switch is atomic.** When a version replaces another, `Spaces` replaces the tree behind `/content/<kind>/<id>/` in one step between two file operations, and only once the new version is switchable. Each call into a worker, the call that delivers an event included, resolves paths under `/content` in the set of trees that was mounted when the call began. A descriptor keeps the tree it was opened in until it is closed, and so does every file and folder opened through it. A worker therefore sees the old folder or the new one, never a mix. A call reads one version from start to end. A task that spans many calls, such as a match that loads its map over an hour, opens the package's folder once and opens every file through that descriptor, and keeps its version until it closes it. An old tree stays readable while any call or descriptor uses it, and that worker keeps its chunks until then, as copies for reading ([Who pays](#who-pays)).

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

    // whether the current deployment epoch names the package, its cover verifies, and the newest records admit it; no message
    fresh: func(digest: string) -> result<_, refusal>;
}
```

NoXerve calls `changed` once for each declared kind after the worker's `start`, with every package mounted, and again after every switch, new package or removal of that kind. Each call carries the whole set for its kind, never a difference, so a repeated call changes nothing and a worker that restarts learns everything from its first call. The call runs after the switch, so what it reads under `/content` is the set it names. NoXerve calls `fetched` when background or on-demand files of a mounted version have arrived in the worker's storage, naming the version by its digest so that a late call about a replaced version is recognised. A worker never polls its folders to learn of a change, and needs no timer to do so.

These events are calls from the worker's own NoXerve, so nothing about them travels between workers and nothing is lost in between. What must survive is each user's deployment, in its replicated record, and the chunks, in the group's replica sets. The events only report them, as rule S6 asks ([primitives.md](primitives.md#event)).

**Enforced by:** the WIT, through whose exports alone NoXerve enters a service (design principle 7); the packer's refusal of `[accepts]` without the export (planned); and a test that `changed` reports the mounted set after each switch and at start, named `content_events_report_the_mounted_set` (planned).

## Revocation and pauses

**Revocation.** A revocation list revokes a content package by its digest, its publisher's key, or that key from a counter on ([Key-scoped revocation](#key-scoped-revocation)). When a worker takes a list that revokes a package it keeps, its NoXerve removes the package's object, which raises the object's floor by handles.md's rule ([What revokes it](#what-revokes-it-and-who-reads-it)). So the folder leaves new calls at once, every further read through a descriptor of it fails with `denied` and the reason `revoked`, NoXerve calls `changed` with the set without it, and its roots are dropped. A revoked package is never mounted again under that list or a later one that still revokes it.

**Pauses.** A **pause record** halts work that has not started yet, without revoking anything. It is a small signed record, complete like a revocation list, ordered by a counter of its own and signed by a pause key that the trust set names, which lists the package ids or digests that are paused. It names no account, since it goes to every worker, and one user learns another's account id only from that user ([users.md](users.md#refusal-looks-like-absence)). A user halts a rollout of their own by a new epoch of their deployment. Workers pass the newest pause record to their peers as they pass authority heads, and every authority head names the pause record current at its counter, so a worker that holds a head learns of every pause before it. NoXerve refuses the install and the mount of a triple that a fresh epoch adds when the pause record of that epoch's head covers its package, or in gossip mode the newest it holds. A pause binds no other triple and is no recall. It never unmounts a package, and a rollback may bring the package back. Revocation is the recall. A service that is about to act on content, such as a flasher about to write a device, calls `content-check.fresh` with the package's digest. Its NoXerve answers at once from what the worker holds, with no message. It answers `ok` only if the current committed epoch of the user's deployment names the package, the epoch's cover verifies where the cluster has witnesses, and the newest revocation list and pause record the worker holds admit the package. Without witnesses, it also refuses while the worker's records are more than `Δ` counters behind, as gossip mode does. A newer pause record without the entry ends the pause.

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

1. **Plan.** It asks the device for its signed report, and refuses unless the job's epoch is the device's current assignment, the latest committed epoch of the user's deployment that assigns firmware to this device, the device's hardware id is in `compatible`, the device meets `depends`, `security-version` is at least the device's security floor, no pause or revocation covers the package, the cover of the job's epoch verifies where the cluster has witnesses, and `content-check.fresh` answers `ok` for the package. So an old job cannot be replayed, even after its records are gone.
2. **Verify.** The host already checked the manifest's signature, and each chunk of the image is checked as it is read, so the whole image is verified before the first byte is written.
3. **Write the inactive slot only,** never the slot the device runs. The journal records the last chunk written, so a resumed job goes on from there. A device with one slot is written only after the whole image is staged and verified.
4. **Read back.** The flasher reads the slot back and checks its digest against the signed file entry.
5. **Switch tentatively.** One write sets the new slot to boot with `max-boot-attempts` tries.
6. **Confirm on the device.** The device runs `confirm` on itself and marks the new slot good, with no server needed. If it cannot confirm within its tries, the bootloader falls back to the old slot by itself.
7. **Raise the security floor,** only after confirmation, and only to the lowest `security-version` among the slots the device keeps bootable, so a working older image stays a way back until a security fix requires otherwise.
8. **Report.** The device's signed report, with the image it runs, goes to the flasher's state, and a failure halts the service manager's rollout of the firmware to further devices.

A job that resumes at any phase before the tentative switch first checks again that it is the device's current assignment and calls `content-check.fresh` again, and stops if either fails. A rollback by a user is an ordinary flash, under a new job, of an older release that the user's epoch names again, whose `security-version` still meets the device's security floor. A rollback to an epoch kept within `G` may name a release that a later snapshot dropped, never a revoked one, and a paused release is not flashed, since `content-check.fresh` refuses it. The previous slot stays as it is until the new image is confirmed, and nothing is fetched into it while the current one is unconfirmed.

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

- **The witnesses.** How many keys a witness set has and its threshold `k`, within `2k > n`, how often the head counter advances, the bound `Δ` of gossip mode, and who keeps witness keys online so that installs are not held up. The size of a head's list of leaves, which grows with the content ids of the cluster, and how often a committing service manager fetches it, are to be measured in the costs harness.
- **The new records together.** The delegation set, the authority head, witnessed snapshots, key-scoped revocation, the co-signature of a user's deployment epoch and the pause record count epochs and counters where expiry dates would do it with a clock. Each is built from proven parts, but they are not proven as a whole, and need a model check together.
- **Collection.** The rule of [Collection](#collection) is unverified, as said there, and `G` is open.
- **The cost of a read.** Every read decompresses its chunk and hashes it again. Whether a worker may keep a checked, decompressed chunk in memory for later reads within one call, and what that cache costs against the worker's memory limit.
- **The journal of a flash.** Recording the last chunk written costs one journal write per 64 KiB chunk, which for a large image is many writes of replicated state. Whether to record progress every so many chunks instead, at the cost of writing some chunks again after a crash.
- **Device keys.** How a device's key is enrolled, and by whom, so that its signed reports can be trusted from its first flash, and how a device that loses its key is enrolled again.
- **The path from outside sources.** Which part fetches the tar and the chunk folder from a URL or a folder outside the root cluster, each worker through its host's network capability or the service manager, and whether a single file that bundles a package, its signature and its chunk folder is needed for machines that install offline.
- **Small devices.** A device that cannot check a whole image relies on its flasher to check it, and keeps only its device key, its counters and one signature and one hash check per install. Such devices trust the deployment more, so how much higher their deployment threshold should be.
- **A switch for the whole group.** Each worker switches on its own, so for a moment two workers of one group may serve two versions. Whether a service may ask for one switch for its whole group, at one epoch, as a group moves to a new API level together ([packages.md](packages.md#api-levels)).
- **A schema for a kind.** Whether a consumer may name a WIT record type for its kind's `[fields]`, checked at install, as typed state plans for state ([primitives.md](primitives.md#state)).
- **Names of kinds.** Kinds are short names such as `skill`, shared by every service that accepts them, and delegations scope them. Whether kinds need reverse-DNS names, so that two unrelated services cannot mean different things by one kind.
- **Limits per consumer.** The consuming installation's allotment already bounds the bytes of all the content it keeps. Whether a consumer also declares the most content of a kind it takes, as a space declares its size, and what happens to a package past it.
