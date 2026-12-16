# noxerve: the Python client library

A Python program on the same node as a worker of a NoXerve service connects to the worker's Unix socket, calls its functions, and holds a lease through it. The worker learns who the program is from the kernel: its user, group and process id. The program is a **local client** ([concepts](../../docs/concepts.md)); it is not a worker and joins no group.

Pure Python 3.10 or later. Dependencies: `cryptography` (Ed25519) and `cbor2` (CBOR). Linux and macOS; Windows has no Unix sockets for the runtime library.

```sh
pip install ./clients/python
```

## Calls

```python
from noxerve import Client

c = Client.connect_unix("/run/jobs/worker.sock", key_file="me.key")
print(c.worker, c.service)                       # the worker's id and service
print(c.functions())                             # ['jobs.whoami', ...]
me = c.call("org.example.jobs", "jobs.whoami")   # the service, the function, the arguments
c.close()
```

`connect_unix` runs the link's handshake (protocol.md, section 4.3) with a peer key: the one in `key_file`, created there if missing, or `key=PeerKey(...)`, or a new key per connection. With `peer=`, the worker must prove that peer ID. `credential=` and `detail=` go in the hello for the worker's admission decision; it raises `Refused` if the worker does not admit this program.

A call can present a caller credential (protocol.md, section 14), such as one that NoxIdentity issued: pass `call_credential=` to `connect_unix`, or call `client.present(credential)` (`None` to present none). Its bytes cross the connection once; later calls name it by number. The worker checks it before the function runs, and refuses with `CallFailed` of kind `denied`.

```python
with Client.connect_unix("/run/app/worker.sock", call_credential=token) as c:
    c.call("org.example.jobs", "jobs.caller")   # the function sees who called
```

`call(service, function, args)` sends a call (section 9.3) and returns its value. The worker must run `service`. Values are `None`, `bool`, `int`, `float`, `str`, `bytes`, lists, dicts with text keys, and `Callable`s: callables the worker lent to this connection, which `invoke` runs and `release` gives back. `key=` routes the call by placement; `idempotent=True` lets a worker repeat a forwarded call that failed. A failed call raises `CallFailed` with its `kind`: `not-found`, `unavailable`, `denied`, `invalid`, `timeout` or `failed`.

## Leases

A worker that lends a lease (`WorkerBuilder::lend` in the runtime library) holds it for one local client at a time:

```python
with c.lease("scheduler", wait=30) as lease:   # raises LeaseRefused or LeaseTimeout
    while lease.held():                         # False once this process's own deadline passes
        do_work(lease.token)                    # send the token with every effect
```

- `lease.held()` says whether this program may act now. It asks the worker again at most every `poll` seconds (0.2 by default) and otherwise reads only the local clock.
- `lease.token` is the fencing token, a `Token(epoch, sequence)`: larger for every grant. Send it with every effect, so that the receiver's `SinkFence` refuses a former holder's effects.
- `lease.release()` stops acting and releases the lease; leaving the `with` block does the same. `lease.handover(worker)` stops acting and hands it to another worker of the service, which gives it to a client waiting there, or releases it if none waits.
- `lease.watch()` and `c.watch(name)` stream `LeaseEvent`s: `held`, `lost` and `holder`. `c.holder(name)` says who holds it.

**Deadline.** The worker answers each question with the time left before its own deadline, `remaining`, read when it answers. The client takes the time it sent the question on `time.monotonic()`, adds `remaining`, and subtracts its own `margin` (0.1 s by default). The round trip comes out of `remaining`, so the client always stops before the worker's deadline: `lease.held()` turns False first. The rule is in [protocol.md, section 9.5.1](../../docs/protocol.md#951-leases-lent-to-local-clients-version-0-provisional).

**Tied to the process.** The worker releases the lease at once when the client's connection closes: when it closes it, and when its process dies, since the system then closes its socket. A client that stops asking loses the lease when the last deadline the worker told it runs out.

**Receivers.** `SinkFence` is the receiving side of a holder's effects:

```python
from noxerve import SinkFence, Stale, Duplicate

fence = SinkFence()
fence.accept(token, effect_id)   # raises Stale (an older token than one seen) or Duplicate
```

## asyncio

`noxerve.aio.AsyncClient` has the same methods, to await. It runs the client in threads, so it never blocks the event loop.

```python
from noxerve.aio import AsyncClient

c = await AsyncClient.connect_unix("/run/jobs/worker.sock")
async with await c.lease("scheduler", wait=30) as lease:
    while await lease.held():
        await do_work(lease.token)
```

## Tests

```sh
python -m venv .venv && .venv/bin/pip install -e './clients/python[test]'
cargo build -p noxerve-example-local
.venv/bin/pytest clients/python
```

`tests/test_vectors.py` checks the library against the protocol's test vectors: peer IDs, frames and the Unix handshake byte for byte (`spec/vectors/net.json`), and NoxDataType payloads (`spec/vectors/datatype.json`). The one difference from the reference decoder's leniency (section 5.4): a map with a duplicate key is refused.

`tests/test_local.py` runs three workers of [`examples/local`](../../examples/local) in one group, each with its own socket: a call that sees this process from the kernel, a worker that admits another user and refuses this one, two Python processes that contend for the lease through two workers and through one, with the holder killed by `SIGKILL`, and a client whose own deadline passes before the worker's. It finds the worker in `$NOXERVE_LOCAL_BIN` or in the Cargo target directory.
