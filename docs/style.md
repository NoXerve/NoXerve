# Repository and documentation style

Terms, boundaries, versions and owners are defined in [model.md](model.md).

Every NoXerve repository (NoXerve itself, NoxSystem, NoxShell, the base services) uses the same README layout, the same docs layout and the same diagram style, so a reader who knows one knows them all.

## README

The parts below come in this order. A section with nothing to say yet is left out; the order never changes.

1. **Header**, centred:
   - the logo, `imgs/NoXerveDark.png` (other repos link the raw file from NoXerve), with `width` only: with both width and height, GitHub paints a grey placeholder behind the transparent logo;
   - the logo's sources are SVG: `imgs/NoXerve.svg` (mark and name), `imgs/NoXerve-icon.svg` (mark) and `imgs/NoXerve-wordmark.svg` (name). The name is Montserrat Bold thickened by 2.3 units at 512, drawn as outlines. The PNG is the SVG rendered at 2048 px: browsers draw an SVG at screen size with few edge samples, a large PNG scales down smoothly;
   - no `<h1>`: GitHub already shows the repository's name above the README, and a heading makes the logo look smaller than in the other repositories;
   - the tagline in bold, starting with the repository's name (`NoxSystem: the service manager of NoXerve.`), then one plain sentence;
   - in NoXerve itself only, the platform's property line (**Fully distributed** · **Zero center** · **Logical time** · **No planned downtime**); services inherit these properties and do not repeat them;
   - the badges, on one line of their own (see [Badges](#badges));
2. `---`
3. **Status**, as a quote: `> **Status: <planned | in progress | usable | stable>.** <one or two sentences>`, linking the roadmap.
4. In NoXerve only: `## Declarative services, with placement transparency`. The first design principle, stated before anything else, with its table and its enforcer.
5. In NoXerve only: `## Parallel by default, coordinated only where correctness requires it`. The second design principle, right after the first, with its table and its enforcer.
6. `## What it is`: short bullets.
7. `## How it fits together`: a short paragraph, with one diagram (below) only in NoXerve itself and in services whose workers are placed in a way of their own (for example one per node, or a rolling master group): they draw NoXerve's README graph with their own workers in it. An ordinary service is workers placed by NoXerve, so NoXerve's diagram already shows it; draw nothing.
8. Sections that only this repository needs, for example a planned manifest.
9. `## Repository layout`: a `text` block, one line per folder or crate.
10. `## Quick start`: commands that work today.
11. `## Documentation`: a link to `docs/README.md` (or to NoXerve's docs when the repository has none) and one bullet per main document.
12. `## License`: Apache License 2.0, linking `LICENSE`.

### Badges

The badges are one centred paragraph, `<p align="center">`, after the tagline (and in NoXerve the property line) and before `---`. Each is an `<img>` with a real `alt` text inside an `<a>`, one per line of the source. A badge states only what a check behind it keeps true, so a repository shows only the badges that apply to it, always in this order:

| Badge | Image | Links to | Where |
|---|---|---|---|
| CI | GitHub's workflow badge, `https://github.com/NoXerve/<repo>/actions/workflows/ci.yml/badge.svg?branch=master` | the workflow's runs on `master` | every repository with a `ci.yml` |
| Fuzz | the same, for `fuzz.yml` | its runs | NoXerve only |
| Protocol checks | the same, for `protocol.yml`, the nightly protocol checks | its runs | NoXerve only |
| Coverage | a shields.io endpoint badge that reads `coverage.json` from the `badge-data` branch | the CI runs, whose coverage job uploads the report | public repositories whose CI measures coverage: NoXerve |
| License | static shields.io badge `license-Apache--2.0-blue` | `LICENSE` | every repository |
| MSRV | static shields.io badge `MSRV-<rust-version>-blue` with the Rust logo | `Cargo.toml` | every repository whose CI builds and tests with that release |

- **No outside accounts.** Badges come from GitHub itself or from shields.io, which needs no account. There are no crates.io or docs.rs badges until the crates are published.
- **Private repositories.** A private repository's workflow badges show to its members only, and shields.io cannot read its files, so it has no coverage badge. Its static badges work for everyone who can read the README.
- **MSRV.** The version is the `rust-version` of the workspace's `Cargo.toml`, and a CI job builds and tests with exactly that release and fails if the badge names another (NoXerve's `ci.yml`; the `msrv` option of the shared workflow in NoXerve-CI).
- **Coverage.** CI runs cargo-llvm-cov on Linux on every push to `master`, uploads the lcov and HTML report as an artifact, and replaces the one commit of the orphan `badge-data` branch with a shields.io endpoint file, `coverage.json`. Only that job has write access, and only on `master`.

## docs/

- `docs/README.md` is the index: a table of `Document | What it covers`, then anything that applies to all documents (such as principles).
- Every document starts with `# Title`. A document whose subject is not all built starts with a line `Status: planned.` or `Status: partly built.`, and marks planned parts as "(planned)".
- **Every concept is a defined mathematical object, or is built from defined ones, with its laws; a term that cannot be defined this way is not used.** The definitions are the [ontology](foundations.md#ontology) in foundations.md.
- **The ontology is categorical.** Every object and every runtime primitive is stated in the language of category theory, each definition followed by its unfolding in elementary terms, so that every law can be checked by a property test named after it. Where an object is not exactly categorical, the ontology says what it is instead. Plain words appear only in the glossary, [concepts.md](concepts.md), and in user-facing guides.
- **One term per object, one object per term.** Terms follow [model.md](model.md) and [concepts.md](concepts.md), each in its one meaning: a **process** speaks the protocol; a **cluster** is a set of processes within some cost of each other, and the **root cluster** is everything one operator runs; a **node** is the cluster of one machine; a **scope** is the cluster an operation is limited to; a **group** is one service's workers, and a **worker** is one of them, one running copy of the service in its own WebAssembly VM instance, with NoXerve linked in; **NoXerve** is the WebAssembly library that each service links like a shared library, compiled once per node, never a process, and it never names the **host**, the thin layer of machine code with the WebAssembly virtual machine that a program embeds and that gives NoXerve its imports; "instance" is never a noun of its own: a running copy of a service is a worker, and the VM's container for it is its WebAssembly VM instance; a **store** is the virtual machine's container for one worker's WebAssembly VM instance; a **trust domain** is the services whose workers the host lets share one operating-system process, by its policy; the **client component** is the one WebAssembly component that holds the client side of the protocol, for every client language; an **API level** is a version `noxerve:platform@1.L.0` of the platform's WIT package, and the **group level** is the one level a service's group runs at; a **peer** is the other end of a link, and **identity** is for users; an **epoch** is a value of a counter that orders authority, and a **version** is only a package's or a service's; a **deployment** is one user's record of what they run, which the service manager keeps, and the **cluster record** is the administrators'; an **account** is a user or a machine account, a **user** is a person, and the **owners** are the k of n people who hold the owner key's shares, never the owner of an object, which is its **owning account**; a **compartment** is everything named under one user and their machine accounts, never a scope; the **calling account** of a call decides its authority, payment and keying, and the **originating account** only splits fair shares; **kernel mode** is a mode a host gives a service, not a user; a **handle** is how a worker uses anything, and **a worker's handles** are the set one worker holds, never called a view or a capability, and a handle's **possessor** is the group and account that may use it, never called its holder, which is a hold's word; the host's imports, keys used by reference and open file descriptors are not handles ([handles.md](handles.md#what-a-handle-is)). NoXerve itself never runs and is never a process; the programs that embed it run, and their processes are theirs. Never write "NoXerve's process". Say who acts: the protocol, NoXerve, the host, the program, or the service.
- **Where a name comes from.** Ask in this order:
  1. Does it have an established name? Use that name: quorum, reconciliation, recovery.
  2. Is it a guarantee? State it as a law, in the language of the ontology.
  3. Is it NoXerve's own, with no established name? Biology is the first place to look: chimera, stem set. The word is taken only if the likeness helps a reader guess how the thing works, the word means nothing else in NoXerve, and it has a definition with a law in the ontology.

  The behaviours of the whole system (differentiation, homeostasis, regeneration, immune response) are named in the ontology, the glossary and [architecture.md](architecture.md#how-the-whole-behaves), each next to its law and its mechanism. Code, commands, messages and the protocol name the mechanism: placement, reconciliation, recovery, eviction. Where a name and its definition disagree, the definition holds. **Enforced by:** the CI step "Words kept out of code", for the four behaviours; other biology words by review.
- Say runtime primitive or service primitive; never a bare primitive. Runtime primitives are in [foundations.md](foundations.md), service primitives and patterns in [primitives.md](primitives.md).
- **Every principle names its enforcer**: the test, lint, type, check or protocol rule that keeps it true, in a sentence that starts with **Enforced by:** right after the principle. A principle, or a part of one, that nothing keeps true yet says **Not yet enforced**, and is listed in the [hardening list](security.md#hardening-list) with the task that closes it. A law names its test, and a guarantee the mechanism and the check behind it.
- **Say what is not built.** What NoXerve deliberately does not do is stated, with the reason and what keeps it out, in [decisions.md](decisions.md#what-noxerve-does-not-build), in final-design wording: what NoXerve does instead, never how the choice was reached. A document whose subject invites one of those mechanisms links there.
- **Decisions answer the checklist** in [decisions.md](decisions.md#the-decision-checklist): which tier, which rung of the ladder, logical time, one owner per mechanism, laws and tests, declare what, never who or where, and depth and span.
- Public docs state the final design only: what NoXerve is and why it works, never how it was reached (no history, earlier versions, prior-art surveys or sources of inspiration). Published papers may be cited as references. That material lives in the organization's private project.
- Relative links only between documents of the same repository; absolute GitHub links across repositories.

## Code

- **One concept per file.** A file of code (`.rs`, `.py`) starts with a header that says in a sentence or two what it holds, and its name says the same. A module that holds several concepts is split into submodules by responsibility, and re-exports their public items, so paths do not change.
- **At most 1,000 lines per file**, and 300 to 700 is the size to aim for. Tests live in a file of their own once the file would pass the limit: `mod tests;`, with `tests.rs` in the module's folder, under the same limit. **Enforced by:** the CI step "Code files of at most 1,000 lines". The files still over the limit are listed in [`long-files.txt`](../.github/long-files.txt); the step also fails when a listed file is within the limit or gone, so the list only gets shorter.
- **Tests drive the real code.** A simulation or a model check drives the real state machines, in one simulated world per layer, and only injects faults and chooses schedules. A harness that re-implements a decision of the runtime is debt ([foundations.md](foundations.md#how-the-laws-are-tested)). **Enforced by:** review ([below](#review-checks)).

## Diagrams

- **Structure** (nodes, the layers of a node): SVG files in `imgs/`, in the banded style of [the README diagram](../imgs/how-it-fits.svg). A node is a frame. Inside it, each worker is a card of two fixed-height layers: the service, with its name and worker count (44), over one amber layer reading "NoXerve + WASM VM" (28), since every worker runs its own NoXerve and WebAssembly VM; several workers of one service on a node are a stack of cards. Under the cards is the operating system, a dark band 40 tall with a second line in small grey text naming the files workers share ("shared files: compiled NoXerve, packages, folders", or "shared files" in narrow nodes). Links between nodes are a dashed band beneath the frames. The host is mechanism and is not drawn; nothing of NoXerve is drawn for a whole node, and a diagram never shows NoXerve or a worker as a process.
- **Behaviour over time** (calls, protocols, updates): Mermaid `sequenceDiagram`.
- **Composition** (string diagrams of calls in the ontology): Mermaid `flowchart LR`, with values on the edges and calls as boxes.
- Never ASCII art.
- Embed SVGs centred, with `width` only: `<p align="center"><img width="…" src="…" alt="…"/></p>`, and always write a real `alt` text.

The palette comes from the logo:

| Use | Colour |
|---|---|
| NoXerve, the WebAssembly library | logo yellow `#f8c02c`, charcoal text |
| kernel mode, links band | logo orange `#fc9c18`, charcoal text |
| host and WebAssembly virtual machine | slate `#57606a`, white text |
| operating system | logo charcoal `#303434`, white text |
| worker of a service | white `#ffffff` or light yellow `#fdefc4` to tell two services apart, text `#1f2328` |
| frames, lines and labels | grey `#8c959f`, readable on light and dark pages |
| in-between bands | light yellows `#fdefc4`, `#fbd46a` |

## Writing

Plain, precise technical English. Name things by what they do. Never say a planned feature works.

- A sentence that can do without a colon does; no buzzwords.
- NoXerve software is never an "agent". Avoid "native": say "machine code" or "outside WebAssembly".
- "NoXerve" names the WebAssembly library, never the host. Say "the host" for the layer of machine code that runs the WebAssembly virtual machine, and "the program" for what embeds it.
- Write "noxerve", never "nox", for the project. A "core" is only a worker's deterministic core, which NoXerve keeps for each worker, never a program of its own.
- No issue or task numbers in documents, code comments or commit messages.
- Each mechanism is described in full in one document; the others say it in a sentence and link there.

## Review checks

Some rules have no test that can keep them true, so review checks them.

- **The host makes no NoXerve decision** (rule H2 in [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)). A host function that chooses a peer, a worker, a node, a moment, a retry or how often to act fails review, as does any parameter of the host's API that carries such a choice. The host takes references and carries out NoXerve's actions; NoXerve decides. A standard transport's own internal choices, such as QUIC's congestion control, are not NoXerve decisions. **Enforced by:** review, against this check (planned with `noxerve-host`; the planted bug is a host function that chooses a peer).
- **Code outside WebAssembly names its rule** (W1). A module of the host that cites none of H1 to H4 fails review until the planned CI check over `noxerve-host/PLACEMENT.toml` takes this over.
- **Structure first** ([decisions.md](decisions.md#fixing-a-bug)). A fix changes or generalizes a rule that already exists, or its pull request shows in writing why no existing rule covers the case; otherwise it fails review. A new rule for a single case also needs a model search that shows the general fix fails.
- **A wait ends on an event** (question 3 of the [decision checklist](decisions.md#the-decision-checklist)). A new wait that ends on a count of the pacer's ticks or of the worker's own rounds, or on a fixed duration, fails review. Membership's heartbeat is the one rhythm.
- **A harness decides nothing** ([foundations.md](foundations.md#how-the-laws-are-tested)). A simulation or a model check that re-implements a decision of the runtime, instead of driving the real state machine, fails review.
