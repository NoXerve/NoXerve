# The contract between a service and NoXerve

Terms, boundaries, versions and owners are defined in [model.md](model.md).

Status: partly built. Guarantees G2 and G10 depend on parts that are planned, and G8 is not yet checked end to end; see [roadmap.md](roadmap.md). The contract is NoXerve's wherever its logic runs, today in the Rust code of `noxerve-runtime` and, once the move is done, in the WebAssembly library ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)). The guarantees do not change with the move; the tests that check them are named as they are today.

This contract makes [design principles](README.md#design-principles) 1 (declarative services, with placement transparency) and 2 (parallel by default, coordinated only where correctness requires it) precise.

## Layers

NoXerve is a stack of six layers. At each layer, a peer protocol runs between the same layer on two workers, and the layer gives the layer above it a service: what it guarantees. Each layer assumes only what the layer below it guarantees, and states its guarantees in the mathematics of their kind ([design principle 17](README.md#design-principles)). Every mechanism has one owner, the layer that runs it. The runtime primitives of [foundations.md](foundations.md#runtime-primitives) are mathematics that any layer may use, as links rank relays by rendezvous scores; a layer relies only on the service of the layer below it.

| | Layer | Peer protocol | Service to the layer above | Mathematics |
|---|---|---|---|---|
| 1 | **Links** | QUIC with mutual TLS 1.3, and Unix sockets; hellos, proofs and admission; relayed links ([protocol.md, section 4](protocol.md#4-links)) | Frames only to and from admitted peers. No frame is dropped in silence: one too large is refused or fails at its sender, and one lost on the way closes its link, which the layer above sees as an event. A worker that cannot link to another directly reaches it through one or two relays whenever such a path exists ([placement.md](placement.md#relays)) | Channels; graphs of links and their paths |
| 2 | **Membership** | Gossip of the membership, probes and verdicts; joining ([protocol.md, section 9.2](protocol.md#92-membership)) | A view of the group, the same at every worker that heard the same news. A worker that stops is declared dead by a verdict, and leaves every view (G7). Rounds of membership, one every 100 ticks of the worker's pacer ([rhythms](#rhythms)) | Join-semilattices (the membership); state machines (verdicts, joining); dynamical systems stepped once per round (gossip, detection) |
| 3 | **Placement** | None on the wire: every worker computes rendezvous rankings and selections from its view, without a message ([protocol.md, section 6](protocol.md#6-placement)) | Workers with the same view agree which worker is responsible for each key (G5); the busiest worker carries at most twice the mean load; workers run only on eligible nodes, as many as the load needs (G2 and G10, planned) | Rankings; keyed hashing |
| 4 | **State** | Tags and quorums, holds, logs, blobs and epochs ([protocol.md, section 7](protocol.md#7-fencing-stamps-and-quorums)); digest anti-entropy of maps, and reconciliation of copies (R14, planned in NoXerve); effect records | Each state kind keeps its semantics on the lowest rung of the [coordination ladder](zero-center.md#the-coordination-ladder) that keeps it: `map`, `log` and `blob` coordination-free; `register`, `hold` and the epoch counter by leaderless quorum; effect keys; derived state (G6, G9, G12). Changes reach a service as events, through `map` watches; today's Rust code has them, and watches through the SDK are planned | Join-semilattices (merge); Z-sets (derived state); quorum systems |
| 5 | **Calls** | Call frames and their routing, retries and second copies, the last attempt ([protocol.md, section 9.3](protocol.md#93-calls-and-their-routing)) | Every call ends by its deadline (G4); a call is repeated, reordered, regrouped or run at once only where its declared laws allow (G3, G11); a call that can reach an eligible worker is answered (G8) | The [laws](foundations.md#laws-and-the-freedoms-they-license): idempotence, associativity, commutativity, identity |
| 6 | **Service interface** | None: it runs on one worker. The WIT and the SDK | Placement transparency (G1): a service declares what it is, never where it runs | Types |

Above the six layers run services. NoXerve treats every service alike: one that its host runs in kernel mode, such as a service manager or a shell, a base service such as a database, and any other service all use NoXerve through layer 6 alone. Beneath the stack is the host, which gives layer 1 the network and every layer the files, clock and entropy through its imports, and decides nothing ([architecture.md](architecture.md#noxerve-and-the-host)). In NoXerve's design the host runs QUIC and TLS as machine code, on many threads, while which peers to admit stays layer 1's decision, and every worker runs in its own WebAssembly VM instance with the six layers' logic linked in, its membership, links and replication included, sharing only files with the other workers on its node; beneath the host are the assumptions about the environment: links assume E1 and E2, placement E3, and quorum state E4.

**Who keeps each guarantee.** Each guarantee below belongs to one layer, and names what keeps it true.

| | Layer | Enforced by |
|---|---|---|
| G1 | 6. Service interface | The WIT user world `service-worker`, none of whose functions takes or returns a worker or a node, but for a fixed list of read-only ones, such as this worker's id and its view (`the_user_world_names_no_worker`); the SDK, which has no call to a named worker and no placement query (compile-fail tests `call_a_worker` and `place_a_key`) |
| G2 | 3. Placement | Not yet enforced: starting workers by placement is planned. The ranking of nodes it will use keeps only eligible ones (`place_on_respects_needs`) |
| G3 | 5. Calls | `balancing_chooses_the_worker_never_the_number_of_runs`; the SDK's compile-fail tests `retry_removed`, `hedge_removed`, `change_from_read` and `on_all_change` |
| G4 | 5. Calls | The tests of the `calls` state machine `a_call_that_waits_ends_at_its_deadline` and `a_call_that_waits_for_news_that_never_comes_ends_at_its_deadline`; the SDK's compile-fail tests `call_without_deadline` and `broadcast_without_deadline`; for a component's calls, the host tests `a_component_call_ends_by_the_deadline_the_component_gives` and `a_long_deadline_is_not_cut_at_the_hosts_own`. Not yet for callable invocations and `dynamic` calls, which the host ends by its own deadline of 10 seconds ([sdk.md](sdk.md#planned)) |
| G5 | 3. Placement | The law tests of placement, such as `place_is_a_pure_function_of_the_view`, and its test vectors; for the next worker when the first is overloaded, the `noxerve-sim` groups `routing` and `balance` |
| G6 | 4. State | `random_runs_are_linearizable` (`register`), `the_hold_is_safe_and_live` (`hold`), `map_merge_is_the_least_upper_bound` (`map`), and the seeds of the simulation bus of `hold`, `register` and the epoch counter (`seeds_pass` in `crates/noxerve-check/tests/bus.rs`) |
| G7 | 2. Membership | The `noxerve-sim` group `membership`: a crash reaches every view within its detection bound, at 1,000 workers on every change. Keys of a `map` then move by placement from the new view (G5). Not yet for `register` keys and holds, whose replica and voter sets are pinned when first used and never move ([hardening list](security.md#faults-and-quorums)) |
| G8 | 5. Calls | Not yet enforced. The calls bus checks that every root call ends once the faults end (`seeds_pass` in `crates/noxerve-check/tests/calls.rs`), and the [challenge suite](../examples/challenges/README.md) that services keep deciding through crashes and partitions; no check holds every call to an answer within its deadline |
| G9 | 4. State | Not yet enforced in NoXerve. Every worker keeps a full copy of each `map`, and maps converge by digest anti-entropy: every 2 seconds each worker compares digests of 64 buckets with one random worker, and both repair what differs; the end-to-end tests of the examples check it. Reconciliation of copies (R14) is model-checked (`copies_that_compare_end_with_the_join`, `a_joining_worker_ends_whole`), and maps move onto it in roadmap M4 |
| G10 | 3. Placement | Not yet enforced: scaling is planned ([hardening list](security.md#principles-not-yet-enforced), principle 17) |
| G11 | 5. Calls | `pack_refuses_a_function_without_a_law`; the SDK's compile-fail tests `reduce_unordered_monoid` and `state_update`; the law tests of the runtime primitives. Not yet enforced for every reordering and regrouping ([hardening list](security.md#principles-not-yet-enforced)) |
| G12 | 4. State | The seeds of the calls bus (`seeds_pass` in `crates/noxerve-check/tests/calls.rs`); the law tests of effect keys (`effect_laws.rs` in `noxerve-replication`); the keyed write of the `register` model |

The services of layers 1 to 3 that carry no guarantee number are kept by: admission on every hello (`a_peer_that_is_not_admitted_learns_nothing_of_the_worker`); the order of relays (`the_first_stream_takes_a_listed_path_whenever_there_is_one`) and the `noxerve-sim` group `relays`; the `noxerve-sim` group `balance`, which holds the busiest worker to ⌈1.25 × mean⌉ keyed calls.

**How the code maps to the layers.** The depth of a call ([foundations.md](foundations.md#depth-and-span)) counts modules of code, not layers. In today's Rust code, the SDK, the WIT boundary and the `host` module of `noxerve-runtime` belong to layer 6; `replicas` and `hold` to layer 4; and `mesh`, one worker's side of the protocol, holds parts of layers 1, 2, 3 and 5: its relays and frame queues, its gossip and joining, its ranking of members for a key, and its routing of calls. The crates beneath `noxerve-runtime` each belong to one layer: `noxerve-net` to links, `noxerve-membership` to membership, `noxerve-placement` to placement and `noxerve-replication` to state.

### Rhythms

The goal is that NoXerve acts only on events, and keeps a rhythm only for what sends no event, such as a worker that has gone silent: membership's round, every 100 ticks of the worker's pacer, which ticks every 10 ms. Only membership's heartbeat keeps a rhythm, for what sends no event, such as a worker that has gone silent, and an object type's declared rate only inserts advance events into that object's admission order, from one timer per worker, so every wait ends on an event, an answer, a link that opens or closes, membership's verdict or the advance a call waits for, and no wait that guesses at a failure ends on a timer. That goal is not yet met. These loops also repeat on the pacer's ticks, whether or not anything changed: maps compare digests with one random worker every 200 ticks (2 seconds); watches resync every 100; blob replicas run every 10; a hold's candidate runs every `HoldOptions::pace` (100 ms by default); a quorum operation sends its phase again after 30. An idle worker is woken about 115 times a second ([benchmarks.md](benchmarks.md#wake-ups)). Some waits end after a fixed time rather than on an event: a `register` operation, its epoch counter round included, fails with `timeout` after 5 seconds, and a `map` read on a worker outside the key's replica set waits up to 1 second for each replica in turn, then returns the worker's own copy, which may be older. None of them decides an epoch, a tag or a verdict. The waits that are bounded by time are in the [hardening list](security.md#logical-time).

### What NoXerve never does

So that it stays general purpose, NoXerve never:

| | Never | Kept out by |
|---|---|---|
| N1 | **Depends on a particular service.** Base services and services in kernel mode are optional and replaceable; NoXerve depends only on interfaces. | [What NoXerve does not build](decisions.md#what-noxerve-does-not-build): an assumption that any service is installed |
| N2 | **Interprets a service's data.** Values that a service sends or stores are opaque: NoXerve moves, stores, merges and converts them by their kinds, tags and WIT types, never by what they mean. | Review; not yet enforced by a check |
| N3 | **Sets policy.** It enforces the policies that programs and hosts declare, such as admission, grants and trust sets, and chooses none. | `WorkerBuilder`, whose `start` fails without the program's admission decision |
| N4 | **Has a center.** No leader, coordinator, daemon or command of its own. | [What NoXerve does not build](decisions.md#what-noxerve-does-not-build): a daemon, a command, or any process of its own; a central coordinator |
| N5 | **Orders or decides anything by a clock.** Order comes from counters; the pacer's ticks only pace each worker's own loop. No method reads a clock, and every value a clock produces, where an advance lands, `elapsed` and a client's offset, is an input saved with its intake, so a replay gives the same result, and only the host's driver reads the clock (planned, [as-of.md](as-of.md#2-order-at-each-object)). | [What NoXerve does not build](decisions.md#what-noxerve-does-not-build): rules decided by time; the [time lint](decisions.md#the-time-lint). Not yet enforced: loops that repeat on ticks whether or not anything changed, and waits that end after a fixed time ([rhythms](#rhythms)) |
| N6 | **Shows placement to a service,** or lets it choose a worker. No function of the user world takes a worker, and none says which workers placement gives a key. | G1 |
| N7 | **Grows the features of a service,** such as an SQL engine or a user interface. Those are libraries, or services above layer 6. | Review, against question 1 of the [decision checklist](decisions.md#the-decision-checklist) |

### What a service never does

A service never:

- keeps durable data outside declared state (S1);
- assumes that it is the only worker, or relies on a node, an address or a moment (S4, S6): G1 gives it none to rely on, and no response time is guaranteed;
- builds its own replication, consensus, failure detection or heartbeat beside NoXerve's (S9);
- breaks the laws it declares (S8);
- reaches the node except through the interfaces granted to it (S10);
- acts on a call with no deadline (S3).

## Definitions

- **Node.** A machine.
- **Worker.** One running copy of the service's WebAssembly component on a node, sandboxed and sharing nothing with other workers, which reaches NoXerve through the SDK.
- **Declaration.** Everything the service's `manifest.toml` declares ([packages.md](packages.md)): its exported and imported interfaces; its state and holds, and the kind of each part (for example `map`, `register`, `hold`); the law of each function (`[laws]`); its needs (`[needs]`: the features and amounts a node must offer); its scale bounds and the copies each key keeps (`[workers] min`, `max` and `replicas`), or `placement = "per-node"` for what cannot be distributed; its storage spaces, the imports it asks the host for, and access lists.
- **Eligible node.** A node whose stated profile meets the service's `[needs]`.
- **Placement.** Which worker serves each call; on which nodes workers and copies of state live; how many workers run; and when each starts, stops or moves.
- **Placement transparency.** No interface lets the service name a node, a worker, an address, a number of workers per node or a moment to act; and the service gives the same results under every placement, except that a call may fail by its deadline.
- **Deadline.** The time by which a call returns a result or fails. A call that fails may or may not have taken effect.
- **Law.** An equation that an operation satisfies for all inputs: associative, commutative, idempotent, has an identity, read-only. A service declares the laws of its functions, combiners and state.
- **Available.** Every call from a client that can reach an eligible worker of the service is answered within its deadline.
- **Elastic.** NoXerve changes the number of workers to follow the load, within `min` and `max`, without the service acting.
- **Safety property.** Something that never goes wrong, in any run.
- **Liveness property.** Something that eventually happens, in every run that meets the stated assumptions.

## The contract

The contract is a pair: assumptions and guarantees. The guarantees hold in every run in which the assumptions hold.

**Assumptions the service meets (the service rules).**

| | Rule |
|---|---|
| S1 | **No hidden state.** Durable data lives only in declared state. |
| S2 | **Safe to repeat by default.** A function that changes something says so, as `once` or `idempotent` in the package's manifest, which the Rust SDK writes from a receiver of `&mut self`; every other function is `read-only`. |
| S3 | **Deadlines on every call,** including calls the service makes. |
| S4 | **No singletons.** The service never assumes it is the only worker; exclusivity uses declared holds and linearizable keyed state. |
| S5 | **Start and stop fast,** within the limits the manifest declares. |
| S6 | **Any worker may vanish.** The service is correct if any worker stops at any instant. |
| S7 | **Compatible with the previous version.** Version N+1 accepts N's calls and reads N's state. |
| S8 | **Declared laws hold.** A function declared `read-only`, by taking `&self` in Rust, or `idempotent` is so; in Rust a write to declared state, or a call of a function that changes, from a function that takes `&self` does not compile, and in any form or language the host refuses every change, a file write included, from a call whose law is `read-only`; the effect key of a `once` function names its effect, so calls with the same key and arguments are one effect; a combiner declared associative, commutative or with an identity is so; a state type declared to merge has a merge that is associative, commutative and idempotent. |
| S9 | **One mechanism each.** The service keeps copies, agrees, detects failures and keeps a rhythm only through NoXerve: declared state, holds, events and deadlines. It runs no replication, consensus, failure detector or heartbeat of its own beside them (question 4 of the [decision checklist](decisions.md#the-decision-checklist)). |
| S10 | **Granted interfaces only.** A service reaches NoXerve, the node, other services and the world outside only through the interfaces its host links, and the kernel interfaces only in kernel mode; the sandbox keeps it so ([security.md](security.md#inside-the-host)). |

**Assumptions about the environment.**

| | Assumption |
|---|---|
| E1 | Workers and nodes fail only by stopping. An admitted worker follows the protocol. |
| E2 | Messages may be delayed, lost or reordered, but the links are eventually stable for long enough for workers that are up to reach each other, directly or through other workers that relay for them. |
| E3 | Enough eligible nodes exist for the load, up to `[workers] max`. |
| E4 | For state that needs a quorum (`register`, `hold`), a majority of the workers holding it are up and can reach each other. |

**Guarantees: safety.** These hold always, under any pattern of failures and delays.

| | Guarantee |
|---|---|
| G1 | No interface lets the service name a node, a worker, an address, a number of workers per node or a moment to act. NoXerve picks the worker that runs each call and takes each hold. A service may read its own worker's id and its view, for logs and status, but no call takes them. |
| G2 | A worker runs only on an eligible node. |
| G3 | A call not declared idempotent is never sent to a second worker, unless its function names an effect key (G12). |
| G4 | No call waits past its deadline: it returns a result or fails by then. |
| G5 | Workers that share the same view of their group agree on which worker is responsible for each key, and a call with that key goes to it unless its caller sees it overloaded, then to the next in the same ranking. |
| G6 | Declared state keeps the semantics of its kind: a `register` behaves as a single copy; copies of a `map` that received the same updates hold the same value; a `hold` has at most one holder per epoch, its epochs only grow, and a fenced sink takes a holder's effects in epoch order, never an older epoch after a newer one. |
| G11 | NoXerve repeats, reorders, regroups or runs at once only operations whose declared laws allow it, so a result never depends on how many times, in what order, in what grouping or how concurrently the parts of an operation ran. G3 is the case of repetition. |
| G12 | A `once` function that names an effect key runs at most once for each key while the key's record is kept: until every call tree that used it is 1,024 calls behind on the worker where it began, or that worker has started again. Every other copy of the call, on any worker, answers with that run's outcome, or says that the run may or may not have taken effect; one with other arguments is refused. No call tree runs a key twice. |

**Guarantees: liveness.** These hold eventually, whenever E2–E4 hold.

| | Guarantee |
|---|---|
| G7 | A worker that stops or becomes unreachable is detected, and its calls and keys move to other workers. |
| G8 | The service is available: every call from a client that can reach an eligible worker is answered within its deadline. With many users (planned, [users.md](users.md#admission)), an answer may be the definite refusal `busy`, from a worker full beyond the caller's account's share, or `quota` or `insufficient-credit`, from a limit of the caller's own account; each is an answer, and none is recorded. |
| G9 | Every update to declared state reaches every copy that is up and connected. |
| G10 | The number of workers returns to within `[workers] min` and `max` and follows the load, and workers lost to failures are replaced. |

**Not guaranteed.**

- Exactly-once execution ([L4](facts.md#beneath-the-stack-the-environment)): a call that failed by its deadline may or may not have taken effect. Every reply says which of three outcomes the caller has, an answer, a definite failure, or an unknown outcome (`unavailable`, or cancelled), which says it may have taken effect. Today a definite failure says the call did not take effect only when it is a refusal before the run, since a function's own failure may follow changes it made; that every definite failure means nothing changed is planned. S2 makes retries safe, and an effect key makes the retries of a `once` call safe while its record is kept (G12). An effect key derived for every `once` call, so that every call that changes something runs once without a key its author names, is planned ([sdk-next.md](sdk-next.md#exactly-once-in-noxerve)).
- Progress for quorum state on the side of a network split that holds less than a majority: those calls fail by their deadline.
- Any response time while the links are unstable.
- Failure detection without mistakes ([L2](facts.md#beneath-the-stack-the-environment)): a slow worker can be taken for a stopped one. S4 and S6 make this safe.
- `[workers] min` when fewer eligible nodes exist than it needs.
- Behaviour under workers that do not follow the protocol.
- A speed-up in proportion to the number of workers ([L42](facts.md#layer-5-calls)): work that waits for every part runs at the pace of the slowest part, and coordination costs grow with the number of workers that take part.

## References

- L. Lamport. Proving the correctness of multiprocess programs. IEEE TSE 3(2), 1977.
- B. Alpern, F. B. Schneider. Defining liveness. Information Processing Letters 21(4), 1985.
- M. Abadi, L. Lamport. Conjoining specifications. ACM TOPLAS 17(3), 1995.
- C. Dwork, N. Lynch, L. Stockmeyer. Consensus in the presence of partial synchrony. JACM 35(2), 1988.
- J. Waldo, G. Wyant, A. Wollrath, S. Kendall. A note on distributed computing. Sun Microsystems Laboratories, SMLI TR-94-29, 1994.
- G. Candea, A. Fox. Crash-only software. HotOS IX, 2003.
- N. R. Herbst, S. Kounev, R. Reussner. Elasticity in cloud computing: what it is, and what it is not. ICAC 2013.
