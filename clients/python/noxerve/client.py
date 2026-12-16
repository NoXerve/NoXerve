"""The client: calls a worker on this node over its Unix socket, and holds a
lease through it (protocol.md, sections 9.1, 9.3, 9.4 and 9.5.1).

A :class:`Client` runs one reader thread per connection, so its methods may
be called from several threads at once.
"""

from __future__ import annotations

import os
import queue
import threading
import time
from dataclasses import dataclass
from typing import Any, Iterator

from . import datatype
from .datatype import Index, Raw
from .errors import (
    CallFailed,
    ConnectionClosed,
    LeaseRefused,
    LeaseTimeout,
    NotHeld,
    ProtocolError,
    Refused,
)
from .fence import Token
from .keys import PeerKey, worker_id
from .link import UnixLink

#: The envelope version this library speaks (section 9.1).
VERSION = 0
#: How long a call waits for its result by default, in seconds.
CALL_DEADLINE = 10.0
# The number a client gives the one caller credential it presents.
_CREDENTIAL_NUMBER = 1
#: How much sooner than the worker's deadline a lease holder stops, by default.
MARGIN = 0.1
#: How often :meth:`Lease.held` asks the worker again, at most, by default.
POLL = 0.2


@dataclass(frozen=True)
class Callable:
    """A callable that a worker lent to this client, valid while the connection is open."""

    export: int
    owner: int
    local_id: int

    def __str__(self) -> str:
        return f"callable:{self.owner}/{self.local_id}"


@dataclass(frozen=True)
class Refusal:
    """Why the voters refused to grant a lease (section 7.5)."""

    kind: str
    holder: int | None = None
    successor: int | None = None
    version: int | None = None

    def __str__(self) -> str:
        if self.kind == "held":
            return f"held by worker {self.holder}"
        if self.kind == "reserved":
            return f"reserved for worker {self.successor}"
        if self.kind == "behind":
            return f"behind version {self.version}"
        return self.kind


@dataclass(frozen=True)
class Holder:
    """A holder of a lease, as the worker knows it."""

    worker: int
    token: Token
    #: Whether it holds the lease for this client.
    yours: bool


@dataclass(frozen=True)
class LeaseEvent:
    """News of a lease: ``held`` (this client holds it under ``token``), ``lost``
    (this client no longer holds the lease it held under ``token``) or ``holder``
    (``worker`` holds it under ``token``, for itself or for another client)."""

    kind: str
    token: Token
    worker: int | None = None


class _Waiter:
    __slots__ = ("event", "frame")

    def __init__(self):
        self.event = threading.Event()
        self.frame: dict | None = None


def _token(item: dict) -> Token:
    return Token(int(item["epoch"]), int(item["sequence"]))


def _refusal(item) -> Refusal:
    if isinstance(item, str):
        return Refusal(item)
    ((kind, fields),) = item.items()
    return Refusal(
        kind,
        holder=fields.get("holder"),
        successor=fields.get("successor"),
        version=fields.get("version"),
    )


def _one(frame: Any) -> tuple[str, Any]:
    if not isinstance(frame, dict) or len(frame) != 1:
        raise ProtocolError(f"not a frame: {frame!r}")
    ((kind, body),) = frame.items()
    return kind, body


class Client:
    """A connection to one worker of a service, on this node.

    >>> c = Client.connect_unix("/run/app/worker.sock", key_file="me.key")  # doctest: +SKIP
    >>> c.call("org.example.jobs", "jobs.whoami")                         # doctest: +SKIP
    """

    def __init__(
        self,
        link: UnixLink,
        credential: bytes = b"",
        detail: dict | None = None,
        call_credential: bytes | None = None,
    ):
        self._link = link
        self._lock = threading.Lock()
        # Held while a call frame is numbered and sent, so that the worker
        # reads a credential's bytes before any call that names its number.
        self._sending = threading.Lock()
        self._call_credential: bytes | None = bytes(call_credential) if call_credential else None
        self._call_credential_sent = False
        self._next = 0
        self._waiting: dict[int, _Waiter] = {}
        self._watches: dict[int, queue.Queue] = {}
        self._received: dict[int, int] = {}
        self._hello: dict | None = None
        self._hello_seen = threading.Event()
        self._error: Exception | None = None
        self._reader = threading.Thread(target=self._read, name="noxerve-reader", daemon=True)
        self._reader.start()
        hello: dict[str, Any] = {"version": VERSION}
        if credential:
            hello["credential"] = bytes(credential)
        if detail:
            hello["detail"] = {str(k): str(v) for k, v in detail.items()}
        self._send({"hello": hello})

    # ----- connecting ---------------------------------------------------------

    @classmethod
    def connect_unix(
        cls,
        path: str | os.PathLike,
        *,
        key: PeerKey | None = None,
        key_file: str | os.PathLike | None = None,
        peer: bytes | None = None,
        credential: bytes = b"",
        detail: dict | None = None,
        call_credential: bytes | None = None,
        timeout: float = 10.0,
    ) -> Client:
        """Connects to the worker listening on the Unix socket `path`.

        The client proves `key` (or the key in `key_file`, created there if
        missing; without either, a new key). With `peer`, the worker must
        prove that peer ID. `credential` and `detail` go in the hello, for
        the worker's admission decision; the worker also learns this
        process's user, group and process id from the kernel.
        `call_credential` is the caller credential that calls present, as
        with :meth:`present`.

        Raises :class:`~noxerve.errors.Refused` if the worker does not admit
        this client.
        """
        if key is None:
            key = PeerKey.load_or_create(key_file) if key_file is not None else PeerKey.generate()
        link = UnixLink.connect(path, key, peer, timeout)
        client = cls(link, credential, detail, call_credential)
        try:
            # The worker answers only once it has admitted the hello.
            client.functions(deadline=timeout)
        except BaseException:
            client.close()
            raise
        return client

    def __enter__(self) -> Client:
        return self

    def __exit__(self, *exc) -> None:
        self.close()

    @property
    def peer_id(self) -> bytes:
        """The worker's peer ID, as the link proved it."""
        return self._link.peer_id

    @property
    def worker(self) -> int:
        """The worker's id."""
        return worker_id(self._link.peer_id)

    @property
    def service(self) -> str | None:
        """The service the worker said it runs."""
        self._hello_seen.wait(1.0)
        return (self._hello or {}).get("service")

    def close(self) -> None:
        """Closes the connection. The worker gives up what it lent on it, and
        releases a lease it holds for this client."""
        self._link.close()
        self._reader.join(timeout=2.0)

    def present(self, credential: bytes | None) -> None:
        """Presents `credential`, a caller credential (protocol section 14),
        with the calls this client makes from now on; ``None`` to present
        none. Its bytes go with the next call, and later calls name it by
        number. The worker checks it before the function runs; a refusal
        raises :class:`~noxerve.errors.CallFailed` with ``denied``."""
        credential = bytes(credential) if credential else None
        with self._sending:
            if credential != self._call_credential:
                self._call_credential = credential
                self._call_credential_sent = False

    # ----- frames -------------------------------------------------------------

    def _send(self, frame: dict) -> None:
        if self._error is not None:
            raise self._error
        self._link.send(datatype.dumps(frame))

    def _new_id(self) -> int:
        with self._lock:
            self._next += 1
            return self._next

    def _read(self) -> None:
        error: Exception = ConnectionClosed("the worker closed the connection")
        try:
            while True:
                payload = self._link.recv()
                if payload is None:
                    break
                try:
                    kind, body = _one(datatype.loads(payload))
                except Exception as e:  # noqa: BLE001 - any decoding failure ends the link
                    error = ProtocolError(f"malformed frame: {e}")
                    break
                if kind == "hello":
                    if body.get("version") != VERSION:
                        error = ProtocolError(f"the worker speaks envelope version {body.get('version')}")
                        break
                    self._hello = body
                    self._hello_seen.set()
                elif kind == "refused":
                    error = Refused(str(body.get("reason")), str(body.get("message", "")))
                    break
                elif kind in ("reply", "local-lease-reply"):
                    with self._lock:
                        waiter = self._waiting.pop(body.get("id"), None)
                    if waiter is not None:
                        waiter.frame = {kind: body}
                        waiter.event.set()
                elif kind == "local-lease-event":
                    with self._lock:
                        q = self._watches.get(body.get("id"))
                    if q is not None:
                        event = body["event"]
                        if isinstance(event, dict) and "held" in event:
                            q.put(LeaseEvent("held", _token(event["held"])))
                        elif isinstance(event, dict) and "lost" in event:
                            q.put(LeaseEvent("lost", _token(event["lost"])))
                        elif isinstance(event, dict) and "holder" in event:
                            h = event["holder"]
                            q.put(LeaseEvent("holder", _token(h["token"]), int(h["worker"])))
                # Other frames are not for clients.
        except Exception as e:  # noqa: BLE001
            error = e if isinstance(e, (ConnectionClosed, ProtocolError)) else ConnectionClosed(str(e))
        self._error = error
        self._hello_seen.set()
        with self._lock:
            waiting = list(self._waiting.values())
            self._waiting.clear()
            watches = list(self._watches.values())
        for w in waiting:
            w.event.set()
        for q in watches:
            q.put(None)
        self._link.close()

    def _request(self, kind: str, body: dict, wait: float) -> tuple[str, dict]:
        """Sends a request and waits for its reply."""
        waiter = _Waiter()
        with self._lock:
            if self._error is not None:
                raise self._error
            self._waiting[body["id"]] = waiter
        try:
            with self._sending:
                fresh = False
                if kind == "call" and self._call_credential is not None:
                    body["credential-ref"] = _CREDENTIAL_NUMBER
                    if not self._call_credential_sent:
                        body["credential"] = self._call_credential
                        fresh = True
                try:
                    self._send({kind: body})
                except BaseException:
                    if fresh:
                        self._call_credential_sent = False
                    raise
                if fresh:
                    self._call_credential_sent = True
        except BaseException:
            with self._lock:
                self._waiting.pop(body["id"], None)
            raise
        if not waiter.event.wait(wait):
            with self._lock:
                self._waiting.pop(body["id"], None)
            raise CallFailed("timeout", f"no answer within {wait:.1f} s")
        if waiter.frame is None:
            raise self._error or ConnectionClosed("the connection closed")
        return _one(waiter.frame)

    @staticmethod
    def _result(body: dict):
        result = body.get("result")
        if not isinstance(result, dict) or len(result) != 1:
            raise ProtocolError(f"bad result: {result!r}")
        if "Err" in result:
            failure = result["Err"]
            raise CallFailed(str(failure.get("kind")), str(failure.get("message", "")))
        if "Ok" not in result:
            raise ProtocolError(f"bad result: {result!r}")
        return result["Ok"]

    # ----- calls --------------------------------------------------------------

    def _args(self, values) -> tuple[list[Raw], list[dict]]:
        """Encodes values, putting the callables they hold in one table."""
        table: list[Callable] = []

        def swap(v):
            if isinstance(v, Callable):
                if v not in table:
                    table.append(v)
                return Index(table.index(v))
            if isinstance(v, (list, tuple)):
                return [swap(x) for x in v]
            if isinstance(v, dict):
                return {k: swap(x) for k, x in v.items()}
            return v

        swapped = [swap(v) for v in values]
        raws = [Raw(datatype.encode(v, len(table))) for v in swapped]
        return raws, [{"returned": {"export": c.export}} for c in table]

    def _returned(self, returned: dict):
        table = []
        for desc in returned.get("callables") or []:
            lent = desc.get("lent") if isinstance(desc, dict) else None
            if lent is None:
                raise ProtocolError(f"a client cannot hold {desc!r}")
            c = Callable(int(lent["export"]), int(lent["owner"]), int(lent["local-id"]))
            with self._lock:
                self._received[c.export] = self._received.get(c.export, 0) + 1
            table.append(c)
        value = datatype.from_item(returned.get("value", "Null"), len(table))

        def swap(v):
            if isinstance(v, Index):
                return table[v.index]
            if isinstance(v, list):
                return [swap(x) for x in v]
            if isinstance(v, dict):
                return {k: swap(x) for k, x in v.items()}
            return v

        return swap(value)

    def call(
        self,
        service: str,
        function: str,
        args=(),
        *,
        key: bytes | None = None,
        idempotent: bool = False,
        deadline: float = CALL_DEADLINE,
    ):
        """Calls `function` of the service `service` with `args`, and returns
        its value.

        `function` is the name the worker answers to (``interface.function``
        for a hosted component). The worker must run `service`. With `key`,
        the call runs on the worker that placement picks for the key; with
        `idempotent`, the caller declares it safe to repeat. Raises
        :class:`~noxerve.errors.CallFailed` if the call fails.
        """
        if service != self.service:
            raise CallFailed("not-found", f"this worker runs {self.service}, not {service}")
        return self._call(function, args, key=key, idempotent=idempotent, deadline=deadline)

    def _call(
        self,
        function: str,
        args=(),
        *,
        key: bytes | None = None,
        idempotent: bool = False,
        deadline: float = CALL_DEADLINE,
    ):
        raws, callables = self._args(list(args))
        body: dict[str, Any] = {
            "id": self._new_id(),
            "function": function,
            "args": raws,
            "deadline-ms": int(deadline * 1000),
        }
        if callables:
            body["callables"] = callables
        if key is not None:
            body["key"] = bytes(key)
        if idempotent:
            body["idempotent"] = True
        _, reply = self._request("call", body, deadline + 2.0)
        return self._returned(self._result(reply))

    def invoke(self, callable: Callable, arg=None, *, deadline: float = CALL_DEADLINE):
        """Invokes a callable this client was lent, with one argument."""
        raws, callables = self._args([arg])
        body: dict[str, Any] = {
            "id": self._new_id(),
            "target": {"export": callable.export},
            "args": raws[0],
            "deadline-ms": int(deadline * 1000),
        }
        if callables:
            body["callables"] = callables
        _, reply = self._request("invoke", body, deadline + 2.0)
        return self._returned(self._result(reply))

    def release(self, callable: Callable) -> None:
        """Gives a lent callable back; it is invalid on this connection afterwards."""
        with self._lock:
            count = self._received.pop(callable.export, 0)
        if count:
            self._send({"release": {"export": callable.export, "count": count}})

    def functions(self, *, deadline: float = CALL_DEADLINE) -> list[str]:
        """The worker's functions, as ``interface.function``."""
        return list(self._call("functions", deadline=deadline))

    # ----- leases -------------------------------------------------------------

    def _lease_op(self, name: str, op, wait: float = CALL_DEADLINE):
        body = {"id": self._new_id(), "name": name, "op": op}
        _, reply = self._request("local-lease", body, wait + 2.0)
        return body["id"], self._result(reply)

    def lease(
        self,
        name: str,
        wait: float = 30.0,
        *,
        margin: float = MARGIN,
        poll: float = POLL,
    ) -> Lease:
        """Holds the lease `name` through the worker, waiting up to `wait`
        seconds; with a `wait` of 0, makes one attempt.

        Returns a :class:`Lease`, which releases the lease when it is used as
        a context manager and the block ends. Raises
        :class:`~noxerve.errors.LeaseRefused` if the voters refused the
        attempt, or :class:`~noxerve.errors.LeaseTimeout` if the lease was
        not granted in time.
        """
        sent = time.monotonic()
        try:
            _, answer = self._lease_op(
                name, {"acquire": {"wait-ms": int(wait * 1000)}}, max(wait, CALL_DEADLINE)
            )
        except CallFailed as e:
            if e.kind == "timeout":
                raise LeaseTimeout(e.message) from e
            raise
        if isinstance(answer, dict) and "refused" in answer:
            raise LeaseRefused(_refusal(answer["refused"]))
        if not (isinstance(answer, dict) and "held" in answer):
            raise LeaseTimeout(f"the lease {name} was not granted: {answer!r}")
        lease = Lease(self, name, margin, poll)
        lease._update(sent, answer["held"])
        return lease

    def holder(self, name: str) -> Holder | None:
        """The holder of the lease `name` that the worker knows of, if any."""
        _, answer = self._lease_op(name, "holder")
        h = answer.get("holder") if isinstance(answer, dict) else None
        if h is None:
            return None
        return Holder(int(h["worker"]), _token(h["token"]), bool(h.get("yours", False)))

    def watch(self, name: str) -> Watch:
        """A stream of :class:`LeaseEvent` for the lease `name`, from now on,
        while the connection is open."""
        q: queue.Queue = queue.Queue()
        body = {"id": self._new_id(), "name": name, "op": "watch"}
        with self._lock:
            self._watches[body["id"]] = q
        try:
            _, reply = self._request("local-lease", body, CALL_DEADLINE)
            self._result(reply)
        except BaseException:
            with self._lock:
                self._watches.pop(body["id"], None)
            raise
        return Watch(self, body["id"], q)


class Watch:
    """News of a lease, in the order the worker sent it. Iterate over it, or
    call :meth:`next` with a timeout."""

    def __init__(self, client: Client, id: int, q: queue.Queue):
        self._client = client
        self._id = id
        self._queue = q

    def next(self, timeout: float | None = None) -> LeaseEvent:
        """The next event; raises ``TimeoutError`` after `timeout` seconds, and
        :class:`~noxerve.errors.ConnectionClosed` once the connection closed."""
        try:
            event = self._queue.get(timeout=timeout)
        except queue.Empty as e:
            raise TimeoutError("no lease event in time") from e
        if event is None:
            self._queue.put(None)
            raise ConnectionClosed("the connection closed")
        return event

    def __iter__(self) -> Iterator[LeaseEvent]:
        while True:
            try:
                yield self.next()
            except ConnectionClosed:
                return

    def close(self) -> None:
        """Stops collecting events."""
        with self._client._lock:
            self._client._watches.pop(self._id, None)


class Lease:
    """A lease this client holds through the worker.

    The client keeps its own deadline on its monotonic clock: the time it sent
    the request that the worker last answered, plus the ``remaining`` time
    the worker reported, minus `margin`. The round trip and the margin come
    out of the time the worker allowed, never on top of it.
    :meth:`held` asks the worker again at most every `poll` seconds, which
    moves the deadline forward while the worker renews the lease. A client
    that stops asking loses the lease when the deadline the worker last told
    it runs out.
    """

    def __init__(self, client: Client, name: str, margin: float, poll: float):
        self._client = client
        self.name = name
        self.margin = margin
        self.poll = poll
        self.token: Token | None = None
        self._deadline = 0.0
        self._asked = 0.0
        self._ended = False

    def _update(self, sent: float, held: dict) -> None:
        token = _token(held["token"])
        remaining = int(held["remaining-us"]) / 1_000_000
        if self.token is not None and token != self.token:
            # Not the grant this object stands for.
            self._lose()
            return
        self.token = token
        self._deadline = sent + remaining - self.margin
        self._asked = sent

    def _lose(self) -> None:
        self._deadline = 0.0
        self._ended = True

    @property
    def deadline(self) -> float:
        """The time, on ``time.monotonic()``, at which this client must stop acting."""
        return self._deadline

    def remaining(self) -> float:
        """Seconds left before this client's own deadline, or 0."""
        return max(0.0, self._deadline - time.monotonic())

    def refresh(self) -> bool:
        """Asks the worker now; returns whether this client still holds the lease."""
        if self._ended:
            return False
        sent = time.monotonic()
        try:
            _, answer = self._client._lease_op(self.name, "held")
        except ConnectionClosed:
            self._lose()
            return False
        if isinstance(answer, dict) and "held" in answer:
            self._update(sent, answer["held"])
        else:
            self._lose()
        return time.monotonic() < self._deadline

    def held(self, refresh: bool = True) -> bool:
        """Whether this client may act under the lease now.

        False once its own deadline has passed, or once the worker said it no
        longer holds the lease. With `refresh`, asks the worker first if the
        last answer is older than `poll` seconds. Check it before every
        action, and send :attr:`token` with the action.
        """
        if self._ended:
            return False
        if refresh and time.monotonic() - self._asked >= self.poll:
            try:
                self.refresh()
            except CallFailed:
                pass
        return time.monotonic() < self._deadline

    def release(self) -> bool:
        """Stops acting and releases the lease, so that another contender need
        not wait for it to expire. Returns False if this client no longer
        held it."""
        if self._ended:
            return False
        self._lose()
        _, answer = self._client._lease_op(self.name, "release")
        return answer == "done"

    def handover(self, worker: int) -> None:
        """Stops acting and hands the lease over to worker `worker` of the same
        service, which takes it at once, for the client waiting there if any.
        Raises :class:`~noxerve.errors.NotHeld` if this client no longer held it."""
        if self._ended:
            raise NotHeld(f"this client no longer holds {self.name}")
        self._lose()
        _, answer = self._client._lease_op(self.name, {"handover": {"to": int(worker)}})
        if answer != "done":
            raise NotHeld(f"this client no longer held {self.name}")

    def watch(self) -> Watch:
        """A stream of news of this lease; see :meth:`Client.watch`."""
        return self._client.watch(self.name)

    def __enter__(self) -> Lease:
        return self

    def __exit__(self, *exc) -> None:
        if not self._ended:
            try:
                self.release()
            except (ConnectionClosed, CallFailed):
                pass
