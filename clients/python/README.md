# noxerve: the Python client library

A Python program on the same node as a worker of a NoXerve service connects to the worker's Unix socket, calls its functions, and has a hold through it. The worker learns who the program is from the kernel: its user, group and process id. The program is a **local client** ([concepts](../../docs/concepts.md)); it is not a worker and joins no group.

This client is today's code. In NoXerve's architecture every client language loads one WebAssembly client component through a WebAssembly runtime of its own, such as wasmtime-py, so that clients share one implementation; that component replaces this library ([roadmap](../../docs/roadmap.md#the-move-to-the-webassembly-library)).

Pure Python 3.10 or later. Dependencies: `cryptography` (Ed25519) and `cbor2` 5.8 or later (CBOR). Linux and macOS; Windows has no Unix sockets in today's Rust code.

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

`connect_unix` runs the link's handshake (protocol.md, section 4.3) with a peer key: the one in `key_file`, created there if missing, or `key=PeerKey(...)`, or a new key per connection. With `peer=`, the worker must prove that peer ID. `credential=` (an admission credential) and `detail=` go in the hello for the worker's admission decision. With `secret=`, the hello carries a proof that the program holds that secret, good on this connection only, and the worker must prove the same secret in turn; the secret itself is never sent. The worker lets the program in by a secret only if the secret grants `connect`. The hello carries envelope version 11 (section 9.1), and the client sends nothing else until the worker's hello has come, which the worker sends once it has admitted this program. It raises `Refused` if the worker does not admit this program, and `ProtocolError` if the worker speaks another envelope version.

A call can present a caller credential (protocol.md, section 14), such as one that NoxIdentity issued: pass `call_credential=` to `connect_unix`, or call `client.present(credential)` (`None` to present none). Its bytes cross the connection once; later calls name it by number. The worker checks it before the function runs, and refuses with `CallFailed` of kind `denied`.

```python
with Client.connect_unix("/run/app/worker.sock", call_credential=token) as c:
    c.call("org.example.jobs", "jobs.caller")   # the function sees who called
```

`call(service, function, args)` sends a call (section 9.3) and returns its value. The worker must run `service`. Values are `None`, `bool`, `int`, `float`, `str`, `bytes`, lists, dicts with text keys, and `Callable`s, the callables the worker lent to this connection, which `invoke` runs and `release` gives back. `key=` routes the call by placement. With `any=True` and no key, any worker of the service will do, and the worker this program is connected to may run the call on another one, which it chooses by load. `request=` is the call's request id of 16 bytes. Give the same one when sending the same call again, and the worker's routing repeats its choices for it; without one, the worker gives the call an id of its own. `idempotent=True` is a hint that the call is safe to repeat, and never decides a retry. A worker tries another worker only when the function's own law allows it, or when a worker refused the call, which ran nothing there. `deadline=` is how many seconds the call may take, 10 by default. It counts from the moment the call starts and covers the wait for the worker's hello as well as for the result, and the worker is told the time that is left of it. Every call has one, and `invoke`, `functions()`, `members()`, `describe()` and `close_session()` take it too. A failed call raises `CallFailed` with its `kind`: `not-found`, `unavailable`, `denied`, `invalid`, `timeout`, `failed` or `refused`. `unavailable` and `timeout` say that the call may or may not have run (`CallFailed.unknown`), unless the deadline passed before the request went out. `refused` is definite. Every worker the call went to refused to start it, as one at its limit does, so nothing of it ran or changed, and the program may send it again or report it. A call that one worker may have run before another refused it fails with `unavailable`.

`functions()`, `members()` and `describe()` call the names that NoXerve answers itself: the worker's functions, the workers of its view (each a dict of `worker`, `addrs`, `node`, `health` and `detail`, from which a client of a per-node service picks the worker on its own node), and the service's description. A function that returns a session returns the text `session:<n>`, which later calls pass to the session's methods; `close_session(session)` closes it, and closing the connection closes them all.

## Holds

A worker that lends a hold (`WorkerBuilder::lend` in today's Rust code, for a hold scoped to the node) holds it for one local client at a time:

```python
with c.hold("scheduler") as hold:   # waits until granted
    while hold.held():                # asks the worker: True while it has the hold for this program
        do_work(hold.token, hold.certificate)   # send both with every effect
```

- `c.hold(name)` waits until the worker has the hold for this program, or the connection closes.
- `c.hold(name, wait=0)` makes one attempt, which gets the hold if it is free. Otherwise it raises `HoldRefused` with the voters' reason, or `GivesWay` if the voters grant only a worker ranked before this one. Its answer is awaited for the default deadline of a request, 10 seconds.
- `c.hold(name, wait=s)` gives up `s` seconds after it asked. The wait covers the worker's hello and its answer.
- A program that gives up, the one attempt of `wait=0` included, raises `HoldTimeout` at once. If its request went out, the client sends `release` at once. If the worker answers the request it gave up on by saying it won the hold for this program, the client releases the hold at once. Requests that change a hold (`acquire`, `try`, `release` and `handover`) go out one at a time for each hold, each once the one before is answered, except the release that ends a request given up on; questions go out at once. The wait is the program's patience; nothing in the hold depends on it.
- `hold.held()` asks the worker whether this program still has the hold. `held(refresh=False)` answers from the worker's last answer, without asking.
- `hold.confirm()` has the worker ask a majority of the voters whether the epoch is still their newest and this worker's, and returns True once they answer yes, False if the hold was lost. Use it before an effect on a sink that cannot check epochs. It narrows the time in which a newer holder may exist unknown to the worker, and it cannot close it.
- `hold.token` is the hold's epoch, a `Token(epoch, 0)` with a newer epoch for every grant, and `hold.certificate` the certificate of its grant, the signed votes of a majority of the voters for that epoch and the lending worker. Send both with every effect, so that the receiver's `Fence` refuses a former holder's effects and any epoch nobody granted.
- `hold.release()` stops acting and releases the hold, and another contender is granted it at once; leaving the `with` block does the same. `hold.handover()` stops acting and hands it to the worker that NoXerve places next for it, which gives it to a client waiting there, or releases it if none waits or no other worker is known. The client does not choose the worker.
- `hold.watch()` and `c.watch(name)` stream `HoldEvent`s: `held` (with its certificate), `lost` and `holder`. `c.holder(name)` says who has it.
- `c.voters(name)` is the hold's `VoterSet`: the bytes that name its instance and the voters' public keys, which a sink pins. It raises `CallFailed` with kind `unavailable` while the worker does not know every voter's key yet.

**No clocks.** Whether this program has the hold is what the worker last answered; neither side reads a clock to decide it. The worker has the hold until a newer epoch supersedes it, which the voters grant only once membership declares the worker dead or the worker stops; then the worker stops, and says so to the program's next question. The rules are in [protocol.md, section 9.5.1](../../docs/protocol.md#951-holds-lent-to-local-clients-version-0-provisional).

**Tied to the process.** The worker releases the hold at once when the program's connection closes: when it closes it, and when its process dies, since the system then closes its socket. A program that stays connected keeps the hold, also when it asks nothing for a while.

**Receivers.** `Fence` is the receiving side of a holder's effects. It pins the voters, got through a channel the sink trusts, and checks every certificate with Ed25519 under the strict rules of protocol.md, section 2.1:

```python
from noxerve import Fence, Stale, Duplicate, Uncertified, Equivocation

fence = Fence(voters)                              # c.voters(name), pinned once
fence.raise_to(token, certificate)                 # a new holder raises the fence before it reads
fence.accept(token, certificate, effect_id)        # raises Stale, Duplicate or Uncertified
```

A second valid certificate for an epoch the fence took, naming another holder, raises `Equivocation` with the keys of the voters that signed both; `fence.liars` keeps them. If the hold moved to other voters, its certificate brings the signed moves with it: the fence checks each from the set it is at, and then takes certificates of the new set (`fence.workers`). `SinkFence` fences by the epoch alone, for a sink that cannot check signatures: it trusts whoever can reach it.

## asyncio

`noxerve.aio.AsyncClient` runs the client in threads, so it never blocks the event loop. Its methods to await are `call`, `functions`, `members`, `describe` and `close_session`, with the same `deadline=`, and `hold`, `holder`, `voters` and `watch`; `present` is the client's own. It has no `invoke`, and no `release` of a lent callable. For those, run the methods of the client underneath, `AsyncClient.client`, in a thread.

```python
from noxerve.aio import AsyncClient

c = await AsyncClient.connect_unix("/run/jobs/worker.sock")
async with await c.hold("scheduler") as hold:
    while await hold.held():
        await do_work(hold.token)
```

## Tests

The tests of `test_local.py` start workers of the Rust workspace, which needs Rust 1.97 or later.

```sh
python -m venv .venv && .venv/bin/pip install -e './clients/python[test]'
cargo build -p noxerve-example-local
.venv/bin/pytest clients/python
```

`tests/test_vectors.py` checks the library against the protocol's test vectors, the same files the Rust tests check: peer IDs, frames and the Unix handshake byte for byte (`spec/vectors/net.json`), NoxDataType payloads (`spec/vectors/datatype.json`), and from `spec/vectors/state.json` the frames between a worker and a client byte for byte (the client's hello, its calls and invocations, its requests about a lent hold with their answers and news, and a refusal) with the proof of a shared secret. `tests/test_hold_vectors.py` checks certificates and the sink's fence against `spec/vectors/hold.json`. The one difference from the reference decoder's leniency (section 5.4) is that a map with a duplicate key is refused.

`tests/test_cbor.py` checks the library's CBOR. The library writes frames with cbor2 and reads CBOR with a decoder of its own, so that it reads the same under every cbor2 release it supports; the tests pin the bytes of frames, and how items and floats are read, NaNs bit for bit. CI runs the tests with cbor2 5.8 and with the newest release.

`tests/test_local.py` runs three workers of [`examples/local`](../../examples/local) in one group, each with its own socket: a call that sees this process from the kernel, a worker that admits another user and refuses this one, two Python processes that contend for the hold through two workers and through one, with the holder killed by `SIGKILL`, a client that asks nothing and keeps the hold, and a client that gives up waiting. It finds the worker in `$NOXERVE_LOCAL_BIN` or in the Cargo target directory.
