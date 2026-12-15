# Architecture

## Two layers

**Services** are WebAssembly components. A service contains only its own logic: the functions it offers, what it does when called, the callables it hands out. It never opens a socket to another service, never chooses where it runs, and never stores data outside what the runtime gives it.

**The NoXerve runtime** is one Rust process per machine. It:

- hosts workers of any number of services in wasmtime, each sandboxed with the limits and capabilities its manifest grants;
- connects peer-to-peer to the other runtimes of the deployment, one encrypted connection per pair of machines, multiplexed;
- implements the `noxerve:agent` WIT interfaces that services import: worker sockets, scopes, groups, replicated variables, activity sessions, logging;
- keeps the NoxDataType import/export tables, so a callable created on one machine can be invoked from any other;
- computes placement and agrees on membership with the other runtimes;
- installs, starts, stops and scales service packages.

There is no third layer. No machine runs a scheduler, a registry or a broker. The runtimes together are the "service system", which the prototype called NoxServiceSystem and described as an operating system that runs on the network.

## The WIT boundary

[`wit/noxerve.wit`](../wit/noxerve.wit) is the contract. A service is built against the world `noxerve:agent/service-worker@0.1.0`:

| Imported by the service | Purpose |
|---|---|
| `worker` | `my-id`, `peers`, `place`; `worker-socket` (one-to-one), `scope` (one-to-many), `group` and `variable` (replicated state) |
| `activity` | `session`: call another service as a client |
| `log` | structured logging |
| `types` | `payload`, `callable`, `error` |

| Exported by the service | Purpose |
|---|---|
| `service.start` / `stop` | lifecycle |
| `service.handle-call` | a function was called by an activity or another worker |
| `service.invoke-callable` | someone invoked a callable this worker created |
| `service.drop-callable` | the last handle to a callable is gone |

Because the contract is WIT, the same service can be written in any language with Component Model tooling, and the runtime does not know or care which one.

## How a call travels

A worker of service A on machine 1 calls a function on a worker of service B on machine 2:

```text
A (wasm) ──WIT──► runtime 1 ══ QUIC stream ══► runtime 2 ──WIT──► B (wasm)
             session.call                          service.handle-call
```

1. A calls `session.call("put", payload)` through the `activity` interface.
2. Runtime 1 finds B's worker for this session (placement, see [placement.md](placement.md)), encodes the payload, and exports any callables in it into its table for runtime 2.
3. Runtime 2 imports those callables as proxies and calls B's `handle-call`.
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
