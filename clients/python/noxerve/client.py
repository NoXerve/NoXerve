"""The client: calls a worker on this node over its Unix socket, and holds a
hold through it (protocol.md, sections 9.1, 9.3, 9.4 and 9.5.1).

A :class:`Client` runs one reader thread per connection, so its methods may
be called from several threads at once.
"""

from __future__ import annotations

import hashlib
import hmac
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
    GivesWay,
    HoldRefused,
    HoldTimeout,
    NotHeld,
    NoxerveError,
    ProtocolError,
    Refused,
)
from .fence import Certificate, Token, VoterSet
from .keys import PeerKey, worker_id
from .link import UnixLink

#: The envelope version this library speaks (section 9.1).
VERSION = 11
#: The label a link exports the proof of a shared secret under (section 9.7).
PROOF_LABEL = b"EXPORTER-noxerve hello proof"
#: The labels of the two sides of a link in a proof: the side that opened
#: it, as a client does, and the side that accepted it.
DIAL = b"dial"
ACCEPT = b"accept"
#: The fewest bytes a shared secret has.
MIN_SECRET = 16
#: How long a call waits for its result by default, in seconds.
CALL_DEADLINE = 10.0
# The number a client gives the one caller credential it presents.
_CREDENTIAL_NUMBER = 1
#: The bytes of a request id (section 9.3).
REQUEST_ID = 16
# The fields of the requests a client sends, in the order of the tables of
# sections 9.3, 9.4 and 9.5.1, in which the reference implementation writes
# them.
_FIELDS = {
    "call": (
        "id",
        "function",
        "args",
        "callables",
        "key",
        "deadline-ms",
        "idempotent",
        "any",
        "credential",
        "credential-ref",
        "request",
    ),
    "invoke": ("id", "target", "args", "callables", "deadline-ms", "request"),
    "local-hold": ("id", "name", "op"),
}


def hello(credential: bytes = b"", proof: bytes | None = None, detail: dict | None = None) -> dict:
    """The hello a client sends as its first frame (section 9.1), with the
    fields of a client only. The detail's keys are in ascending order, as
    the reference implementation writes them."""
    body: dict[str, Any] = {"version": VERSION}
    if credential:
        body["credential"] = bytes(credential)
    if proof:
        body["proof"] = bytes(proof)
    if detail:
        body["detail"] = dict(sorted((str(k), str(v)) for k, v in detail.items()))
    return {"hello": body}


def _ordered(kind: str, body: dict) -> dict:
    return {k: body[k] for k in _FIELDS[kind] if k in body}


# The clock that deadlines are read on.
_clock = time.monotonic


def _until(deadline: float | None) -> float | None:
    """The instant `deadline` seconds from now; None for no deadline."""
    return None if deadline is None else _clock() + deadline


def _left(end: float | None) -> float | None:
    """The seconds left until `end`, at least 0; None for no deadline."""
    return None if end is None else max(0.0, end - _clock())


def _wait(event: threading.Event, end: float | None) -> bool:
    """Waits for `event` until the instant `end`, or with None until it is
    set. Every wait of the client goes through here, so each ends on an
    event or on a deadline its caller gave."""
    return event.wait(_left(end))


def _call_until(deadline: float) -> float:
    """The instant a call's deadline passes. Every call has one."""
    if deadline is None:
        raise ValueError("a call needs a deadline, in seconds")
    return _clock() + deadline


def _not_sent() -> CallFailed:
    return CallFailed("timeout", "the deadline passed before the request went out")


def _request_id(request: bytes | None) -> None:
    if request is not None and len(request) != REQUEST_ID:
        raise ValueError(f"a request id has {REQUEST_ID} bytes, not {len(request)}")


def proof(secret: bytes, exporter: bytes, side: bytes, prover: bytes) -> bytes:
    """The proof that the peer `prover`, on `side` (:data:`DIAL` or
    :data:`ACCEPT`) of a link that exports `exporter` under
    :data:`PROOF_LABEL`, holds `secret` (section 9.7)."""
    return hmac.new(secret, exporter + side + prover, hashlib.sha256).digest()


def _shared_secret(secret: bytes | None) -> bytes | None:
    if secret is None:
        return None
    secret = bytes(secret)
    if len(secret) < MIN_SECRET:
        raise ValueError(f"a shared secret has at least {MIN_SECRET} bytes, drawn at random")
    return secret


def _varint(data: bytes, pos: int) -> tuple[int, int] | None:
    value, shift = 0, 0
    while pos < len(data) and shift < 64:
        byte = data[pos]
        pos += 1
        value |= (byte & 0x7F) << shift
        if byte < 0x80:
            return value, pos
        shift += 7
    return None


def _is_credential(data: bytes) -> bool:
    """Whether `data` has the form of an admission credential (section 14):
    a Biscuit token, whose top-level fields are an optional root key id
    (1), the authority block (2), more blocks (3) and the proof (4). Only
    the form: the worker checks the rest."""
    pos, numbers = 0, []
    while pos < len(data):
        tag = _varint(data, pos)
        if tag is None:
            return False
        (key, pos), number = tag, tag[0] >> 3
        if (number, key & 7) == (1, 0):
            read = _varint(data, pos)
        elif number in (2, 3, 4) and key & 7 == 2:
            read = _varint(data, pos)
            if read is not None:
                read = (0, read[1] + read[0])
        else:
            return False
        if read is None or read[1] > len(data):
            return False
        pos = read[1]
        numbers.append(number)
    return numbers.count(1) <= 1 and numbers.count(2) == 1 and numbers.count(4) == 1


def _admission_credential(credential: bytes) -> bytes:
    credential = bytes(credential)
    if credential and not _is_credential(credential):
        raise ValueError(
            "the credential is no admission credential: a shared secret goes in `secret`, "
            "and never in a hello"
        )
    return credential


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
    """Why the voters refused to grant a hold (section 7.5): ``recovering``,
    ``behind`` (with ``version``), ``held`` (with ``holder``), ``stale``,
    ``superseded``, ``no-path``, ``named`` (with ``holder``, the better-ranked
    worker the voter waits for) or ``dead`` (the voter takes the lifetime
    that asked for over)."""

    kind: str
    holder: int | None = None
    version: int | None = None

    def __str__(self) -> str:
        if self.kind == "held":
            return f"held by worker {self.holder}"
        if self.kind == "named":
            return f"worker {self.holder} is named"
        if self.kind == "behind":
            return f"behind version {self.version}"
        return self.kind


@dataclass(frozen=True)
class Holder:
    """A holder of a hold, as the worker knows it."""

    worker: int
    token: Token
    #: Whether it has the hold for this client.
    yours: bool


@dataclass(frozen=True)
class HoldEvent:
    """News of a hold: ``held`` (this client holds it under ``token``, granted
    with ``certificate``), ``lost`` (this client no longer has the hold it
    held under ``token``) or ``holder`` (``worker`` holds it under ``token``,
    for itself or for another client)."""

    kind: str
    token: Token
    worker: int | None = None
    certificate: Certificate | None = None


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
    return Refusal(kind, holder=fields.get("holder"), version=fields.get("version"))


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
        secret: bytes | None = None,
        key: PeerKey | None = None,
    ):
        self._link = link
        self._secret = _shared_secret(secret)
        credential = _admission_credential(credential)
        self._lock = threading.Lock()
        # Held while a call frame is numbered and sent, so that the worker
        # reads a credential's bytes before any call that names its number.
        self._sending = threading.Lock()
        self._call_credential: bytes | None = bytes(call_credential) if call_credential else None
        self._call_credential_sent = False
        self._next = 0
        self._waiting: dict[int, _Waiter] = {}
        # The requests about each hold that the worker has not answered yet,
        # by name and id, and the name of each by id. A request about a
        # hold goes out only once every earlier one about it is answered.
        self._open: dict[str, dict[int, threading.Event]] = {}
        self._open_names: dict[int, str] = {}
        self._ended = threading.Event()
        self._watches: dict[int, queue.Queue] = {}
        self._received: dict[int, int] = {}
        self._hello: dict | None = None
        self._hello_seen = threading.Event()
        self._error: Exception | None = None
        self._reader = threading.Thread(target=self._read, name="noxerve-reader", daemon=True)
        self._reader.start()
        shown = None
        if self._secret is not None:
            if key is None:
                raise ValueError("proving a shared secret needs the client's peer key")
            shown = proof(self._secret, link.export(PROOF_LABEL), DIAL, key.peer_id)
        self._send(hello(credential, shown, detail))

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
        secret: bytes | None = None,
        timeout: float = 10.0,
    ) -> Client:
        """Connects to the worker listening on the Unix socket `path`.

        The client proves `key` (or the key in `key_file`, created there if
        missing; without either, a new key). With `peer`, the worker must
        prove that peer ID. `credential` (an admission credential, section
        14.8) and `detail` go in the hello, for the worker's admission
        decision; the worker also learns this process's user, group and
        process id from the kernel. With `secret`, the secret the worker's
        group shares, the hello carries a proof that this client holds it,
        good on this connection only, and the worker must prove it in turn:
        the secret itself is never sent.
        `call_credential` is the caller credential that calls present, as
        with :meth:`present`.

        Raises :class:`~noxerve.errors.Refused` if the worker does not admit
        this client.
        """
        # Nothing goes out with a credential or secret that cannot be used.
        _admission_credential(credential)
        _shared_secret(secret)
        if key is None:
            key = PeerKey.load_or_create(key_file) if key_file is not None else PeerKey.generate()
        link = UnixLink.connect(path, key, peer, timeout)
        try:
            client = cls(link, credential, detail, call_credential, secret, key)
        except BaseException:
            link.close()
            raise
        try:
            # The worker says hello once it has admitted this client.
            client._admitted(timeout)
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
        """The service the worker said it runs, once it has said hello."""
        return (self._hello or {}).get("service")

    def close(self) -> None:
        """Closes the connection. The worker gives up what it lent on it, and
        releases a hold it holds for this client."""
        self._link.close()
        # Closing the link ends the reader's wait for the next frame.
        _wait(self._ended, None)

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
        try:
            self._link.send(datatype.dumps(frame))
        except ConnectionClosed:
            # A worker that refuses this client closes the connection only
            # once this end has the refusal (protocol.md, section 9.7): the
            # reader reads what is left, and a refusal there is the answer.
            _wait(self._ended, None)
            if isinstance(self._error, Refused):
                raise self._error from None
            raise

    def _new_id(self) -> int:
        with self._lock:
            self._next += 1
            return self._next

    def _said_hello(self, end: float | None) -> None:
        """Waits for the worker's hello. The end that opened the link sends
        nothing but its hello until the other end's has come (section 9.1),
        and the hello names the worker's service. The hello, the end of the
        connection or the request's deadline `end` ends the wait."""
        if not _wait(self._hello_seen, end):
            raise _not_sent()
        if self._hello is None:
            raise self._error or ConnectionClosed("the worker closed the connection")

    def _admitted(self, timeout: float) -> None:
        """Waits for the worker's hello, which comes once it has admitted
        this client, and with a shared secret checks that the worker proved
        it."""
        if not _wait(self._hello_seen, _until(timeout)):
            raise ProtocolError("the worker did not say hello")
        if self._hello is None:
            raise self._error or ConnectionClosed("the worker closed the connection")
        if self._secret is None:
            return
        expected = proof(self._secret, self._link.export(PROOF_LABEL), ACCEPT, self._link.peer_id)
        if not hmac.compare_digest(expected, bytes(self._hello.get("proof", b""))):
            raise ProtocolError("the worker did not prove that it holds the shared secret")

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
                elif kind in ("reply", "local-hold-reply"):
                    with self._lock:
                        waiter = self._waiting.pop(body.get("id"), None)
                        if kind == "local-hold-reply":
                            self._answered(body.get("id"))
                    if waiter is not None:
                        waiter.frame = {kind: body}
                        waiter.event.set()
                elif kind == "local-hold-event":
                    with self._lock:
                        q = self._watches.get(body.get("id"))
                    if q is not None:
                        event = body["event"]
                        if isinstance(event, dict) and "held" in event:
                            held = event["held"]
                            q.put(
                                HoldEvent(
                                    "held",
                                    _token(held["token"]),
                                    certificate=Certificate.from_wire(held["certificate"]),
                                )
                            )
                        elif isinstance(event, dict) and "lost" in event:
                            q.put(HoldEvent("lost", _token(event["lost"])))
                        elif isinstance(event, dict) and "holder" in event:
                            h = event["holder"]
                            q.put(HoldEvent("holder", _token(h["token"]), int(h["worker"])))
                # Other frames are not for clients.
        except Exception as e:  # noqa: BLE001
            error = e if isinstance(e, (ConnectionClosed, ProtocolError)) else ConnectionClosed(str(e))
        self._error = error
        self._hello_seen.set()
        with self._lock:
            waiting = list(self._waiting.values())
            self._waiting.clear()
            watches = list(self._watches.values())
            for id in list(self._open_names):
                self._answered(id)
        for w in waiting:
            w.event.set()
        for q in watches:
            q.put(None)
        self._link.close()
        self._ended.set()

    def _answered(self, id) -> None:
        """Marks the request about a hold `id` answered, or over with the
        connection. Called with the lock held."""
        name = self._open_names.pop(id, None)
        if name is None:
            return
        requests = self._open[name]
        requests.pop(id).set()
        if not requests:
            del self._open[name]

    def _claim(self, name: str, id: int, end: float | None, ends_earlier: bool = False) -> None:
        """Waits until no earlier request of this client about the hold
        `name` is unanswered, then counts request `id` as open. A worker
        need not apply two requests of one connection in the order it read
        them, so a client sends one request about a hold at a time. A
        release that ends this client's own wait (`ends_earlier`) goes at
        once, as it is that wait's end. Only the answers, the end of the
        connection or the deadline `end` end the wait."""
        while True:
            with self._lock:
                if self._error is not None:
                    raise self._error
                earlier = list(self._open.get(name, {}).values())
                if ends_earlier or not earlier:
                    self._open.setdefault(name, {})[id] = threading.Event()
                    self._open_names[id] = name
                    return
            if not _wait(earlier[0], end):
                raise _not_sent()

    def _request(self, kind: str, body: dict, end: float | None, give_up=None) -> tuple[str, dict]:
        """Sends a request and waits for its reply, until the instant `end`
        or, with None, until it comes or the connection closes. One deadline
        covers the wait for the worker's hello, for the answers to earlier
        requests about the same hold, and for the reply. If the deadline
        passes once the request went out, `give_up` is called before the
        timeout is raised."""
        self._said_hello(end)
        name = body["name"] if kind == "local-hold" else None
        if name is not None:
            self._claim(name, body["id"], end)
        waiter = _Waiter()
        with self._lock:
            if self._error is None:
                self._waiting[body["id"]] = waiter
            error = self._error
        try:
            if error is not None:
                raise error
            self._post(kind, body, end)
        except BaseException:
            with self._lock:
                self._waiting.pop(body["id"], None)
                self._answered(body["id"])
            raise
        if not _wait(waiter.event, end):
            with self._lock:
                self._waiting.pop(body["id"], None)
            if give_up is not None:
                give_up()
            raise CallFailed("timeout", "no answer before the deadline")
        if waiter.frame is None:
            raise self._error or ConnectionClosed("the connection closed")
        return _one(waiter.frame)

    def _post(self, kind: str, body: dict, end: float | None) -> None:
        """Sends a request, with the caller credential if it is a call.
        Nothing goes out once the deadline `end` has passed, whatever the
        request. A call is told the time that is left of it as
        ``deadline-ms``, read as it goes out."""
        with self._sending:
            left = _left(end)
            if left is not None:
                ms = int(left * 1000)
                if ms == 0:
                    raise _not_sent()
                if "deadline-ms" in _FIELDS[kind]:
                    body["deadline-ms"] = ms
            fresh = False
            if kind == "call" and self._call_credential is not None:
                body["credential-ref"] = _CREDENTIAL_NUMBER
                if not self._call_credential_sent:
                    body["credential"] = self._call_credential
                    fresh = True
            try:
                self._send({kind: _ordered(kind, body)})
            except BaseException:
                if fresh:
                    self._call_credential_sent = False
                raise
            if fresh:
                self._call_credential_sent = True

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
        any: bool = False,
        request: bytes | None = None,
        deadline: float = CALL_DEADLINE,
    ):
        """Calls `function` of the service `service` with `args`, and returns
        its value.

        `function` is the name the worker answers to (``interface.function``
        for a hosted component). The worker must run `service`. With `key`,
        the call runs on the worker that placement picks for the key. With
        `any` and no `key`, any worker of the service will do, and the
        worker this client is connected to may run the call on another one,
        which it chooses by load. `idempotent` is a hint that the call is
        safe to repeat, and never decides a retry. A worker tries another
        worker only when the function's own law allows it. `request` is the
        call's request id of 16 bytes. Give the same one when sending the same
        call again, so that the worker's routing repeats its choices for it;
        without one, the worker gives the call an id of its own.

        `deadline`, in seconds, counts from the moment the call starts. It
        covers the wait for the worker's hello as well as for the result,
        and the worker is told the time that is left of it. Raises
        :class:`~noxerve.errors.CallFailed` if the call fails, with
        ``timeout`` once the deadline passed.
        """
        end = _call_until(deadline)
        _request_id(request)
        self._said_hello(end)
        if service != self.service:
            raise CallFailed("not-found", f"this worker runs {self.service}, not {service}")
        return self._call(
            function, args, key=key, idempotent=idempotent, any=any, request=request, end=end
        )

    def _call(
        self,
        function: str,
        args=(),
        *,
        key: bytes | None = None,
        idempotent: bool = False,
        any: bool = False,
        request: bytes | None = None,
        end: float,
    ):
        # `end` is the instant the call's deadline passes.
        _request_id(request)
        raws, callables = self._args(list(args))
        body: dict[str, Any] = {"id": self._new_id(), "function": function, "args": raws}
        if callables:
            body["callables"] = callables
        if key is not None:
            body["key"] = bytes(key)
        if idempotent:
            body["idempotent"] = True
        if any:
            body["any"] = True
        if request is not None:
            body["request"] = bytes(request)
        _, reply = self._request("call", body, end)
        return self._returned(self._result(reply))

    def invoke(self, callable: Callable, arg=None, *, deadline: float = CALL_DEADLINE):
        """Invokes a callable this client was lent, with one argument.
        `deadline` is as for :meth:`call`."""
        end = _call_until(deadline)
        raws, callables = self._args([arg])
        body: dict[str, Any] = {
            "id": self._new_id(),
            "target": {"export": callable.export},
            "args": raws[0],
        }
        if callables:
            body["callables"] = callables
        _, reply = self._request("invoke", body, end)
        return self._returned(self._result(reply))

    def release(self, callable: Callable) -> None:
        """Gives a lent callable back; it is invalid on this connection afterwards."""
        with self._lock:
            count = self._received.pop(callable.export, 0)
        if count:
            self._send({"release": {"export": callable.export, "count": count}})

    def functions(self, *, deadline: float = CALL_DEADLINE) -> list[str]:
        """The worker's functions, as ``interface.function``."""
        return list(self._call("functions", end=_call_until(deadline)))

    def members(self, *, deadline: float = CALL_DEADLINE) -> list[dict]:
        """The workers of the worker's view, itself included, in the view's
        order (section 9.3). Each is a dict of ``worker``, ``addrs`` (the
        worker address first), ``node`` (None when its host did not name
        it), ``health`` (``serving``, ``degraded`` or ``draining``) and
        ``detail``. A client of a per-node service picks the worker on its
        own node from it."""
        return list(self._call("members", end=_call_until(deadline)))

    def describe(self, *, deadline: float = CALL_DEADLINE):
        """The service's description as a value, which says what the service
        exports, with types and laws (section 9.9)."""
        return self._call("describe", end=_call_until(deadline))

    def close_session(self, session: str, *, deadline: float = CALL_DEADLINE) -> None:
        """Closes the session ``session:<n>`` that this connection opened.
        The worker also closes every session of a connection when the
        connection closes. Raises :class:`~noxerve.errors.CallFailed` with
        ``not-found`` if the connection holds no such session."""
        self._call("drop-session", [str(session)], end=_call_until(deadline))

    # ----- holds -------------------------------------------------------------

    def _hold_op(self, name: str, op, deadline: float | None = CALL_DEADLINE):
        """Asks the worker `op` about the hold `name`, and returns the
        request's id and the answer. `deadline`, in seconds from now, covers
        the wait for the worker's hello and for the answer; with None, the
        answer or the end of the connection ends the wait. A request that
        may win the hold for this client, given up at its deadline, is
        released (:meth:`_give_up`)."""
        end = _until(deadline)
        body = {"id": self._new_id(), "name": name, "op": op}
        give_up = (lambda: self._give_up(name)) if op in ("acquire", "try") else None
        _, reply = self._request("local-hold", body, end, give_up)
        return body["id"], self._result(reply)

    def _give_up(self, name: str) -> None:
        """Tells the worker that this client waits no longer for the hold
        `name`, after a request for it went out (section 9.5.1, client
        rules). The worker stops contending for it, and releases the hold if
        it won it meanwhile. The caller does not wait for the answer, but
        the release counts as open until it comes, and the next request
        about the hold goes out only after the answers to both. Nothing it meets
        is raised, as the caller raises its own timeout. A connection that
        closes ends the lending all the same."""
        id = self._new_id()
        try:
            self._claim(name, id, None, ends_earlier=True)
        except (NoxerveError, OSError):
            return
        try:
            self._post("local-hold", {"id": id, "name": name, "op": "release"}, None)
        except (NoxerveError, OSError):
            with self._lock:
                self._answered(id)

    def hold(self, name: str, wait: float | None = None) -> Hold:
        """Has the hold `name` through the worker.

        With `wait` None, the worker contends until it has the hold for
        this client, and a holder on a worker that ranks later gives way.
        Only the answer, or the end of the connection, ends that wait.
        With a `wait` of 0, it makes one attempt, which gets the hold if it
        is free; no holder gives way to it. Its answer is awaited for the
        default deadline of a request. With another `wait`, this client
        gives up that many seconds after it asked. The one wait covers the
        worker's hello, the answers to this client's earlier requests about
        the hold, and the answer. A client that gives up after its request
        went out, the try's included, sends ``release``, which ends the
        worker's contending for it or the hold it won meanwhile. It raises
        :class:`~noxerve.errors.HoldTimeout` at once, and its next request
        about the hold goes out once the release is answered. The wait is
        this client's patience; nothing in the hold depends on it.

        Returns a :class:`Hold`, which releases the hold when it is used as
        a context manager and the block ends. Raises
        :class:`~noxerve.errors.HoldRefused` if the voters refused the one
        attempt, :class:`~noxerve.errors.GivesWay` if they grant only a
        worker ranked before this client's, which wants the hold, and
        :class:`~noxerve.errors.NotHeld` if the hold was not granted.
        """
        op, deadline = ("try", CALL_DEADLINE) if wait == 0 else ("acquire", wait)
        try:
            _, answer = self._hold_op(name, op, deadline)
        except CallFailed as e:
            if e.kind != "timeout":
                raise
            raise HoldTimeout(f"the hold {name} was not granted before the client gave up") from e
        if isinstance(answer, dict) and "refused" in answer:
            raise HoldRefused(_refusal(answer["refused"]))
        if answer == "gives-way":
            raise GivesWay(f"a worker ranked before this one wants the hold {name}")
        if not (isinstance(answer, dict) and "held" in answer):
            raise NotHeld(f"the hold {name} was not granted: {answer!r}")
        held = answer["held"]
        return Hold(self, name, _token(held["token"]), Certificate.from_wire(held["certificate"]))

    def voters(self, name: str) -> VoterSet:
        """The pinned voters of the hold `name`, by key, for a sink to check
        certificates with (:class:`~noxerve.fence.Fence`). Raises
        :class:`~noxerve.errors.CallFailed` with kind ``unavailable`` while
        the worker does not know every voter's key yet."""
        _, answer = self._hold_op(name, "voters")
        v = answer.get("voters") if isinstance(answer, dict) else None
        if v is None:
            raise ProtocolError(f"not a voter set: {answer!r}")
        return VoterSet.of(v["instance"], v["keys"])

    def holder(self, name: str) -> Holder | None:
        """The holder of the hold `name` that the worker knows of, if any."""
        _, answer = self._hold_op(name, "holder")
        h = answer.get("holder") if isinstance(answer, dict) else None
        if h is None:
            return None
        return Holder(int(h["worker"]), _token(h["token"]), bool(h.get("yours", False)))

    def watch(self, name: str) -> Watch:
        """A stream of :class:`HoldEvent` for the hold `name`, from now on,
        while the connection is open."""
        q: queue.Queue = queue.Queue()
        body = {"id": self._new_id(), "name": name, "op": "watch"}
        with self._lock:
            self._watches[body["id"]] = q
        try:
            _, reply = self._request("local-hold", body, _until(CALL_DEADLINE))
            self._result(reply)
        except BaseException:
            with self._lock:
                self._watches.pop(body["id"], None)
            raise
        return Watch(self, body["id"], q)


class Watch:
    """News of a hold, in the order the worker sent it. Iterate over it, or
    call :meth:`next` with a timeout."""

    def __init__(self, client: Client, id: int, q: queue.Queue):
        self._client = client
        self._id = id
        self._queue = q

    def next(self, timeout: float | None = None) -> HoldEvent:
        """The next event; raises ``TimeoutError`` after `timeout` seconds, and
        :class:`~noxerve.errors.ConnectionClosed` once the connection closed."""
        try:
            event = self._queue.get(timeout=timeout)
        except queue.Empty as e:
            raise TimeoutError("no hold event in time") from e
        if event is None:
            self._queue.put(None)
            raise ConnectionClosed("the connection closed")
        return event

    def __iter__(self) -> Iterator[HoldEvent]:
        while True:
            try:
                yield self.next()
            except ConnectionClosed:
                return

    def close(self) -> None:
        """Stops collecting events."""
        with self._client._lock:
            self._client._watches.pop(self._id, None)


class Hold:
    """A hold this client holds through the worker, under :attr:`token`.

    The worker has the hold for this client while the client stays
    connected, also when it asks nothing. No count of rounds ends a
    lending, and a question (:meth:`held`, :meth:`confirm`) changes nothing
    about it. No clock decides whether the client holds it: the worker's
    answer does. Send :attr:`token` and :attr:`certificate`
    with every action, to a sink that fences by them
    (:class:`~noxerve.fence.Fence`, which checks the certificate against
    the voters it pinned, or :class:`~noxerve.fence.SinkFence`, which
    trusts the token): a newer holder may exist that the worker has not
    heard of yet, and only the sink's fence refuses the former holder's
    actions.
    """

    def __init__(self, client: Client, name: str, token: Token, certificate: Certificate):
        self._client = client
        self.name = name
        self.token: Token | None = token
        #: The certificate of the grant: the signed votes of a majority of
        #: the voters for :attr:`token` and the worker that holds it.
        self.certificate = certificate
        self._ended = False

    def _answer(self, answer) -> bool:
        held = answer.get("held") if isinstance(answer, dict) else None
        if held is not None and _token(held["token"]) == self.token:
            return True
        self._ended = True
        return False

    def _ask(self, op: str) -> bool:
        if self._ended:
            return False
        # A confirm waits for a majority of the voters, however long.
        deadline = None if op == "confirm" else CALL_DEADLINE
        try:
            _, answer = self._client._hold_op(self.name, op, deadline)
        except ConnectionClosed:
            self._ended = True
            return False
        return self._answer(answer)

    def held(self, refresh: bool = True) -> bool:
        """Whether this client still has the hold, as the worker says.

        With `refresh`, asks the worker; without, answers from what the worker last said. Check it before
        every action, and send :attr:`token` with the action.
        """
        if not refresh:
            return not self._ended
        return self._ask("held")

    def confirm(self) -> bool:
        """Asks the worker to have a majority of the voters confirm that
        :attr:`token` is still their newest and this worker's; True once
        they did, False if the hold was lost. It narrows, before an action
        on a sink that cannot check tokens, the time in which a newer holder
        may exist unknown to the worker; it cannot close it. It waits until
        a majority answers."""
        return self._ask("confirm")

    def release(self) -> bool:
        """Stops acting and releases the hold, so that another contender is
        granted it at once. Returns False if this client no longer held it."""
        if self._ended:
            return False
        self._ended = True
        _, answer = self._client._hold_op(self.name, "release")
        return answer == "done"

    def handover(self) -> None:
        """Stops acting and hands the hold over to the worker the runtime
        library places next for it, which takes it at once, for the client
        waiting there if any; with no other worker known, releases it. The
        client does not choose the worker.
        Raises :class:`~noxerve.errors.NotHeld` if this client no longer held it."""
        if self._ended:
            raise NotHeld(f"this client no longer holds {self.name}")
        self._ended = True
        _, answer = self._client._hold_op(self.name, "handover")
        if answer != "done":
            raise NotHeld(f"this client no longer held {self.name}")

    def watch(self) -> Watch:
        """A stream of news of this hold; see :meth:`Client.watch`."""
        return self._client.watch(self.name)

    def __enter__(self) -> Hold:
        return self

    def __exit__(self, *exc) -> None:
        if not self._ended:
            try:
                self.release()
            except (ConnectionClosed, CallFailed):
                pass
