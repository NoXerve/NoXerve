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
with c.lease("scheduler") as lease:   # waits until granted
    while lease.held():                # asks the worker: True while it holds the lease for this program
        do_work(lease.token)           # send the token with every effect
```

- `c.lease(name)` waits until the worker holds the lease for this program. `wait=0` makes one attempt and raises `LeaseRefused` with the voters' reason; another `wait` gives up after that many seconds of this program's own, tells the worker to stop contending for it, and raises `LeaseTimeout`. The wait is the program's patience; nothing in the lease depends on it.
- `lease.held()` asks the worker whether this program still holds the lease. `held(refresh=False)` answers from the worker's last answer, without asking.
- `lease.confirm()` has the worker ask a majority of the voters whether the token is still their newest and this worker's, and returns True once they answer yes, False if the lease was lost. Use it before an effect on a sink that cannot check tokens: it narrows the time in which a newer holder may exist unknown to the worker; it cannot close it.
- `lease.token` is the fencing token, a `Token(epoch, 0)` with a newer epoch for every grant. Send it with every effect, so that the receiver's `SinkFence` refuses a former holder's effects.
- `lease.release()` stops acting and releases the lease, and another contender is granted it at once; leaving the `with` block does the same. `lease.handover(worker)` stops acting and hands it to another worker of the service, which gives it to a client waiting there, or releases it if none waits.
- `lease.watch()` and `c.watch(name)` stream `LeaseEvent`s: `held`, `lost` and `holder`. `c.holder(name)` says who holds it.

**No clocks.** Whether this program holds the lease is what the worker last answered; neither side reads a clock to decide it. The worker holds the lease until a newer epoch supersedes it, which the voters grant only once membership declares the worker dead or the worker stops; then the worker stops, and says so to the program's next question. The rules are in [protocol.md, section 9.5.1](../../docs/protocol.md#951-leases-lent-to-local-clients-version-0-provisional).

**Tied to the process.** The worker releases the lease at once when the program's connection closes: when it closes it, and when its process dies, since the system then closes its socket. Each question (`held`, `confirm`) is a sign of life; a program that asks nothing for a number of the worker's own rounds (`LeaseOptions::stop_after`) loses the lease.

**Receivers.** `SinkFence` is the receiving side of a holder's effects:

```python
from noxerve import SinkFence, Stale, Duplicate

fence = SinkFence()
fence.raise_to(token)            # a new holder raises the fence before it reads
fence.accept(token, effect_id)   # raises Stale (an older token than one seen) or Duplicate
```

## asyncio

`noxerve.aio.AsyncClient` has the same methods, to await. It runs the client in threads, so it never blocks the event loop.

```python
from noxerve.aio import AsyncClient

c = await AsyncClient.connect_unix("/run/jobs/worker.sock")
async with await c.lease("scheduler") as lease:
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

`tests/test_local.py` runs three workers of [`examples/local`](../../examples/local) in one group, each with its own socket: a call that sees this process from the kernel, a worker that admits another user and refuses this one, two Python processes that contend for the lease through two workers and through one, with the holder killed by `SIGKILL`, a client that stops asking and loses the lease, and a client that gives up waiting. It finds the worker in `$NOXERVE_LOCAL_BIN` or in the Cargo target directory.
