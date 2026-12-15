# Prior art and novelty

A survey of more than thirty systems (actor frameworks, distributed device operating systems, capability RPC, network operating systems, IoT middleware, WebAssembly platforms, and the placement and replication literature) informed this summary.

## The short answer

**NoXerve is novel as a combination, not in any single mechanism.** No surveyed system joins:

1. an **installable-package application model for server clusters**: a service is a manifest-described, installable package run by many cooperating workers and used by client activities;
2. **placement and replica selection computed identically by every worker**, with no node, process or committee special, and agreement that uses the weakest correct form (computed, CRDTs, leaderless quorums, leaderless consensus) instead of a coordinator;
3. **callable handles that cross nodes and can be stored inside replicated group objects**, planned as WebAssembly component resources.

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
| Last-writer ownership of variables (prototype; dropped) | Ivy's dynamic distributed manager (Li & Hudak, 1989) |
| Worker shoaling (recursive groups) | Astrolabe zones (2003), holonic multi-agent systems |
| Rotating master group (RDMG; prototype idea, dropped) | Rotating coordinators (Chandra–Toueg 1996, Mencius 2008); seed-chained committees (DFINITY, Algorand) |
| Gossip membership | SWIM (Das, Gupta and Motivala, 2002) |
| `map` state | CRDTs (Shapiro et al., 2011), last-writer-wins registers |
| `register` state | ABD (Attiya, Bar-Noy and Dolev, 1995) |
| `lock`, `queue` state (planned) | Leaderless consensus: EPaxos (2013), CASPaxos (2018) |
| Fencing tokens, static stability | Kleppmann (2016); AWS Builders' Library |
| Callables as values | E/CapTP, Java RMI, Cap'n Proto, Jini, Erlang pids |
| Rust host for WIT components | wasmCloud, Spin, Golem; Inferno/Dis as an ancestor |

The rewrite adopts these by name. Where the prototype's version was weaker (GDR's reshuffling, ATR's missing epochs), the published version replaces it.

## Novelty statement

> NoXerve is a design for a self-organizing service operating system for server clusters, from data-centre servers down to single-board computers. To our knowledge, no prior system combines three things: (i) an installable-package application model in which a Service is a manifest-described, installable package executed by many cooperating workers on different nodes and consumed by client Activities; (ii) placement and replica selection that every worker computes identically from shared deterministic inputs and node profiles, with no node, process or committee special and agreement that always uses the weakest correct form, from coordination-free replicated data types to leaderless quorums; and (iii) remotely callable capability handles, planned as WebAssembly component resources, that can be passed between nodes, nested, and stored inside replicated group objects. NoXerve deliberately builds on established techniques (weighted rendezvous placement, gossip membership, CRDTs, leaderless quorums and consensus, fencing tokens, and WebAssembly component hosting). Its contribution is their integration into one programming model whose aim is not decentralization for its own sake but scalability and self-adaptation: clusters that grow, shrink and recover without an operator configuring a control plane. The design is partly built: placement, quorum and fencing checks, NoxDataType and packages exist, and the runtime hosts a WebAssembly worker in wasmtime; networking between workers, membership and replication are not yet implemented.

## Claims to avoid

The prior art refutes each of these:

- first peer-to-peer or decentralized service platform (DDS, Holochain, Fluence);
- first deterministic placement (HRW, CRUSH, jump hash, Dapr);
- first cross-device object references between app components (OpenHarmony RPC, Mobile Plus);
- first remote functions as values (CapTP, Jini, Fluence, Unison);
- a new quorum or consensus protocol (Gifford, VR, Raft);
- a new membership protocol (SWIM);
- a new consistency model or CRDT (Shapiro et al.);
- first WebAssembly service platform (wasmCloud, Spin, Golem).

Also be precise about "no coordinator". No node, process or committee coordinates the deployment, and no correctness property depends on a leader. A replica set may still let one replica go first as a speed-up, and strong agreement still needs a reachable majority. See [zero-center.md](zero-center.md).

## The one-sentence answer

The 2020 project advisor asked how NoXerve differs from traditional systems. The clearest answer the survey found:

> ZooKeeper's primitives (leader election, locks, queues, membership), provided in-network by a service's own workers instead of a separate ensemble, plus functions you can pass around and store like data.

## Naming note

Fluence's Rust peer, which also hosts WebAssembly services, is called **Nox**. NoXerve's base services keep their `Nox` prefix (NoxFile, NoxDataType...), but documents comparing the two should say "NoXerve" in full.
