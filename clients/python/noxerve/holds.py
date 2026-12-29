"""A hold that a client has through the worker, and the news of it
(protocol.md, section 9.5.1). :class:`~noxerve.client.Client` asks the
worker; these are what it answers with."""

from __future__ import annotations

import queue
from dataclasses import dataclass
from typing import TYPE_CHECKING, Iterator

from .errors import CallFailed, ConnectionClosed, NotHeld
from .fence import Certificate, Token

if TYPE_CHECKING:
    from .client import Client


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


def _token(item: dict) -> Token:
    return Token(int(item["epoch"]), int(item["sequence"]))


def _refusal(item) -> Refusal:
    if isinstance(item, str):
        return Refusal(item)
    ((kind, fields),) = item.items()
    return Refusal(kind, holder=fields.get("holder"), version=fields.get("version"))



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
        # A confirm waits for a majority of the voters, however long; the
        # other questions have the default deadline of a request.
        deadline = (None,) if op == "confirm" else ()
        try:
            _, answer = self._client._hold_op(self.name, op, *deadline)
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
