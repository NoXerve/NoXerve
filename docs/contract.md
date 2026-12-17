# The contract between a service and the runtime library

Status: design. Guarantees G2 and G10 depend on parts that are planned; see [roadmap.md](roadmap.md). So do most of the laws that rule S8 and guarantee G11 cover: today a service can declare only that a call is idempotent, and the caller declares it (see [primitives.md](primitives.md#declaring-laws)).

**Principle.** A service declares only what it is: its interfaces, its state and the kind of that state, what a node must offer to run it, and the bounds of its scale. The runtime library alone decides, and hides from the service, which worker serves each call, where workers and copies of state live, and how many workers run and when they start, stop or move.

**Second principle.** Parallel by default, coordinated only where correctness requires it. The service declares the laws its operations obey; the runtime library repeats, reorders, regroups or runs at once only what those laws allow, and coordinates only where they cannot keep a result or a declared invariant correct. See [foundations.md](foundations.md).

## Definitions

- **Node.** A machine.
- **Worker.** An operating-system process that embeds the runtime library and runs the service's code.
- **Declaration.** The service's exported and imported interfaces; its state and the kind of each part (for example `map`, `register`, `hold`); its needs (`[needs]`: the features and amounts a node must offer); and its scale bounds (`[workers] min` and `max`).
- **Eligible node.** A node whose stated profile meets the service's `[needs]`.
- **Placement.** Which worker serves each call; on which nodes workers and copies of state live; how many workers run; and when each starts, stops or moves.
- **Placement transparency.** No interface lets the service name a node, an address, a number of workers per node or a moment to act; and the service gives the same results under every placement, except that a call may fail by its deadline.
- **Deadline.** The time by which a call returns a result or fails. A call that fails may or may not have taken effect.
- **Law.** An equation that an operation satisfies for all inputs: associative, commutative, idempotent, has an identity, read-only. A service declares the laws of its functions, combiners and state.
- **Available.** Every call from a client that can reach an eligible worker of the service is eventually answered.
- **Elastic.** The runtime library changes the number of workers to follow the load, within `min` and `max`, without the service acting.
- **Safety property.** Something that never goes wrong, in any run.
- **Liveness property.** Something that eventually happens, in every run that meets the stated assumptions.

## The contract

The contract is a pair: assumptions and guarantees. The guarantees hold in every run in which the assumptions hold.

**Assumptions the service meets (the service rules).**

| | Rule |
|---|---|
| S1 | **No hidden state.** Durable data lives only in declared state. |
| S2 | **Idempotent by default.** A call that is not idempotent is declared so. |
| S3 | **Deadlines on every call,** including calls the service makes. |
| S4 | **No singletons.** The service never assumes it is the only worker; exclusivity uses declared holds and linearizable keyed state. |
| S5 | **Start and stop fast,** within the limits the manifest declares. |
| S6 | **Any worker may vanish.** The service is correct if any worker stops at any instant. |
| S7 | **Compatible with the previous version.** Version N+1 accepts N's calls and reads N's state. |
| S8 | **Declared laws hold.** A function declared `read-only` or `idempotent` is so; the effect key of a `once` function names its effect, so calls with the same key and arguments are one effect; a combiner declared associative, commutative or with an identity is so; a state type declared to merge has a merge that is associative, commutative and idempotent. |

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
| G1 | No interface lets the service name a node, an address, a number of workers per node or a moment to act. |
| G2 | A worker runs only on an eligible node. |
| G3 | A call not declared idempotent is never sent to a second worker, unless its function names an effect key (G12). |
| G4 | No call waits past its deadline: it returns a result or fails by then. |
| G5 | Workers that share the same view of their group agree on which worker is responsible for each key, and a call with that key goes to it unless its caller sees it overloaded, then to the next in the same ranking. |
| G6 | Declared state keeps the semantics of its kind: a `register` behaves as a single copy; copies of a `map` that received the same updates hold the same value; a `hold` has at most one holder per epoch, its epochs only grow, and a fenced sink takes a holder's effects in epoch order, never an older epoch after a newer one. |
| G12 | A `once` function that names an effect key runs at most once for each key while the key's record is kept: until every call tree that used it is 1,024 calls behind on the worker where it began, or that worker has started again. Every other copy of the call, on any worker, answers with that run's outcome, or says that the run may or may not have taken effect; one with other arguments is refused. No call tree runs a key twice. |
| G11 | The runtime library repeats, reorders, regroups or runs at once only operations whose declared laws allow it, so a result never depends on how many times, in what order, in what grouping or how concurrently the parts of an operation ran. G3 is the case of repetition. |

**Guarantees: liveness.** These hold eventually, whenever E2–E4 hold.

| | Guarantee |
|---|---|
| G7 | A worker that stops or becomes unreachable is detected, and its calls and keys move to other workers. |
| G8 | The service is available: every call from a client that can reach an eligible worker is answered within its deadline. |
| G9 | Every update to declared state reaches every copy that is up and connected. |
| G10 | The number of workers returns to within `[workers] min` and `max` and follows the load, and workers lost to failures are replaced. |

**Not guaranteed.**

- Exactly-once execution: a call that failed by its deadline may or may not have taken effect. S2 makes retries safe, and an effect key makes the retries of a `once` call safe while its record is kept (G12).
- Progress for quorum state on the side of a network split that holds less than a majority: those calls fail by their deadline.
- Any response time while the links are unstable.
- Failure detection without mistakes: a slow worker can be taken for a stopped one. S4 and S6 make this safe.
- `[workers] min` when fewer eligible nodes exist than it needs.
- Behaviour under workers that do not follow the protocol.
- A speed-up in proportion to the number of workers: work that waits for every part runs at the pace of the slowest part, and coordination costs grow with the number of workers that take part.

## References

- L. Lamport. Proving the correctness of multiprocess programs. IEEE TSE 3(2), 1977.
- B. Alpern, F. B. Schneider. Defining liveness. Information Processing Letters 21(4), 1985.
- M. Abadi, L. Lamport. Conjoining specifications. ACM TOPLAS 17(3), 1995.
- C. Dwork, N. Lynch, L. Stockmeyer. Consensus in the presence of partial synchrony. JACM 35(2), 1988.
- J. Waldo, G. Wyant, A. Wollrath, S. Kendall. A note on distributed computing. Sun Microsystems Laboratories, SMLI TR-94-29, 1994.
- G. Candea, A. Fox. Crash-only software. HotOS IX, 2003.
- N. R. Herbst, S. Kounev, R. Reussner. Elasticity in cloud computing: what it is, and what it is not. ICAC 2013.
