# Repository and documentation style

Every NoXerve repository (NoXerve itself, NoxSystem, NoxShell, the base services) uses the same README layout, the same docs layout and the same diagram style, so a reader who knows one knows them all.

## README

The parts below come in this order. A section with nothing to say yet is left out; the order never changes.

1. **Header**, centred:
   - the logo, `imgs/NoXerveDark.png` (other repos link the raw file from NoXerve), with `width` only: with both width and height, GitHub paints a grey placeholder behind the transparent logo;
   - no `<h1>`: GitHub already shows the repository's name above the README, and a heading makes the logo look smaller than in the other repositories;
   - the tagline in bold, starting with the repository's name (`NoxSystem: the service manager of NoXerve.`), then one plain sentence;
   - in NoXerve itself only, the platform's property line (**Fully distributed** · **Zero center** · **Zero time** · **No single point of failure** · **No planned downtime**); services inherit these properties and do not repeat them;
2. `---`
3. **Status**, as a quote: `> **Status: <planned | in progress | usable | stable>.** <one or two sentences>`, linking the roadmap.
4. In NoXerve only: `## Declarative services, with placement transparency`. The first design principle, stated before anything else, with its table.
5. In NoXerve only: `## Parallel by default, coordinated only where correctness requires it`. The second design principle, right after the first, with its table.
6. `## What it is`: short bullets.
7. `## How it fits together`: a short paragraph, with one diagram (below) only in NoXerve itself and in services whose workers are placed in a way of their own (for example one per node, or a rolling master group): they draw NoXerve's README graph with their own workers in it. An ordinary service is workers placed by NoXerve, so NoXerve's diagram already shows it; draw nothing.
8. Sections that only this repository needs, for example a planned manifest.
9. `## Repository layout`: a `text` block, one line per folder or crate.
10. `## Quick start`: commands that work today.
11. `## Documentation`: a link to `docs/README.md` (or to NoXerve's docs when the repository has none) and one bullet per main document.
12. `## License`: Apache License 2.0, linking `LICENSE`.

## docs/

- `docs/README.md` is the index: a table of `Document | What it covers`, then anything that applies to all documents (such as principles).
- Every document starts with `# Title`. A document about something not built yet starts with a line `Status: planned.` and marks planned parts as "(planned)".
- Terms follow [concepts.md](concepts.md), each in one meaning: a **node** is a machine; a **worker** is one instance of a service in its own process, which embeds the **runtime library**; a **host** is a program that runs a service's component; a worker has a **peer ID**, and **identity** is for users; **kernel mode** is a mode a host gives a hosted service, not a user. NoXerve itself never runs: the programs that embed it do. Say who acts: the protocol, the runtime library, the program or host, or the service.
- Say runtime primitive or service primitive; never a bare primitive. Runtime primitives are in [foundations.md](foundations.md), service primitives and patterns in [primitives.md](primitives.md).
- Public docs state the final design only: what NoXerve is and why it works, never how it was reached (no history, earlier versions, prior-art surveys or sources of inspiration). Published papers may be cited as references. That material lives in the organization's private project.
- Relative links only between documents of the same repository; absolute GitHub links across repositories.

## Diagrams

- **Structure** (nodes, worker processes, layers): SVG files in `imgs/`, in the layered style of [the README diagram](../imgs/how-it-fits.svg). A node is a frame; a worker process is one block, edge to edge, with the worker on top and the runtime library as its base layer; the operating system is a bar underneath; links are a dashed layer at the bottom.
- **Behaviour over time** (calls, protocols, updates): Mermaid `sequenceDiagram`.
- Never ASCII art.
- Embed SVGs centred, with `width` only: `<p align="center"><img width="…" src="…" alt="…"/></p>`, and always write a real `alt` text.

The palette comes from the logo:

| Use | Colour |
|---|---|
| NoXerve runtime library | logo yellow `#f8c02c`, charcoal text |
| kernel mode, links layer | logo orange `#fc9c18`, charcoal text |
| operating system | logo charcoal `#303434`, white text |
| worker | white `#ffffff`, text `#1f2328` |
| frames, lines and labels | grey `#8c959f`, readable on light and dark pages |
| in-between layers | light yellows `#fdefc4`, `#fbd46a` |

## Writing

Plain, precise technical English. Name things by what they do. Never say a planned feature works.
