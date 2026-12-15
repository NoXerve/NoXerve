# Architecture

## Two layers

**Services** are WebAssembly components. A service contains only its own logic: the functions it offers, what it does when called, the callables it hands out. It never opens a socket to another service, never chooses where it runs, and never stores data outside what the runtime gives it.

**The NoXerve runtime** is one Rust process per machine. It:

- hosts workers of any number of services in wasmtime, each sandboxed with the limits and capabilities its manifest grants;
- connects peer-to-peer to the other runtimes of the deployment, one encrypted connection per pair of machines, multiplexed;
- implements the `noxerve:agent` WIT interfaces that services import (node information, peer calls, replicated state, dynamic calls, logging) and routes calls to every service's own declared interfaces;
- keeps the NoxDataType import/export tables, so a callable created on one machine can be invoked from any other;
- computes placement and agrees on membership with the other runtimes;
- installs, starts, stops and scales service packages.

There is no third layer. No machine runs a scheduler, a registry or a broker. The runtimes together are the "service system", which the prototype called NoxServiceSystem and described as an operating system that runs on the network.

## The WIT boundary

Every service has two contracts, both in WIT:

1. **Its own interfaces**, declared in its own WIT package and listed in `manifest.toml`. This is its API: typed functions and sessions (resources). Activities import them and get typed proxies. See [`examples/hello/wit/hello.wit`](../examples/hello/wit/hello.wit).
2. **The platform**, [`wit/noxerve.wit`](../wit/noxerve.wit). The service's world includes `noxerve:agent/service-worker@0.1.0`:

| Imported by the service | Purpose |
|---|---|
| `node` | `my-id`, `peers`, `place` |
| `peer` | `call` one peer, `broadcast` to all, by `interface.function` |
| `state` | `store`: the replicated objects declared under `[state.<name>]` |
| `dynamic` | `describe`, `call` and `session` by name with NoxDataType values, for shells and gateways |
| `log` | structured logging |
| `types` | `payload`, `callable`, `error` |

| Exported by the service | Purpose |
|---|---|
| `lifecycle.start` / `stop` | lifecycle |
| `callables.invoke` | someone invoked an untyped callable this worker created |
| `callables.drop` | the last handle to such a callable is gone |
| its own interfaces | everything activities call |

```wit
world service {
    include noxerve:agent/service-worker@0.1.0;
    export greet;                        // example:hello/greet
    // import example:chat/chat@1.0.0;   // another service it uses
}
```

Because the contracts are WIT, a service can be written in any language with Component Model tooling, and a client in another language calls it with compile-time-checked types. The runtime does not know or care which language either uses. A component carries the WIT of everything it imports and exports, so `noxerve inspect` reads it back, and `noxerve pack` refuses a component that exports or imports anything the manifest does not declare.

## How a call travels

A worker of service A on machine 1 calls a function on a worker of service B on machine 2:

```text
A (wasm) ──WIT──► runtime 1 ══ QUIC stream ══► runtime 2 ──WIT──► B (wasm)
        import example:kv/store            export example:kv/store
             store.put(k, v)                      store.put(k, v)
```

1. A calls `put` on the typed proxy of `example:kv/store`, an interface A imports and B exports.
2. Runtime 1 picks B's worker (placement, see [placement.md](placement.md); a session stays with the worker that opened it), encodes the arguments, and exports any callables or handles in them into its table for runtime 2.
3. Runtime 2 imports those as proxies and calls B's export with the decoded arguments.
4. The result travels back the same way.

If both workers are on the same machine, the runtime delivers the call in memory.

## Comparison with the prototype

| Prototype (Node.js, 2019–2021) | Rewrite |
|---|---|
| Each worker is a Node process that loads the NoXerve Agent library | Each worker is a WASM instance inside a shared runtime |
| One agent implementation per language (planned) | One runtime; services in any language |
| Every socket, scope and activity opens its own tunnel and handshake | One connection per pair of machines, many streams |
| WebSocket only; TCP, UDP and Unix transports were empty stubs | QUIC with mutual TLS |
| NoxServiceSystem is one more service | Service management is part of every runtime |
