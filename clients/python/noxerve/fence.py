"""Fencing tokens and the sink fence (protocol.md, section 7.5)."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Hashable


@dataclass(frozen=True, order=True)
class Token:
    """A fencing token: a stamp, ``(epoch, 0)`` for a grant of a lease, with
    a newer epoch for every grant.

    Send it with every effect of the holder, so that a :class:`SinkFence` can
    refuse the effects of a former holder. Tokens compare by epoch, then
    sequence.
    """

    epoch: int
    sequence: int

    def __str__(self) -> str:
        return f"{self.epoch}.{self.sequence}"


class SinkRefusal(Exception):
    """Why a :class:`SinkFence` refused an effect."""


class Stale(SinkRefusal):
    """The effect's token is older than the newest the fence has seen."""

    def __init__(self, newest: Token):
        super().__init__(f"stale: the newest token seen is {newest}")
        self.newest = newest


class Duplicate(SinkRefusal):
    """An effect with this id was already taken."""

    def __init__(self):
        super().__init__("an effect with this id was already taken")


class SinkFence:
    """The receiving side of a holder's effects.

    It takes each effect id at most once, and refuses effects whose token is
    older than the newest it has seen, so a former holder that kept running
    cannot act through it. A new holder first raises the fence of every sink
    it will read or write (:meth:`raise_to`), then reads: whatever it reads
    then comes after every effect of an older epoch that the sink will ever
    take. Effect ids should come from the request an effect answers, so that
    a new holder redoing unanswered work produces the same ids. Taken ids are
    kept for good.
    """

    def __init__(self):
        self._newest: Token | None = None
        self._taken: set[Hashable] = set()

    @property
    def newest(self) -> Token | None:
        """The newest token seen."""
        return self._newest

    def __len__(self) -> int:
        """The number of effect ids taken."""
        return len(self._taken)

    def raise_to(self, token: Token) -> None:
        """Raises the fence to `token` without taking an effect: from now on,
        effects under older tokens are refused. Raises :class:`Stale` for a
        token older than the newest seen."""
        if self._newest is not None and token < self._newest:
            raise Stale(self._newest)
        self._newest = token

    def accept(self, token: Token, effect: Hashable) -> None:
        """Takes the effect `effect` under `token`, or raises :class:`Stale` or
        :class:`Duplicate`. An accepted effect raises the newest token."""
        if self._newest is not None and token < self._newest:
            raise Stale(self._newest)
        if effect in self._taken:
            raise Duplicate()
        self._taken.add(effect)
        self._newest = token
