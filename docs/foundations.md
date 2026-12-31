# Foundations

Terms, boundaries, versions and owners are defined in [model.md](model.md).

Status: design, partly built. Each runtime primitive below says what exists in the code and which law tests exist. Parts marked (planned) are not built, and law tests listed as planned do not exist yet.

This document is for implementers of the protocol and of NoXerve, the WebAssembly library that holds its logic. It begins with the **ontology**: every concept NoXerve uses is one of the mathematical objects defined there, or is built from them, with its laws. Then come the **runtime primitives**, the objects the protocol and NoXerve are built from, each with the laws it obeys and the test that checks each law. Services never use runtime primitives directly. They use the **service primitives** in [primitives.md](primitives.md), which are built from these. [concepts.md](concepts.md) is the glossary: it says each concept below in plain words and links back here.

The laws here are what make NoXerve's second [design principle](README.md#design-principles) hold: **parallel by default, coordinated only where correctness requires it.** Each law lets NoXerve change how an operation runs without changing its result; where no law allows a change, NoXerve does not make it.

## Ontology

The ontology is stated in the language of category theory. Each definition is one statement with its symbol, followed by its unfolding in elementary terms, so that every law can be checked by a property test; the test is named after the law. A law whose test does not exist yet says so.

### 0. Conventions

- **Thin categories.** A preorder (X, ≤) is a category with at most one arrow x → y, present exactly when x ≤ y. A monotone map is a functor between such categories. In a thin category, the coproduct of x and y is their join x ⊔ y, the product is their meet x ⊓ y, an initial object is a least element ⊥, a terminal object is a greatest element ⊤, and the colimit of a diagram is the join of its objects. Every isomorphism in a partial order is an identity, so a colimit that exists is unique.
- **Subobjects.** In the category of sets, a subobject of a set X is a subset S ⊆ X, the pullback of two subobjects of X is their intersection, and the initial object is ∅.
- **Enriched categories.** For an ordered monoid V = (V, ≼, ⊗, I), a V-category X has a hom-object X(x, y) ∈ V for every pair, with I ≼ X(x, x) and X(x, y) ⊗ X(y, z) ≼ X(x, z). Two choices of V matter here: V₊ = ([0, ∞], ≥, +, 0) and V_max = ([0, ∞], ≥, max, 0). A V-functor f: X → Y satisfies X(x, x′) ≼ Y(fx, fx′); for V₊ and V_max that means Y(fx, fx′) ≤ X(x, x′): f does not expand distances.
- **Notation.** ⊕ is a combining operation and e its identity; ⊔ is a join and ⊥ the least element; f ∘ g is composition; a · b runs a, then b; a ‖ b runs a and b at once; ⊗ is the monoidal product of section 11.

### 1. Processes and cost

**Definition.** The processes form a finite set P, totally ordered by id, and the communication cost is a symmetric dissimilarity d: P × P → [0, ∞], with d(p, p) = 0 and d(p, q) = d(q, p); when it also satisfies the triangle inequality, (P, d) is a symmetric V₊-category.

**Unfolding.** d(p, q) is the cost of a message from p to q, and an infinite cost means no route. Two distinct processes may be at cost 0, and nothing below needs the triangle inequality. A map f: (P, d) → (Q, d′) is a morphism when it does not expand costs: d′(fp, fq) ≤ d(p, q).

A **process** is the unit of this model that implements the protocol: a worker or a client (section 4). It is not an operating-system process. A worker is one sandboxed running copy of a service's WebAssembly component, which links NoXerve like a shared library, has its own copy of NoXerve, and shares nothing with any other ([S2](decisions.md#one-method-noxerve-as-a-webassembly-library)). Each node runs a host, a program that compiles NoXerve once for every worker on it and runs the workers in as many operating-system processes and threads as it chooses ([architecture.md](architecture.md#nodes-workers-and-hosts)). In today's Rust code each worker is still an operating-system process of its own ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)). P is everything one operator runs.

- **The node convention.** d(p, q) = 0 exactly when p and q run on the same machine, which the operating system tells; for p and q on different machines, d(p, q) = D(node(p), node(q)), a matrix over machines with values in ℕ ∪ {∞}, so all arithmetic is exact.
- **Declared cost.** An operator states that machines are in one place by giving each a path of places, such as `["asia", "taipei", "rack-3"]`; the declared cost between two paths of length k is k minus the length of their common prefix, which is already an ultrametric.
- **The agreed cost** (planned). Declared and measured costs go into a replicated table, and every use on which correctness depends reads it only through a snapshot D_η taken at an epoch η of an epoch counter. Whatever the costs say, every process computes the same hierarchy from the same snapshot, so safety never depends on d, only performance: a cost that a clock measured may decide which processes are near, never what is correct. This is logical time applied to cost.

**Laws.** d(p, p) = 0 and symmetry. Tests: planned, with the agreed cost.

### 2. The hierarchy: clusters and nodes

**Definition.** The hierarchy is the subdominant ultrametric u of d: the reflection of (P, d) into the full subcategory of symmetric V_max-categories, whose unit is the identity of points η: (P, d) → (P, u).

**Unfolding.** u(p, q) is the least, over chains p = x₀, x₁, …, xₙ = q, of the largest step d(xᵢ₋₁, xᵢ): the minimax path cost, computed by single linkage over a minimum spanning tree whose ties are broken by id. It satisfies u(p, r) ≤ max(u(p, q), u(q, r)), u ≤ d, and every ultrametric v ≤ d satisfies v ≤ u, so u is the largest ultrametric below d. The universal property says that every map from (P, d) to an ultrametric space that does not expand costs factors uniquely through η. Small changes of d move u little: the largest difference between u and u′ is at most the largest difference between d and d′.

**Definition.** A **cluster** is a ball B(p, r) = {q ∈ P : u(p, q) ≤ r} for some p ∈ P and r ∈ [0, ∞], and H is the set of clusters, a thin category under inclusion.

**Unfolding.** In an ultrametric, every point of a ball is a centre of it, so two clusters are either disjoint or nested, and the clusters that contain a given one form a chain: (H, ⊆) is a rooted tree, with at most 2M − 1 clusters over M machines. Its terminal object is the **root cluster** P = B(p, ∞), everything one operator runs. The **height** h(C), the largest u between two elements of C, is a functor (H, ⊆) → ([0, ∞], ≤), and u(p, q) is the least height of a cluster that contains both p and q. For each radius r, the balls of radius r partition P, and r ↦ P/~_r is a functor from ([0, ∞], ≤) into the partitions of P ordered by refinement: the dendrogram. On a finite set, ultrametrics and dendrograms determine each other, so the hierarchy is the ultrametric and the tree at once. Two processes lie in different branches at height h when u(p, q) > h.

**Definition.** A **node** is a cluster of height 0: node(p) = B(p, 0).

**Unfolding.** Under the node convention, B(p, 0) is the set of processes on p's machine, under one operating system, whose host compiles NoXerve once for all of them, and the nodes partition P. A node's **profile** (weight, features, amounts) is a function on nodes that placement reads (section 7). Every other grouping of nodes, a rack, a building, a city, is a cluster at some greater height; the hierarchy has no other named levels.

**Laws.** u ≤ d, and u is the largest ultrametric below d; the strong triangle inequality; u and H are pure functions of D and the ids; every point of a cluster is its centre; two clusters are disjoint or nested; the balls of one radius partition P; B(p, 0) is p's node; for declared paths, u = d. Tests: the law tests of [R11](#r11-hierarchy). NoXerve does not use the hierarchy yet: today's Rust code knows three heights, the node, the cluster a node's profile states, and the root cluster.

### 3. Scopes

**Definition.** The **scope** of radius r around a caller p is the cluster B(p, r), and r ↦ B(p, r) is a functor ([0, ∞], ≤) → (H, ⊆).

**Unfolding.** A scope contains its caller and grows with its radius. Because every point of a ball is its centre, every caller inside a scope sees the same scope: q ∈ B(p, r) implies B(q, r) = B(p, r), so two scopes never partly overlap. A primitive at scope r around p acts on G ∩ B(p, r), the workers of its group G (section 4) inside the scope. Three radii mean the same whatever the unit of d: 0, the caller's node; cover(k), the least r with |G ∩ B(p, r)| ≥ k, the smallest cluster around p that holds k workers of G; and ∞, the root cluster, so all of G. Scoped primitives are planned; today every primitive acts at the root scope, except that a per-node service acts at scope 0.

**Definition.** A scope's **anchor** is the point its ball is centred at: `own`, the caller p, which gives B(p, r); or `key`, the **home** home(k, r) of a key k: the block of the partition P/~_r, among those that hold a worker of G, that the ranking of the blocks for k puts first (section 7).

**Unfolding.** With the anchor `own`, each cluster of radius r has its own object or holder. With the anchor `key`, every caller computes the same home for a key, wherever it stands, so the key's replicas or voters gather in one cluster of radius r. The blocks are ranked as workers are, one level up: each is named by its least node and weighted by the sum of the weights of G's workers in it. So a change of the hierarchy moves a key's home only when it removes the home's block or creates a block that outranks it. At r = ∞ the home is the root cluster.

**Laws.** p ∈ B(p, r); r ≤ r′ implies B(p, r) ⊆ B(p, r′); callers in one scope agree on it; cover(k) grows with k, holds at least k workers whenever |G| ≥ k, and no smaller cluster around p does; a key's home is a block of radius r and moves only with the blocks a change of the hierarchy creates or removes. Tests: `clusters_grow_with_the_radius`, `scopes_are_monotone_in_the_radius`, `every_point_of_a_cluster_is_its_centre`, `members_of_a_cluster_select_alike`, `cover_is_the_least_radius_holding_k`, `cover_scope_holds_k_candidates`, `home_moves_only_with_the_clusters_it_creates_or_removes` ([R11](#r11-hierarchy) and [R5](#r5-placement)). That a scoped service primitive sends only inside its scope is tested with the scoped service primitives (planned).

### 4. Groups, workers and clients

**Definition.** The **group** of a service s is a subobject G_s ↪ P, and the groups of two services are disjoint.

**Unfolding.** G_s is the set of processes that run s's code and have admitted and joined each other. Where many accounts share a root cluster, s stands for one installation, a service run in one compartment, so two users' groups of one package are disjoint (section 18, planned). A **worker** is an element of a group: one process, one service, realized as one sandboxed running copy of the service's component. A **client** is a process in no group that calls workers. The restriction of a group to a scope, G ∩ B(p, r), is the pullback of G ↪ P ↩ B(p, r).

A **peer** of a process is the process at the other end of one of its links. Every process has a **peer key**, an Ed25519 key pair, and is named by the **peer ID** derived from it; a worker's **worker id** is derived from its peer ID ([protocol.md, section 2](protocol.md#2-identities)).

**Definition.** The **chimera** of a set of nodes N is the coproduct X_N = ∐_s (G_s ∩ ⋃N) over all services s, with its **mark** λ: X_N → Σ into the set Σ of services, which sends a worker to the service it runs.

**Unfolding.** X_N is every worker on the nodes of N, whatever its service, and the fibre of λ over s is the part of s's group that runs there. The groups are disjoint, so the coproduct is their union inside P and no worker has two marks. The chimera of every node is the chimera of the root cluster. Nothing is shared between its groups except the nodes: each has its own code, views and state, and a worker reaches another group only through calls.

**Laws.** Every worker has exactly one mark; for N ⊆ N′, X_N is the pullback of X_N′ along ⋃N ↪ ⋃N′, so fewer nodes hold a smaller chimera with the same marks. Tests: planned.

### 5. Counters, epochs, incarnations and tags

**Definition.** A **counter** is a strictly monotone functor c: (A, <) → (N, <) from a set of events A, ordered by happened-before or by real-time precedence, into a total order N, usually ℕ.

**Unfolding.** If event a comes before event b, then c(a) < c(b). A counter's values are compared only by their order; no counter reads a clock, and none is converted into time.

- **Lamport counter.** A worker's counter for its writes: one more at each write, and never below the largest counter it has merged. It is a counter for happened-before. Test: `lamport_counters_grow_strictly`.
- **Incarnation.** For a worker id w, inc_w maps the starts of w's process, ordered in real time, into ℕ: a pair of a count and 32 random bits, the **draw**, ordered by the count. The count is a counter on the starts that a start has heard of, from w's data directory or from the workers it joins through: it is larger than all of theirs. Two starts that had not heard of each other can have the same count; they are still told apart by the draw, except with probability s/2³² for s such starts, and each passes the other. A worker that has heard of a start refuses every other start that it passes, so no state but that of the last start is answered with, as far as the workers met have heard ([protocol.md, section 2.5](protocol.md#25-incarnation)). Tests: `each_start_counts_one_more_than_the_last`, `two_starts_from_one_state_pass_each_other`, `a_start_without_state_passes_the_starts_the_group_knows`, `state_that_was_passed_is_set_aside`, `without_a_directory_starts_differ`, `an_older_start_of_a_worker_is_refused` (unit tests in `noxerve-runtime`), `a_worker_that_lost_its_directory_starts_later_than_before`, and in a simulated group `a_worker_without_the_last_state_it_had_recovers_before_it_answers`.
- **Epoch.** An element of a chain E, issued by a counter and read only through its order. An **epoch counter** ([R10](#r10-epoch-counter)) is a counter for the real-time order of its increments, held by a quorum; a worker's view epoch (section 6) is a counter of its own view changes; a trust set's revocation epoch and a revocation list's epoch are counters of their issuers' lists.
- **Tag.** An element of a lexicographic product of chains that names one write, so a total order in which two writes never share a tag. A register tag is (epoch, sequence, writer, incarnation, operation); a `map` tag is (counter, writer, incarnation); a `log` key is (counter, writer, sequence). A **stamp** is the prefix (epoch, sequence), `Stamp` in code. Tests: `stamp_order_is_a_strict_total_order`, `register_tags_order_by_stamp_then_writer_incarnation_and_op`, `map_tags_are_unique_per_writer_and_incarnation`.
- **Premise.** The register tag of the value a `map` write was made from, or the zero tag, the tag of a register never written, for a write made from none. A `map` entry is ordered by (premise, tag): a lexicographic product of chains again, in which a register's order comes before the map's ([mixing rungs](#mixing-rungs)). Tests: `map_writes_from_newer_register_reads_win`, `map_writes_are_written_in_order_or_superseded`.
- **Version vector.** A product of chains, one per writer, ordered and joined pointwise: a join-semilattice (section 9). `log` digests and watch cursors are version vectors.

### 6. Membership and views

**Definition.** The **membership** of a group is a join-semilattice (M, ⊔, ⊥) of records, one per worker id, each ordered by incarnation and then status; a worker's membership over time is a functor m: (ℕ, ≤) → (M, ≤), indexed by its view epoch e.

**Unfolding.** Merging two copies of a membership keeps, for every worker id, the larger record, which is their join, so copies that received the same updates hold the same records in any order of delivery. A worker's own copy only grows, one view change after another. Suspicions are outside the lattice: they count accusers and wait, which no merge covers. Test: `member_list_is_independent_of_update_order`.

**Definition.** The **view** of a worker at view epoch e is the pair (G_e, e), where G_e = V(m_e) is the set of workers whose record is alive or suspected.

**Unfolding.** V is a function M → subsets of G, but it is not monotone: a worker that leaves or is declared dead drops out of later views. So e ↦ G_e is not a functor into sets and inclusions; two views of one worker are related by the span G_e ⊇ G_e ∩ G_e′ ⊆ G_e′ of the workers they share. View epochs are local: two workers whose views hold the same set of workers may have different epochs, so views are compared by their **digest**, a homomorphism from finite sets of workers under disjoint union to an XOR group. Test: `view_digest_is_a_homomorphism`.

**Definition.** A worker's view is its **gossip view**. An **agreed view** (planned) is a pair (G_e, e) in which e is an epoch of an epoch counter (section 5) whose increments name the next set of workers, so that every worker that holds epoch e holds the same G_e.

**Unfolding.** Gossip views may differ between workers for a while; agreed views never do, at the price of a quorum round per change, which is why they change only when correctness depends on the set: when a key's replica set or a hold's candidates must be the same for everyone (section 15). Each group keeps its own membership, in each of its workers; no membership is shared by the groups on a node.

**Design (not built): many workers on a node.** NoXerve is a library that each service links, so every worker runs in its own WebAssembly VM instance with NoXerve linked in, and does its own membership, links and replication for its service's group, exactly as the laws above state for workers today ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library), step 2). Nothing running is shared between workers and none speaks for a node: the workers on a node share only files, which are NoXerve's compiled code in the code cache, the package store and the node's folders. Worker ids stay one for each worker, derived from peer keys that the host keeps by reference, so placement, hold votes and signed statements do not change, and a group's key stays its package digest, never NoXerve's version, so that updating NoXerve never splits a group. The host, machine code with many threads, carries each worker's links over QUIC and TLS, so the workers of a node run in parallel over its threads, processes and cores ([architecture.md](architecture.md#parallelism-on-a-node)). NoXerve keys every object by service, digest and name, and keeps bulk values such as blob bytes in the host's storage at keys it names (rule M1 in [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)).

**Law (agreement).** A function of the view, f(G_e), is agreed by every worker that evaluates it at the same set of workers; workers whose gossip views differ may compute different answers, and section 7 bounds how many differ. A function of an agreed view is agreed by every worker that holds its epoch. This is the first instance of the rule in section 12: a computed answer is only as agreed as its inputs.

### 7. Keys and rankings

**Definition.** For a salt σ, a domain δ and a key k, the **ranking** is a natural transformation rank_{σ,δ,k}: 1 ⇒ Lin, where Lin is the presheaf on finite sets of worker ids and inclusions that sends a set S to its set of linear orders and an inclusion S′ ⊆ S to restriction, Lin(S) → Lin(S′).

**Unfolding.** Naturality says that ranking S and then forgetting the workers outside S′ gives the ranking of S′: restricting the ranking equals ranking the restriction. Rendezvous hashing has this property because each worker's score, a keyed hash of (σ, δ, k, worker), depends on that worker alone. **Placement** takes a prefix: place(S, k, n) is the first min(n, |S|) workers of rank_k(S).

A **key** is a byte string; a **domain** separates unrelated uses of keys (a service's calls, the replica sets of a state object); the **salt** is derived from the group's **seed**, so groups with different seeds rank differently. A **shard** is a block of the partition of the keys by their first-ranked worker.

**Laws.**

- **Naturality (minimal disruption).** For a worker m ∉ S, place(S ∪ {m}) ⊆ place(S) ∪ {m}; for m ∈ S outside place(S), place(S ∖ {m}) = place(S). A join or a leave moves only the keys that worker wins or loses. Tests: `place_is_a_prefix_of_the_full_ranking`, `removing_a_member_moves_only_its_keys`, `adding_a_member_moves_only_the_keys_it_wins`.
- **A function of the set.** The ranking depends on S, never on the order S is listed in, and it lists distinct workers. Tests: `place_is_a_pure_function_of_the_view`, `place_returns_k_distinct_members`.
- **Weighted ranking and needs.** Ranking nodes by weighted scores, after keeping only the nodes whose profile meets a service's needs, is natural too: the filter commutes with restriction, and each weighted score depends on one node. Tests: `place_on_is_independent_of_node_order`, `place_on_respects_needs`, `place_on_returns_no_duplicates`, `place_on_returns_k_distinct_when_k_is_at_most_eligible`, `place_on_adding_a_node_moves_only_the_keys_it_wins`.

**Definition.** The **local ranking** from a process p is the lexicographic product of the preorder by u(p, ·) (section 2) with rank_k: nearer workers first, and rank_k among workers at one distance.

**Unfolding.** Restricting a lexicographic product of a preorder and a natural linear order restricts each factor, so the local ranking is natural too.

**Definition.** A **count** cuts a ranking, and a **selection** select(k, r, c) is the ranking of k at C = G ∩ B(p, r), the workers of positive weight in a scope (section 3), cut by the count c:

- **N(n)**, the prefix of length min(n, |C|). It is lax natural: for C ⊆ C′, top_n(C′) ∩ C ⊆ top_n(C). At the root scope, N(n) is placement.
- An **exact share** p ∈ [0, 1], with bounds min and max: the prefix of length ⌈p · |C|⌉, raised to min, then lowered to max and to |C|. Its length depends on |C|, so it is not natural; it is a function of the view.
- A **sampled share** p: the workers m with sampled_k(m, p), a test of m's own score against a threshold of p. The workers it holds form one subset S_k of all workers, and S_k(C) = S_k(C′) ∩ C: a natural transformation into the powerset presheaf.

**Unfolding.** Every count is a cut of one order, so a scope only restricts the workers, and one mechanism serves a node, a cluster and the root cluster alike. A worker that wins against more competitors also wins against fewer, so a join changes N(n) only by bringing the newcomer in, and a leave of a worker outside N(n) changes nothing. A join or a leave changes an exact share by at most two workers, one in and one out. A sampled share needs no view: each worker decides alone whether it is in, and a worker of weight w is in with chance 1 − (1 − p)^w, independently of every other worker, so a worker of weight 2 counts as two of weight 1.

**Laws.** Naturality of the global and the local ranking; lax naturality of N(n); the exact length of an exact share, and at most two changes per join or leave; monotone in the share, p ≤ p′ ⟹ select(p) ⊆ select(p′); naturality of a sampled share, its rate and its independence; weights respected in proportion; selection at a scope equals selection at the root among the workers inside it. Tests: the law tests of [R5](#r5-placement), under **Select**.

### 8. Replica sets and quorum systems

**Definition.** The **replica set** of a key k at scope r around p is R = place(G_e ∩ B(p, r), k, n), a subobject of G ∩ B(p, r); today every replica set is taken at the root scope.

**Definition.** A **quorum system** over a replica set R is a pair of families (Q_w, Q_r) of subobjects of R such that the pullback of any A ∈ Q_w with any B ∈ Q_w ∪ Q_r is not initial.

**Unfolding.** Any two write quorums share a replica, and every read quorum shares a replica with every write quorum. With n replicas, write quorums of size w and read quorums of size r, that is 2w > n and r + w > n. Every quorum must also be attainable: 1 ≤ w ≤ n and 1 ≤ r ≤ n. Since R is a subobject of G ∩ B(p, r), so is every quorum: the quorums of a scoped primitive, such as a hold (section 10), lie in its scope.

**Laws.** Intersection and attainability. Tests: `any_two_quorums_intersect`, `quorums_are_attainable`, `quorum_new_accepts_exactly_the_valid_configurations`, `majority_is_the_smallest_valid_quorum`. How many faulty replicas a quorum system tolerates, and of which kind, is in [section 15](#15-faults).

**Definition (designed, not built yet).** A **lifetime** is one start of a worker: its worker id and its incarnation (section 5). It is **over**, for good, once a certified change of the stem dropped it, or a later start of its worker is known.

The **stem set** of a group is a family (T_e) of finite sets of lifetimes, at most one per worker, indexed by the epochs of one epoch counter (section 5). T_0 = {f}, where f is the lifetime that founded the group.

Its **keepers** at e are K_e = place(T_e, stem, t_e), with t_e the largest odd number at most min(5, |T_e|). Placement ranks a lifetime by its worker id and spreads the keepers over the hierarchy.

T_e′, for the epoch e′ that follows e, is agreed by a write quorum of K_e. The completion of that change, with the set O_e of lifetimes of T_e counted out, is agreed by a write quorum of K_e′.

The **first set** of an object k at e is S_e(k) = place(T_e, k, n_e), spread over the hierarchy the same way. n_e is min(n, |T_e|) for a key with n replicas, and for a hold, the largest odd number at most min(5, |T_e|).

The **decree** of k is one single-decree Paxos whose value is k's first set, run as Vertical Paxos (Lamport, Malkhi and Zhou, 2009). Its acceptors are lifetimes, and its master is the keepers. Its ballots are ordered by epoch, and within an epoch, lowest first:
- (e, 0), the **first ballot**: the first uses at e, which all propose S_e(k), and the transfer of the change to e;
- (e, 1, n, rank), the rounds.

The configuration of every ballot of epoch e is S_e(k), with its read and write quorums.

A set once used is the object's own: a stem change never moves it, and it changes only by the object's own growth, which only grows.

**Unfolding.** The stem set is the one set that every first replica set and every first voter set of the group is taken from.
- It is agreed, where a gossip view is not (section 6), so two workers never take an object's first set from two different sets of workers.
- It is the group, spread out, so first sets spread over every worker it holds, not over a few.
- The keepers are a bounded prefix of it. Agreeing a change costs O(t) whatever |T|, and needs a quorum of the keepers alive, never one of T.

- **Growth.** T takes in newcomers in batches, each change at least half again as large as T, so a group of n forms through O(log n) changes. While T is smaller than 2 · 5, it takes in each newcomer at once, so a small group never waits.
- **Shrinking.** A lifetime that is dead, leaving or degraded is dropped by a change at once. A worker that cannot store must say it is degraded, so it never holds the stem up. A later lifetime of a worker of T replaces the earlier one with the same ranks: nothing it holds moves, and it is no drop. Leaving and degraded lifetimes go fewer than half of T at a time; dead ones in any number, as long as each keeper that accepts the change has them declared dead by its own membership. Changes follow one another without waiting for completions.
- **Carrying.** A change from T_e to T_e′ moves no used set. It changes S_e′(k) only for objects that a newcomer wins a place in, or that lose a dropped lifetime.

  Each member of T_e that learns of e′ votes for no first use at (e, 0) from then on, starting in the same step. Once the change to e is complete, it promises (e′, 0) for every object. This is phase 1 of (e′, 0) for every object at once, and like phase 1 of Vertical Paxos I it reads back to a complete ballot: over e and every earlier epoch of the retained region (below). For each object k it holds anything of, it pushes its **reply** to the rest of S_e′(k): the decision if it knows it, or else its vote at each of those epochs whose first set holds it. Of an object it holds nothing of, its reply is that it voted nothing, and it sends nothing. A lifetime of an earlier stem of the region that runs with its state reports too.

  It reports once each push was taken. A push to a lifetime that is over counts as taken without an answer only once a change dropped that lifetime or its worker lost its state, and the report names it.

  The change is complete once every lifetime of T_e has reported, been dropped, or lost its state, and K_e′ agreed on two sets:
  - R_e′, the lifetimes that reported, of T_e and of the region; those of T_e outside it are the out set O_e;
  - U_e, the lifetimes of T_e′ that the reports name as not reached.

  The **read set** P_j(k), at each epoch j read, is S_j(k) within R_e′. The decree fixes them, so every receiver reads the same replies.
- **The transfer.** A member of S_e′(k) that U_e does not name, once it knows the completion, holds every reply of R_e′. It runs Vertical Paxos's VFindSafe on them, from e down to j_0, the latest epoch whose first ballot is settled for k:
  - a decision gives its value;
  - else, at each epoch j from the top, none if P_j(k) is no read quorum of S_j(k);
  - else the vote in the highest ballot of epoch j gives its value;
  - else, at j_0, the value is **free**: every value is safe at (e′, 0), and a first use at e′ may take S_e′(k);
  - else on to j − 1.

  A member votes the value it found at (e′, 0) in the step in which it learns the decree, so before it answers anything above (e′, 0). Where it found nothing, a round finds the decision.
- **Settled.** (0, 0) is settled. (e′, 0) is settled for k once P_j(k) is a read quorum of S_j(k) at every epoch j from j_0 to e, and the members of S_e′(k) that U_e does not name are a write quorum of it. It is a function of the decrees and placement, so every worker computes it alike, also for an object that nobody holds anything of. A decree never changes, so neither does what it settles.
- **Rounds.** A round at epoch k′ runs once its resolver knows the change to k′ complete, and carries that decree. It is phase 1 of Vertical Paxos I: it reads a read quorum of S_k′, then S_k′−1, and down, the lifetimes of O included. It stops at the first decision or vote found, or below an epoch whose first ballot is settled with no vote found there, where every value is safe. It then settles the value found, or S_k′ if every value is safe, on a write quorum of S_k′. A resolver that needs many objects batches its reads per lifetime of each epoch, and a lifetime that holds nothing of an object answers for it without naming it.
- **Retained regions.** Every worker keeps the stems, R and U of every epoch whose first ballot is not settled for some object, down to the latest epoch settled for every object. Without them, no worker could tell which objects are settled there, since an object nobody used has no state anywhere. Every change reads the whole region, so a lifetime that comes back with its state counts at the next change, and one that comes back makes the keepers propose a change, with nothing to add or drop if nothing else is due. That is activation in Vertical Paxos II: each change's first ballot is a new ballot, and no decree ever changes. An audited action, run by a component in kernel mode through the service manager, may instead declare an epoch's first ballot settled for every object.

- **Sets only grow.** The stem set may lose members; an object's set does not. A first set is taken once, at first use, and grows by the agreed step of its object (section 10 for holds); a stem change never touches it. So the arguments that rest on a set growing into a superset (the floor of a hold's move, a register growth's seal) hold as they are.

**Laws.**

- **One stem set per epoch.** T_e′ is the value of one round of single-decree Paxos among K_e. Every two write quorums of K_e meet, so two certificates for e′ name one set. The same holds for the completion among K_e′. A keeper votes only in slots whose base stem lists its current lifetime, so a keeper that lost its state votes nowhere it may have voted before. Planned tests: `a_stem_epoch_has_one_set`, `two_proposers_agree_one_stem_change`. In the model checker (`stem_model`): plants for a change by fewer than a quorum of keepers, and for a keeper that lost its state and votes.
- **Keepers are a function of the set.** Every worker that knows T_e computes the same K_e. Planned test: `keepers_are_placed_over_the_stem_set`.
- **One decision per object.** The decree is Vertical Paxos, so it suffices that every vote keeps its fundamental invariant: an acceptor votes in a ballot only for a value safe there, that is, for a value with no other value choosable below it, and no two values are voted in one ballot.
  - A first use votes S_e(k) at (e, 0) only where the transfer gave free, and at (0, 0) every value is safe.
  - **The transfer** is VFindSafe on the decreed read sets. Each reply is final below (e′, 0), since its lifetime voted and promised before it pushed. The decree fixes the read sets, and a receiver computes only once it holds every reply, U_e naming those that may not. So every receiver reads the same replies, and they vote one value at (e′, 0). It is safe there because each read set it passes is a read quorum. Two read quorums could give two values, which is why the decree fixes them.
  - **A round** is VFindSafe. Where it stops below a settled (j, 0) with no vote there, every value is safe at (j, 0): had the transfer given a value, every reached member voted it before answering above (j, 0), and they are a write quorum of S_j(k), which meets every read quorum.
  - A lifetime that lost its state is a new acceptor, so no quorum counts one that forgot its vote.

  Planned tests: `an_object_has_one_decision`, `a_stray_first_use_is_adopted_or_dropped`. In the model checker (`decree_model`): the fundamental invariant at every vote, with safety computed from every vote below and exact quorums; one value per ballot; every transfer vote equal to VFindSafe on the decreed read sets; and the settled predicate as computed equal to its definition in every state. Each execution that a review found against an earlier design runs as a scenario that holds, and `outcome_model` still finds each under the design it broke. Planted bugs are found.
- **An object has at most one first set.** Its first set is its decision, and the decree has one.
- **Strays.** A first use that reached fewer than a write quorum before the freeze is a vote like any other. A VFindSafe that finds it adopts it, and one that does not chose nothing there.
- **Completion is live.** Every lifetime of T_e reports, is dropped, or lost its state. A dead worker is dropped, and a worker that cannot store says so and is dropped. A report waits only for pushes, which count as taken once their lifetime is dropped or lost its state, and for the completion before. So every change completes, and decisions are known without a question while nothing is out.
- **Settling catches up.** Take k with latest settled first ballot (j_0, 0). Once a write quorum of each of S_j0(k) to S_c(k) is up with its state, and of S_c+1(k), the change to c + 1 settles (c + 1, 0) for k: every lifetime of the region that is up reports, the proposer waits for those in its view, and one that comes back triggers a change. So a round, and a change, reach back only over epochs whose changes lost a read quorum or missed a write quorum of receivers since the latest epoch settled for every object: bounded by the faults since then, not by the number of changes. Per object, a lifetime keeps its promise and one vote per epoch of the region, or the decision; the latest settled epoch follows from the decrees and placement. Each epoch read needs a read quorum of S_j(k) up with its state, like a register that lost a majority otherwise; the audited action gives up what such a set may still hold.

- **A stem change moves no used set.** Planned test: `a_stem_change_leaves_used_sets_in_place`.
- **Costs.** A join takes the stem with its admission: no frame of its own. A change costs about 3|T_e| + 2|N| + 8t frames for N newcomers. With objects in use it adds one entry per acceptance during the epoch and member of the set, and one per used object and member it newly places. A group of n forms with O(n) frames of stem changes in all, at most about 11n.

Groups that formed apart have two stem sets, from two founders, and can each have placed a first set of one key: that case stays open ([protocol.md, section 13](protocol.md#13-open-questions), item 26). Until the stem set is built, a first set comes from the workers each worker has seen, with the limits of that item.

**What the decree model does not check.** `decree_model` checks the stem-set design, in which a key's first set at an epoch is a function of the stem set there. The first sets that the code chooses until the stem set is built come from another layer: a candidate takes a set from its voter's pin, the voters' answers, its catch-up and advertisements, counts the sets in use, and places one of its own, again as its universe grows (protocol, section 9.5, voter set, rule 3). The decree model has no such choice, so it cannot reach a bug there, however small or large its worlds. Two checks cover that layer: the growth runs of the runtime's simulation (`machines::sim::growth`), random seeds over crashes with kept pins, which found that rule 3 counted no voter's refusal of an epoch as its pin; and the first-set search (`machines::first_set`), every order of three workers over the real `pins` machine, with members' promises, refusals of an epoch, kept pins and starts again, at a scope small enough to search whole.

### 9. State

**Definition.** **Keyed state** is a function from keys to values, replicated on each key's replica set, that declares one of two semantics: `merge` or `linearizable` (planned as one declaration; today the kinds `map` and `register`). Today every worker keeps a full copy of each `map`. A write is applied to the writer's copy and sent to the key's replica set, which serves the reads of other workers, and anti-entropy with one random worker every 2 seconds brings every copy up to date ([protocol.md, section 13](protocol.md#13-open-questions), item 21). A map is therefore bounded by one worker's memory.

**Definition (`merge`).** The replicas of a mergeable value form a join-semilattice (S, ⊔, ⊥), a thin category in which ⊔ is the coproduct and ⊥ the initial object; a replica that has received the updates U holds the colimit ⊔U.

**Unfolding.** Merge is associative, commutative and idempotent, with ⊥ as its identity, so the colimit of a set of updates does not depend on their order, grouping or repetition: replicas that received the same updates hold the same state. Convergence is the existence and uniqueness of that colimit. Every local update is inflationary, s ≤ u(s). Each kind is a semilattice:

- `map`: per key, the entries (premise, tag, value or tombstone) form a chain by premise, then tag, whose join is the maximum; the map is the product of these chains over all keys.
- `log`: sets of entries under union.
- `blob`: sets of chunks, addressed by their hash, under union.

**Deltas.** A state that is the join of its join-irreducible parts (single entries, single chunks) has an optimal delta Δ(a, b), the parts of a not below b: Δ(a, b) ⊔ b = a ⊔ b, and every c with c ⊔ b = a ⊔ b lies above Δ(a, b).

**Watches.** A **projection** is a join-preserving map π: S → S′, such as the entries of a `map` under a key prefix. A **watch** is a read-only replica of π(s), and its **cursor** is an element of S′, or a version vector, that only grows; the values a watch reports may be overwritten or removed.

**Definition (change).** The **rows** of a state are what it holds: the present (key, value) pairs of a `map`, the entries of a `log`. A **change** of rows is an element of the free abelian group ℤ[Row], a **Z-set**: an insert is +1, a removal −1. The **edge** edge(x, δ) = rows(x ⊔ δ) − rows(x) turns a lattice delta δ into the change it makes to the rows of the state x it is joined into ([R12](#r12-change-group)).

**Definition (query).** A **query** Q is a map from an input to a result in a **carrier**: a join-semilattice, labelled **monotone**, or an abelian group, labelled **linear**. An **operator** is a query that is a morphism of its label's category: of join-semilattices with ⊥ (it commutes with joins), or of abelian groups (it distributes over sums). The edge is the one functor between the two. **Derived state** is the result of a query kept up to date from the changes of its input; **partitioned derived state** keeps it per block of a split of the input and combines the blocks ([R13](#r13-query)).

**Definition (`linearizable`).** Each replica holds a tagged value, so replicas again form a chain under the tag order; a history of operations, ordered by real-time precedence, is a thin category, and it is **linearizable** when it has a linearization: a functor into (ℕ, ≤) that is injective on objects and lists a legal sequence of the register.

**Unfolding.** A linearization is a linear extension of real-time precedence in which every read returns the value of the latest write before it; failed operations may be counted as taken effect or not. Merging by the largest tag gives convergence, but not recency: a read must see the latest completed write. A register therefore runs every operation through a quorum system (section 8), and a read writes back what it read. This is why `linearizable` sits one rung above `merge` on the coordination ladder (section 12).

**Laws.** The laws of [R1](#r1-merge) for `merge`, of [R12](#r12-change-group) for changes and of [R13](#r13-query) for queries; a linearizability check of every simulated history for `linearizable` ([R4](#r4-quorum-system)).

### 10. Holds and fences

**Definition.** A **hold** is an epoch counter (section 5) on a replica set within a scope, together with a partial function holder: E ⇀ G from its epochs to workers, so that each epoch has at most one holder.

**Unfolding.** Acquiring a hold increments its epoch counter, and the increment names the holder; quorum intersection (section 8) gives each epoch one holder. A hold has no deadline: the holder's authority is its epoch, and it lasts until a newer epoch exists. The epoch carries the certificate of its grant: the signed votes of a quorum of its voters, each "epoch e of this instance to this start", which anyone who knows the voters' keys checks ([section 15](#15-faults)). A handover is a grant too: the voters vote for the next epoch and the successor at once, so the two tenures meet with no gap and no overlap. A hold has one instance per scope: one for the group, or one per node for a machine hold, whose voters are the workers on the node. The hold is the one service primitive for acting alone; its wire form and fencing are described in [replication.md](replication.md#hold-leaderless-quorum).

**Definition.** A **fence** at a sink k is a functor ε: (A_k, ≤) → (E, ≤) from the effects the sink takes, in the order it takes them, to the epochs they carry, together with the set of effect ids it has taken.

**Unfolding.** A sink takes an effect only if its epoch is at least the largest it has taken, and only once per effect id: it never takes an older epoch after a newer one. The fence's state, a pair (largest epoch, set of ids taken), is a join-semilattice under (max, ∪), and taking an effect is inflationary and idempotent. The set of ids grows with every effect the sink takes (bounded memory is planned). Every effect of a holder therefore factors through the epoch it was made under, and a former holder's late effect is refused.

**Definition.** A **certified fence** is a fence whose arrows exist only at certified epochs: it pins the voters V of one instance by key, and takes an epoch e, with an effect or a raise, only together with a certificate of e valid for V.

**Unfolding.** A fence that takes any epoch it is shown is fenced out by anyone who can send it a large one; a certified fence is fenced out only by an epoch a quorum of V granted. Shown a second valid certificate for an epoch it took, naming another holder, it refuses it and keeps the two as proofs against the voters in both. A plain fence remains for sinks that cannot check signatures, and trusts whoever can reach them.

**Definition.** A **move** of an instance's voters is an arrow V → T between voter sets with V ⊊ T, certified by a quorum of V: each voter's seal of (V, T, ballot) with the newest epoch it granted. The largest of those epochs is the move's **floor**. The moves of an instance compose into one chain V₀ → V₁ → ⋯ → Vₙ, and a voter set of the chain is the codomain of at most one move.

**Unfolding.** Every epoch granted on V was voted by a quorum of V, which meets the quorum that sealed the move, so the floor is at least every epoch granted on V; a voter of T grants only above the floor. The epochs granted along the chain therefore form one counter, with at most one holder per epoch, and the holder of the floor keeps its epoch on T. A certified fence pinned to V takes a certificate of T only together with the moves from V to T, and then raises its epoch to their floor: it follows the chain, and never takes an epoch that V's quorum did not order.

**Laws.** Tests: `sink_fence_refuses_stale_tokens`, `sink_fence_takes_each_key_at_most_once`, `sink_fence_is_idempotent_under_duplicate_delivery`, `the_fence_takes_only_certified_epochs_and_catches_equivocation`, `a_certificate_needs_a_quorum_of_distinct_valid_voters`; in the model checker, `a_forged_certificate_is_refused`, `a_trusting_fence_is_found` and `a_sink_without_certificates_is_found`. Moves: `a_hold_used_alone_moves_to_three_with_its_holder`, `two_movers_with_different_sets_move_to_one`, `an_install_without_a_quorum_of_the_old_set_changes_nothing`.

### 11. Calls

**Definition.** Calls are the morphisms of a monoidal category whose objects are lists of WIT types, with sequential composition g ∘ f, parallel composition f ⊗ g (running at once), the empty list as unit, and a symmetry that swaps two parts.

**Unfolding.** On pure functions this is a symmetric monoidal category: f ⊗ g and g ⊗ f agree up to the swap, and the interchange law (f ⊗ g) ∘ (f′ ⊗ g′) = (f ∘ f′) ⊗ (g ∘ g′) holds. Calls with effects satisfy interchange only as an inequality of behaviours, (a ‖ b) · (c ‖ d) ≤ (a · c) ‖ (b · d), and a · b ≤ a ‖ b: running parts one after another is always one of the behaviours of running them at once ([composition laws](#composition-laws)). A string diagram of effectful calls therefore stands for the set of schedules it allows.

```mermaid
flowchart LR
    A(["A"]) --> f["f"]
    B(["B"]) --> g["g"]
    f -- "C" --> h["h"]
    g -- "D" --> h
    h --> E(["E"])
```

The diagram is h ∘ (f ⊗ g): f and g run at once on A and B, and h combines their results.

**Definition.** A call's **target** is a selector, evaluated on the view at the caller's scope, that names the set T ⊆ G ∩ B(p, r) of workers it goes to: `worker(w)`, the named worker; `key(k)`, the first-ranked worker for k that is not overloaded; `any`, a worker chosen by load; `all`, every worker. Its **reply** is one value, none, or a stream. (Planned as one call; today's Rust code offers `call`, `call_key`, `call_any` and `broadcast`.)

**Composites.**

- A **task group** is a parallel composite f₁ ⊗ … ⊗ fₙ with one deadline, the meet of its parent's deadline and its own; no part outlives it ([R7](#r7-task-groups-partly-planned)).
- A **gather** takes the n results of a task group as a bag, the quotient of Bⁿ by all permutations, because they arrive in any order; it names how many it needs (all, first, at least k).
- A **reduction** of parts in a monoid (M, ⊕, e) is the unique monoid homomorphism List(A) → M that extends f: A → M, since lists are the free monoid. It factors through bags, the free commutative monoid, exactly when ⊕ is commutative, and through finite sets, the free join-semilattice, when ⊕ is also idempotent ([R2](#r2-reduction-planned)).
- **Scatter-gather** is a reduction after a task group after a copy: reduce ∘ (f₁ ⊗ … ⊗ fₙ) ∘ copy.
- A **pipeline** is composition in the Kleisli category of lists: each stage A → List(B) emits zero or more items for each item it reads.

**Definition.** A function's **law** is its grade in the ordered monoid ({1, R, I, O}, ·, 1) with 1 ≤ R ≤ I ≤ O, and a function of grade g is an arrow A → T_g B of the graded monad T, so that law(g ∘ f) ≤ law(f) · law(g).

**Unfolding.** R is `read-only`, I is `idempotent`, O is `once`, and 1 is a computation with no effect, the unit. Read-only functions are idempotent, and every function is a `once` function, so the grades order the classes by inclusion. Running f and then g has the grade in the row of f and the column of g:

| f, then g | 1 | R | I | O |
|---|---|---|---|---|
| **1** | 1 | R | I | O |
| **R** | R | R | O | O |
| **I** | I | I | O | O |
| **O** | O | O | O | O |

A read followed by a write is not idempotent in general: reading a counter and writing one more is an increment, although each step is idempotent alone; nor are two idempotent writes when the second depends on what the first wrote. A write followed by reads is idempotent, because the write covers what the reads see. The SDK may lower R · I and I · I to I only when no write takes an argument derived from an earlier read of the same or an unknown service (planned). Today the SDK types each function's handle by its declared grade, and the callee's grade alone decides retries: no call has a retry or a hedge of its own. Tests: the SDK's refusals of `.retry(..)` and `.hedge_after(..)` (`retry_removed`, `hedge_removed` in `crates/noxerve-sdk/tests/ui`), and `the_callee_law_decides_retries`.

### 12. Agreement

**Definition.** The **coordination ladder** is the chain of rungs 1 < 2 < 3 < 4 (computed, coordination-free, leaderless quorum, leaderless consensus), ordered by what they cost, and an operation runs on the least rung at which its laws keep its result and its invariants correct.

**Unfolding.** The rungs are defined in [When coordination is needed](#when-coordination-is-needed): a pure function of shared inputs; a join-semilattice merge; an overwrite whose reads must see the latest write, or one holder per epoch; an order agreed by a majority.

**Law (a computed answer is only as agreed as its inputs).** A rung-1 answer f(x₁, …, xₙ) is agreed exactly as strongly as the weakest of its inputs: equal inputs give equal answers, and nothing more is promised. Placement over a view is a function of gossip, which is coordination-free, so it is only eventually agreed; results that depend on it must be fenced by an epoch, today a hold's epoch (section 10), later the view epoch that `place` will return (planned).

### 13. Links, admission and permissions

**Definition.** The **links** form a symmetric relation L ⊆ P × P, and a link carries a sequence of **frames**, byte strings delivered whole and in order; a **relayed link** is a path of at most three links whose two ends run one session through it.

**Unfolding.** Two processes talk only over a link or a relayed link; the processes between the ends of a relayed link are **relays**, which pass bytes on and see neither content nor keys. A **partition** splits P into parts with no link or relayed link between them ([protocol.md, sections 3 and 4](protocol.md#3-frames)).

**Definition.** A process's **admission** is a function adm_p: (peer ID, credential, detail) → {allow, deny(reason)}, asked once for every link.

**Unfolding.** Each process decides for itself about every process that opens a link to it, with no agreement step; a group is the set of workers of one service that have admitted each other ([protocol.md, section 9.7](protocol.md#97-admission-and-joining)).

**Definition.** A **start** is a pair (worker id, incarnation). While a start s joins, an address it was given is **settled** once the worker there refused s, or a count of attempts in a row got no answer. Its **dependence** D(s) is the set of starts behind its addresses that are not settled, all of them joining themselves; D is undefined at s while the start behind one of those addresses is not known to be joining. The **closed set** C(s) is the least set that holds s and contains D(t) for every t in it; it is defined when D is defined at each of its elements.

**Unfolding.** Any one admission releases a joining start, so a group reaches s only along a chain of admissions, from a member to a start that depends on it and so on to s. A chain that ends in C(s) has its last part inside C(s), since D leads from C(s) only into C(s), and none of its starts is in a group: no admission can reach any of them. A start knows its own D; it learns the rest from **reports**, each the value of D at one start with a number from a counter (section 5) of that start. Two reports of one start merge to the one with the larger number, so a set of reports is a join-semilattice, and the order and repetition of their delivery do not matter. A start whose set is closed **founds** (it starts a group), fails, or waits, as its program says.

**Law (founding).** If a member of a group can still admit any start of the closed set, nobody in it founds; and of the starts that may found and whose sets meet, at most one founds, also when a start between them stops and a later start of its worker answers in its place. A start that may found gives way to the smallest start of its set that says it may, if smaller than its own, says from then on that it does not, for good, and founds only once it gave way to none and no other start of its set says it may: the relation of giving way follows the order of starts down, so it has no cycle, and the smallest start of a set gives way to none. Only a founding that the program forces breaks this, by its choice. For take the first start t of C(s) that is admitted after its report was made. Its admitter is in D(t), so in C(s), and was admitted before t, but after its own report, which said that it was joining: so t was not the first. A start that learns, as it joins, that a later one passed it is over, and the worker goes on as a new start, whose dependence is undefined until its addresses have answered it. The law speaks of the addresses as the reports settled them. A member behind an address that was settled as silent, and answers again later, is outside it ([security.md](security.md#known-limits)). Tests: `no_worker_founds_next_to_a_group_that_can_admit_it`, `three_workers_found_one_group_whatever_their_addresses`, `a_crash_of_a_joining_worker_starts_no_second_group`, `two_founders_found_one_group_when_one_starts_again`, `two_founders_in_a_ring_found_one_group_when_a_waiting_worker_starts_again`, `a_founding_that_waits_on_a_worker_down_for_good_is_told_and_forced`, `a_worker_that_goes_on_as_a_later_start_breaks_no_law` and `random_orders_of_events_hold_the_laws` ([`machines/join/model.rs`](../crates/noxerve-runtime/src/machines/join/model.rs) and the files beside it).

**Definition.** A **caller credential** denotes a set of permitted calls, and attenuation is a map c ↦ c · b with perm(c · b) ⊆ perm(c); a **trust set** carries one revocation epoch, and a credential is valid while its epoch is at least the trust set's. A trust set also carries a **floor**, a map f from subjects to subject epochs, 0 where undefined, and a credential c of subject s(c) with subject epoch e(c), 0 where it has none, is valid only while f(s(c)) ≤ e(c). Floors only grow, f ≤ f′ pointwise from one trust set to the next.

**Unfolding.** Any bearer can narrow a credential and none can widen it; raising a trust set's epoch revokes every older credential at once, and no clock is read. Raising the floor of one subject revokes every credential of that subject below it at once, and leaves every other subject's credentials as they were. Tests: `attenuation_cannot_widen`, `attenuation_never_widens`, `raising_the_epoch_revokes`, `no_clock_is_read` ([`credential/tests/credentials.rs`](../crates/noxerve-credential/tests/credentials.rs)), `a_floor_refuses_exactly_its_subjects_credentials_below_it`, `a_floor_revokes_its_subject_only` ([`credential/tests/floors.rs`](../crates/noxerve-credential/tests/floors.rs)), and `spec/vectors/credentials.json`.

**Definition.** A **handle** (planned beyond callables and caller credentials) is a tuple h = (kind, target, rights, account, epoch, possessor, chain) of a kind from the finite set 𝒦 of kinds, a target, which is an object of that kind, the rights, an element of the kind's finite meet-semilattice of rights (Ω_kind, ⊓, ⊤), the account it acts for, or the cluster, with the subject epoch se(h) of the credential that proved it, an epoch, the possessor, a pair of a group and an account that may use it, and the chain id, made from its issue and each pass. An **object** is a declared state object of a service or an installed content package (planned). **Narrowing** by b ∈ Ω_kind is the map n_b(h) that replaces rights(h) by rights(h) ⊓ b and keeps every other field.

**Unfolding.** Handles that differ only in their rights form a thin category, with an arrow h → h′ when rights(h) ≤ rights(h′); narrowing is a functor on it that is deflationary, n_b(h) ≤ h, and n_b ∘ n_c = n_{b ⊓ c} = n_c ∘ n_b, so the narrowings form a commutative idempotent monoid acting on handles, and no composite of narrowings widens a handle. A caller credential (above) proves the account a caller acts for, and the check of the callee's access list that follows it issues a handle of the kind `interface` whose rights are the calls that list allows. A callable (section 14) is a handle of the kind `callable`. What a host grants a component at start (its declared state and holds, the interfaces it imports, and in kernel mode the kernel interfaces) are handles too, and everything not granted does not exist for the component; the host's imports themselves, the outer wall, are not handles. Each operation of a kind is labelled **monotone**, which runs on rung 2 or below with no coordination, or **coordinating** (section 12); freeing what a removal left, an answer of absence that a possessor acts on, and every operation of a hold are coordinating. The kinds, their operations and how each is distributed are in [handles.md](handles.md).

**Definition.** The **owning service** of an object is the one service whose code keeps it, a function from objects to services Σ, as the mark λ is from workers (section 4).

**Definition.** **A worker's handles** H_i(w) is the set of handles a worker w holds after its i-th step (planned), written H(w) when the step does not matter; it is a function of a worker, not the set H of clusters of section 2.

**Unfolding.** The set is not monotone in i, since a worker drops handles, and handles are revoked. It grows only in four ways, so that there is no ambient authority. For every h ∈ H_{i+1}(w) ∖ H_i(w), either w issued h and the owning service of target(h) is w's service; or h arrived in a value of a call or a reply from a process that held some h′ with h ≤ h′; or the host granted h at w's start, within what w's manifest declares; or the worker that started w held some h′ with h ≤ h′.

**Definition.** A **floor** is the lowest value still accepted. Each target t has one floor φ(t), an epoch merged by the largest value, and a set of revoked ids ρ(t), merged by union (planned). A handle to t is issued with epoch(h) = φ(t). It is **valid** at a worker that holds φ(t) and ρ(t) when epoch(h) ≥ φ(t), no id of chain(h) is in ρ(t), and, if it acts for an account, se(h) is at least that subject's credential floor in the trust set. A use of h over a link ℓ is **accepted** when h is valid and possessor(h) = prov(ℓ), the group that ℓ's admission proved with the account that the credential presented on ℓ proved.

**Unfolding.** Raising φ(t) by one revokes every handle to t at once, adding an id to ρ(t) revokes every handle whose chain holds it, and raising a subject's credential floor revokes every handle that acts for it; no clock is read, and a worker never takes a lower floor or a smaller set, so a revoked handle never becomes valid again. A use of h is checked at the worker that hosts t, inside its NoXerve, before the service's code runs. A revocation writes to a quorum of each replica set that keeps φ(t) and ρ(t), so a use that needs a quorum of t's replicas meets a replica that refuses it, and a use that one replica serves is refused once that replica holds the change. Since prov is a function of the link, a handle accepted over ℓ is refused over every link ℓ′ with prov(ℓ′) ≠ possessor(h), so a copy of it replayed from another group or account is refused.

**Laws.** Narrowing never widens, is idempotent, and narrowings commute; a worker gains handles only in the four ways; a handle below the floor, or with a revoked id, or of a revoked subject, is refused; a handle is accepted only over a link that proves its possessor; every object has exactly one owning service. The tests for caller credentials are `attenuation_cannot_widen`, `attenuation_never_widens`, `raising_the_epoch_revokes` and `no_clock_is_read`, and the planned tests for every kind are `narrowing_never_widens`, `narrowings_commute`, `a_worker_gains_handles_only_in_four_ways`, `a_handle_below_the_floor_is_refused`, `a_suspended_accounts_handles_are_refused`, `a_sealed_handle_from_another_group_is_refused` and `every_object_has_one_owning_service` ([handles.md](handles.md#laws-and-tests)).

**Definition.** **Kernel mode** is the grant of the handles of the kernel world, a superset of the user world of platform interfaces, made only when the package declares it and its host grants it.

**Unfolding.** A component that imports a kernel interface without both the declaration and the grant does not start ([architecture.md](architecture.md#kernel-mode-and-user-mode)).

### 14. Packages, interfaces and values

**Definition.** A **package** is a tar stream with its manifest and component, named by its **digest**, the BLAKE3 hash of the stream; a **signature** is a publisher's signature over the digest, and a **revocation list** is a signed set of digests and keys numbered by an epoch.

**Unfolding.** The same contents give the same digest, so a signature holds for every compression of them; a host takes a revocation list only if its epoch is larger than the newest it holds ([packages.md](packages.md)). Tests: `spec/vectors/pkg.json`, `spec/vectors/signing.json`.

**Definition.** An **interface** is a set of typed functions and resources declared in WIT: objects and morphisms of the category of calls (section 11); a **session** is an instance of a resource, a value with state of its own whose methods are calls.

**Definition.** A **value** is a NoxDataType payload, a CBOR data item together with a table of **callables**; a callable is a value that names a function of the worker that created it, so that any holder can call it.

**Unfolding.** A callable always runs on the worker that created it; it is a handle of the kind `callable` (section 13), so holding one is the permission to call it ([datatype.md](datatype.md)). Tests: `spec/vectors/datatype.json`.

**Definition.** **Evolution** is the preorder ⊑ on the packages of one service in which p ⊑ q when q may run beside p and replace it: on the types of their values, a ≤ b when the decoder of b accepts every value of a with the same meaning; on functions, f ⊑ g when each parameter type of f is ≤ the one of g, the result type of g is ≤ the one of f, and the grade of g (section 11) is at most that of f; on interfaces, each function of the first evolves to the function of the same name in the second; on packages, each exported interface evolves to the one of the same name, and each declared state is declared again alike. A change from p to q is **same** when p ⊑ q and q ⊑ p, **compatible** when only p ⊑ q, and **breaking** otherwise; versions are semantic versions, and a compatible change needs a new feature version, a breaking one a new compatibility class.

**Unfolding.** Parameters are contravariant and results covariant, as for any function type, so an old caller's calls still type-check against q and q's results against the old caller's types. A record may gain `option` fields, since a missing one is read as `none`; a variant, enum or flags may gain cases where values flow in and lose them where values flow out; primitives are related only to themselves. ⊑ is reflexive and transitive, so a chain of allowed versions is allowed as a whole ([protocol.md, section 8.11](protocol.md#811-evolution)). Tests: `fits_itself`, `fits_transitively`, `fits_soundly` (against a model of NoXerve's decoder) and `laws_are_preordered` in `crates/noxerve-pkg/tests/evolution/main.rs`.

### 15. Faults

**Definition.** A **run** assigns each process a sequence of steps, and a **fault class** is a set of sequences that a faulty process may take; the three classes form a chain Crash ⊆ Recovery ⊆ Byzantine, a thin category under inclusion.

- **Crash.** A process follows the protocol until some step, and takes no step after it.
- **Crash-recovery.** A process follows the protocol, may stop, and may start again from its durable state under a new incarnation (section 5). With **amnesia**, it starts again with part or all of that state lost; it then counts as faulty until it has recovered by reading a quorum (as the epoch counter's law 6 requires, [R10](#r10-epoch-counter)).
- **Byzantine.** A process takes any sequence of steps at all, including messages the protocol never sends; it cannot sign with another process's key.

**Unfolding.** Every crashed process is also a crash-recovery process that never starts again, and every crash-recovery process is also an arbitrary one, so the classes are nested. Tolerance is order-reversing: an object that tolerates a class tolerates every smaller one. A process outside every fault class is **correct**, or honest.

**Definition.** A **quorum system** over the replicas (or voters) V of one object is an up-set Q of the subsets of V, equivalently a monotone map χ_Q: (𝒫(V), ⊆) → ({0 < 1}, ≤); its **fail-prone sets** are the down-set F_f = {F ⊆ V : |F| ≤ f}; and its **fault model** is the pair (Q, b) with a **liar bound** b ≤ f. It **tolerates** the model when:

- **Meets (consistency).** For all A, B ∈ Q and every F ∈ F_b, the pullback A ∩ B is not a subobject of F: |A ∩ B| ≥ b + 1.
- **Availability.** For every F ∈ F_f, some A ∈ Q is disjoint from F.

**Unfolding.** A superset of a quorum is a quorum. The meet law says that two quorums share at least b + 1 replicas, so at least one that does not lie; availability says that the silence of f replicas always leaves a quorum. Section 8's read and write quorums are the case b = 0. A family of sets of processes that may fail together, closed under subsets, is a **fault structure**; the threshold structure F_f is one, and the failure of a whole cluster adds that cluster to it. With n replicas, quorums of size q and at most f faulty:

| Fault model | Liar bound b | Meets | Least n | Quorum | Tolerates |
|---|---|---|---|---|---|
| A: crash and crash-recovery, signed (the default) | 0: liars are detected, not masked | at least 1 replica | 2f + 1 | majority, ⌊n/2⌋ + 1 | f < n/2 |
| B: `byzantine` (declared, planned) | f | at least f + 1 replicas, so one honest | 3f + 1, on pairwise distinct nodes | ⌈(n + f + 1)/2⌉, 2f + 1 when n = 3f + 1 | f < n/3 |

**The fault model.** NoXerve's quorums are majorities ([L18](facts.md#layer-4-state)), so an object keeps its laws while fewer than half of its replicas are faulty at once by crash or crash-recovery, amnesia included. A Byzantine worker is detected and evicted, not masked. Holds are built this way: their votes and answers are signed, their epochs carry certificates, and two votes of one key for two holders of one epoch are a proof that stops every worker of the hold from counting that voter. For the other objects, and for eviction through the trust epoch, this is planned:

- **Statements.** Every replicated write (a delta, an append, a register write, a pin), every quorum answer (a read reply, an acknowledgement) and every vote (a grant, a promise, an acceptance, an epoch increment) is signed by the process that makes it, over its content, its object and the trust epoch it was made under. A correct process applies, counts or passes on no statement that does not verify, so a worker can write only as itself. Calls are not statements, and no reply to a call counts toward a quorum.
- **Certificates.** A quorum of signed votes or acknowledgements is a certificate: a hold's epoch carries the certificate of its grant, and a completed linearizable write keeps its certificate of acknowledgements.
- **Proofs.** Two statements signed by one key that no correct process signs together form a proof: two values for the same object, key and tag, or two votes for different holders in one epoch (equivocation); an answer that denies what a certificate shows the same key signed (contradiction); or a statement that breaks its object's rules (an invalid statement). Every process checks a proof from public keys alone, without trusting whoever passes it on.
- **Eviction.** Any process that holds a proof proposes a compare-and-set on the root cluster's **trust epoch**, an epoch counter ([R10](#r10-epoch-counter)) whose voters accept exactly when the proof verifies. The new trust epoch removes the key from the trust set, raises the credential revocation epoch, so the worker's credentials stop working, and drops the worker from every agreed view; from then on, correct processes refuse its statements. Eviction needs no clock and no judgement: the proof is the whole case.

Under model A, a liar in the meet of two quorums can break the safety of what that meet decides, but only by signing the contradiction, which ends with its eviction; it can never forge another worker's writes. Under model B (planned), quorums whose meets hold f + 1 replicas carry the newest signed value from any write quorum to any read quorum: dissemination quorums over signed values. Linearizable keyed state under model B also needs certificates: a write is certified by a quorum of signed acknowledgements, and a reader takes a value only with its certificate, or when f + 1 replicas report it alike. A machine that lies, lies with all its processes, so the replicas of a `byzantine` object are on pairwise distinct nodes, and f counts nodes.

**What declares `byzantine`** (planned): keyed state (`consistency = "byzantine"`), holds (`faults = "byzantine"`), the epoch counters under them, and the agreed view and trust epoch of a group that declares anything `byzantine`. State that merges needs no declaration: every entry is signed by its writer, so a liar changes only its own entries, merge is a join, so the order and repetition of delivery cannot be exploited, and equivocation is a proof; gossip with every replica defeats a liar that withholds.

**Fault bounds.** Every bound applies to one quorum system at a time, never to P as a whole:

1. **Per quorum system.** For a key k at scope r, let R(k) be its replica set, a subobject of G ∩ B(p, r), and F ∩ R(k) the pullback of the faulty set F ↪ P along R(k) ↪ P. The key keeps its laws while |F ∩ R(k)| < |R(k)|/2 under model A, and, for state declared `byzantine` (planned), while |F ∩ R(k)| < |R(k)|/3 with |R(k)| = 3f + 1. No other key's replicas count.
2. **Rolling replica sets.** R(k) is a function of the view (section 8), so it changes when the view does. It changes at a handover epoch of the key's epoch counter ([R10](#r10-epoch-counter)), from R_e(k) to R_e′(k), and until the handover epoch e′ completes, both the old set and the new set must each stay within the bound. Keyed state with `linearizable` consistency does not roll: its R(k) is pinned at the key's first use and only grows, from R to R′ ⊋ R, by an agreed step on R (a growth: a majority of R promises it, then seals the value and R′, then a majority of R′ takes the value), when the key was first used while fewer than the declared count of workers were known. A handover to a set that does not hold the old one is planned.
3. **Correlated failure.** The failure of a cluster C = B(p, r) makes every replica in R(k) ∩ C faulty at once. A key survives the failure of any one cluster of a given height only if no such cluster holds more than f of its replicas: its replicas are spread over the branches of the hierarchy H, at most f under any one of them (planned; today replica sets are taken from the ranking alone, and a node's cluster only reorders a ranking). A hold scoped to a cluster has all its quorums inside that cluster (section 10), so it is lost with the cluster.
4. **The root.** No quorum system spans the root cluster: every quorum lies in the replica set of one object. So there is no global failure bound: a faulty set F stops exactly the keys k whose bound F ∩ R(k) exceeds, and a failure that meets none of k's replicas does not affect k.
5. **Membership is not a quorum.** Membership is a join-semilattice spread by gossip (section 6), with no meet law, so no fault bound protects it. Under `byzantine` (planned), declaring a worker dead needs K > f confirmations of the suspicion, each signed by a different worker, so that f faulty workers cannot remove a correct one.
6. **Trust roots.** Issuer, publisher and revocation keys are the only objects every process of the root cluster trusts. Each declares its own bound: it is a threshold key shared by n key holders, or a single key (k = n = 1), and a signature is valid exactly when a set S of key holders with |S| ≥ k made it. The signing sets form an up-set of the subsets of the key holders, so up to k − 1 compromised key holders cannot sign, and signing stays possible while at most n − k of them are unavailable. The key record states k and n, and a record is refused unless its shares lie on one polynomial of degree exactly k − 1, so the declared k is the true one ([protocol.md, section 8.10](protocol.md#810-threshold-keys)).
7. **A group with no member left.** A group goes on admitting new starts while it keeps a member, a worker out of limbo that joined and did not leave, or a start set to found. Once every worker is in limbo or down, the starts left, in limbo or joining with their stored state, start again only from a start set to found (protocol section 9.7), and if each is set to fail, each ends unreachable at once and frees its addresses. This is a known limit, which a start that holds the group's state and resumes the group (planned) lifts. The growth simulations keep their faults within it, taking a loss or a crash only while another worker of the group is out of limbo, and count the faults they refuse so; a scripted run of the case checks the outcome stated here.

**Laws.** Under model A, majority quorums over each replica set meet and are available: `any_two_quorums_intersect`, `quorums_are_attainable`, `majority_is_the_smallest_valid_quorum`. For holds, every vote and answer verifies under its maker's key alone (`votes_and_answers_verify_under_their_key_alone`), two certificates for one epoch prove the voters in both (`two_certificates_for_one_epoch_prove_the_voters_in_both`), and with a voter that signs anything, no sink takes two holders of one epoch and every pair of certificates for one epoch convicts the liar and no one else (`an_equivocating_voter_is_convicted`, `an_equivocating_server_is_convicted`). Under crash-recovery with amnesia, the epoch counter's laws hold with fewer than a quorum of replicas without their state at once (`epoch_recovery_reads_a_quorum_first`). A threshold signature needs k key holders: k − 1 commitments make no request, a share from outside the request, a missing share or a wrong share makes no signature, and a record whose shares lie on a polynomial of lower degree than its k claims is refused (`refusals_match` and `records_match` in `crates/noxerve-pkg/tests/threshold_vectors.rs`, and the unit tests of `noxerve_credential::threshold`). Planned: a superset of a quorum is a quorum; under model B, every two quorums share at least f + 1 replicas, and the replicas of a `byzantine` object are on distinct nodes; every statement a correct process applies verifies under its maker's key at a trust epoch that trusts the key; every proof verifies everywhere, and no two statements of a correct process form one; under model A, every run whose safety breaks ends with a correct process holding a proof; after an eviction, no correct process applies a statement by the evicted key; spread replica sets put at most f replicas under any cluster of the stated height.


### 16. State machines and drivers

**Definition.** A **state machine** with inputs I and outputs O is a coalgebra σ: S → (S × O\*)^I of the functor F(X) = (X × O\*)^I: a Mealy machine whose step from a state s and an input i gives the next state and a finite list of outputs. Its **behaviour** from a state s is the map β_s: I\* → (O\*)\*, defined by β_s(ε) = ε and β_s(i · w) = o · β_s′(w) where σ(s)(i) = (s′, o); β is the unique morphism of coalgebras from (S, σ) into the final coalgebra.

**Unfolding.** A state machine reads only its state and its input. An input is a frame that arrived, a tick of the pacer, the result of a write to storage or of one of the service's functions, or a request of the service; an output is a frame to send, a write to make, a function to run, an answer to give or an event to report. A state machine reads no clock, draws no entropy from the host and touches no link, file or task: every choice that looks random is a draw by pedigree (section 7, [R5](#r5-placement)), a function of its inputs.

**Definition.** The **composite** of state machines M₁, …, M_n under a **wiring** w is the state machine on S₁ × … × S_n whose step feeds the input to the machine w names, and feeds every output that w addresses to another machine to that machine, in order, until no output is addressed inside; the other outputs leave, in the order they were given.

**Unfolding.** NoXerve's **core** is one such composite: the machines `links`, `view`, `leave`, `calls`, `blobs` and `effects`, each owning its own state ([architecture.md](architecture.md#the-deterministic-core)). The `join` machine runs before a worker is in its group, and the `register` replicas and holds are state machines of the replication crate that NoXerve drives outside the core (planned to join it). A machine reaches another only through an output the wiring carries, never through shared state, so the composite has no locks.

**Definition.** A **driver** is a state machine whose inputs are the core's outputs and the **events** of its process (a frame arrived, a link opened or closed, a write completed, a function returned, the pacer ticked), and whose outputs are the core's inputs; a **run** is the feedback composite of the core and its driver.

**Unfolding.** The driver is the only code of NoXerve that acts outside its state machines: it reads the clock, draws entropy, sends and receives on links, writes to storage and runs tasks, each through an import of the host. Everything inside WebAssembly is deterministic, and every nondeterministic input enters through a host import ([D1](decisions.md#one-method-noxerve-as-a-webassembly-library)). Its own step decides nothing; it turns each event into an input and each output into an action. The **pacer** is its one source of ticks: an increasing sequence of inputs that carry no value, from which the core counts membership's rounds, the one rhythm it keeps. A wait ends on an event, never on a count of ticks or rounds ([decisions.md](decisions.md#the-decision-checklist), question 3). Two drivers that see the same events in the same order give the core the same inputs, so a simulation that makes the events, from one seed, replays a run exactly. Once NoXerve is a WebAssembly library, the simulator runs that build only, the exact file that ships, and gives it those events through the same imports; today it drives the Rust code of the same core ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)).

**Laws.**

- **Determinism.** The step reads the state and the input alone, so the behaviour β is well defined: two state machines built alike, given equal sequences of inputs, give equal sequences of outputs, step by step. A run of the core is therefore fixed by its inputs, which the driver can record and replay. Tests: `a_pure_machine_obeys_both_laws` and `hash_order_breaks_the_determinism_law` ([`noxerve-machine`](../crates/noxerve-machine/src/lib.rs)); `membership_is_deterministic` ([`membership/tests/machine_laws.rs`](../crates/noxerve-membership/tests/machine_laws.rs)); `epoch_replica_is_deterministic`, `register_replica_is_deterministic` and `hold_voter_is_deterministic` ([`replication/tests/machine_laws.rs`](../crates/noxerve-replication/tests/machine_laws.rs)).
- **The state is the whole state.** For every prefix u and continuation w, a copy of the state reached after u gives β(w) as the state itself does: nothing outside the state carries from one step to the next, no global, no thread-local and no lock shared with another machine. Tests: `state_outside_the_machine_breaks_the_whole_state_law`, `the_state_of_membership_is_its_whole_state`, and the replicas' tests above.
- **Composition.** The composite of deterministic state machines under a wiring is deterministic, since the wiring is a function of the outputs. Test: `one_seed_gives_one_trace_of_every_step_of_every_core`, which runs the composite of the core's machines built so far, for five workers, on a seeded bus with loss, duplication, delays, crashes and restarts, twice per seed, and compares every step ([`machines/sim/tests.rs`](../crates/noxerve-runtime/src/machines/sim/tests.rs), the bus in [`machines/sim.rs`](../crates/noxerve-runtime/src/machines/sim.rs)); `after_the_faults_every_view_holds_every_worker` checks the same runs for convergence. On the same bus the workers call a function with an effect key, routed by `calls`, and the bus drives their attempts over one register of effect records whose reads and compare-and-sets fail at random while faults last; `an_effect_runs_once_while_its_callers_need_it_and_every_answer_agrees` checks that a record is taken anew only once the floors close every root that used it, that no call runs a key's function twice, that every outcome a call answers with is a run's, and that every call made after the faults answers with the outcome or with the record of a run that stopped. `a_call_that_waits_for_news_that_never_comes_ends_at_its_deadline` checks that a call whose last attempt waits for news of a worker that lives, and hears none, ends at its deadline. The workers also put, pin, read and unpin blobs over storage that outlives their crashes, whose writes fail and whose items get damaged while faults last, and which a crash may catch between two outputs of one step ([`machines/sim/blobs.rs`](../crates/noxerve-runtime/src/machines/sim/blobs.rs)): `a_pin_told_stored_keeps_its_blob_whole_on_its_replica_set`, `a_blob_nobody_pins_leaves_no_item_and_no_pin_behind` and `once_the_faults_are_over_every_read_of_a_pinned_blob_ends_with_it`. A step of these workers looks at one to eight chunks, so that the work on a large blob is split among other inputs and crashes. A program writes a blob twice at once, and pins or unpins it within a write; a write fails because a chunk was damaged before it ended; and messages about pins overtake each other on a second link. Every worker pins under the same pinner's name. A write that fails ends its own pin and no other; `work_split_over_many_steps_gives_what_it_gives_at_once` compares it with the same work in one step: the same requests in the same order and the same storage, also after a crash behind any step. The driver is fixed by its events in the same way: in the world of whole workers ([`sim.rs`](../crates/noxerve-runtime/src/sim.rs)), where one seed draws which task goes on, how long each frame and each write takes, and which machines crash or are cut off from each other, `a_run_is_a_function_of_its_seed` compares two runs of a seed, task by task and frame by frame, and `a_group_keeps_its_promises_through_cuts_and_crashes` checks what the programs were told: among it, that no read of a register misses a write that was told done before the read began. `a_worker_that_was_shut_down_is_silent` checks that a worker sends nothing, opens no link and takes none once its `shutdown` returned. `NOXERVE_SIM_FIRST` and `NOXERVE_SIM_SEEDS` choose the seeds of both. A run of the world whose test has not ended once its trace holds 16,777,216 steps fails there and shows the last 64 steps, so that a test that waits for what never comes fails on that check, and never passes so, rather than fill its runner's memory (`a_run_whose_test_goes_on_fails_at_the_bound_of_its_trace`). For holds, `the_hold_network_obeys_the_laws_and_grants_each_epoch_once` takes three voters and three candidates as one composite, whose inputs schedule each message's delivery or loss, and checks both laws and that no epoch is held twice under random schedules; `the_blob_network_obeys_the_laws_of_state_machines` does the same for three blob stores, `the_blobs_machine_obeys_the_laws_of_state_machines` for a declared blob object, `the_effects_machine_obeys_the_laws_of_state_machines` for the attempts of calls with an effect key, `the_calls_machine_obeys_the_laws_of_state_machines` for the routing of calls, and `the_join_machine_obeys_the_laws_of_state_machines` for a newcomer's join. The joins of several workers are one composite too, explored in every order of events ([below](#how-the-laws-are-tested)).

### 17. Behaviours of the whole

A behaviour of the whole is a law about all the workers of a group or a chimera (section 4) together, which no single worker carries out. Each has one name, one law and one mechanism.

**Definition.** **Differentiation** is the map role_G: G → 𝒫(K) that sends a worker m of the view G to the keys it holds a place for, role_G(m) = {k ∈ K : m ∈ place(G, k, n)}.

**Unfolding.** Every worker of a group runs the same code, and what sets one apart is only its id and the view. No worker is told its role, and none asks for it. The mechanism is placement (section 7).

**Law.** role is a function of the view alone: workers that hold the same view agree on every worker's role. Tests: `place_is_a_pure_function_of_the_view`, `place_returns_k_distinct_members`.

**Definition.** For a deployment δ and a set of nodes N, let X be the set of chimeras that can run on N, ρ_δ: X → ℕ the number of workers to start or stop until the chimera is as close to δ as N allows, and F_δ: X → X one step of the service manager. **Homeostasis** is the law that the equalizer of F_δ and id_X, the fixed points of F_δ, is exactly ρ_δ⁻¹(0), and that ρ_δ(F_δ(x)) < ρ_δ(x) everywhere else.

**Unfolding.** While δ and N stay as they are, the steps reach what was declared after at most ρ_δ(x) of them, and then change nothing. A failure, a new node or a new deployment changes x, N or δ, and the steps start again from there. This is self-stabilization limited to crash and crash-recovery faults (section 15): it says nothing about a state that a Byzantine process corrupted. The mechanism is **reconciliation**: each node compares what is declared with what runs, computes the same assignment as the others, and does its own part.

**Law.** The fixed points are the states at distance 0, and every other step comes closer. It binds a service manager, and NoXerve's own scaling ([architecture.md](architecture.md#scaling-and-spawning-planned)), which is planned. Tests: planned.

**Definition.** For a quorum system (Q_w, Q_r) over the replicas of an object whose states form a chain or a join-semilattice, **regeneration** is the map that sends a replica without its state to ⊔_{q ∈ A} x_q, the join of the states of a read quorum A ∈ Q_r.

**Unfolding.** A replica that lost its state answers nothing until it has read a quorum, and then holds the newest of what the quorum holds. The mechanism is recovery from a quorum (section 15, crash-recovery with amnesia).

**Law.** For every completed write w, w ≤ ⊔_{q ∈ A} x_q, since A meets the write quorum of w: a regenerated replica never answers with less than was completed. It holds while fewer than a quorum of the replicas are without their state at once. Tests: `epoch_recovery_reads_a_quorum_first`, `a_replica_that_lost_its_state_recovers_before_answering`, `a_voter_that_lost_its_state_recovers_from_the_others`.

**Definition.** Let T be the trust set and Π the set of proofs (section 15). The **immune response** is the map Π × 𝒫(T) → 𝒫(T) that sends a proof π signed by the key κ, and a trust set, to the trust set without κ.

**Unfolding.** The group removes a worker that lied, and nobody judges it: the proof is two statements signed by the worker's own key. The mechanism is eviction.

**Laws.** Soundness: a correct process never signs a proof, so it is never removed. Order does not matter: removals commute and are idempotent, so every worker that holds the same proofs trusts the same keys. Tests: `two_certificates_for_one_epoch_prove_the_voters_in_both`, `an_equivocating_voter_is_convicted`, `an_equivocating_server_is_convicted`, `voters_that_sign_two_grants_of_one_epoch_are_evicted`. Today a proof removes a voter from the hold it lied about; removing the key from the trust set is planned.

### 18. Accounts, compartments and credits

Planned, in [users.md](users.md).

**Definition.** The **accounts** form a finite set A = U ⊔ M, the coproduct of the users U and the machine accounts M, with a parent map par: M → U ⊔ {cluster}. The **compartments** are C = U ⊔ R, the users together with a finite set R of reserved compartments, `cluster` and `public`. The map comp: A ⊔ R → C sends a user to itself, a machine account to its parent's compartment, and a reserved compartment to itself. **Ownership** is a function own: O → A ⊔ R, which gives each object its owning account, or a reserved compartment for an object of the cluster or of `public`. The compartment an object is in is comp ∘ own, and the **compartment** of c is the fibre (comp ∘ own)⁻¹(c).

**Unfolding.** Every object has exactly one owning account or reserved compartment, because own is a function, and so exactly one compartment, and the compartments of two users are disjoint fibres. State that a service keeps for a caller is a family of objects, one for each calling account, each owned by that account, so it lies in the caller's compartment and not in the service's, whichever installation keeps it. A machine account sits in its parent's compartment, so making more of them gives a user nothing outside it, and every account answers to a user or to the administrators.

**Definition.** The **names** are the coproduct N = ∐_{c ∈ C} N_c of the names inside each compartment, so a name is a pair (c, n).

**Unfolding.** The injections of a coproduct have disjoint images, so two compartments never share a name, whatever the text of n. Resolution from a caller in compartment c looks only in N_c and in the names the shared services publish, so a name of another compartment is never reached.

**Definition.** The **compartment encoding** is an injective map enc: C → bytes with enc(U) ∩ enc(R) = ∅, and every hash that mixes a compartment hashes enc(c) under a key derived from a context of its own purpose.

**Unfolding.** A user's code is the byte 0 and the user's id, a reserved compartment's the byte 1, its name's length and its name. No user, whatever they are called, hashes like a reserved compartment, and two purposes never give the same key.

**Definition.** A **credit ledger** for a total T over a set of parties H is a family of rows, one per party, where row i is an element of the product of chains ℕ × ℕ, what came to party i, c(i), and what it reserved, r(i), written by compare-and-set and ordered pointwise. Party i reserves only while r(i) ≤ c(i), and uses credit, u(i), only within what a quorum of its row shows reserved, so u(i) ≤ r(i). A credit is at each moment in one place, unreserved in a row, reserved and unused, used as a charge or as carried credit, in the mint register, in flight between two places, or lost.

**Unfolding.** Each move takes credit from one place before it adds it to the next, and a charge goes back to its payer at most once, since it is counted once into its group's grow-only returned total for the payer, and the payer takes from each shard of that total only by the highest committed value of that shard it has seen, a value being committed when a finished compare-and-set left it on a quorum, so that what is reported is linearizable, so the credit in all places together is T less what was lost, and never more. Recording ahead makes every loss go the safe way, since a dead party can have used only what its row shows reserved. Only party i reserves from row i, and only while r(i) ≤ c(i), so no copy shows a party holding less than nothing. The ledger has one row per party, so its size grows with H and never with H². This is escrow, the runtime primitive [R15](#r15-credits-planned). A credit of a relayed stream is the case of two parties.

**Laws.** own and comp are functions; the injections of N are disjoint; enc is injective and keeps R apart from U; conservation, u ≤ r and r ≤ c on every row. The tests are planned, and named in [users.md](users.md#laws-and-tests) and in R15.

### 19. Objects, revisions and joint actions (planned)

Planned, in [as-of.md](as-of.md).

**Definition.** A **keyed object** is a state machine (section 16) whose state is kept under one hold (section 10) per key. Its **revisions** form a chain r: ℕ → S of its states, each the state after one **intake** of calls, and each named by the pair (e, n) of the epoch under which it was issued and its number, with n injective across epochs and e monotone in n.

**Unfolding.** A holder issues revision n + 1 only after revision n is saved under its epoch's fence, and a new holder raises its epoch before it loads, so it starts above the last saved revision and its first revision is the raise itself. No pair (e, n) is ever issued twice, and a published revision is never changed. Any type may declare an **advance**, an event of the object's admission sequence, admitted like any call, that closes an intake, with a **trigger** that says when, every call, every k calls, all of its registered participants' inputs, or a rate, the **pace**, at which the holder's timer inserts advance events. A type that declares none closes an intake with every call. A counting trigger also declares a ceiling, a rate at which the timer advances it if the count has not. The advance receives the whole number of periods elapsed on the current holder's clock, saved with its intake. A call's result is a function of its as-of, its arguments, its reads and its intake alone. No method reads a clock, and every value a clock produces, where an advance lands, `elapsed` and a client's offset, is an input saved with its intake, so a replay gives the same result, and only the host's driver reads the clock. A timer's advance is the object's own in the fair order, ahead of the calls that arrive after it, and a schedule is an object with a pace. A method reads only its own object and state whose key is known before it runs, fetched at admission with its (epoch, revision) saved with the call, and every kind of state outside its own object, registers, maps and other services among them, is read that way or changed through the outbox, and its changes to other objects leave from a saved outbox after its revision, so an apply never waits on another object, every apply and save ends by itself, and a **lull**, a moment with neither, always comes. This surface is decided for every object, with or without a lookback.

**Definition.** The **lookback** of an object type is a number W ∈ ℕ, counted in periods, each revision m lasting e(m) ≥ 1 periods, the `elapsed` its advance received, and the **ring** of an object at revision n is the restriction of r to the largest interval [j, n] with e(j + 1) + … + e(n) ≤ W, at most W + 1 revisions. The **as-of** of a call is a partial function from the objects the call touches to revision names, with at most 8 points, together with an offset in a bounded chain [0, L].

**Unfolding.** The judged revision of a call at an object is the revision its as-of names there when that revision is in the ring, and the present r(n) otherwise. The call's method reads the judged revision and writes the present, so a judgement is a map S × S × Args → S from the judged revision and the present to the next present, and the ring is never written. Order is the order of admission, which the as-of does not enter. With W = 0 the ring is {r(n)} and every call is judged against the present.

**Definition.** A **joint action** over a finite set of objects P, |P| ≤ 8, is a family of **legs**, one per participant, each a judgement at its object. Each participant's **answer** is an element of the two-element lattice {pledged ≤ refused} with join, saved before it is sent, and the outcome is the join of all answers, commit for pledged and abort otherwise. Each action has a **rank** in the lexicographic product ℕ × Id of its **ticket** and its id, fixed when it starts, a lower ticket ranking higher, where the ticket is the next value of a counter of the worker that begins it, a chain saved in its data directory and merged by max on every joint frame.

**Unfolding.** A participant pledges its leg by saving it unapplied, and holds at most one open pledge, during which it makes no other change. The outcome is a join of saved answers, so every participant that has them all computes the same one, and committed actions take one order at every object they share. Legs are judged in lulls, and a leg waits at an object only for a save, a lull or the outcome of a younger action, so waits form no cycle, and an attempt is refused by rank only by an older action already open. A refused attempt goes again with the same ticket once what refused it has ended. Each worker issues each ticket once, so finitely many actions are older than any one, and by induction from the oldest every action ends. An action waits only while some participant whose answer never left it has no holder.

**Laws.** Revision names are issued once, the ring holds W + 1 revisions, an as-of never changes the order, beyond the ring the present, all or none, no leg twice, one order at every object, every wait points to a younger action, a save or a lull. The tests and the model checks are planned, and named in [as-of.md](as-of.md#10-how-it-is-checked).

## Laws and the freedoms they license

- **Law.** An equation that an operation satisfies for all inputs, such as associativity or idempotence. A service declares the laws of its functions, combiners and state; a runtime primitive states its own.
- **Licensed execution.** An execution that differs from one sequential execution of the program only by changes that its laws allow: regrouping, reordering, repeating, running parts at once or one after another, and moving parts to other workers.
- **Coordination.** An operation waits for, or agrees with, other workers before it takes effect.
- **Confluent.** Every licensed execution that completes gives the same result.
- **Monotone.** More input never retracts output: if S ⊆ T, then P(S) ⊆ P(T).
- **Invariant-confluent.** A set of operations is invariant-confluent for an invariant I when any two states that satisfy I, reached by running operations concurrently from a common state that satisfies I, merge into a state that satisfies I.
- **Threshold read.** A read that reveals only whether the state has passed a given point, such as "at least 3 replicas have acknowledged". A threshold read of a growing state is a monotone map into the two-element chain, so its answer never changes once it is yes.
- **Exact read.** A read of the exact current value, such as "every replica has acknowledged" or "there are exactly 5 entries". Its answer can change as the state grows.

Each law licenses one thing NoXerve may do without changing a result. Without the law, NoXerve must do the slower thing in the last column.

| Law | Equation | NoXerve may | Without the law, it must |
|---|---|---|---|
| Associative | (a ⊕ b) ⊕ c = a ⊕ (b ⊕ c) | split the input anywhere, combine parts in any grouping, combine early near the data, batch | combine the parts one at a time, left to right |
| Identity | e ⊕ a = a = a ⊕ e | use empty or speculative parts, and drop them | use every part, and only real parts |
| Commutative | a ⊕ b = b ⊕ a | combine parts in the order they arrive | wait, and combine in a fixed order |
| Idempotent | a ⊕ a = a, or f ∘ f = f, and f ∘ g ∘ f = g ∘ f for every g that may run between two copies | retry, send a second copy when the first is slow, deliver at least once | run at most once, and let a failure reach the caller |
| Pure | the same input gives the same output, with no effect | recompute after a loss, run equal calls once, compute ahead | run once and keep the result |
| No hidden state (S1), with the laws above | the result does not depend on the worker | place, replicate and move freely | keep the work on one worker |
| Monotone, or invariant-confluent | S ⊆ T ⇒ P(S) ⊆ P(T) | skip coordination; release output early | coordinate, at the weakest correct rung of the [coordination ladder](zero-center.md#the-coordination-ladder) |
| Invertible | a ⊕ (−a) = e | retract a part; update a result incrementally | recompute from scratch |
| Sequence refines concurrency | a · b ≤ a ‖ b | run the parts of a task group one after another or at once | (always holds for the parts of a task group; nothing to declare) |

Two consequences matter throughout:

- **Associativity alone fixes the order of the parts.** It allows any grouping of a₁ ⊕ a₂ ⊕ … ⊕ aₙ, but not any order. Combining replies from many workers as they arrive needs commutativity as well.
- **Idempotence is what makes at-least-once delivery equal exactly-once in effect.** A commutative monoid that is not idempotent, such as addition of integers, does not survive retries unless every update carries a unique id that the receiver takes once. A grow-only counter therefore keeps one count per replica and merges by taking the maximum of each, which is idempotent.

### The principle, stated formally

Let p be a service's program, L the laws declared for its operations, and I its declared invariants, including the semantics of its state. Let Exec_L(p) be the set of executions obtained from one sequential execution of p by the rewrites that L licenses:

- regrouping associative combinations;
- inserting or dropping identity elements;
- permuting commutative combinations;
- repeating idempotent operations;
- running the parts of a task group one after another or at once (a · b ≤ a ‖ b);
- moving any part to another worker (placement transparency).

Principle 2 has four clauses:

1. **Confluence.** If every declared law holds, any two completed executions in Exec_L(p) give the same observable result, except for calls that fail by their deadline. **Enforced by:** the law tests of each runtime primitive, below, and the law tests that `#[noxerve::laws]` generates for a service's combiners.
2. **Freedom.** NoXerve may choose any execution in Exec_L(p). **Enforced by:** the simulation buses of `noxerve-check` and `noxerve-runtime`, which run its state machines under every order, loss, duplication and crash their seeds draw.
3. **Restraint.** NoXerve never chooses an execution outside Exec_L(p). This is guarantee G11 in [contract.md](contract.md); G3 is its case of repetition. **Enforced by:** `balancing_chooses_the_worker_never_the_number_of_runs`, the laws of effect keys ([R8](#r8-effect-keys)) and the SDK's compile-fail tests, for repetition; not yet enforced for every reordering and regrouping ([hardening list](security.md#hardening-list)).
4. **Minimal coordination.** An operation coordinates only if the operations that may run concurrently with it are not invariant-confluent for I, and then at the lowest rung of the coordination ladder that keeps I. **Enforced by:** the label laws of [R13](#r13-query) for queries; elsewhere not yet enforced: review, against question 2 of the [decision checklist](decisions.md#the-decision-checklist).

Principle 1 says a service's results do not depend on its placement: who runs its work, where, how many and when. Principle 2 says they do not depend on its schedule: the order, grouping, repetition and degree of concurrency that its laws allow. Together, a service's results depend only on what it declares. Principle 1 also relies on principle 2: moving a worker, retrying a call on another worker and replicating state are each licensed by idempotence or by a merge law.

## When coordination is needed

Two theorems draw the line between work that needs no coordination and work that does ([L28](facts.md#layer-4-state)).

- **Monotone programs need none.** A program has a consistent, coordination-free distributed implementation if and only if it is monotone (Hellerstein and Alvaro; proved by Ameloot, Neven and Van den Bussche). Consistent here means confluent: the same output for every order and batching of the input.
- **Invariant confluence is the exact condition.** A set of operations can run without coordination, stay available and converge while keeping an invariant I, if and only if it is invariant-confluent for I (Bailis et al.).

Invariant confluence depends on the operation and the invariant together:

| Invariant-confluent: no coordination | Not invariant-confluent: needs coordination |
|---|---|
| generating a unique id from the worker id and a local counter | choosing the next value of a sequence |
| incrementing a value that must stay above a lower bound | decrementing a value that must stay above a lower bound |
| inserting entries that refer to existing entries, when nothing is removed | keeping an exact count ("exactly n entries") |
| adding to a set | choosing one specific value that no other worker may choose |

The rungs of the [coordination ladder](zero-center.md#the-coordination-ladder) follow from these conditions:

| Rung | Algebraic condition | Runtime primitives | In NoXerve |
|---|---|---|---|
| 1. Computed | a pure function of shared inputs | [placement](#r5-placement), [fan-out tree](#r6-fan-out-tree) | placement, replica sets, broadcast trees, the order in which candidates for a hold ask |
| 2. Coordination-free | a join-semilattice merge; monotone; invariant-confluent | [merge](#r1-merge), [tag order](#r3-tag-order) | keyed state with `merge` (`map` today), `log`, `blob`; `counter` and `set` (planned) |
| 3. Leaderless quorum | an overwrite whose reads must see the latest write; one holder per epoch | [quorum system](#r4-quorum-system), [tag order](#r3-tag-order), [effect keys](#r8-effect-keys), [epoch counter](#r10-epoch-counter) | keyed state with `linearizable` (`register` today), holds (the kind `hold`) |
| 4. Leaderless consensus | not invariant-confluent: a unique chosen value, a sequence, a bounded decrement | [agreed sequence](#r9-agreed-sequence-planned) | `queue` (planned) |

Linearizable keyed state sits on rung 3, not rung 2, because confluence says nothing about recency: replicas that merge agree eventually, but a linearizable value promises that a read returns the latest completed write.

**Threshold reads need no coordination; exact reads do.** On a state that only grows, "at least k have acknowledged" is a threshold read: once true, it stays true, so its answer does not depend on the schedule. "Every replica has acknowledged" or "exactly n entries" is an exact read: it needs a barrier, or an operation on rung 3 or 4. `log` compaction is such a step. Appends are joins and never wait, but choosing a cut reads every replica's marks, so compaction needs every replica of the set to answer (see [replication.md](replication.md#compaction)).

**A weaker interface moves an operation down the ladder.** When operations commute in the interface, an implementation exists in which they do not conflict (Clements et al.). So the interface should promise only what callers need: "some unique id" is coordination-free, while "the next id" exists only as a `queue` operation on rung 4. A function whose result is a set should say so in its type: an ordered list makes every caller's combination depend on the order.

### Mixing rungs

**Definition.** A value read from state carries a **label**: the rung it was read at, in the chain merge < quorum < consensus (rungs 2, 3 and 4). A value computed from several takes the least of their labels, as a computed answer is only as agreed as its inputs ([ontology, section 12](#12-agreement)). A **sink** is where a value goes: a write, a fenced effect, a decision. A **mix** is a flow from a read at one rung into a sink at another.

**Unfolding.** Labels form a chain, so the least of several always exists, and a mix goes either down the chain or up it. Down is free of coordination but not of order: the weaker state must still place the write where the stronger read placed its value. Up needs a way up, since a weak value says nothing about the strong state. Nine rules govern mixes:

| Rule | Statement | Enforced by | Tier | Status |
|---|---|---|---|---|
| M1 | Every read returns its value with its label; a function of the value keeps the label, and a pair of values takes the weaker | types, with a constructor private to NoXerve | service | planned |
| M2 | A sink at rung s accepts only values labelled s or above, and a branch on a weaker value reaches no stronger sink | types | service | planned |
| M3 | Down the chain needs no coordination, and the write carries the order of its read: a `map` write made from a `register` value names that value's tag as its **premise**, and a `map` orders a key's writes by premise first (below) | the `map` order | service and runtime | built in the replication crate; NoXerve's calls planned |
| M4 | A value stored in state at rung r, a fence token included, reads back labelled with the weaker of r and its own label | types | service | planned |
| M5 | There are three ways up: a read again at the stronger rung, a fence token presented to a fenced sink ([section 10](#10-holds-and-fences)), and an endorsement with a stated reason, which a report lists | types and a report | service | planned |
| M6 | A gather yields an unordered bag: a fold of it needs a commutative combiner, and an idempotent one under at-least-once delivery, and its result is labelled per element | trait bounds | service | planned |
| M7 | Acting once on a weak trigger needs a predicate that stays true under merge, an effect key derived from the triggering fact, and an effect that is idempotent under that key ([R8](#r8-effect-keys)) | effect keys, and a marker backed by a law test | service and runtime | effect keys built; the marker planned |
| M8 | A quorum or consensus write whose inputs include merge reads carries the writes those reads saw, and is not exposed before they are merged | the runtime protocol | runtime | planned |
| M9 | A replicated name has one kind, so one rung, and opening it as another kind is an error | NoXerve's check on open | runtime | built |

**Enforced by:** the column of that name. The rules marked planned are not yet enforced, and are listed in the [hardening list](security.md#hardening-list).

M3 and M8 are duals: each carries the order of the read across the mix, M3 from a register into a map, M8 from a map into a quorum write.

**M3, the object.** For one key of a `map`, an entry is a triple (p, t, v) of a premise p, a register tag or the zero tag ⊥; a `map` tag t ([R3](#r3-tag-order)); and a value or tombstone v. Entries are ordered lexicographically, so each key's entries form a chain, and the map, the product of these chains over its keys, is a join-semilattice: [R1](#r1-merge) holds as it did. A register's tags follow its linearization ([R4](#r4-quorum-system)), so premises order a key's writes as the register ordered the values they were made from.

**M3, the write.** On a replica that holds (q, t, v) for the key, or q = ⊥ when it holds nothing:

- a write that names premise p < q is **superseded**: the state stays as it was, nothing is sent, and the caller is told q;
- a write that names p ≥ q writes (p, t′, v′), with t′ above every tag the replica issued or merged;
- a write that names no premise writes (q, t′, v′).

Every write is therefore an inflation that ranks above the entry its replica held, or the identity with a report. None lowers the state, and none is lost in silence for its writer having merged less of the map.

**M3, the laws.**

- **Lattice.** The laws of R1, over entries with premises.
- **The register order comes first.** Of two writes of a key that name p < p′, every replica that merges both keeps the one of p′, whatever each writer had merged of the map, and whatever the order of delivery.
- **Written in order or superseded.** A write that names p is superseded exactly when its replica holds a larger premise for the key; otherwise it takes p. A write that names none takes the premise held.
- **Causally later writes win, after the register order.** A write made after its replica merged a write of the same key has at least its premise and a larger tag.
- **One register per key.** The premises named for one key are tags of one register. Tags of two registers are each ordered, but not against each other, so ranking a key's writes by premises from two registers orders nothing that the service meant.

**M3, the licenses.** A service that reads a register and writes news of the value under one `map` key keeps one key: the news of the newest value wins on every replica, and every replica it changes passes it on to watches, so every watcher of the key ends with it. No coordination is added on the map side, and no clock decides anything.

**M3, not licensed.** A write made from a register value that names no premise: it is ordered by what its writer merged of the map, and loses to news of an older value that its writer had not merged, with no error and no watch event. Two writes that name the same premise and different values are concurrent, and one of them is kept, as of any two concurrent `map` writes.

**M3, tests.** The law tests `map_writes_from_newer_register_reads_win`, `map_writes_are_written_in_order_or_superseded` and `map_causally_later_writes_win`, and the R1 laws over entries with premises, in [`stamps.rs`](../crates/noxerve-replication/tests/laws/stamps.rs) and [`merge.rs`](../crates/noxerve-replication/tests/laws/merge.rs) of `replication/tests/laws`; [`replication/tests/mixing.rs`](../crates/noxerve-replication/tests/mixing.rs), which runs a configuration change against real register replicas: a worker cut off from the map while five changes were made writes the news of the next one with a counter far below theirs, and every replica ends with it; `spec/vectors/map.json`.

## Runtime primitives

Each runtime primitive is an object of the ontology, or built from them, with its laws.

| | Runtime primitive | Object | Licenses | Status |
|---|---|---|---|---|
| R1 | [Merge](#r1-merge) | join-semilattice: join as coproduct, convergence as colimit | gossip in any order, batching and repetition; skipping coordination | built |
| R2 | [Reduction](#r2-reduction-planned) | the monoid homomorphism out of a free monoid; scan | split anywhere, combine in a tree, in arrival order with commutativity | in the Rust SDK only (`Gather::reduce`, on the caller); planned in NoXerve, and scan |
| R3 | [Tag order](#r3-tag-order) | chains and their lexicographic products | a winner without messages; fencing; a register's order carried into a `map` ([M3](#mixing-rungs)) | built |
| R4 | [Quorum system](#r4-quorum-system) | subobjects whose pairwise pullbacks are not initial | linearizable keyed state; one holder per epoch | built |
| R5 | [Placement](#r5-placement) | a ranking natural in the set of workers, and its cuts by a count at a scope (select); with load, a function of the caller's observations | agreement without messages; routing; balancing without a balancer; replica sets; shares | built; weights, needs, clusters and select built in the placement crate, not yet used by NoXerve, which ranks its whole view unweighted |
| R6 | [Fan-out tree](#r6-fan-out-tree) | a tree order computed per message from a ranking | broadcast with no root and no negotiation | built as a state machine |
| R7 | [Task groups](#r7-task-groups-partly-planned) | parallel composites in the category of calls, with deadlines as meets | choosing the degree of concurrency; cancelling; deadlines | deadlines built; task groups in the Rust SDK (spreads and joins), whose parts run at once and cancel the rest on an error or a satisfied first-of; otherwise planned |
| R8 | [Effect keys](#r8-effect-keys) | a join-semilattice of ids taken, with fencing | turning an effect into an idempotent one | built |
| R9 | [Agreed sequence](#r9-agreed-sequence-planned) | a chain agreed by a majority | operations that are not invariant-confluent | planned |
| R10 | [Epoch counter](#r10-epoch-counter) | a counter of real-time increments, held by a quorum | fencing with no clock; a new holder that every sink can tell from an old one | built |
| R11 | [Hierarchy](#r11-hierarchy) | the subdominant ultrametric of the cost: the reflection into ultrametric spaces, whose balls form a rooted tree | scopes that name no place; a key's home; nearer workers first | built in the placement crate, not yet used by NoXerve |
| R12 | [Change group](#r12-change-group) | the free abelian group on rows; the edge from a lattice with rows | retractions as values; counts and sums kept from changes; changes derived from deltas delivered at least once | built (sans-IO) |
| R13 | [Query](#r13-query) | morphisms of join-semilattices (monotone) and of abelian groups (linear), composed through the edge | results kept from changes; monotone results kept anywhere without coordination; results split into blocks and combined | built (sans-IO) |
| R14 | [Reconciliation](#r14-reconciliation) | finite maps from a chain of names into a join-semilattice, restricted to ranges; a digest homomorphism | comparing large contents at the cost of what differs; taking a content in pieces, from many copies, in any order | built (sans-IO) |
| R15 | [Credits](#r15-credits-planned) | a total split between parties, each with a row of what came in and what it reserved, recorded ahead of use | spending a bounded amount without asking; quotas with no shared counter | planned |

Each runtime primitive gets one property test per law. The service primitives each is used by are in [primitives.md](primitives.md).

### R1. Merge

**Object.** A join-semilattice (S, ⊔, ⊥) seen as a thin category: ⊔ is the binary coproduct, ⊥ the initial object, and the state of a replica that has received a set of updates is their colimit ([ontology, section 9](#9-state)). Unfolded:

- a ⊔ (b ⊔ c) = (a ⊔ b) ⊔ c
- a ⊔ b = b ⊔ a
- a ⊔ a = a
- ⊥ ⊔ a = a

**Updates only grow the state.** A local update u never moves the state down: s ≤ u(s).

**Deltas.** For a replica's state s, a peer's state t and the peer's digest d(t), the delta Δ(s, d(t)) that the replica sends brings the peer up to the merge: t ⊔ Δ(s, d(t)) = t ⊔ s.

**Optimal deltas.** A state that is the join of parts none of which is a join of smaller ones (single map entries, single log entries, single chunks) has an optimal delta: Δ(a, b) is the set of a's parts that are not already at or below b. It obeys:

- Δ(a, b) ⊔ b = a ⊔ b
- Δ(a, a) = ⊥, and Δ(a, b) ≤ a
- minimality: every c with c ⊔ b = a ⊔ b satisfies Δ(a, b) ≤ c, and dropping any part of Δ(a, b) breaks the first law
- the inflation filter: merging δ into s returns exactly Δ(δ, s), the parts that strictly raised s; so a duplicate delivery returns ⊥, and only real changes are passed on
- the base: a delta whose parts depend on earlier ones (a `log` entry on its writer's earlier entries) takes effect only on a state that holds its base; a `map` delta has none and takes effect on any state

**Watches.** A watch is a read-only replica of the image of a join-preserving projection: it applies deltas idempotently, so it tolerates at-least-once delivery, and its cursor, which names writes and never a replica's offsets, never goes back. The values the watch reports are not monotone: they may be overwritten or removed.

**Maps between lattices.** A read that is a monotone function of the state (a ≤ b ⇒ f(a) ≤ f(b)), such as a threshold read, is a functor between thin categories, and its answers never go back. A map that also preserves joins and ⊥ is a monotone operator ([R13](#r13-query)): it is kept up to date from deltas alone.

**Licenses.** Delivering updates in any order, in any batches, any number of times and over any topology; repairing a replica by copying any other; serving a watch from any replica; and skipping coordination.

**In NoXerve.**

- `map`: per key, the entry with the larger premise wins, then the one with the larger tag (Lamport counter, then writer id, then incarnation), and equal tags are broken by the larger value. Taking the maximum over a chain is its join, so the map, a product of chains, is a semilattice. This holds only because the order of premises and tags does not depend on arrival; [R3](#r3-tag-order) underpins R1.
- `log`: the state is a set of entries, merged by union. Readers fold it in (counter, writer, sequence) order, which depends only on which entries are held.
- `blob`: the state is a set of chunks addressed by their hash, merged by union.

Code: [`map.rs`](../crates/noxerve-replication/src/map.rs), [`log.rs`](../crates/noxerve-replication/src/log.rs), [`blob.rs`](../crates/noxerve-replication/src/blob.rs).

**Tests today.** Watches: `a_map_watcher_ends_with_the_projection` and `a_log_watcher_ends_with_the_state` (proptest, a watcher that moves between replicas under loss, duplication, reordering and compaction) in [`replication/tests/watch.rs`](../crates/noxerve-replication/tests/watch.rs). `map`: `merge_is_commutative`, `merge_is_associative`, `merge_is_idempotent`, the delta law, and `replicas_converge_under_loss_and_reordering` (proptest, over entries with and without premises). `log`: `replicas_converge_to_one_fold` (proptest). `blob`: a property test against a model and a deterministic simulation (see [replication.md](replication.md#blob-coordination-free)).

**Law tests.** [`replication/tests/laws/merge.rs`](../crates/noxerve-replication/tests/laws/merge.rs): for `map`, `log` and `blob`, merge is associative, commutative and idempotent, the empty state is its identity, it is the least upper bound, and updates are inflationary (for `map`, over entries with premises, and with writes that name one, a superseded write leaving the state as it was); a `map` or `log` delta for a peer's digest is that peer's full state; for `map` and `log`, the optimal delta laws above (`map_optimal_delta_joined_with_its_base_is_the_join`, `map_optimal_delta_is_minimal`, `map_merge_reports_exactly_the_inflated_entries`, `map_delta_needs_no_base`, and the same for `log`, with `log_delta_is_folded_only_on_its_base`); the `log` fold does not depend on insertion order; a `blob` store does not depend on the order chunks arrived in, and a blob's id is determined by its bytes alone. [`membership/tests/laws.rs`](../crates/noxerve-membership/tests/laws.rs): membership does not depend on the order of updates (`member_list_is_independent_of_update_order`).

### R2. Reduction (planned)

**Object.** A monoid (M, ⊕, e) and, for a function f: A → M, the unique monoid homomorphism h: List(A) → M with h([a]) = f(a), which exists because lists are the free monoid on A. Unfolded:

- h(x ++ y) = h(x) ⊕ h(y)
- h([]) = e

Every such h is a map followed by a reduction: h = reduce⊕ ∘ map f. If ⊕ is associative, a reduction over any tree shape equals the left fold. h factors through bags, the free commutative monoid, exactly when ⊕ is commutative, and then the parts may be combined in any order; it factors through finite sets, the free join-semilattice, when ⊕ is also idempotent, and then parts may be repeated.

**Scan.** scan(x)ᵢ = x₁ ⊕ x₂ ⊕ … ⊕ xᵢ, for every prefix. Any associative ⊕ allows a scan with O(n) work and O(log n) depth, so a library that offers reduction offers scan for the same laws. Scan computes offsets, running totals and packing.

**Shape the intermediate value as a monoid.** A mean is not associative, but the pair (sum, count) is a commutative monoid, and the mean is computed from it at the end. Some functions are not homomorphisms at all: the longest sorted prefix of a list is not determined by the longest sorted prefixes of its two halves.

**Licenses.** Splitting the input anywhere, combining in a tree, batching and combining near the data; with commutativity, combining in arrival order.

**In NoXerve.** The Rust SDK's `Gather::reduce` reduces parts on the caller, one after another, for a combiner whose type declares the laws their order needs ([primitives.md](primitives.md#reduce-and-scan)). Reduction as a runtime primitive, in a tree or near the data, and scan are planned.

**Tests planned.** Generic checks shared by NoXerve and the SDK: the monoid laws; h(x ++ y) = h(x) ⊕ h(y) at random split points; every random tree shape equals the left fold; scan equals the sequential prefixes.

### R3. Tag order

**Object.** Chains, and lexicographic products of chains ([ontology, section 5](#5-counters-epochs-incarnations-and-tags)):

- a stamp (epoch, sequence), ordered by epoch, then sequence;
- a register tag (stamp, writer, incarnation, operation): the writer's incarnation names one start of its process ([protocol.md, section 2.5](protocol.md#25-incarnation)), and its operations are numbered within it;
- a `map` tag (counter, writer, incarnation), and a `log` entry's key (counter, writer, sequence), where the counter is the writer's Lamport counter: it rises by one at each write and takes in the largest counter the writer merged. No clock enters any of them;
- a `map` entry's rank (premise, tag), where the premise is a register tag ([mixing rungs](#mixing-rungs)).

**Laws.**

- Each order is total, and does not depend on when or where a stamp or tag was seen.
- **Growth per issuer.** Each tag a worker issues is larger than every tag it issued or merged before.
- **Causally later writes win, after the register order.** A `map` write made after its writer merged another write of the same key has at least its premise and a larger tag, so every replica keeps it, whatever the order of delivery. A write made after another only through writes of other keys has a larger tag, and wins unless the other names a larger premise.
- **The register order comes first.** Of two `map` writes of one key that name premises p < p′, every replica that merges both keeps the one of p′, whatever each writer had merged of the map.
- **Written in order or superseded.** A `map` write that names a premise below the one its replica holds for the key is superseded: it leaves the state as it was, and its caller is told the premise held. Every other write takes the premise it names, or, naming none, the premise held, and ranks above the entry held.
- **One write per tag.** Two register writes never share a tag, even with equal stamps: from two writers, the writer differs; from one writer, the incarnation or the operation does, also after a restart without stable storage. Two `map` writes never share a tag either: within one incarnation the counter grows, and incarnations differ. So the largest tag picks one value, whatever order the replies come in.
- **Fencing.** A sink accepts an epoch t only if t ≥ m, where m is the largest epoch it has accepted: the epochs it accepts, in the order it accepts them, form a functor into the chain of epochs.
- **Maximum is a merge.** The maximum of a chain is its join, associative, commutative and idempotent: a semilattice, which [R1](#r1-merge) uses.
- **The freshest of several replies does not depend on their order**: freshest(π(replies)) = freshest(replies) for every reordering π.

**Licenses.** A deterministic winner without messages; a `log` order that does not depend on arrival; fencing at sinks.

Code: [`lib.rs`](../crates/noxerve-replication/src/lib.rs) (`Stamp`, `freshest`), [`lamport.rs`](../crates/noxerve-replication/src/lamport.rs), [`map.rs`](../crates/noxerve-replication/src/map.rs), [`log.rs`](../crates/noxerve-replication/src/log.rs).

**Tests today.** `ticks_after_observing_are_larger`, `old_owner_is_fenced_by_epoch`, `read_picks_latest_stamp`, `a_write_after_a_merge_wins_whatever_the_counts`, `a_restarted_writer_never_reuses_a_tag`, `a_write_after_a_newer_register_read_wins_though_its_writer_merged_less`, `a_write_after_an_older_register_read_is_superseded`, `a_write_that_names_no_premise_takes_the_premise_held` (unit tests).

**Law tests.** [`replication/tests/laws/stamps.rs`](../crates/noxerve-replication/tests/laws/stamps.rs): stamp order is a strict total order, consistent with epochs (`stamp_order_is_a_strict_total_order`, `stamp_order_is_consistent_with_epochs`); `register_tags_order_by_stamp_then_writer_incarnation_and_op`; a Lamport counter is monotone (`lamport_counters_grow_strictly`); under runs of writes that name premises or none, deliveries and restarts that forget everything, `map` tags are unique per writer and incarnation (`map_tags_are_unique_per_writer_and_incarnation`), causally later writes win after the register order (`map_causally_later_writes_win`), the register order comes first (`map_writes_from_newer_register_reads_win`), and every write is written in order or superseded (`map_writes_are_written_in_order_or_superseded`); `freshest` picks the largest stamp and does not depend on the order of its replies (`freshest_picks_the_largest_stamp`, `freshest_is_permutation_invariant`; ties are broken by stamp, then writer, then value).

### R4. Quorum system

**Object.** A pair of families (Q_w, Q_r) of subobjects of a replica set R, such that the pullback of a write quorum with any quorum is not initial ([ontology, section 8](#8-replica-sets-and-quorum-systems)). Unfolded, for n replicas, write quorums of size w and read quorums of size r:

- **Intersection.** Two write quorums share a replica: 2w > n. A read quorum and a write quorum share a replica: r + w > n.
- **Attainability.** Every quorum can be formed: n ≥ 1, 1 ≤ w ≤ n and 1 ≤ r ≤ n.

**Licenses.** Linearizable keyed state without a leader; at most one holder per epoch; progress with any quorum. With majorities, an operation completes while at most ⌊(n − 1) / 2⌋ replicas are faulty by crash or crash-recovery: fewer than half of them ([ontology, section 15](#15-faults)). Quorums intersect only as subobjects of one R, so a key of keyed state with `linearizable` consistency **pins** its replica set: its replicas keep the first R(k) they accept, computed by placement over the **universe** (the set of every worker a worker has seen, a join-semilattice under union), and refuse requests for any other; a worker that starts without state learns every key's R(k) before its replicas answer, and R(k) changes only by a growth that a majority of the old R(k) agrees to, into a set that holds it; every quorum of the key is then a subobject of one R(k) of a chain, whatever view a client computes from ([protocol.md, section 9.5](protocol.md#95-replicated-state)).

Code: `Quorum` in [`lib.rs`](../crates/noxerve-replication/src/lib.rs), [`register.rs`](../crates/noxerve-replication/src/register.rs), [`hold.rs`](../crates/noxerve-replication/src/hold.rs).

**Tests today.** `quorums_must_overlap` (unit); a linearizability check of `register` histories in a deterministic simulation, with compare-and-sets alone contending for one key in a second sweep ([`register_linearizable.rs`](../crates/noxerve-replication/tests/register_linearizable.rs)); a Stateright model of the register that finds a client forming a quorum of a smaller set of its own, a replica that answers from nothing after losing its state, a replica that forgets its promise when a store fails, and a write run twice ([`register_model.rs`](../crates/noxerve-check/src/register_model.rs)); a property test of a hold voter; a model and a simulation bus in which each hold epoch has one holder (see [replication.md](replication.md#how-it-is-tested)).

**Law tests.** [`replication/tests/laws/main.rs`](../crates/noxerve-replication/tests/laws/main.rs): any two quorums intersect, checked over every pair of subsets for n ≤ 9 (`any_two_quorums_intersect`); every quorum can be formed (`quorums_are_attainable`: a configuration with `w > n` or `r > n` is refused, and `majority(0)` is refused; `quorum_new_accepts_exactly_the_valid_configurations`); `majority(n)` is the smallest valid quorum (`majority_is_the_smallest_valid_quorum`).

### R5. Placement

**Object.** The ranking rank_{σ,δ,k}: 1 ⇒ Lin, natural in the finite set of workers, and its prefix place(σ, δ, S, k, n), a list of min(n, |S|) distinct workers, where S is the set of workers of a view whose node's profile meets the service's needs ([ontology, section 7](#7-keys-and-rankings)).

**Laws.**

- **Deterministic.** The same inputs give the same list, on every worker.
- **A function of the set.** place(σ, δ, π(S), k, n) = place(σ, δ, S, k, n) for every reordering π of the list S is given in.
- **Distinct.** No worker appears twice.
- **Natural, so minimal disruption.** For a worker m ∉ S: place(S ∪ {m}) ⊆ place(S) ∪ {m}. For a worker m of S that is not in place(S): place(S ∖ {m}) = place(S). A join or a leave moves only the keys that worker wins or loses.
- **Needs.** Only workers whose node meets the needs are chosen.
- **Weights.** Over many keys, each node's share of first places is proportional to its weight.

**Select.** select(k, scope, order, count) is the ranking of a key at C = G ∩ B(p, r), cut by a count ([ontology, section 7](#7-keys-and-rankings)). Its inputs are a salt, a domain and a key; the candidates, each a worker (or a node) with its node and weight, at a view epoch e; a hierarchy at a hierarchy epoch η ([R11](#r11-hierarchy)); a scope: the root, a ball B(p, r) around a node at a radius r or at cover(k), or the key's home at a radius; the global or the local order; and a count: N(n), an exact share (p, min, max), or a sampled share p, with shares in parts per million. Weighted rendezvous gives each candidate m the key (W(m), S(m), m), largest first, which depends on m alone. A sampled share selects m exactly when L(h) ≤ w · L(h_p), with h from m's score, w its weight and h_p = ⌊(10⁶ − p) · 2⁶⁴ / 10⁶⌋, which has chance 1 − (1 − p)^w. A key's home at radius r is ranked the same way among the blocks of radius r that hold a candidate, each named by its least node, weighted by its candidates' weights, and scored under the domain followed by `/home`. The result names the selected candidates in ranking order, the radius the scope came to, and the epochs (e, η) ([protocol.md, section 6.12](protocol.md#612-select)). Laws:

- **Deterministic and agreed.** The same inputs give the same selection, whatever order the candidates come in, and it names both epochs it was computed at.
- **Natural.** For C ⊆ C′, the global and the local ranking of C′ restricted to C are the rankings of C.
- **Distinct and in scope.** A selection names distinct candidates of positive weight inside the scope; N(n) takes min(n, |C|).
- **Lax natural, so minimal disruption.** top_n(C′) ∩ C ⊆ top_n(C). At a fixed scope, removing a candidate that N(n) or a sampled share did not select changes nothing, and a newcomer changes them only by entering.
- **Exact share.** It takes ⌈p · n⌉ of the n candidates in scope, raised to min, then lowered to max and to n, from the front of the ranking; a join or a leave changes at most two of them.
- **Monotone in the share.** p ≤ p′ ⟹ select(p) ⊆ select(p′), for exact and sampled shares.
- **Sampled.** A candidate is in a sampled share exactly when it decides so alone, so S(C) = S(C′) ∩ C; it is in with chance 1 − (1 − p)^w, and two candidates are in together with the product of their chances.
- **Weights.** Over many keys, each candidate's share of first places is its weight over the total.
- **Moved fraction.** A join of weight w among candidates of total weight W changes N(1) for w / (W + w) of the keys, and N(n) with equal weights for n / (|C| + 1) of them.
- **Scopes.** r ≤ r′ gives nested scopes, the sampled share at r is the one at r′ restricted, and N(n) at r′ restricted to B(p, r) lies in N(n) at r; two members of one cluster select alike at its radius; cover(k) holds k candidates whenever k exist; a key's home moves only with the blocks a change of the hierarchy creates or removes.
- **One mechanism.** Selecting at a scope is selecting at the root among the candidates inside it.
- **Locality first.** In the local order from p, u(p, a) < u(p, b) puts a before b.

**With load.** Choosing the worker for one call adds the caller's own observations: its calls in flight to each worker, f, and a peak-EWMA latency. Two functions do it. Neither is natural in the set of workers: a choice depends on the loads of the others.

- bounded(ranked, f, c) returns the first m of a key's full ranking with f(m) < ⌈c × (Σf + 1) / n⌉, for a load bound c ≥ 1 (rendezvous hashing with bounded loads).
- two_choices(S, local, cost, d) picks two workers of S by the pair of draws d, adds the caller itself when the call may run there, and returns the one with the lowest (f + 1) × latency (the power of two choices).

**Draws.** Every random choice is a function of where it is made, never of a shared stream. A draw is

draw(κ, p, ℓ, c) = the first 64 bits of H_κ(p, ℓ, c)

for the group's draw key κ (derived from its placement seed), a pedigree p, a purpose label ℓ and a counter c, where H_κ is keyed BLAKE3 over the length-prefixed parts. The pedigree names the computation that chooses: a call's request id, which every attempt and every copy of the call shares, for choices made on the call's behalf (attempt a of a call draws its pair at counters 2a and 2a + 1); a worker id and incarnation for its own loop, counted by its rounds; a message's sender and sequence number for choices about that message. A request id is itself a function of the call's place in its tree: a root's is a hash of the worker, its incarnation and the root's number, and a child's a hash of its parent's request id, the function and the arguments, so a parent that runs again makes the same child calls under the same ids. These are the pedigrees of deterministic parallel random-number generation (Leiserson, Schardl and Sukha), with a keyed hash in place of their compression function. Laws:

- **A function of its position.** A draw depends on κ, p, ℓ and c alone: drawing any other positions first, in any order, changes nothing. So a retried call draws, for each attempt index, what its first try drew for that index, on any worker, and two runs of one seed make the same choices whatever else ran in between.
- **Apart.** Draws at distinct positions are independent and uniform: equal only by a 64-bit collision. The length prefixes keep a pedigree and a label from running into each other.
- **Uniform choice.** index(x, n) = ⌊x · n / 2⁶⁴⌋ maps a uniform draw to a uniform index in 0..n, up to n / 2⁶⁴.

Entropy from the host is left for secrets: keys, and nothing that chooses.

Their laws:

- **Affinity under equal load.** If f is the same for every worker, bounded(ranked, f, c) = ranked[0], and the retry order is the ranking itself.
- **Bounded.** After any sequence of assignments by bounded, every worker that took one holds at most ⌈c × mean⌉, the mean over the final loads.
- **Within the view.** two_choices returns a worker of S, and nothing when S is empty.
- **Deterministic.** The same ranking and loads give the same bounded choice; the same workers, observations and draws give the same two_choices, whatever order S is given in.

**Licenses.** Agreement without messages among workers that share a view; routing; replica sets; the order of candidates for a hold; deciding locally whether a key is this worker's, never whether it acts alone, which takes a hold. Workers with different views may disagree for a moment, so results that depend on placement must be fenced by an epoch, today a hold's epoch, later the view epoch that `place` will return (planned). With load: each caller balances its own calls, with no balancer and no coordination, and moves a call to another worker only as placement transparency allows (principle 1); it chooses which worker runs a call, never how many (G3).

Code: `place`, `place_on`, `prefer_cluster` in [`noxerve-placement`](../crates/noxerve-placement/src/lib.rs), of which NoXerve uses `place` alone, ranking every worker of its view unweighted and blind to needs and clusters; `Ranking::select`, `Ranking::rank`, `Ranking::sampled`, `Ranking::home`, `Candidates`, `Scope`, `Order` and `Count` in [`select.rs`](../crates/noxerve-placement/src/select.rs); `bounded`, `bounded_order`, `two_choices`, `call_pair` and `Loads` in [`balance.rs`](../crates/noxerve-placement/src/balance.rs); `draw`, `index` and `NodeDraws` in [`draw.rs`](../crates/noxerve-placement/src/draw.rs); `succession` in [`hold.rs`](../crates/noxerve-replication/src/hold.rs). See [placement.md](placement.md#choosing-by-load), [placement.md](placement.md#select-counts-shares-and-scopes) and [protocol.md, sections 6.10 and 6.12](protocol.md#610-draws).

**Tests today.** `deterministic_and_distinct`, `removing_a_worker_only_moves_its_keys`, `needs_filter_nodes`, `weights_shift_load_proportionally` (unit tests, the last statistical).

**Law tests.** [`placement/tests/laws.rs`](../crates/noxerve-placement/tests/laws.rs): `place_is_a_pure_function_of_the_view`, `place_returns_k_distinct_members`, `place_is_a_prefix_of_the_full_ranking`; `removing_a_member_moves_only_its_keys` and `adding_a_member_moves_only_the_keys_it_wins`; `place_on_is_independent_of_node_order`, `place_on_respects_needs`, `place_on_returns_no_duplicates`, `place_on_returns_k_distinct_when_k_is_at_most_eligible` and `place_on_adding_a_node_moves_only_the_keys_it_wins`. With load: `bounded_loads_with_equal_load_is_the_first_rank`, `bounded_loads_never_exceeds_the_bound`, `bounded_loads_is_deterministic`, `two_choices_picks_only_members_of_the_view` and `two_choices_is_deterministic_for_a_seed`. Draws: `draws_do_not_depend_on_other_draws` (a call's draws and choices stay the same when other calls are drawn first, in any order), `distinct_positions_draw_apart`, `node_streams_are_their_own` and `draws_spread_evenly`; [`draw_vectors.rs`](../crates/noxerve-placement/tests/draw_vectors.rs) checks the draws against a reference written from the protocol, with the vectors of [`spec/vectors/draw.json`](../spec/vectors/draw.json). NoXerve's own test, [`runtime/tests/laws.rs`](../crates/noxerve-runtime/tests/laws.rs), checks that balancing never runs a `once` call twice (`balancing_chooses_the_worker_never_the_number_of_runs`).

**Select law tests.** [`placement/tests/select_laws.rs`](../crates/noxerve-placement/tests/select_laws.rs), over random candidates with repeated ids, weight 0 and shared nodes, hierarchies from paths and from costs with missing pairs, nodes the hierarchy does not list, and every kind of scope, order and count: `select_is_deterministic_and_order_independent`, `ranking_is_natural`, `select_returns_distinct_candidates_in_scope`, `n_is_lax_natural`, `removing_an_unselected_candidate_changes_nothing`, `adding_a_candidate_moves_at_most_itself`, `exact_share_has_its_size`, `exact_share_moves_at_most_two`, `shares_are_monotone_in_the_share`, `sampled_share_is_natural_and_decided_alone`, `scopes_are_monotone_in_the_radius`, `members_of_a_cluster_select_alike`, `cover_scope_holds_k_candidates`, `home_moves_only_with_the_clusters_it_creates_or_removes`, `a_scope_restricts_the_candidates_and_nothing_else` and `local_order_puts_nearer_candidates_first`. Over many keys with a fixed salt, each within five standard deviations of its binomial count: `weights_are_respected_in_proportion`, `sampled_share_matches_its_rate_and_is_independent` and `adding_a_candidate_moves_the_expected_fraction`. [`select_vectors.rs`](../crates/noxerve-placement/tests/select_vectors.rs) checks selections against a reference written from the protocol, with the vectors of [`spec/vectors/select.json`](../spec/vectors/select.json).

### R6. Fan-out tree

**Object.** For a broadcast message, a tree order on S ∪ {sender} with the sender as its least element, in which the workers below any worker form a chain: tree(σ, S, sender, seq, f), computed by every worker from a ranking, without a message.

**Laws.**

- **Exactly once.** The tree covers S ∪ {sender}, and every worker appears in it exactly once.
- **Rooted at the sender.** The sender is the root, even when it is outside S.
- **Bounded fan-out.** No worker has more than f children.
- **Shallow.** The depth d is the smallest with 1 + f + … + f^d ≥ n.
- **Agreement.** Workers with the same view compute the same tree.
- **At most once.** Each worker's set of delivered (sender, sequence) pairs only grows, so each worker delivers each message at most once.

**Licenses.** Broadcast with no master, no fixed root and no negotiation; forwarding load spread evenly over the workers; duplicates absorbed by the receiver.

Code: [`fanout.rs`](../crates/noxerve-placement/src/fanout.rs), built as a sans-IO state machine; NoXerve does not use it yet, and its `broadcast` sends directly to every worker.

**Tests today.** `trees_cover_everyone_once_within_bounds` and `every_member_computes_the_same_tree` (proptest), load tests, and the simulation in [`fanout_sim.rs`](../crates/noxerve-placement/tests/fanout_sim.rs).

**Law tests.** [`placement/tests/laws.rs`](../crates/noxerve-placement/tests/laws.rs): each live worker appears exactly once and has at most f children (`fanout_tree_has_each_member_exactly_once`); the depth is at most ⌈log_f n⌉, or, with clusters, the bound `depth_bound` gives (`fanout_tree_depth_is_logarithmic`); the tree is deterministic for a view and a message (`fanout_tree_is_deterministic`); the relay delivers each message at most once (`relay_delivers_each_message_at_most_once`).

#### The tree

Each message gets its own tree:

1. **Rank.** Every worker other than the sender gets a rendezvous score for the message, keyed by the group's salt, the sender and the message key (the sender's sequence number). Workers are sorted by score, highest first; the sender goes first.
2. **Lay out.** The sorted list is read as an implicit `f`-ary heap: the worker at position `i` forwards to the workers at positions `f·i + 1` to `f·i + f`.

Why this layout:

- **Exactly once.** Every position except 0 has exactly one parent, so every worker of the view is reached exactly once, and the root is the sender.
- **Depth.** A heap is as shallow as a tree with fan-out `f` can be: 1,000 workers at fan-out 8 are 4 hops deep.
- **Even load.** The scores change with every message, so each worker is an inner node of about one tree in `f`, at a random place, with no tree to build or repair by negotiation. Over 10,000 messages from one sender to 200 workers at fan-out 8, every worker but the sender forwarded between 0.92 and 1.08 times the mean; with the sender changing from message to message, between 0.91 and 1.07 times the mean. The tests require 15%.
- **Cost.** A plan made once per view hashes every worker; each message then costs one keyed hash and a sort, `O(n log n)`. One tree over 1,000 workers takes about 750,000 instructions ([counted in CI](#how-performance-is-checked)). Trees are cached per view epoch, sender and sequence number.
- **Small groups.** A group of at most `f + 1` workers gets a star: the sender sends to every worker directly.

**Clusters.** When workers carry the cluster of their node, the highest-ranked worker of each cluster becomes its *head* for the message. The heads form a small tree of their own, rooted at the sender, with fan-out `ceil(f / 2)`; each head then roots a heap over the rest of its cluster, using the slots it has left. A message crosses between clusters once per cluster other than the sender's, the least possible, and every law above still holds. The depth is at most the depth of the heads' tree, plus one, plus the depth of a heap over the largest cluster. The head of a cluster changes with the message, so the work between clusters rotates through the cluster.

#### Repair

Each worker runs a `Relay`, a state machine that sends the messages it returns and reads no clock. The caller calls its `tick` at a pace of its choosing, a tick carrying no value, and its waits are still counts of those ticks, timeouts that are known debt ([decisions.md](decisions.md#round-counts-being-removed)); the defaults suit a tick every 25 ms. The tree is the fast path; gossip is the safety net.

- **Push.** A worker that receives a message for the first time delivers it and forwards it to its children, however the message reached it, so a worker that was repaired repairs its subtree too.
- **Gaps.** Sequence numbers are per sender. A worker that receives message 9 before message 8 waits 3 ticks for the tree, then pulls 8 from its parent in 8's tree.
- **Checks.** 3 ticks after delivering a message, a worker sends its digest (the highest sequence number it has delivered, per sender) to its children in that message's tree, and 6 ticks after, to its grandchildren. A child that a lost copy missed learns of the message from its parent; a worker whose parent crashed learns of it from its grandparent. Either pulls it from whoever told it.
- **Gossip.** For 10 digests after it last delivered something new, a worker also sends its digest to one random worker every 4 ticks. This finds what both a parent and a grandparent missed, and the last message of a burst, which no gap reveals.
- **Pulls.** A pull goes first to the worker that revealed the message, then to the parent in the tree, then to random workers. It moves on when the worker asked is reported unreachable or leaves the view, or after 5 ticks without an answer, at most 10 times, after which the message is reported lost.
- **View changes.** When membership removes a worker, every worker recomputes trees on the new view, and a pull waiting on the removed worker is sent again at once, to the parent in the new tree.

A parent crashes before forwarding; the grandparent's check repairs the subtree:

```mermaid
sequenceDiagram
    participant G as Grandparent
    participant P as Parent
    participant X as Worker
    participant C as Children of X
    G->>P: data (sender S, seq 7)
    Note over P: crashes before forwarding
    Note over G: 6 ticks later
    G->>X: digest: S up to 7
    X->>G: pull S 7
    G->>X: data (S, 7)
    X->>C: data (S, 7): first delivery, so X forwards
```

Workers forward with their own view. While two workers hold different views, they may compute different trees for the same message; the result is duplicates or gaps, which the repair absorbs.

Delivery is eventual and unordered: workers deliver a message at different times, and one sender's messages may arrive out of order. A worker that both its parent and its grandparent fail to reach depends on gossip, so it receives the message with high probability, not certainty, unless a later message from the same sender reveals the gap. A message that no reachable worker holds any more is reported lost.

#### Measured

A deterministic simulation ([`fanout_sim.rs`](../crates/noxerve-placement/tests/fanout_sim.rs)) sends one broadcast to 1,000 workers. Each message takes 1 to 20 ms, and 5% of messages are lost. Each worker's uplink sends one message at a time: a copy of the 64 KiB payload takes 524 µs (1 Gbit/s), a control message 1 µs. 5% of the workers crash at random times in the first 40 ms of the broadcast. Each worker ticks its relay every 25 ms, at a phase of its own. The same broadcast also goes out as direct sends (one copy from the sender to every worker), with the same repair. Medians over 20 seeds, with the range:

| | Tree, fan-out 8 | Direct sends |
|---|---|---|
| half of the live workers have it | 45 ms (37 to 54) | 235 ms (232 to 241) |
| 90% have it | 130 ms (104 to 171) | 421 ms (404 to 430) |
| 99% have it | 229 ms (198 to 367) | 532 ms (515 to 551) |
| every live worker has it | 516 ms (379 to 686) | 656 ms (559 to 983) |
| copies of the payload sent | 1,071 (1,050 to 1,112) | 1,395 (1,384 to 1,419) |
| copies sent by the sender | 9 (8 to 14) | 1,025 (1,021 to 1,039) |
| duplicate copies received | 19 (8 to 53) | 334 (315 to 350) |
| pulls | 121 (80 to 173) | 419 (404 to 438) |
| digests (checks and gossip) | 11,386 | 10,499 |

Every live worker received the message in every run. Without loss or crashes, the tree reaches all 1,000 workers in 64 ms with exactly 999 copies and no repair traffic; direct sends take 531 ms, because the last copy leaves the sender's uplink 999 × 524 µs after the first; meanwhile gossip tells the workers still waiting, and 419 of them pull their copy from workers that already have it. Along the tree, the sender sends 8 copies instead of 999, and no worker sends more than 8 per message plus the pulls it answers.

The cost of the safety net is control messages: about 11 digests per worker per broadcast, each holding a sender id and a sequence number per sender it lists, which is under 1% of the bytes of the payload copies here. Gossip runs for a fixed number of digests after the last new delivery, at one digest every 4 ticks whatever the message rate; checks cost about two digests per worker per message, merged per recipient while they wait. The tail ("every live worker") is set by gossip, which repairs the workers that both their parent and grandparent failed to reach.

`noxerve-sim` runs the same broadcast with 1,000 workers on every change and 5,000 nightly (seed 1); membership drops the crashed workers 25 membership rounds after they crash, and each worker ticks its relay every 25 ms. It counts hops, copies, and relay rounds, the relay's digest interval of 4 ticks (100 ms), and it checks the tree's laws over 10,000 messages from random senders:

| | 1,000 workers | 5,000 workers | Limit |
|---|---|---|---|
| deepest tree, fan-out 8 | 4 hops | 5 hops | the heap's depth: 4 and 5 |
| deepest tree with three clusters | 4 hops | 5 hops | `depth_bound`: 5 and 6 |
| copies forwarded per worker, busiest / idlest over the mean | 1.08 / 0.92 | 1.10 / 0.89 | 1.2 / 0.8 |
| crossings between clusters beyond one per other cluster | 0 | 0 | 0 |
| 5% loss, 5% crashed: live workers reached | 950 of 950 | 4,750 of 4,750 | all |
| 99% have it, tree / direct sends | 2.23 / 5.28 rounds | 3.02 / 11.08 rounds | tree below direct |
| every live worker has it, tree / direct sends | 5.55 / 6.66 rounds | 7.52 / 15.73 rounds | – |
| copies of the payload per worker | 1.05 | 1.09 | 1.5 |
| copies sent by the sender | 8 | 9 | 50 |
| without faults: copies of the payload | 999 | 4,999 | one per worker |
| without faults: every worker has it | 0.72 rounds | 0.90 rounds | – |

### R7. Task groups (partly planned)

**Object.** A parallel composite f₁ ⊗ … ⊗ fₙ in the category of calls ([ontology, section 11](#11-calls)), nested in a tree of task groups, with four combinators whose laws are in [composition laws](#composition-laws):

| Combinator | Meaning |
|---|---|
| f \| g | parallel: f and g run at once, and both publish their results |
| f >x> g | sequence: for each result x that f publishes, a new g runs with it |
| f <x< g | first-of: f runs with x bound to the first result of g; the rest of g is cancelled |
| f ; g | otherwise: g runs only if f ends without publishing a result |

**Task-group laws.**

- **Deadlines only shrink down the tree.** A child's deadline is min(its parent's deadline, its own). Deadlines with min form a meet-semilattice, so the order in which limits are applied does not matter.
- **No part outlives its task group.** A task group ends only when all its children have ended.
- **An error cancels the rest.** An unhandled error in one child cancels its siblings and is raised in the task group.
- **Sequence refines concurrency.** a · b ≤ a ‖ b: running the children one after another is always a correct way to run them at once.

**Licenses.** Choosing the degree of concurrency, from one child at a time to all at once, from capacity; cancelling the losers of a first-of; carrying errors and deadlines; bounding run time by work and span (see [composition laws](#composition-laws)).

**In NoXerve.** Built: every call has a deadline, and the time left travels with each forwarded hop ([architecture.md](architecture.md#how-a-call-travels)), except a hosted component's call to another worker, which the host ends by its own deadline of 10 seconds ([sdk.md](sdk.md#calls)); and the Rust SDK's spreads and joins, task groups that no part outlives, whose parts run at once, and which cancel the parts still running on an error or once a first-of or an at-least has what it needs. Planned: otherwise.

**Tests today.** `a_call_that_waits_ends_at_its_deadline` (the `calls` state machine) and `a_call_that_waits_for_news_that_never_comes_ends_at_its_deadline` (the core's simulation bus); the SDK's compile-fail case `task_escapes`; the host tests `an_error_cancels_the_siblings` and `a_gather_cancels_what_it_no_longer_needs`.

**Law tests.** [`replication/tests/laws/main.rs`](../crates/noxerve-replication/tests/laws/main.rs) checks a pure model of the deadline law (`deadline_meet_is_a_semilattice`: the meet is `min`) and that no child outlives its task group (`no_child_outlives_its_scope`). Planned, once a task group exists: an error cancelling its siblings; the laws of the four combinators as observational tests; every sequential run of a task group being among its concurrent results.

### R8. Effect keys

**Object.** A pair of join-semilattices and the record cells they collect.

- **Roots and marks.** A start s, one worker in one incarnation, numbers its **roots**, the calls that begin a call tree on it, 0, 1, 2, …. Its **mark** μ_s is the number of its oldest root still open, or of its next one: a chain that only rises. Marks travel with every call and merge by max, so the marks a worker knows form the product of chains ℕ^S under pointwise max. A root r of s is **closed** when r < μ_s, or when s is over: a later start of its worker exists.
- **Floors.** For each worker w that rooted a call in a slot, a **floor** (i, n) in the lexicographic order of incarnation, then number: a chain. Floors merge by pointwise max, and close every root of an earlier start of w, and every root of start (w, i) below n.
- **Records.** A slot is one cell of a linearizable register ([R4](#r4-quorum-system)) holding a partial map from effect keys to records, each the hash of the arguments that claimed the key, its users (a nonempty set of roots), and a state, running under a **claim** (the worker, incarnation and run that holds the key) or done with an outcome; and the slot's floors. Every change is one compare-and-set from the value read, after collection.

An attempt of a call steps by what it reads: its own claim is **mine**, and runs; a closed root is refused; an empty key is **claimed**, then run, then **finished** with its outcome; other arguments **conflict**; a root not among the users is **adopted**; a done record is **replayed**; a running claim whose start is over is settled as **uncertain**, an outcome that says the effect may have taken place; any other claim is **waited** for.

**Laws.**

- **One root per call.** Every attempt of a call is recorded under the root its caller opened, on whichever worker it runs. The other laws rest on this one: under a root of the callee's own, the record would end with the callee's start, while the caller still repeats the call. So the root travels with every call between workers of a group, a link carries no call before both ends know that they are such workers, and a call whose root is missing is refused, not given another.
- **Once while kept.** A key runs again only after every root that used its last run is RETAIN roots behind its caller's mark, or of a start that is over.
- **A root runs a key once.** No root runs a key twice, whatever was collected and whatever the attempt's worker has heard: a floor closes every root of a record it dropped, wherever a late copy arrives.
- **Closed roots never run.** An attempt never claims for a root that is closed by what its worker knows; a claim taken while the root was open is run by its attempt even if the root closed since.
- **Replays are outcomes.** Every answer from a record is the outcome of the run that claimed it, or the uncertain outcome.
- **Collection.** collect is idempotent and floors only rise. It drops exactly the records all of whose users its floors close, unless they run under a claim that has not stopped. No claim is left unsettled: its attempt records the outcome, past the call's deadline in the background, or, once it stopped, any worker that knows settles it as uncertain.

**Rung.** A claim chooses one value that no other worker may choose, which is not invariant-confluent, so the records need coordination; but each claim concerns one key, and no order among keys or slots is ever needed: one compare-and-set on one register, a round of single-decree Paxos over a leaderless quorum (CASPaxos), decides it. That is rung 3, not rung 4: no agreed sequence. Marks and floors are rung 2: they only rise and merge by max.

**Bound.** Records are collected by counted roots, never by time. A record is kept while any of its users is fewer than RETAIN = 1024 roots behind its caller's mark, so a call that repeats one of its caller's last 1024 calls still finds it; then it goes with the next write of its slot, and each worker sweeps the slots it wrote every 10 of its membership rounds. A client's root stays open while its connection is, for at most 256 of the client's later calls on it. Each function has 1,024 slots; a slot holds the records kept and one floor per worker that rooted a call in it. Each claim, finish and collection rewrites the whole slot, so a call with an effect key costs about 46 frames and 16 KB at 1,000 workers, against 2 frames for a call by key ([benchmarks.md](benchmarks.md#what-an-operation-costs)); a `once` function without a key is the cheaper choice where no retry is needed.

**Licenses.** Turning an effect that is not idempotent into one that is, so that retries, second copies, hedges and a parent that runs again are safe: a `once` function that names an effect key may repeat (G3, rule S2). The same law protects sinks from the holders of a hold: a sink takes each effect id once and refuses epochs older than the newest it has seen.

#### Amendment for exactly once by default

Status: proposed, an owner decision, to be built with steps 2 to 6 of [sdk-next.md](sdk-next.md#exactly-once-in-noxerve). These change the object. The law **A closed root takes no effect twice** below replaces **Closed roots never run** above, which the records of today keep until step 6 builds this, and the other laws above stay.

- **Starts per account.** Every root belongs to a start that its account's counter numbers, a counter that only rises. A client's and an edge's starts are drawn from it, and so is a worker's for each account it roots calls for, and a client or a worker reserves a block of numbers at once. Each account has a **start floor**, a chain, which closes every start of its below it, and each start a register of its own, from its first root until it closes. A copy whose start has no register is closed. A start closes on an event, never by a timer. A worker's start for an account closes once the worker has no open root for that account, or when the worker start is over, so an account has at most R of them. An account has at most S open client and edge starts. A new start that finds them full closes the oldest client start with no open root, whose copies answer as closed, definitely, or is refused with `Busy`. A start of a caller without a credential closes with its connection. An edge's start is closed only by its own register or its account's start floor. It is no worker's incarnation, so no later start of a worker closes it.
- **Floors per start.** Floors move from slots to one register per pair of an account and a rooting start, at that start's home, and raising an account's start floor drops the registers of the starts it closes.
- **No claim returns to empty.** An attempt never turns a claimed key back into an empty one. A run that attempted nothing, its children refused before they ran, records that it attempted nothing. If its answer may be sent again, a later copy of the same call may supersede that outcome, and only that one, by compare-and-set with a claim of its own, since it holds no effect. So a record is superseded at most once for each copy that reaches it, one at a time. A definite answer is never superseded. So every record goes from empty to claimed, from claimed to done, to attempted nothing or to settled as uncertain, and from attempted nothing to claimed again, never back to empty (proposed, it waits on a model check; if it fails, an outcome of attempted nothing is final like any other).
- **A closed root takes no effect twice.** A copy whose root is closed claims nothing, supersedes nothing and records nothing, and every absorbed write it attempts is refused at its target.
- **Op ids carry their root.** An op id is the root's start and sequence, in clear, and the hash of the effect key and path. A target that absorbs writes refuses an op whose root is at or below the floor it folded for that start, or whose start is below its account's start floor, so a late copy changes nothing there either.

**Law tests planned.** `a_claim_never_returns_to_empty`, `a_retryable_outcome_is_superseded_by_one_copy_at_a_time`, `an_edge_start_closes_only_by_its_accounts_start_floor`, `a_start_beyond_its_accounts_quota_closes_an_idle_one_or_is_busy`, `a_copy_with_another_salt_claims_nothing` and `a_lazy_copy_below_its_floor_absorbs_nothing`, run against the cell of `effect_laws.rs` with starts of several accounts.

**In NoXerve.** The records are pure functions in [`effect.rs`](../crates/noxerve-replication/src/effect.rs) (`step`, `finish`, `collect`, `settle_stopped`, the slot's encoding); NoXerve drives them on the callee's side over the reserved register `noxerve:effects` ([`effects.rs`](../crates/noxerve-runtime/src/effects.rs)), and keeps roots, marks and the starts it knows are over ([`pedigree.rs`](../crates/noxerve-runtime/src/pedigree.rs)). The protocol is [section 9.11](protocol.md#911-effect-records). For sinks, `SinkFence::accept(epoch, id)` in [`hold/sink.rs`](../crates/noxerve-replication/src/hold/sink.rs) takes each effect id at most once and refuses epochs older than the newest it has seen; `SinkFence::raise(epoch)` refuses older epochs from then on without taking an effect, and a new holder raises the fence of a sink before it reads from it.

**Tests today.** Unit tests in `effect.rs`: `a_key_is_claimed_once_then_replayed`, `a_claim_whose_start_is_over_is_uncertain`, `collection_drops_closed_records_and_keeps_their_floor`, `stopped_claims_are_settled_and_their_owner_still_runs`, `a_running_record_stays_until_its_claim_stops` and `the_encoding_round_trips_and_refuses_disorder`; `the_sink_takes_each_effect_once_and_fences_old_tokens`. [`effect_vectors.rs`](../crates/noxerve-replication/tests/effect_vectors.rs) checks the hashes, slots and encoding against a reference written from the protocol, with the vectors of [`spec/vectors/effects.json`](../spec/vectors/effects.json). NoXerve's [`effects/tests.rs`](../crates/noxerve-runtime/src/effects/tests.rs) calls a keyed function through every worker of a group: `a_key_runs_once_across_workers_and_every_copy_replays`, `a_copy_on_another_worker_is_woken_by_the_end_of_the_run`, `a_failed_run_is_final_and_other_arguments_conflict` and `a_run_cut_short_by_a_restart_never_runs_again`. In the world of whole workers, `a_call_on_a_new_link_is_recorded_under_its_callers_root` crashes the worker that ran a key and calls it again, and every run checks that no call went out without its root.

**Law tests.** [`replication/tests/effect_laws.rs`](../crates/noxerve-replication/tests/effect_laws.rs) runs attempts against a compare-and-set cell in every interleaving proptest finds, with lost replies, stopped runs, marks that rise, callers that restart, late copies from their earlier starts at workers that have not heard, and collection between any two steps: `effect_records_take_each_key_once` checks the first four laws and that the slot's encoding round-trips, and `collection_keeps_open_records` the collection law. Planting a bug that drops running records, or one that lets a closed root claim, makes them fail. [`replication/tests/laws/main.rs`](../crates/noxerve-replication/tests/laws/main.rs): a `SinkFence` takes each key at most once (`sink_fence_takes_each_key_at_most_once`), refuses stale epochs (`sink_fence_refuses_stale_tokens`) and is idempotent under duplicate delivery (`sink_fence_is_idempotent_under_duplicate_delivery`); a `register` write repeated with the same stamp and value is accepted again and answers as it did the first time (`replica_write_is_idempotent_in_state_and_reply`, `register_store_is_idempotent_in_state_and_reply`).

#### Amendment for joint actions

Status: decided by the owner, to be built with joint actions ([as-of.md](as-of.md#6-actions-across-several-objects)). A copy of a call whose run began a joint action is answered with that action's outcome, and waits for it while the action is open, for as long as the action's records are kept. Once the floors have collected them, a copy answers that the outcome is unknown, the uncertain outcome, and runs nothing. The laws above stay.

### R9. Agreed sequence (planned)

**Object.** One chain of operations, the same functor from the operations into (ℕ, ≤) on every replica, agreed by a majority of replicas (consensus).

**Licenses.** The operations that are not invariant-confluent: choosing a unique value, issuing sequential ids, decrementing under a bound. It is the top rung of the ladder and the most expensive.

**In NoXerve.** Planned, for `queue` (see [replication.md](replication.md#planned)).

**Tests planned.** Linearizability of `queue` histories; epochs that only grow.

### R10. Epoch counter

**Object.** A counter from the real-time order of its completed increments into the chain of epochs `(number, maker, incarnation, op)`, ordered lexicographically ([R3](#r3-tag-order)), kept by a replica set with intersecting read and write quorums ([R4](#r4-quorum-system)); the maker is the worker that made the epoch, the incarnation names that worker's start, and `op` its operation. Three operations: `read`, `increment`, and `advance_if(expected)`, a compare-and-set that moves the counter to a new epoch of its caller only if it holds `expected`. Every change of value is a round of single-value Paxos whose ballot is an epoch, and a new value is the round's own ballot; a read returns the epoch accepted under the largest ballot, as an ABD read does ([protocol.md, section 7.8](protocol.md#78-epochs-version-0-provisional)).

**Laws.** With fewer than a quorum of replicas without their state at once:

1. **Monotone.** A replica's accepted ballot and promise never decrease, restarts included, and neither does the counter's value.
2. **Unique.** No two completed increments return the same epoch: the counter is injective. No two rounds share a ballot: a ballot names its operation, the ballots of one operation grow, and every start of a worker has an incarnation of its own. So a worker may run any number of operations at once.
3. **Ordered in real time.** An increment that completes before another starts returns a smaller epoch, with a smaller number: the counter is strictly monotone.
4. **Reads see completed increments.** A read that starts after an increment completed returns that epoch or a larger one.
5. **Quorum only.** Only a side of a partition that holds a quorum of the replicas completes an increment or a read. Epochs made on different sides at different times are still ordered, so a sink that took the larger refuses the smaller.
6. **Recovery before answers.** A replica that restarts with its stored state goes on at once. One that lost its state answers nothing but `recovering` until it has read enough other replicas that every quorum includes one of them, and then holds every epoch completed before its recovery started. It holds that epoch as adopted, not accepted, until it accepts one itself, and an operation does not count an adopted epoch toward a write quorum. The replicas it read record the recovery and name it in their replies, so an operation drops an answer whose state was lost.
7. **Fair.** While a quorum answers and no message is delayed for ever, every operation completes, also when others never stop starting new ones. Operations that contend are totally ordered by the largest number they saw when they began, then by worker, incarnation and operation. Numbers only grow, so every operation has finitely many predecessors in that order, and the others let it go first. A claim to go first that no such operation can have made is ignored.

A compare-and-set swaps only when the counter holds the expected epoch, and at most one swaps from a given epoch; one that ends in a conflict may or may not take effect, as an increment would.

**Licenses.** Fencing with no clock: a sink that has taken an epoch refuses every smaller one, so a new holder is told apart from an old one by an order every worker shares, not by a timeout. In NoXerve, each key of keyed state with `linearizable` consistency has an epoch counter on its pinned replica set: a worker that sends an operation to a set that neither holds nor lies in the set of its last completed operation on the key increments it first, and the epoch number fences the key's operations. Law 6 applies to the key's register replicas as well: a replica that lost its state answers `recovering` until it has read a quorum, holds what it read as adopted, and an operation counts no adopted copy toward a write quorum.

**In NoXerve.** [`epoch.rs`](../crates/noxerve-replication/src/epoch.rs): `EpochReplica`, `EpochClient`, `EpochOp`, `Recovery`; NoXerve's use for registers is in [`replicas.rs`](../crates/noxerve-runtime/src/replicas.rs).

**Tests today.** Unit tests in `epoch.rs`, among them `an_answer_lost_in_a_recovery_does_not_count`, `a_passed_round_does_not_swap`, `an_adopted_epoch_does_not_count_as_held` and `the_operation_that_contends_for_longer_goes_first`.

**Law tests.** [`replication/tests/laws/epochs.rs`](../crates/noxerve-replication/tests/laws/epochs.rs), over seeded runs of three replicas and three workers, one of which runs two operations at once, that lose, duplicate and reorder messages, with restarts that keep or lose state, and partitions: `epoch_replicas_are_monotone` (1), `epoch_ballots_are_unique` and `epoch_increments_are_unique` (2), `epoch_increments_are_ordered_in_real_time` (3), `epoch_reads_see_completed_increments` (4, with the compare-and-set's rules), `epoch_needs_a_quorum` (5), `epoch_recovery_reads_a_quorum_first` (6), `epoch_operations_complete` and `epoch_false_claims_hold_nobody_up` (7). [`epoch_contention.rs`](../crates/noxerve-replication/tests/epoch_contention.rs) checks law 7 under contention that never ends, also for a worker whose messages are slow. `epoch_runs_cover_recovery_and_compare_and_set` checks that the runs reach recoveries, swaps and mismatches.

### R11. Hierarchy

**Object.** The subdominant ultrametric u of a cost table D_η over nodes, taken at a hierarchy epoch η, given by the unit of the reflection of (P, d) into symmetric V_max-categories ([ontology, section 2](#2-the-hierarchy-clusters-and-nodes)), with its balls B(p, r), their heights, and cover(k) ([section 3](#3-scopes)). A pair the table does not state costs ∞, and a node the table does not list is alone at ∞ from every other node; declared location paths give the cost K + 1 − (common prefix) for K the longest path, which is already an ultrametric ([protocol.md, section 6.11](protocol.md#611-hierarchy)).

**Laws.**

- **U1, below.** u ≤ d.
- **U2, strong triangle.** u(a, c) ≤ max(u(a, b), u(b, c)).
- **U3, deterministic.** u and the balls are pure functions of the table and the ids: the order of the entries, repeated entries and the epoch change nothing.
- **U4, minimax paths.** u(a, b) is the least, over paths from a to b, of the largest cost along the path, which is the largest edge on a minimum spanning tree's path.
- **U5, stable.** max |u_d − u_d′| ≤ max |d − d′|.
- **U6, nested or disjoint.** B(p, r) ∩ B(q, r′) ∈ {∅, B(p, r), B(q, r′)}.
- **U7, every point a centre.** q ∈ B(p, r) ⟹ B(q, r) = B(p, r).
- **U8, monotone.** r ≤ r′ ⟹ B(p, r) ⊆ B(p, r′).
- **U9, partition.** The balls of one radius partition the nodes; a ball's height is the largest distance inside it.
- **U10, nodes.** When distinct nodes cost at least 1, B(p, 0) is p's node.
- **U11, cover.** cover(k) grows with k; B(p, cover(k)) holds k of the given nodes whenever k are given, and no smaller ball does.
- **U12, declared paths.** For location paths, u = d.
- **U13, factoring.** Every map f from the nodes into an ultrametric space (Q, v) that does not expand d does not expand u: v(f a, f b) ≤ u(a, b). With f the identity, u is the largest ultrametric below d.

**Licenses.** Scopes that name no place: a radius around the caller is the same cluster for every caller in it. A key's home, and nearer workers first. Whatever the costs say, every process that holds the same table at the same epoch computes the same clusters, so a cost a clock measured decides only performance.

**In NoXerve.** [`hierarchy.rs`](../crates/noxerve-placement/src/hierarchy.rs): `Hierarchy::from_costs` and `Hierarchy::from_paths` compute u by single linkage, Kruskal's algorithm over the pairs ordered by (cost, smaller id, larger id), as a dendrogram whose clusters are ranges of one leaf order; `distance`, `around`, `ball`, `cover` and `Ball`. The replicated cost table, its agreed snapshots and the hierarchy epoch are planned, with the agreed view; until then NoXerve does not use the hierarchy.

**Law tests.** [`placement/tests/hierarchy_laws.rs`](../crates/noxerve-placement/tests/hierarchy_laws.rs), over random tables of up to eight nodes with repeated, reversed, missing and infinite entries, against a reference that computes the minimax path cost by a closure over every path: `hierarchy_lies_below_the_costs` (U1), `hierarchy_satisfies_the_strong_triangle_inequality` (U2), `hierarchy_is_a_function_of_the_cost_table` (U3), `hierarchy_is_the_minimax_path_cost` (U4), `hierarchy_is_stable_under_cost_changes` (U5), `clusters_are_nested_or_disjoint` (U6), `every_point_of_a_cluster_is_its_centre` (U7), `clusters_grow_with_the_radius` (U8), `clusters_of_one_radius_partition_the_nodes` (U9), `radius_zero_is_the_node` (U10), `cover_is_the_least_radius_holding_k` (U11), `declared_paths_are_already_ultrametric` (U12), `ultrametrics_below_the_costs_lie_below_the_hierarchy` (U13). [`select_vectors.rs`](../crates/noxerve-placement/tests/select_vectors.rs) checks distances, balls and covers against [`spec/vectors/select.json`](../spec/vectors/select.json).

### R12. Change group

**Object.** For a set of rows T, the free abelian group ℤ[T]: the finite functions T → ℤ, added pointwise, with the unit T → ℤ[T] that sends a row to its insert. An element is a **Z-set**: an insert is weight +1, a removal −1, an overwrite −old + new. Weights are integers modulo 2⁶⁴, a commutative ring, so every law holds exactly, on overflow too. Unfolded:

- (a + b) + c = a + (b + c)
- a + b = b + a
- 0 + a = a
- a + (−a) = 0

**The edge.** A join-semilattice S of state comes with its rows, rows: S → ℤ[Row], each row held with weight 1. Rows are not a homomorphism: an overwrite raises a `map` in its order and removes a row. So a change of rows is derived where the state it describes is held, against that integrated state x:

- edge(x, δ) = rows(x ⊔ δ) − rows(x), and the edge moves x to x ⊔ δ
- edge(x ⊔ δ, δ) = 0: a delta delivered twice yields nothing the second time
- rows(x₀) + Σᵢ edge(xᵢ, δᵢ) = rows(xₙ): the changes add up to the rows of the state reached

**Licenses.** A removal as a value, not as silence; counts and sums kept from changes rather than recomputed; changes derived from lattice deltas that arrive at least once, in any order.

**Not licensed.** Sending a Z-set across a hop between workers: adding a change twice counts it twice. Changes cross as lattice deltas and become Z-sets at the edge, inside the one worker that holds the state; a block's linear result crosses as a stamped contribution, which is a lattice again ([R13](#r13-query)).

**In NoXerve.** [`zset.rs`](../crates/noxerve-replication/src/zset.rs): `ZSet`, `Group`, and `Rows` with its edge for `map` (rows are the present keys with their values; a tombstone holds none), sets, maxima, minima and pointwise lattices. Each computes the edge from the parts that inflated, not by comparing all rows.

**Law tests.** [`replication/tests/query_laws.rs`](../crates/noxerve-replication/tests/query_laws.rs): `zset_addition_is_an_abelian_group`, `zset_weights_wrap_and_stay_a_group`, and `edge_is_the_change_of_the_rows` (the three edge laws, for maps, sets, maxima, minima and pointwise maxima, under duplicate deliveries).

### R13. Query

**Object.** A **carrier** is a join-semilattice (L, ⊔, ⊥), labelled **monotone**, or an abelian group (G, +, 0), labelled **linear** ([`lattice.rs`](../crates/noxerve-replication/src/lattice.rs) and R12). A **query** Q: I → O maps an input to a result in a carrier and is kept up to date from changes of its input. An **operator** is a query that is a morphism in the category of its label, **SLat** (join-semilattices and maps that preserve ⊔ and ⊥) or **Ab** (abelian groups and homomorphisms):

- monotone operators commute with joins: Q(a ⊔ b) = Q(a) ⊔ Q(b), and Q(⊥) = ⊥
- linear operators distribute over sums: Q(a + b) = Q(a) + Q(b), and Q(0) = 0

So an operator keeps up from changes alone, Q(x ⊕ δ) = Q(x) ⊕ Q(δ), and keeps no state. A monotone result's changes are lattice deltas: idempotent, so they may be delivered any number of times, in any order, and from any replica, with no coordination. A linear result's changes are signed: each is added exactly once, inside the one worker that derived it.

**The operators.** A set, Set(T) under union, is the free join-semilattice on T: every function f: T → L into a lattice extends in exactly one way to a morphism Set(T) → L, x ↦ ⊔ₜ f(t). So every function of rows gives a monotone operator on sets, whatever the function does. Likewise ℤ[T] is the free abelian group on T, so every function of rows gives a linear operator on Z-sets. On a `map`, whose parts are entries ordered per key by tag, a function of entries preserves joins exactly when it keeps each entry's tag, so that the newer write of a key still wins.

| Operator | Monotone, on | Linear, on | What it computes |
|---|---|---|---|
| filter(p) | sets; `map` (an entry whose row fails becomes a tombstone with its tag) | Z-sets | the rows that satisfy p |
| image(f), flat image(f) | sets | Z-sets (weights summed) | the rows f gives; a count per group is the image under the group |
| fold(f), group by(k, f) | sets into any lattice | | ⊔ₜ f(t), per group k(t): a maximum, a minimum, a union |
| rekey(h), revalue(g), nest(h) | `map` | | the entries under new keys, with new values, or grouped by a function of their keys |
| weigh(f) | | Z-sets | each weight times f(row): with an image, a sum per group |
| union | pairs of lattices (the join L × L → L) | pairs of groups (the sum G ⊕ G → G) | the combination of two inputs |
| pairing ⟨Q, Q′⟩ | lattices (product) | groups (direct sum) | two queries of one input side by side |

Two queries are not operators. The **join** of two relations on a key is a bimorphism on sets, (a ⊔ a′) ⋈ b = (a ⋈ b) ⊔ (a′ ⋈ b) and likewise on the right, and bilinear on Z-sets, with weights multiplied; it keeps both integrated inputs, and a change (δa, δb) changes its result by δa ⋈ b + a ⋈ δb + δa ⋈ δb, with a and b the inputs before the change. The **edge** of R12 takes a lattice with rows to the Z-set of its rows and keeps the integrated input.

**Composition.** Queries compose when the result carrier of the first is the input carrier of the second, and the label of a composite is the label of its last stage:

| then → | monotone | linear |
|---|---|---|
| **after monotone** | monotone | linear, through the edge |
| **after linear** | none: a Z-set has no join | linear |

A composite of operators is an operator, since morphisms compose in SLat and in Ab. A linear stage after monotone ones starts at the edge, the one query that changes the label. A monotone stage after a linear one does not compile. A linear result over state with removals, such as a count, converges on every replica that took the same changes, but it can go down, so it is no threshold read: a decision taken on it once and for all needs a coordination point (planned).

**Derived state.** The result of a query kept up to date from the changes of its input. Its law:

- **incremental equals recomputed**: after every change c₁, …, cₙ, the result kept from the changes equals Q(c₁ ⊕ … ⊕ cₙ); for a monotone query, and for a linear one after the edge, also when a change is delivered more than once

Taking a change into a monotone result returns only the parts that raised it, Δ(change, result), so a change taken twice passes nothing on.

**Partitioned derived state.** A **split** of an input into n **blocks** is a family of restrictions s₀, …, sₙ₋₁ (each keeps the parts whose key, or row, lies in its block) whose combination is the whole, ⊕ᵢ sᵢ(x) = x, and whose rows are disjoint, rows(x) = Σᵢ rows(sᵢ(x)). A restriction is an operator, so each block is kept from its restriction of every change, wherever that change comes from. When placement chooses the blocks, each block is a shard. A query **splits** when

- **partitioned equals whole**: Q(x) = ⊕ᵢ Q(sᵢ(x)), the blocks' results joined (monotone) or added (linear)

Every operator splits, under every split. The edge splits, because the blocks' rows are disjoint. A join splits under splits by its join key. A composite B ∘ A splits when A splits and B is an operator, or when A **keeps splits** (it takes every split of its input to a split of its result, as a filter does and an image does not) and B splits. Each query states whether it is an operator, splits and keeps splits, composition computes the three for a composite, and partitioning a query that does not split does not compile. A `map` split by a function of its rows, with a filter per block, places a linear result by its output group: a key whose value moves to another group leaves its old block, because there the filter's tombstone outranks the old value.

**Contributions.** A block's linear result is a Z-set, which may not cross a hop. It crosses as a contribution: the block's whole partial, stamped (epoch, sequence), where the epoch is that of the [hold](#10-holds-and-fences) under which a worker keeps the block, and the sequence counts the changes that worker took in that epoch. Contributions keep, per block, the partial with the largest stamp: a product of chains, so a join-semilattice. Their total, the sum of the winning partials, is the result of the whole:

- **contributions total the whole**: delivered in any order and any number of times, while a block moves to another worker, under a newer epoch, that computes its partial from the block's whole input, and the old worker goes on sending its stale partial, the total equals Q(x)

**Licenses.** Keeping a result from changes instead of recomputing it; keeping a monotone result on any replica, from deltas delivered at least once, in any order and over any topology, with no coordination; splitting a result into blocks placed by key or by output group and combining them; moving a block to another worker without a handover protocol, since a newer epoch replaces an older one's contribution.

**In NoXerve.** [`query.rs`](../crates/noxerve-replication/src/query.rs): `Label`, `Carrier`, `Query` (with `HOMOMORPHISM`, `SPLITS` and `KEEPS_SPLITS`), the operators, `Then`, `Edge`, `Join` and `Derived`, and law checkers (`laws::preserves`, `laws::incremental`, `laws::splits`) that a query written elsewhere can run on its own samples. [`partition.rs`](../crates/noxerve-replication/src/partition.rs): `Partitioned` and `Contributions`. [`lattice.rs`](../crates/noxerve-replication/src/lattice.rs): the carriers `Set`, `Max`, `Min`, `Pointwise`, pairs and `map`, each with its optimal delta. Built as pure code; derived state run by NoXerve, declared in the manifest and in the SDK, is planned.

**Law tests.** [`replication/tests/query_laws.rs`](../crates/noxerve-replication/tests/query_laws.rs): the carriers are join-semilattices with optimal deltas, and accumulating a change returns what raised the result (`carriers_are_join_semilattices`, `carrier_optimal_delta_joined_with_its_base_is_the_join`, `accumulating_a_monotone_change_returns_what_raised_the_result`); `monotone_operators_commute_with_joins`; `linear_operators_distribute_over_sums`; `set_join_is_a_bimorphism`; `zset_join_is_bilinear`; `map_operators_act_on_rows`; incremental equals recomputed for monotone queries, linear queries and linear queries after the edge, with duplicate deliveries (`monotone_incremental_equals_recomputed`, `linear_incremental_equals_recomputed`, `edge_incremental_equals_recomputed`, `a_log_keeps_derived_state_from_what_merge_returns`); `composition_follows_the_label_table` and `composition_carries_the_properties`; `partitioned_equals_whole` (by key, by output group and by join key) and `blocks_by_output_group_hold_only_their_groups`; `contributions_total_the_whole`. Checks of the checks: a set's size declared an operator and squared weights declared linear are found (`a_planted_false_operator_is_found`), an edge after an image that makes rows meet does not split (`a_query_that_does_not_split_says_so`), and a monotone stage after a linear one does not compile (a doctest of `Then`). Planting a bug in the join's change, in the `map` filter's tombstone, in the edge's removal, in the composition of `SPLITS`, or in the stamp's epoch makes these tests fail.

### R14. Reconciliation

**Object.** Names N are a chain. A **content** x gives finitely many names an **item**, an element of a join-semilattice; contents are joined name by name, so they form a join-semilattice as well ([R1](#r1-merge)). A **range** is R = [a, b) in N, open on either side if a or b is missing, and x|R is x restricted to it. The **digest** D(x|R) is the number of items, their length, and the XOR of a 128-bit hash of each. The copy of the worker that founds a group **covers** N, and another copy covers R once it holds at least x|R for a copy x that covers R; a copy is **whole** if it covers N. Unfolded:

- D(x|R ∪ S) = D(x|R) · D(x|S) for disjoint R and S: a digest does not depend on how a range was cut
- D(x|R) = D(y|R) ⟹ x|R = y|R, except with probability 2⁻¹²⁸ for a comparison of contents not chosen to collide
- x = ⨆ᵢ x|Rᵢ for ranges that cover N, in any order and with repetition: a content may travel in **pieces** (R, x|R)
- covered ranges join by union, and a copy that takes x|R from one that covers R covers R

**The exchange.** Two copies compare one digest. If it differs, the asker asks, and the answerer sends either its items in the range or the digests of at most 32 parts of it, with equally many items each; the asker goes on with the parts that differ, and sends back what the answerer lacks. What does not fit one message it sends once it asks about that range again. No copy asks another to compare a name that it still asks about itself, as that would start a second exchange between the two over names the first still asks about, and an item could cross twice. This holds at both ends, for what a copy gives and what it checks, and for the comparisons the other copy then starts. If the items of each name form a chain, each item has a **rank** that orders it, and a few items that weigh more than their ranks are named by rank instead: each side then sends only the items that the other holds less of, so every item crosses at most once, toward the copy that lacks it, for one crossing more. The exception is a copy whose credit for the asker, below, is less than an answer's small replies. It answers the rest with its items, so items the asker holds already may cross, at most one item or `eager` bytes of them per reply and one piece per answer, until a comparison with that copy ends. The question that follows an answer by rank goes to the copy that gave it alone, and covers no more than that answer did. Two items that differ may share a rank, and then neither side holds less of that name. So an answer by rank carries the digest of what its copy holds of the names compared, without those it asks for, and a copy that sends what the other holds less of carries the digest of each range it gave in, at most 64 of them, neighbours joined into their span beyond that, never across a name it still asks about, and those no gift then holds it checks when it asks again: a copy that finds the digest unlike its own compares again with its items, each such range apart and never their span, so no exchange ends while two items of equal rank differ, also beside items that do differ in rank. Every answer is a fact about the copy that gives it, so it is harmless late, twice or unasked. It stays one while the asker runs, as a copy only grows, so no message may cross from one start of a worker to the next. A message that can't be decoded, that no copy sends, or whose bytes are not the ones it encodes to, or an answer that makes no sense, closes its link, and what was asked on it is asked again. An exchange that a closed link cuts off leaves nothing to undo. If nobody writes, both copies end with x ⊔ y. A copy compares with one other at a time: a comparison waits while its copy asks in another exchange, those that wait start in the order they were asked for, at the step that ends the exchange before, and those with one copy become one, of their ranges joined only where they touch, except when a gift brings checks beyond what was lent, so none is lost. What gifts add to them is bounded by the ranges a copy keeps for one asker, and not by joining them, except when a gift brings checks beyond what was lent. Each answer by rank lends the asker one check, which the first gift with checks after that answer takes apart. A copy lends no more than that bound less the ranges that wait or are compared with that copy, a gift without checks, such as one for an answer it kept, takes nothing that was lent, and a closed link or a leave ends what was lent. Checks beyond what was lent, such as those of a gift that a second link between the two brought late, or one sent before the giver left the view and came back, are not read, so a copy that sends more than it was lent only slows itself. One range that covers them waits to be compared, not known to differ, and all that waits for that copy becomes one range if it and what is compared with that copy would be more than that bound. So the ranges that wait or are compared with one copy stay at most that bound beyond what the program asks to compare, in any order of delivery, or one covering range more while that many are compared. A gift that comes while its giver is outside the view is dropped, as nothing is compared with a worker outside it, and the program's next comparison after it enters again finds those ranges. At the bound it answers that copy with items, which need no check, until a comparison with it ends. Nothing waits for this. Answering never waits, and a gift never waits to be taken, so the comparison that drains those ranges runs on the other copy's answers alone, which that copy gives whatever it holds for this one. Two copies that ask each other at once both drain, and a copy that sends more checks than it was lent only slows itself. The other copy always answers a digest, also an equal one, so a comparison has an end even where the copies hold the same, and the copy says when the comparisons with another ended, and whether they ran to their end. A closed link ends none: what was asked on it is asked again at an event that says the link may work, a link to that worker that opens, a message from it, or its entering the view, never after a time. A comparison with a worker outside the view ends at once, unfinished, and so do those under way with one that leaves it; nothing is asked of it again. No message exceeds 64 KiB, unless it carries one item that is larger. What a copy reads is bounded by the protocol's limits, the same for every copy ([protocol.md, section 9.5](protocol.md#95-replicated-state)); its own limits, which may be smaller, bound only what it asks and sends, so copies whose limits differ read each other.

**A copy that joins** holds nothing and covers nothing. It asks up to 8 of the members that were listed as it was admitted, each about another part. A source that does not cover a range says so, and answers as soon as it does. Members are listed in the order of admission, so nobody waits for a copy that waits for it. A read, a write or a listing on this copy waits until its names are covered, and the waiting ends by an event: the names are covered, or the worker is degraded or stops, and then it fails with `unavailable`. What its copy covers, a degraded worker still reads: a laptop that is cut off has all that it took.

**When no source is left.** If every listed member is gone, the copy takes what each member of its view holds, and then covers N, but it **may lack** items that only the members now gone held. It reports that once, before any waiting ends, with the members that are gone. It says the same of those names to every copy that takes them from it, which reports it once as well. **A doubt ends** by ordinary comparison: a copy that holds all that another holds, which covers the names without a doubt, covers them without a doubt too. This holds name by name, also for two copies that are each in doubt of other names. So a member that was gone and returns with its copy ends the doubt in every copy, from one to the next, and each reports once that all of it ended. Until then, or if none returns, a program may go on and accept that entries may be missing. The doubt is about what joining copies took, and its end does not prove that nothing was lost: a write that only members now gone held is lost to every copy, as [a `map` write may be](replication.md#map-coordination-free). That includes one made while the member that returned was away.

**Licenses.** Comparing two contents of k items, of which one differs, in O(log k) questions; taking a content from many copies at once; a guarantee that a name found absent was absent.

**Not licensed.** Equal digests as evidence against someone who chooses the items: XOR can be made to cancel. Equal digests as the test that a copy is whole: others write meanwhile, so the test is that no gap is left between the covered ranges.

**In NoXerve.** [`reconcile`](../crates/noxerve-replication/src/reconcile.rs): `Content`, an ordered tree that keeps the sum of the digests below each node, so that the digest of any range, its cut into parts and a write each take O(log k) steps, and only the item written is hashed; `Ranges`; and `Reconciler`, the state machine of the exchange. NoXerve does not use it yet (planned for maps, the member list and joining). Today a map exchange compares [64 buckets](replication.md#map-coordination-free) and sends whole buckets, and gossip sends whole member lists, both growing with the group.

**Law tests.** [`replication/tests/laws/reconcile.rs`](../crates/noxerve-replication/tests/laws/reconcile.rs): `digests_add_over_disjoint_ranges`, `equal_digests_mean_equal_items`, `pieces_join_in_any_order_and_number`, `a_covered_range_lacks_nothing` and `a_range_covered_without_a_doubt_lacks_nothing` (whose joining copies hold items from deltas before they cover anything), `a_doubt_ends_with_a_copy_that_lacks_nothing`, `a_doubt_ends_wherever_another_copy_is_sure`, `a_comparison_ends_with_the_join_in_both`, `between_chains_an_item_crosses_only_toward_a_copy_that_lacks_it` (with a planted bug that sends equal items, which it finds, and `what_a_gift_cannot_hold_crosses_once`, the case it found where a copy told the other to ask for what did not fit, over names it still asked about itself), `messages_and_questions_are_bounded`, `messages_with_long_names_are_bounded` and `a_reconciler_is_a_state_machine`. `a_covered_range_lacks_nothing` with copies that hold items from deltas is a guard, not a test of the fault of a question by name sent to another source: its sources hold the same, so it can't see that fault, which `a_range_covered_without_a_doubt_lacks_nothing` and the tests in `reconcile_ranks.rs` find. The member list's `ranks_order_entries_as_join_does` is a guard as well: it keeps ranks in the order of the join, and does not test what is sent when two of them tie. [`reconcile_ranks.rs`](../crates/noxerve-replication/tests/reconcile_ranks.rs) has the questions that follow an answer by rank, and the items of equal rank that differ on each path where ranks are compared, whether the copies are known to differ or not: `items_of_equal_rank_that_differ_are_sent`, `a_tie_beside_a_difference_in_an_answer_by_name`, `a_tie_beside_a_given_item` and `copies_with_tied_ranks_end_with_the_join`, and checks that differ around a range the giver still asks about, which the other copy compares apart (`checks_that_differ_are_compared_apart`), and a copy asked about more ranges than it keeps, which holds the rest back and joins none, and ends equal once its comparisons end (`a_copy_that_names_more_ranges_than_the_limit_is_held_back`), a gift for a kept answer, which takes nothing that was lent (`a_gift_for_a_kept_answer_takes_nothing_lent`), gifts that come in another order and a gift after a leave and a return, whose ranges are compared all the same (`gifts_that_come_in_another_order_are_compared`, `a_gift_after_a_leave_and_a_return_is_compared`), checks that were never lent, which are not read and wait as one range (`unlent_checks_wait_as_one_range`), and join all that waits once it would be more than a copy keeps (`unlent_checks_join_what_waits_past_kept`), and a gift that comes while its giver is outside the view, which is dropped (`a_gift_while_its_giver_is_outside_the_view_is_dropped`). [`reconcile_limits.rs`](../crates/noxerve-replication/tests/reconcile_limits.rs) has copies whose limits differ, which read each other, changed bytes, which reach each refusal, and a gift after an answer cut into 150 replies, which checks no more ranges than a copy reads, also where one reply is cut into parts that the copy asks about next, and then joins no span across them (`a_gift_checks_no_span_over_names_its_copy_still_asks_about`), both guards against answers that no live copy sends today, as a question names at most 64 ranges and the pieces of a fragmented answer carry items; the decoder is fuzzed (`fuzz/fuzz_targets/reconcile.rs`), with copies whose limits differ as well. A model check explores every order of messages with closed links and crashes, each link in order, so it does not reach a gift that comes late ([below](#how-the-laws-are-tested)), and [`reconcile_costs.rs`](../crates/noxerve-replication/tests/reconcile_costs.rs) counts frames and bytes at 3, 30, 300 and 3,000 members, and [`reconcile_bursts.rs`](../crates/noxerve-replication/tests/reconcile_bursts.rs) what it takes when up to 1,000 join at once.

### R15. Credits (planned)

**Object.** A credit ledger ([ontology, section 18](#18-accounts-compartments-and-credits)), a total T split between parties, each with a row of two counters, what came to it and what it reserved, written by compare-and-set.

**Laws.**

1. **Conservation.** The credit in all places together is T less what was lost, and never more. Each group keeps, for each paying ledger, a grow-only returned total, sharded, and the payer takes from each shard by moving a register of its own to the highest committed total of that shard it has seen, so a late, repeated or reordered report takes nothing twice. A total is committed when a finished compare-and-set left it on a quorum of the shard, so a reported total is linearizable. It is the value the winner's own compare-and-set returned, or one a quorum read found and wrote back to a quorum before it is reported, never a plain read that could show a compare-and-set still in flight that later loses. Inside the group, each charge is counted once by the current first replica of its key, by a compare-and-set on the payer's shard that names the stem set's epoch and refuses a tag in its list of recent tags, and the count is then marked in the key. A collected tag is never counted again, since a tag leaves the list only once every replica that could free its charge has merged the mark and dropped the charge, and a removed replica is refused by the epoch and the ranking.
2. **Never below zero.** No copy shows a party holding less than nothing, since only the party reserves from its row, and only what the row shows unreserved.
3. **Record ahead.** A party uses only what a quorum of its row shows reserved, so a death loses credit and never makes any.
4. **One mint or burn.** A change of T is applied once, by a compare-and-set on the one register that holds the total last applied ([R10](#r10-epoch-counter)).
5. **One claim.** When membership declares a party dead, one other party closes its row by compare-and-set, takes what it shows unreserved, and takes the rest once, by a second compare-and-set, if the party's finer counters survive.

**Licenses.** Spending without asking, on the path a use already takes; quotas with no counter shared between workers and none kept per node. Only reservations, once per step, mints, burns and claims coordinate.

**In NoXerve.** Planned, for the budgets of accounts ([users.md](users.md#quotas)). A call carries credit out of its calling account's ledger, which the serving worker holds with what it keeps for that caller, and every free goes back to the ledger that paid, through the returned totals of the group that kept it, so what a service keeps for its callers is paid from their ledgers and never from its own. The credit of a relayed stream ([protocol.md, section 9.8](protocol.md#98-relayed-streams)) is the case of two parties, built today.

**Tests planned.** `credits_are_conserved` (1), `a_worker_never_spends_credits_it_does_not_hold` (2), `a_death_only_loses_credit` (3), `a_change_of_allotment_is_minted_or_burned_once` (4), `a_dead_starts_credits_are_claimed_once` (5), `a_collected_tag_is_never_counted_again` and `a_stale_or_repeated_report_changes_nothing` (1), over seeded runs with loss, duplication, reordering, crashes and wrong verdicts.

## Composition laws

The combinators of [R7](#r7-task-groups-partly-planned) obey these laws, where 0 is the expression that publishes nothing and ends:

- f | g = g | f
- (f | g) | h = f | (g | h)
- f | 0 = f
- (f >x> g) >y> h = f >x> (g >y> h), if x does not occur in h
- 0 >x> f = 0
- (f | g) >x> h = (f >x> h) | (g >x> h)
- (f <x< g) | h = (f | h) <x< g, if x does not occur in h
- (f <x< g) >y> h = (f >y> h) <x< g, if x does not occur in h
- (f ; g) ; h = f ; (g ; h)

Two equations do **not** hold, and they matter most:

- f | f ≠ f: running a call twice publishes twice.
- f >x> (g | h) ≠ (f >x> g) | (f >x> h): the right side runs f twice.

Both say the same thing: a rewrite that duplicates or merges calls is sound only for calls declared idempotent or read-only, or made idempotent by an effect key, whose records make every copy after the first a replay ([R8](#r8-effect-keys)). In the category of calls, f ⊗ f is not f, and copying is not natural for effectful calls. This is why S2 asks services to declare which calls are not idempotent, and why G3 and G11 forbid NoXerve from repeating anything else.

**Sequence and concurrency.** Sequential composition · and concurrent composition ‖ satisfy the exchange law (a ‖ b) · (c ‖ d) ≤ (a · c) ‖ (b · d), where ≤ means "every behaviour of the left is a behaviour of the right". With the empty program as the unit of both, it gives a · b ≤ a ‖ b. NoXerve may therefore run a task group's children with any degree of concurrency it chooses. The inequality runs one way only: turning "do a, wait, then do b" into two independent lanes adds behaviours, and is correct only when nothing in b depends on a. On pure functions both sides are equal, and the category of calls is symmetric monoidal ([ontology, section 11](#11-calls)).

**Pipelines need no service primitive of their own.** With stateless stages, any composition of pipelines and farms (pools of identical stages) can be rewritten into one normal form: a farm around a sequential composition of the stages. So a pool and sequential composition generate the stateless part, and a pipeline is a pattern. Separate stages pay off only when they hold state, are pinned to data or hardware, or are dominated by communication. A stage may emit zero or more outputs for each input, as f >x> g allows: it is an arrow of the Kleisli category of lists.

**Series-parallel work.** Computations whose concurrency lives in task groups form series-parallel graphs. For them, a randomized work-stealing scheduler on P workers runs in expected time T₁/P + O(T∞), where T₁ is the total work and T∞ the longest chain of dependent steps.

**Reads that cannot see absence.** Monotone flow of information, with reads that never observe that something is missing, gives results independent of the schedule. A stream handler that polls whether a channel is empty, or a task group that reads how many children are still running, breaks this: its result depends on timing.

## Cost laws

The laws above say what NoXerve may do. The cost laws say what it is worth, and why principle 2 promises no speed-up ([L41 to L43](facts.md#layer-5-calls)):

- **Fixed work.** With a serial fraction σ, the speed-up on p workers is 1 / (σ + (1 − σ) / p), never more than 1/σ.
- **Scaled work.** If the work grows with the number of workers, the scaled speed-up is σ + (1 − σ)p.
- **Contention and coherency.** Throughput on p workers is C(p) = p / (1 + σ(p − 1) + κp(p − 1)), where κ is the cost of keeping workers coherent with each other. It peaks at p* = √((1 − σ) / κ) and falls beyond it.
- **In-flight work.** L = λW: the work in flight is the arrival rate times the time each item spends. It sizes a pool's concurrency and a stream's buffers.
- **The tail of a wait for all.** If each of n parts is slow with probability q, independently, a wait for all of them is slow with probability 1 − (1 − q)ⁿ. With q = 1% and n = 100, that is 63%: each part's 99th percentile becomes the request's 37th.
- **Two choices.** When n calls go to n workers, each to one worker drawn at random, the busiest holds about ln n / ln ln n of them; when each goes to the less loaded of two drawn at random, the busiest holds about ln ln n / ln 2. Most of the gain comes from the second choice; more choices add little.

What they mean for NoXerve:

- **Every wait says how many answers it needs and by when.** A wait for all runs at the pace of the slowest part. Waiting for the first answer, or for at least k, and cancelling the rest, cuts the tail. A second copy sent after the 95th percentile of the expected time costs about 5% more load, and is licensed only for idempotent functions.
- **Fan-out should go through a tree.** Direct sends serialize on the sender's uplink ([measured above](#measured)). NoXerve's `broadcast` still sends directly ([R6](#r6-fan-out-tree)).
- **Each caller balances with two choices, and keys with a bound.** A second random choice is what removes the long queues, so a caller needs no global view of load: the calls it has in flight and the latency it measures are enough (see [placement.md](placement.md#choosing-by-load) for the measurements). Bounded loads keeps every worker within c times the mean at the price of moving a key's calls only while its worker is overloaded.
- **All-to-all updates carry the κ term.** State in which every worker's update must reach every other worker, such as a large room, grows its coordination cost with p², so it is split into shards as it grows. Replies that are independent of each other add no κ term.

## Correctness, data and adaptation

Every guarantee of NoXerve is of one of three kinds, and each kind is stated and checked in the mathematics that fits it ([design principle 17](README.md#design-principles)). A guarantee is of the kind of the question it answers: what may and must happen, what a combination of values gives, or how fast and how steadily the whole follows a change.

| Kind | What it covers | Stated as | Checked by |
|---|---|---|---|
| **Correctness** | the `hold`, `register` and epoch counter runtime primitives, membership's verdicts, joining | invariants and temporal properties of state machines | model checks and seeded simulation buses |
| **Data** | merges, combiners, state kinds, queries | equations | law tests, one property test per law |
| **Adaptation** | the worker count following load, gossip spreading news, load balancing, failure detection | laws of discrete-time dynamical systems, in rounds | `noxerve-sim`, each result held to a limit taken from its law |

**Correctness. Definition.** A state machine of section 16 with its inputs is a transition system (Σ, Σ₀, →): its states, its initial states, and the steps its inputs allow. An **invariant** is a set I ⊆ Σ that contains Σ₀ and is closed under →. A **temporal property** is a set of runs, written in linear temporal logic: □P, P in every state of every run, for safety; ◇P, P in some state, under fairness, for liveness.

**Unfolding.** Safety says what never happens: two holders of one epoch, a history of `register` operations that is not linearizable, a second group founded next to one that could admit its founder. Liveness says what happens once the faults end: an operation completes, a candidate gets the hold. A property is checked by exploring the runs of the real state machines, every run within bounds (model checking) or many runs drawn from seeds (seeded walks). Tests: `the_hold_is_safe_and_live`, `random_runs_are_linearizable`, `every_operation_completes_when_the_network_is_fair`, `three_workers_found_one_group_whatever_their_addresses`, and the others [below](#how-the-laws-are-tested).

**Data.** The algebra of [laws and the freedoms they license](#laws-and-the-freedoms-they-license) and of the runtime primitives R1 to R14: semilattices, monoids and their homomorphisms, each law an equation with a property test named after it, such as `map_merge_is_the_least_upper_bound`.

**Adaptation. Definition.** An adaptive mechanism is a map F: X × U → X, where X is its state and U its inputs, such as the view, the load each worker observes and the declared `[workers] min` and `max`. It steps once per membership round t ∈ ℕ: x_{t+1} = F(x_t, u_t). For a constant input u, its **targets** are its fixed points, the equalizer of F(−, u) and id_X.

**Unfolding.** Time enters only as the count t of the worker's own rounds. The length of a round in seconds decides nothing, as [logical time](concepts.md#what-the-properties-mean) requires, so a law in rounds holds on a slow node and on a fast one.

**Laws.** For every constant input u and every start x₀:

- **Convergence.** x_t is a target for every t ≥ k, where k is a stated bound in rounds that may grow with the group's size n.
- **No oscillation.** There is a map V: X → ℕ that is 0 exactly on the targets and falls at every other step, V(F(x, u)) < V(x). So no state comes back once left, and k ≤ V(x₀). [Homeostasis](#17-behaviours-of-the-whole) is this law for reconciliation, with V = ρ_δ.
- **Bounded overshoot.** A quantity y that follows a target y*(u), such as the worker count following load, never passes it by more than a stated b: y_t ≤ y*(u) + b for every t.
- **Spread.** News that one worker holds reaches every worker within O(log n) rounds with high probability, the bound of epidemic spread.
- **Balance.** In every round, the busiest worker's load is at most twice the mean: max_i ℓ_i ≤ (2/n) Σ_i ℓ_i. A queue grows without bound once its arrivals outpace its service, so this ratio bounds how far below its capacity a group must run.

Tests: the `noxerve-sim` groups ([below](#how-performance-is-checked)) `membership`, whose views converge within ⌈20 log₁₀ n⌉ rounds of the last join and whose crash verdicts reach every view within a detection bound that spreads them in 4⌈log₁₀ n⌉ rounds; `fanout`, whose broadcast trees are no deeper than a heap of their fan-out and whose busiest worker forwards at most 1.2 times the mean; and `balance`, in which bounded loads keep every worker within ⌈1.25 × mean⌉ keyed calls. The laws of scaling are planned with scaling itself ([architecture.md](architecture.md#scaling-and-spawning-planned)).

## Depth and span

A service's call reaches NoXerve through modules of code, and it waits through a chain of steps. These are the two measures that [design principle 16](README.md#design-principles) keeps small.

**Definition.** The path of a call through the code is a composite c = ℓ_d ∘ ⋯ ∘ ℓ₁ of arrows, from a service's call to the system call or frame that it causes, where each ℓ_i is the code of one **module**: code with an interface of its own, such as the SDK, NoXerve's interface or a state machine. The **depth** of the call is d. A module is a unit of code, not one of the [layers](contract.md#layers) of NoXerve, which are each a peer protocol and the service it gives; contract.md says which layer each module belongs to.

**Definition.** A module is **deep** when its interface is small next to the work behind it. It is a **zero-cost abstraction** when writing it and the module it calls as one function, ℓ_{i+1} ∘ ℓ_i, would save no instruction, allocation, copy, message or sync.

**Unfolding.** A deep module earns its place by the work it hides. A thin module that passes a call on adds instructions to every call, and a module that hands the call to a queue, a channel or another task adds a wait. A stack of thin modules is ruled out even when each one is cheap, because their costs add up along every call.

**Definition.** One run of an operation is a finite acyclic graph of steps, with an arrow u → v when v cannot start before u ends. Each step weighs (m, s, i) ∈ ℕ³: the messages it sends, the syncs it makes and the instructions it runs. The **work** T₁ of the run is the sum of the weights of all its steps; its **span** T∞ is the largest sum along one path, taken for each of the three counts on its own.

**Unfolding.** The span is what the caller waits for however many processors and links there are; the work is what the operation costs everyone together. A request with its reply has a span of 2 messages. On P processors a run takes at least max(T₁/P, T∞), and a greedy scheduler stays within T₁/P + T∞ (see [series-parallel work](#composition-laws)).

**How they are counted.** The span in messages is the chain of [benchmarks.md](benchmarks.md#what-an-operation-costs), next to the least possible. Syncs are counted as work, which bounds their span from above. `noxerve-bench` counts the instructions of one operation on one thread, where work and span are equal. The depth is counted by `hot_paths_are_shallow` on the stack from which a call's frames are encoded. Each function of NoXerve's own code on that stack belongs to the module of its file; a file of NoXerve on the path that belongs to no module fails the test, and so does a place on the stack that cannot be read. Consecutive functions of one module count as one module, so a function that passes a call on inside a module adds none, and a module that only passes it on adds one. A task that the path starts continues it, and is a wait; so does the work that the hold's own task does when `acquire` or `try-acquire` wakes it. The driver's functions and those of the crates that NoXerve builds on, which the check names, belong to no module: a state machine counts as part of the module that drives it. A file of a crate the check does not name fails it. On the service's side, the SDK counts as one module when the service calls an item of the SDK and none when it calls a binding of the WIT itself, and the WIT boundary counts as one; these two are counted by rule, since a component's calls into the host exist only in a WebAssembly build. A hot path crosses at most four modules: the SDK, the WIT boundary, the host, and one module of NoXerve that does the work and sends the frame. The paths that cross more are listed in [`deep-paths.txt`](../.github/deep-paths.txt) with their depth, and a step of CI refuses a change that adds a path to the list, lists one deeper, or stops measuring one. Two things are not seen. Work that a path hands on to a task that already runs, through a channel or a wake-up, is followed only for the hold; elsewhere, a frame that such a task sends is not on the path, and the depth of a path is that of the frames it sends from its own stack and from the tasks it starts. And on Windows the test does not run, because backtraces there name each crate's files relative to the crate, so a stack cannot be placed in the workspace; it runs on Linux and macOS.

## How the laws are tested

The tests follow the tiers.

**A harness holds no decision logic.** A simulation or a model check drives the real state machines and only injects faults and chooses schedules. Each layer has one simulated world, which every simulation of that layer drives. Code in a harness that re-implements a decision of the runtime, to do as the runtime does, is debt, such as the parts of `hold_model` and `waits_model` in `noxerve-check` that say so, and the growth simulation of the runtime's machines (`crates/noxerve-runtime/src/machines/sim/growth/`), which copies a voter's rule 7, the drops of kept requests, a voter's recovery and placement, and the door that holds a start's frames until it is admitted (`sim/lives.rs`) rather than driving the machines that make them, and it is deleted as that logic moves into a deterministic state machine that the harness drives instead. A gap of the same kind: the first-set model (`crates/noxerve-runtime/src/machines/first_set.rs`) does not drive rule 7's drop of a hold voter's pin yet, as the drop lives in the hold's desk and not in a machine the model drives, so that no drop makes a second majority is checked by the first-set simulations (`crates/noxerve-runtime/src/sim/tests/first_sets.rs`), not searched. **Enforced by:** review, which refuses a harness that decides ([style.md](style.md#code)), and the determinism law of state machines ([section 16](#16-state-machines-and-drivers)), which lets every harness drive the real ones.

- **Runtime primitives get law tests:** one property test per law, small and fast enough to run on every change. Each runtime primitive above lists its law tests; they are in `tests/laws.rs` in the placement and membership crates, in `tests/laws/` in the replication crate, in `tests/select_laws.rs` and `tests/hierarchy_laws.rs` in the placement crate, and in `tests/effect_laws.rs` (effect keys) and `tests/query_laws.rs` (the change group and queries) in the replication crate. A shared module of generic checks (planned) provides the semigroup, monoid, commutative monoid, semilattice, homomorphism, tree-reduction and scan checks, and the SDK's law declarations call the same checks, so runtime and service laws are checked by one implementation.
- **Runtime primitives also get deterministic simulations** under reordering, duplication, loss, crashes and pauses. They exist today for membership, `register`, `hold`, the epoch counter, `blob` and the fan-out tree (see [replication.md](replication.md#how-it-is-tested)).
- **The epoch counter is model checked.** The `noxerve-check` crate runs three real epoch counter replicas and two or three clients with Stateright, with lost requests and replies, duplicates, restarts that keep the stored state, and a replica that loses its state and recovers. It checks the counter's laws on the history of every run, that no replica's ballot goes down, that no ballot is accepted with two epochs, that a replica without its state answers nothing, and that a recovered replica holds every completed epoch. Every order of every request is explored without faults for an increment against a read and a compare-and-set against a read (about 50,000 states each), and longer runs are explored by random walks (5 million states each): five operations of two clients with three faults, and two compare-and-sets racing three reads of a third client while replicas lose their state twice. A nightly run explores every order for an increment against a read with one fault, and a compare-and-set against an increment (about 5 million states each), and 300 million states of random walks. Where one replica is down and the network may delay a message but not for ever, it also checks that every operation completes: those runs have no bound of their own, and the search of two clients with up to three increments ends (about 440,000 states; 26 million on a slower network in the nightly run). There no operation starts more than `2d + 1` rounds, where the clients take at most `d` steps while a message is in flight. It also checks that operations of one worker, one after another, across a restart or at once, keep the laws. Six planted bugs are found: an operation that counts an answer whose state a recovery lost, a replica that answers from nothing after losing its state, operations that do not hear of each other's claims, or wait no longer for a claim made again, which then reject each other for ever, two starts of a client that share an incarnation, and so a ballot, and operations at once that share a number. A seventh, an operation that counts an epoch a replica adopted in a recovery as held, breaks the laws on a fixed history of the model, and the random walks over three clients find it.
- **Reconciliation is model checked.** The `noxerve-check` crate explores, with Stateright and within bounds, every order of the messages of real `Reconciler`s over three names, with a budget of faults, each a closed link or a crash. It explores three copies that differ and compare while a link closes (one fault); a worker that joins and writes twice while links close and sources crash (three faults); one that joins while the others compare (no fault, one write); two that join, one listed for the other (two faults); two that join while the only whole copy is cut off and returns; three that are each in doubt of other names; and one that holds items from deltas and takes the rest from a copy in doubt and a sure one (one fault each). The protocol checks add a fault to the worker that joins, to the one that joins while others compare, to the three in doubt and to the one with deltas, and a write to the two that join. A covered name lacks nothing that the group held unless the copy said that it may, every joining worker ends whole, no wait is endless, all copies end with the same, and no doubt of a name outlasts a copy without it. Eleven planted bugs are each found, among them an answer by rank that leaves out an item and its check with it.
- **The `hold` runtime primitive is model checked.** The `noxerve-check` crate explores, with Stateright and within bounds (3 voters, 2 candidates and a few rounds), every schedule of the real hold voters and candidates that a budget of faults makes of the order in which their messages were sent. Each round hands its messages over in that order, and a message overtakes another only by a fault, a postponement. The order follows from what the members send and nothing else, so a change in a message's encoding changes no schedule that a search covers; an order by a hash of each message would move with every field added, and change which counterexamples a search can reach. A round is a step of the model in which every candidate takes membership's heartbeat once, in any order; no worker reads it, and no candidate counts it. A shared budget of faults is spent on lost, duplicated and postponed messages (a message between two candidates rides the one link of that pair, which carries it in order, once or loses it, with no reordering between a direct link and a relay, which the waits model covers; a lost `back` tells its sender that no way took it, as the runtime does), a candidate that stalls through a round, a voter that wrongly declares a live candidate dead, a candidate wrongly told that it is suspected, and a crash: a voter that restarts from what it stored, or a candidate that starts again in a new incarnation; a crash loses every message in flight on its links to other candidates, and its requests, replies and withdrawals in flight may still come late. The model checks the three epoch properties: each epoch has one holder, epochs grow from holder to holder, and the sink never takes an older epoch after a newer one. Once calm (faults end, and every voter learns the truth about every candidate), it also checks that some candidate comes to have the hold, and that no holder is superseded unless a voter declared it dead. It does not ask that two holders never overlap: a holder that has not yet learned of a newer epoch still holds in its own eyes, and the sink's fence stops its effects. Every change checks a budget of one fault. The protocol checks take four; a full search of that world outgrows a runner's memory, so they sample it by seeded random walks of 20 million states, and each night search it depth first in eight shares, one after another, each searched in full and begun within 34 minutes, and each holding the runs whose second fault is of its class. A second check adds planned handovers and writes of the replicated state, with a budget of 2 faults (about 5.8 million states): it also checks that a successor never takes a handover while its state version is behind its former holder's. Three more worlds add to it: views that disagree, in which the candidates rank themselves in the order opposite to the voters' until one view change before calm (they agree with each other, and ties are not explored); changes of wish, in which a member that does not hold gives the hold up or wants it again, and once calm some candidate holds if one that wants it is not behind the state; and the allowance, all of these at once, which checks that a round handles at most `(1 + e) × c × a` messages ([protocol.md](protocol.md), attempts per event). Each runs with one fault: about 660,000 states with views that disagree, 440,000 with one change of wish, and 1.7 million for the allowance. Views that disagree with two faults, and a change of wish with two faults, need more memory than a runner's 16 GB, and are out of reach as full searches. The allowance with one fault finds the planted bug `retries-a-refused-attempt-at-once`, and a depth-first search of changes of wish with two faults finds `names-on-a-release-older-than-an-answer` (a member named for good after it gave the hold up), a bug that the world of changes of wish found in the voters' rule 7o; in the order of sending, its late release needs one fault more. Another loses the state of a voter, which recovers from the others before it votes again, and checks the epoch properties again; it finds the planted bugs of a voter that votes from nothing and of candidates that count votes from before a recovery. A third model has no rounds at all: one candidate without rivals, and messages that arrive at any moment, while voters stop for good, answers are lost, and the candidate is cut off and reaches the voters again. It checks that without faults the first attempt gets the hold however slow the voters are, that no attempt ends while a majority has voted or still can, that an attempt without a majority to reach ends, and that the candidate gets the hold once the faults are over. Planted bugs are found in it: an attempt with a deadline, a candidate that does not hear that there is no way to a voter, and one that forgets a vote for that reason.
- **Candidates that wait for a `hold` are model checked.** A second Stateright model (`waits_model`) runs three candidates and three voters, the hold granted to a fourth worker that is dead, which each voter learns on its own. Each link among the six is up or cut, by a graph fixed from the start, and a hold message takes a direct link or passes through one or two other members, as the runtime's relays carry it; each way carries its messages in order, and any way's next message may arrive next, so the orders a search covers do not depend on how a message is encoded. For every graph, one of each set in which the same members reach the same members up to a renaming of the voters, with no fault but the links cut from the start, it checks that once every voter knows the holder dead, if a candidate reaches a majority, a candidate gets the hold, that no two hold at once, and that a run sends at most a bound of messages. Not every search ends within the time a run gives it. Where two candidates reach the same two voters, the search ends after about 26 million states in three and a half minutes, past the 10 seconds each graph gets; where they reach two voters that overlap in one, or all three, or three candidates reach every voter, a search of 30 minutes reached 100 to 280 million states and still grew at the same pace. The checks of one graph each that add a budget of one fault, a late pre-vote, a late grant, a missed release, a holder alive again or ranks that turn around once, are larger still: with two candidates, each reached 160 to 315 million states in 30 minutes, in up to 4.8 GB, and grew at the same pace. Their states differ in what the voters and candidates hold, not in what the model keeps for its checks. Forgetting the model's counts, its record of messages sent and its notes for the laws merges at most a quarter of them, in samples of four million states. Nor does a partial-order reduction merge them, as every candidate may send to every voter and back, so no step of one member can be put first without dropping orders in which a message from another member, sent later, comes before it. Each protocol run samples those by seeded random walks, which find bugs but pass nothing; each night searches them in full for 15 minutes, and a search that stops there reports "incomplete" with its count of states. Until such a search ends, its check is a sample, not a pass. A planted bug, candidates that never withdraw, is found: the voters that the weaker candidates reach go on naming them, and nobody ever has a majority.
- **The `hold`, `register` and epoch counter runtime primitives run together on a seeded simulation bus.** One seed drives real hold voters and candidates and real `register` replicas and clients through loss, duplication, reordering, delays, partitions in one or both directions, paused workers, crashes with restarts from stored state, and a pace of hold rounds that each client changes at random, from 5 to 200 ms. Membership's verdicts come from an oracle that is also wrong during the faults: it declares live clients dead and takes it back, and tells clients they are suspected. After the fault phase, a majority of the servers heal, and the run must then make progress: a holder within 5 s of virtual time after healing; no holder granted the hold after healing loses it unless it gives it up; and every register operation complete. Every run checks the hold's epoch properties and that every effect is sent while its sender has the hold, measures the share of time in which some candidate has the hold, and reports how long two holders overlapped in real time and how many effects the sink's fence refused: a metric, not a failure. It checks the register's history for linearizability. A seed gives the same event log, byte for byte, every time. The bus also checks that no register tag is ever stored with two values, and no ballot of the epoch counter with two epochs. Its clients also read, increment and compare-and-set an epoch counter on the servers, some of which lose their counter state in a crash and recover; every run checks the counter's laws on its history and that every recovery holds every epoch completed before it, and once healed, every counter operation must complete. A run handles at most as many events as each worker waking at the shortest pace through the whole run and sending eight messages to each other worker per wake would make; a run past that, or with that many queued, ran away, and fails as such with its seed, as a loop of messages that feed one another would otherwise grow until memory runs out. Every change runs 64 fixed seeds and every seed that once failed; a nightly run sweeps 200,000 new seeds.
- **Effect keys run on a seeded calls bus.** One seed drives callers that make root calls of a function that may repeat, which calls a `once` function keyed by an order through the real effect records, held in real `register` replicas, with the draws of the real two choices. Links break under calls and replies, and a call cut off may still arrive late and run as an orphan copy; register frames are lost and duplicated; callers and servers crash and restart in new incarnations, so copies of calls from starts that are over keep arriving at workers that have not heard. A server admits a call before it reads, claims or runs anything of it, and one at its limit refuses it then; the call goes on to a server not tried yet, whatever its law, as a refusal is no attempt. Once a copy has read the record, it is never refused, since another copy may run, so one with no room to wait, or one refused when it is admitted again before it claims, answers `unavailable`. Once it claimed, it runs. Every fourth root call is `note.send`, a `once` function with no effect key, which goes to one server. Callers and servers keep their attempts with NoXerve's own code. Every run checks that each order runs once while its record is kept, that each note runs once at most, that every answer is the outcome of a run, that every draw for a request and a pick's index is the same wherever and whenever it is made, that a server refuses no call after it claimed its key and a call that ends refused was claimed and run by no server, and, once the faults end, that every root call ends. A seed gives the same event log every time. Every change runs 200 seeds (about 10,000 root calls, 1,800 of them notes, 2,500 runs, 3,200 replays, 2,500 refusals and 11,000 retries, as a sweep of 20,000 seeds averages). The planted bugs it finds are a call layer that runs the keyed function without its record, draws that count a worker's own choices instead of naming the pick, a call that ends refused after an attempt that may have run, and a server that claims an order's key before it admits the call.
- **A keyed write is model checked.** The `register` model in `noxerve-check` sends the first client's write again after its first run ended, as a retry after a lost reply does, through the write's effect record on one linearizable cell: every order of every request, with one fault (about 1.5 million states), keeps the history linearizable. The same copy run again with a new tag, as a call layer that takes the write for idempotent would, is found to break linearizability.
- **Founding is checked over every graph of addresses.** The composite of the real `join` machines of several joining workers, with or without a member of an existing group, runs through every order in which their requests, answers, reports and closed links can arrive. Every change checks three workers with every way to hand out their addresses and every single link cut, under every setting of what a worker does that nobody admits, and three joining workers next to a member for all 512 graphs of addresses (about 20,000 states). It also has a member refuse a joining worker twice, at any point, as one whose later start it knows. Members crash and come back as starts that join, set to wait, to found, or to fail without their state, through workers in limbo: admitted, and not in the group yet. Such a worker admits nobody, enters the group only once the start that admitted it answers its gossip, and joins again through its own addresses once that start is gone: once a later start of that worker answers, or a member, or that later start, answers its watch; a watch's answer may be lost, and is asked again. A later start of a member that comes back without its state learns of the start before it from such a watch. A link that breaks, or a member away for a while that comes back as the same start, is waited for. Each takes its list only from a worker in the group, so no group forms that the group does not know; a worker that was in limbo, set to found or to fail, neither founds nor fails while the start that admitted it is in the group or away for a while; where no event is left, nobody is in limbo, also in a ring of three, with a member that survives and never hears of the worker in limbo, and in the protocol run over the chains and rings of four. It checks at each founding that no member can still admit a start of the closed set, at each failed start that nobody could have admitted it, and, where no event is left, that nobody who can reach a group or a founder waits outside it, and at every step that no admission is for a start that is over and that both ends of a link go by the same reports. Planted rules are found: a worker in limbo that waits for the start that admitted it once that start is gone waits for its later start, and that start for it, also in the ring; one that admits whoever asks, and whose list they take, makes a group of its own; one that takes the start that admitted it for gone while it is away founds a group of its own or fails; a worker that goes on as a later start without asking again is admitted as the one it was; one that does not hear a member's word, or does not ask again a watch that ended without one, waits in a ring; a later start that does not answer a watch on the start before it, or that a watch teaches nothing, leaves members that came back without their state waiting for each other; a founder that looks at its own addresses alone starts a second group in 128 of the 512 graphs, and one that looks one worker further in 16, the smallest a chain of four workers; by the rule before giving way, two founders start two groups after a crash, both when a founder starts again and when a waiting worker in a ring of four does, and a founder that gives way and still says it founds, or that gives way to a larger start as well, waits for ever with the other; one that does not tell its program what its founding waits on waits for ever once a worker is down for good. With a worker that crashes and stays down, the program is told, forces the founding once nothing else happens, and the laws hold. Random orders of events, with up to six workers, frames kept apart, two crashes with restarts, two refusals of earlier starts and admitted workers that are not in the group yet, run 5,000 times. A nightly run adds the crash and restart of one joining worker at any point, two founders and a worker between them with a crash that comes back or stays down, every single link cut next to a member, four joining workers without a group, and a million random orders.
- **Draws are checked for determinism.** In-process runs of membership give the same event log for one seed (`one_seed_gives_one_event_log`), and the fan-out simulation draws its relays' choices at their pedigrees.
- **The challenge suite composes them end to end.** [`examples/challenges`](../examples/challenges/README.md) solves fifteen classic distributed-systems problems with NoXerve's Rust code alone, among them leader election, a replicated key-value store, counters, unique ids, scatter-gather, a barrier and a saga. Its workers run in one process behind a proxy that partitions them, severs their links and slows their traffic, and they crash and restart with or without their data. The tests check what the workers decide, never how long anything took, and histories of `register` operations are checked for linearizability.
- **Service primitives get refusal tests:** the compile-fail cases of `crates/noxerve-sdk/tests/ui` and `pack_refuses_a_function_without_a_law` check that the SDK and `cargo noxerve pack` refuse code that relies on a law it was not given. Simulations of services (planned) run them under every arrival order of small gathers, duplicated delivery of idempotent calls, a crash at every await point, forced second copies, and deadlines. See [primitives.md](primitives.md#declaring-laws).
- **Service laws are checked when a service is packed.** `cargo noxerve pack` runs the component on a worker of its own and checks, on inputs drawn from a seed and bit for bit, that a function that reads gives one result twice; that an idempotent function run twice gives the result of one run and leaves the same declared maps, registers at the keys it was given, storage spaces and answers of the service's reads; and that each combiner keeps the associativity, commutativity and idempotence it declares. A law it cannot check refuses the package unless `[unchecked]` gives the reason ([sdk-next.md](sdk-next.md#law-checks-at-pack-time)). The tests of `crates/cargo-noxerve/tests/laws.rs` have it refuse a read that answers two ways, increments in a map, a register and a file declared idempotent, and combiners that are not associative, commutative or idempotent, and the planted bug `law-checks-always-pass`, checks that take every two outcomes for the same, is found by them. A simulation of services that finds such an increment within a fixed number of seeds is planned.

Changing the code on purpose to break merge commutativity, quorum intersection, minimal disruption in placement or the sink fence's memory makes the matching law tests fail; so does, for select and the hierarchy, a ranking that depends on how many candidates there are, a sampled share that ignores weights, and single linkage that takes the costs in the wrong order. The hold checks are checked the same way: a planted bug, where a voter that never granted the holder's epoch refuses its confirm and the holder stops at once, is found by the model with two faults and by the simulation bus on seeds 33, 69 and 86, which [`bus.rs`](../crates/noxerve-check/tests/bus.rs) keeps; and a voter that answers a grant before it stores it makes the model find two holders of one epoch.

## How performance is checked

Performance is checked by counting, never by timing. A count is the same on every run, so CI can hold it to a tight limit; timings on shared machines vary too much from run to run for that.

- **Scale simulations.** [`noxerve-sim`](../crates/noxerve-sim/src/main.rs) simulates a root cluster of nodes and a group of workers in one process, in virtual time. One seed drives every scenario, and the same seed gives the same report, byte for byte. Results are counted in protocol periods, relay rounds, hops, messages, keys and service times, never in seconds of the machine that runs the simulation. Most results have a limit taken from a law or a bound stated in these documents, such as ⌈c × mean⌉ for bounded loads, the depth of a heap for a broadcast tree, or the crash-detection bound of membership, and a result beyond its limit fails CI. The others are baselines, reported without a limit: failure detection under stress is one. Every change runs 1,000 workers and 1,000 nodes; a nightly run, 5,000 workers (2,000 for the heterogeneous scenario) and 10,000 nodes. The results are in [placement.md](placement.md) and, for broadcast trees, [above](#measured).

  | Group | What it measures |
  |---|---|
  | `placement` | how evenly keys spread, and how many move when one node leaves, when 1% join, and when a tenth are replaced; weights and needs |
  | `routing` | load-aware routing in one group of 16 workers: a hot key, a slow worker, keys spread evenly |
  | `balance` | bounded loads and two choices over the whole group |
  | `fanout` | the depth of broadcast trees and how evenly they spread forwarding, with and without clusters; delivery by the relays under loss and crashes |
  | `relays` | the choice of relays for workers that others cannot reach directly |
  | `membership` | joins, a crash, loss |
  | `heterogeneous` | slow workers, three distant clusters, a whole cluster failing |
  | `stress-starved`, `stress-lossy`, `stress-slowed` | the failure detector with starved observers, with lossy and flapping links, and in a uniformly slowed cluster |

- **Benchmarks.** [`noxerve-bench`](../crates/noxerve-bench/src/lib.rs) counts the instructions each hot path executes, under Valgrind's Callgrind (with Gungraun). Only the operation is counted, not its setup. A nightly run compares every count with [`baseline.json`](../crates/noxerve-bench/baseline.json) and fails if one is more than 5% above it. Counts depend on the compiler, so the benchmarks are built with the Rust release named in `crates/noxerve-bench/rust-version`. A new release, or an intended change to a hot path, comes with a new baseline: every run uploads its counts as one (`bench-baseline.json`). The baseline is a file in the repository, so a change that moves it shows in review, and the check needs no outside service and no write access to the repository. A count can also move when a change elsewhere alters how the compiler inlines the code it counts, so a failed comparison is a reason to look, not yet a verdict.

  The counts are in [benchmarks.md](benchmarks.md#instructions).

- **Whole workers.** A test of `noxerve-runtime` runs groups of 3, 30 and 300 whole workers in a simulated world, 1,000 at night, and counts the frames, bytes and syncs of each operation and of a worker that has nothing to do. Every cost has a declared growth in the size of the group, or a limit, and CI fails if it breaks it. The results are in [benchmarks.md](benchmarks.md#what-an-operation-costs).

## References

- G. M. Amdahl. Validity of the single processor approach to achieving large scale computing capabilities. AFIPS Spring Joint Computer Conference, 1967.
- J. L. Gustafson. Reevaluating Amdahl's law. CACM 31(5), 1988.
- J. D. C. Little. A proof for the queuing formula L = λW. Operations Research 9(3), 1961.
- J. Gibbons. The third homomorphism theorem. Journal of Functional Programming 6(4), 1996.
- G. E. Blelloch. Prefix sums and their applications. In Synthesis of Parallel Algorithms, 1993.
- J. M. Hellerstein, P. Alvaro. Keeping CALM: when distributed consistency is easy. CACM 63(9), 2020.
- T. J. Ameloot, F. Neven, J. Van den Bussche. Relational transducers for declarative networking. JACM 60(2), 2013.
- M. Shapiro, N. Preguiça, C. Baquero, M. Zawirski. Conflict-free replicated data types. SSS 2011.
- P. Bailis, A. Fekete, M. J. Franklin, A. Ghodsi, J. M. Hellerstein, I. Stoica. Coordination avoidance in database systems. PVLDB 8(3), 2014.
- L. Kuper, A. Turon, N. R. Krishnaswami, R. R. Newton. Freeze after writing: quasi-deterministic parallel programming with LVars. POPL 2014.
- A. T. Clements, M. F. Kaashoek, N. Zeldovich, R. T. Morris, E. Kohler. The scalable commutativity rule: designing scalable software for multicore processors. SOSP 2013.
- D. Kitchin, W. R. Cook, J. Misra. A language for task orchestration and its semantic properties. CONCUR 2006.
- C. A. R. Hoare, B. Möller, G. Struth, I. Wehrman. Concurrent Kleene algebra and its foundations. JLAP 80(6), 2011.
- M. Aldinucci, M. Danelutto. Stream parallel skeleton optimization. PDCS 1999.
- R. D. Blumofe, C. E. Leiserson. Scheduling multithreaded computations by work stealing. JACM 46(5), 1999.
- N. J. Gunther. A general theory of computational scalability based on rational functions. arXiv:0808.1431, 2008.
- J. Dean, L. A. Barroso. The tail at scale. CACM 56(2), 2013.
- Y. Azar, A. Z. Broder, A. R. Karlin, E. Upfal. Balanced allocations. SIAM Journal on Computing 29(1), 1999.
- M. Mitzenmacher. The power of two choices in randomized load balancing. IEEE TPDS 12(10), 2001.
- V. Mirrokni, M. Thorup, M. Zadimoghaddam. Consistent hashing with bounded loads. SODA 2018.
- K. P. Birman, M. Hayden, O. Ozkasap, Z. Xiao, M. Budiu, Y. Minsky. Bimodal multicast. ACM TOCS 17(2), 1999.
- J. Leitão, J. Pereira, L. Rodrigues. Epidemic broadcast trees. SRDS 2007.
- A. Demers, D. Greene, C. Hauser, W. Irish, J. Larson, S. Shenker, H. Sturgis, D. Swinehart, D. Terry. Epidemic algorithms for replicated database maintenance. PODC 1987.
- R. Karp, C. Schindelhauer, S. Shenker, B. Vöcking. Randomized rumor spreading. FOCS 2000.
- L. Lamport, D. Malkhi, L. Zhou. Vertical Paxos and primary-backup replication. PODC 2009.
- L. Lamport. The temporal logic of actions. ACM TOPLAS 16(3), 1994.
- E. W. Dijkstra. Self-stabilizing systems in spite of distributed control. CACM 17(11), 1974.
- G. E. Blelloch. Programming parallel algorithms. CACM 39(3), 1996.
- B. Stroustrup. Foundations of C++. ESOP 2012.
- J. Ousterhout. A Philosophy of Software Design. Yaknyam Press, 2018.
