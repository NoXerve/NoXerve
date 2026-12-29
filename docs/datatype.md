# NoxDataType: passing functions between nodes and languages

Terms, boundaries, versions and owners are defined in [model.md](model.md).

NoxDataType is how NoXerve passes values that contain **callables**: functions of some worker that anyone holding the value can invoke. A callable is one kind of handle, and a value's table carries handles of the other kinds the same way ([handles.md](handles.md#across-workers)). Code: [`crates/noxerve-datatype`](../crates/noxerve-datatype/src/lib.rs).

## What you can do with a callable

- **Return it** from a service function or a callable.
- **Pass it** to another worker, on another node, in another language.
- **Nest it** inside lists, maps and other callables' results.
- **Store it** in replicated state. It stays callable while the worker that made it runs; it is not durable.
- **Invoke it** from anywhere. NoXerve routes the call back to the worker that created it.

A callable that hands back a greeting, written with the SDK (see [`examples/hello`](../examples/hello/src/lib.rs)):

```rust
fn greeter() -> Callable {
    noxerve::callables::new(async |_args| {
        Payload::encode(&Value::Text(format!("hello from worker {}", my_id())))
    })
}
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
| Tables | Each worker keeps, per peer, an **export table** (callables it lends) and an **import table** (callables it borrows). NoXerve keeps them. |
| Invocation | Calling an imported callable sends the call to the exporting worker, which runs it: a closure its program registered, or its component's `callables.invoke(local-id, args)`. |
| Third parties | When A passes B's callable to C, C's calls go through A to B, one hop more, and fail if A is gone though B runs. Direct handoff, C to B, is planned. |
| Release | When no table holds a callable, the owner frees it: a host calls its component's `callables.drop(local-id)`. A worker's own callable stored in replicated state is kept until the worker stops, also after the entry is overwritten or removed, so its memory grows with every callable it stores. A callable stored by another worker is named, not counted, so its owner may free it while the state still names it. |
| Owner gone | Calls fail with `unavailable`. A callable stored in replicated state outlives the state's replicas, not its owner. Store data, not callables, for anything that must outlive a worker. |
