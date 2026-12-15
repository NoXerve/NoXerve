# NoxDataType: passing functions between nodes and languages

NoxDataType (called NSDT, *NoXerve Supported Data Type*, in the prototype) is how NoXerve passes values that contain **callables**: functions of some worker that anyone holding the value can invoke. Code: [`crates/noxerve-datatype`](../crates/noxerve-datatype/src/lib.rs).

## What you can do with a callable

- **Return it** from a service function or a callable.
- **Pass it** to another worker, on another node, in another language.
- **Nest it** inside lists, maps and other callables' results.
- **Store it** in replicated state, so it outlives the call that created it.
- **Invoke it** from anywhere. The runtimes route the call back to the worker that created it.

The 2020 report's example, a callable that hands back another callable:

```js
const callable_structure = NSDT.createCallableStructure({haha: (callback) => {
  const callable_structure_2 = NSDT.createCallableStructure({nah: () => {}});
  callback(callable_structure, callable_structure_2, 321);
}});
```

In the rewrite (see [`examples/hello`](../examples/hello/src/lib.rs)):

```rust
"greeter" => encode(Value::Callable(CallableIndex(0)), vec![Callable::new(GREETER)]),
```

## Wire format

WIT has no recursive types and cannot hide a handle inside bytes, so a value travels as a **payload**:

```wit
record payload {
    data: list<u8>,             // CBOR encoding of the value
    callables: list<callable>,  // handles the value refers to
}
```

Inside `data`, a callable is just its index in `callables`. Any language with a CBOR library can read and write payloads. `Payload::decode` rejects an index outside the table.

## Semantics

Callables follow **object-capability RPC** (E's CapTP, Cap'n Proto, OCapN) rather than a protocol of NoXerve's own:

| Concern | Rule |
|---|---|
| Ownership | A callable always belongs to the worker that created it (`callable(local-id)`). |
| Tables | Each worker's runtime keeps, per peer, an **export table** (callables its worker lends) and an **import table** (callables it borrows). |
| Invocation | Calling an imported callable sends the call to the exporting worker's runtime, which calls its worker's `callables.invoke(local-id, args)`. |
| Third parties | When A passes B's callable to C, the first version proxies through A. Direct handoff (C talks to B) comes later; it is hard enough that Cap'n Proto shipped 1.0 without it. |
| Release | When no table anywhere holds a callable, the owner's `drop-callable(local-id)` runs. |
| Owner gone | Calls fail with `unavailable`. A callable stored in replicated state survives the state's replicas, but not its owner. Services that need durable behaviour should store data and re-create callables. |

## Why this is the novel part

Passing remote functions as values is old: E, Java RMI, CORBA, Jini, Cap'n Proto, Erlang pids. What no surveyed system offers is:

1. **storing such handles inside per-object replicated state** (Croquet forbids it; Agoric does it only through whole-chain consensus; Akka replicates actor references only for service discovery); and
2. **WebAssembly component resources that cross nodes with capability semantics.** wRPC sends resources as opaque bytes and explicitly leaves distributed resource tables "to the application layer".

That gap is where NoXerve's capability layer sits. See [prior-art.md](prior-art.md).
