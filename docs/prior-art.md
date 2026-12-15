# Prior art and novelty

A survey of more than thirty systems (actor frameworks, distributed device operating systems, capability RPC, network operating systems, IoT middleware, WebAssembly platforms, and the placement and replication literature) informed this summary.

## The short answer

**NoXerve is novel as a combination, not in any single mechanism.** No surveyed system joins:

1. an **installable-package application model for server clusters**: a service is a manifest-described, installable package run by many cooperating workers and used by client activities;
2. **placement, ownership and replica selection computed identically by every node**, with no machine provisioned as scheduler, registry or broker, and coordination roles that are themselves computed and rotated;
3. **callable handles that cross machines and can be stored inside replicated group objects**, planned as WebAssembly component resources.

The closest systems each miss in a different place:

| System | Has | Misses |
|---|---|---|
| Azure Service Fabric | Cluster application model with manifests and packages | Central system services; no activity concept |
| HarmonyOS / OpenHarmony | App components (abilities) across devices, cross-device remote objects | "Centralized" service management by its own description; personal devices, not clusters |
| Cornell Derecho | Subgroup layout computed deterministically from a view | Rank-based leader, configured contact node; handles not storable |
| wasmCloud | Rust host, WIT components, capability grants | NATS broker and a Kubernetes operator; resources cross hosts only as opaque bytes |
| Fluence | Rust peer hosting Wasm, closures that run on remote peers | No packaged application model, no automatic placement, no replicated records |
| Akka | Actor references replicated in CRDTs | Seed nodes and a singleton coordinator; replication only for discovery |
| Agoric | Capabilities inside replicated durable state | Whole-chain consensus, not per-object replication |

## Mechanisms are borrowed, on purpose

| NoXerve piece | Published as |
|---|---|
| Deterministic placement (GDR) | Rendezvous hashing (1998), RUSH (2004), CRUSH (2006), jump consistent hash (2014) |
| Absence Tolerance Record | Gifford weighted voting (1979) + Viewstamped Replication / Raft view change |
| Last-writer ownership of variables | Ivy's dynamic distributed manager (Li & Hudak, 1989) |
| Worker shoaling (recursive groups) | Astrolabe zones (2003), holonic multi-agent systems |
| Rotating master group (RDMG) | Rotating coordinators (Chandra–Toueg 1996, Mencius 2008); seed-chained committees (DFINITY, Algorand) |
| Callables as values | E/CapTP, Java RMI, Cap'n Proto, Jini, Erlang pids |
| Rust runtime hosting WIT components | wasmCloud, Spin, Golem; Inferno/Dis as an ancestor |

The rewrite adopts these by name. Where the prototype's version was weaker (GDR's reshuffling, ATR's missing epochs), the published version replaces it.

## Novelty statement

> NoXerve is a design for a self-organizing service operating system for server clusters, from data-centre machines down to single-board computers. To our knowledge, no prior system combines three things: (i) an installable-package application model in which a Service is a manifest-described, installable package executed by many cooperating workers on different machines and consumed by client Activities; (ii) placement, ownership and replica selection that every node computes identically from shared deterministic inputs, so that no machine is provisioned as scheduler, registry or broker and coordination roles are themselves computed and rotated; and (iii) remotely callable capability handles, planned as WebAssembly component resources, that can be passed between machines, nested, and stored inside replicated group objects. NoXerve deliberately builds on established techniques (rendezvous-style deterministic placement, quorum-replicated records with leader replacement, migratory ownership, rotating coordinator committees, and WebAssembly component hosting). Its contribution is their integration into one programming model whose aim is not decentralization for its own sake but scalability and self-adaptation: clusters that grow, shrink and recover without an operator configuring a control plane. The design is partly prototyped; the replication and master-group components are not yet implemented.

## Claims to avoid

The prior art refutes each of these:

- first peer-to-peer or decentralized service platform (DDS, Holochain, Fluence);
- first deterministic placement (HRW, CRUSH, jump hash, Dapr);
- first cross-device object references between app components (OpenHarmony RPC, Mobile Plus);
- first remote functions as values (CapTP, Jini, Fluence, Unison);
- a new quorum or consensus protocol (Gifford, VR, Raft);
- a new committee rotation (DFINITY, Algorand, Chandra–Toueg);
- first WebAssembly service platform (wasmCloud, Spin, Golem).

Also say **"no provisioned coordinator"**, not "no coordinator": the master group is a coordinator, just a computed and rotating one.

## The one-sentence answer

The 2020 project advisor asked how NoXerve differs from traditional systems. The clearest answer the survey found:

> ZooKeeper's primitives (leader election, locks, queues, membership), provided in-network by a service's own workers instead of a separate ensemble, plus functions you can pass around and store like data.

## Naming note

Fluence's Rust peer, which also hosts WebAssembly services, is called **Nox**. NoXerve's base services keep their `Nox` prefix (NoxFile, NoxDataType...), but documents comparing the two should say "NoXerve" in full.
