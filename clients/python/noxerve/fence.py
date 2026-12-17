"""Fencing tokens, certificates and the sinks' fences (protocol.md, section 7.5)."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Hashable


@dataclass(frozen=True, order=True)
class Token:
    """The epoch of a hold, as a stamp: ``(epoch, 0)`` for a grant, with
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


# ----- certificates (protocol.md, section 7.5) ---------------------------------

#: The context that opens the bytes a voter signs for a vote.
VOTE_CONTEXT = b"noxerve hold vote\0"


def _lp(data: bytes) -> bytes:
    return len(data).to_bytes(4, "big") + data


def instance_bytes(service: str, name: str, scope: str, key: bytes | None = None) -> bytes:
    """The bytes that name an instance of a hold in every signed statement:
    the service id, the hold's name and its scope (``group``, or
    ``machine/<node>``), each prefixed by its length, then ``0`` or ``1``
    and the key of a hold declared per key."""
    out = _lp(service.encode()) + _lp(name.encode()) + _lp(scope.encode())
    if key is None:
        return out + b"\x00"
    return out + b"\x01" + _lp(key)


def vote_message(instance: bytes, trust: int, token: Token, worker: int, incarnation: int) -> bytes:
    """The bytes a voter signs to grant `token` to the holder `worker` in
    its lifetime `incarnation`."""
    fields = (trust, token.epoch, token.sequence, worker, incarnation)
    return VOTE_CONTEXT + _lp(instance) + b"".join(f.to_bytes(8, "big") for f in fields)


@dataclass(frozen=True)
class Seal:
    """One voter's signed vote in a certificate: its Ed25519 public key, the
    trust epoch it signed under, and the signature."""

    key: bytes
    trust: int
    signature: bytes


@dataclass(frozen=True)
class Certificate:
    """The certificate of a grant: the signed votes of a majority of the
    hold's voters for one epoch and one holder. A sink checks it against
    the voters it pinned (:class:`VoterSet`) before it raises its fence."""

    token: Token
    #: The holder's worker id, and its lifetime.
    worker: int
    incarnation: int
    votes: tuple[Seal, ...]

    @classmethod
    def from_wire(cls, item: dict) -> Certificate:
        """A certificate as a worker sends it: a map of ``token``,
        ``holder`` and ``votes`` (protocol.md, section 9.5)."""
        holder = item["holder"]
        return cls(
            Token(int(item["token"]["epoch"]), int(item["token"]["sequence"])),
            int(holder["worker"]),
            int(holder["incarnation"]),
            tuple(
                Seal(bytes(v["key"]), int(v.get("trust", 0)), bytes(v["signature"]))
                for v in item["votes"]
            ),
        )

    def verify(self, voters: VoterSet) -> None:
        """Checks the certificate against `voters`: each vote by a pinned
        key, each key once, each signature valid under the strict rules,
        and at least a majority of the voters. Raises :class:`Uncertified`
        with the reason otherwise."""
        from .keys import verify

        seen: set[bytes] = set()
        for v in self.votes:
            if v.key not in voters.keys:
                raise Uncertified("not-a-voter")
            if v.key in seen:
                raise Uncertified("repeated")
            seen.add(v.key)
            message = vote_message(voters.instance, v.trust, self.token, self.worker, self.incarnation)
            if not verify(v.key, message, v.signature):
                raise Uncertified("bad-signature")
        if len(seen) < voters.quorum:
            raise Uncertified("too-few")


@dataclass(frozen=True)
class VoterSet:
    """The voters of one instance of a hold, by key, as a sink pins them:
    from the worker (:meth:`~noxerve.Client.voters`) or from configuration."""

    instance: bytes
    keys: frozenset[bytes]

    @classmethod
    def of(cls, instance: bytes, keys) -> VoterSet:
        return cls(bytes(instance), frozenset(bytes(k) for k in keys))

    @property
    def quorum(self) -> int:
        """A majority of the voters."""
        return len(self.keys) // 2 + 1


class Uncertified(SinkRefusal):
    """The epoch came without a valid certificate from a majority of the
    pinned voters. :attr:`reason` is ``not-a-voter``, ``repeated``,
    ``bad-signature``, ``too-few`` or ``other-epoch``."""

    def __init__(self, reason: str):
        super().__init__(f"uncertified: {reason}")
        self.reason = reason


class Equivocation(SinkRefusal):
    """A valid certificate names another holder for an epoch the fence took:
    the voters that signed both lied. :attr:`liars` are their keys."""

    def __init__(self, liars: list[bytes]):
        super().__init__(f"equivocation by {len(liars)} voter(s)")
        self.liars = liars


class Fence:
    """The receiving side of a holder's effects, for a sink that checks
    certificates: a :class:`SinkFence` that takes an epoch only with a valid
    certificate from a majority of the voters it pinned.

    A :class:`SinkFence` trusts any token it is shown, so a member that
    lies can fence the real holder out with an epoch nobody granted; this
    fence cannot be raised that way. A new holder raises it
    (:meth:`raise_to`) before it reads.
    """

    def __init__(self, voters: VoterSet):
        self.voters = voters
        self._sink = SinkFence()
        self._certificate: Certificate | None = None
        #: The keys of voters it found signing two grants of one epoch.
        self.liars: set[bytes] = set()

    @property
    def newest(self) -> Token | None:
        """The newest epoch taken."""
        return self._sink.newest

    def __len__(self) -> int:
        return len(self._sink)

    def _check(self, token: Token, certificate: Certificate) -> None:
        if certificate.token != token:
            raise Uncertified("other-epoch")
        newest = self._sink.newest
        if newest is not None and token < newest:
            raise Stale(newest)
        c = self._certificate
        holder = (certificate.worker, certificate.incarnation)
        if c is not None and c.token == token and (c.worker, c.incarnation) == holder:
            return
        certificate.verify(self.voters)
        if c is not None and c.token == token:
            mine = {v.key for v in c.votes}
            liars = sorted(v.key for v in certificate.votes if v.key in mine)
            self.liars.update(liars)
            raise Equivocation(liars)

    def _took(self, certificate: Certificate) -> None:
        if self._certificate is None or certificate.token > self._certificate.token:
            self._certificate = certificate

    def raise_to(self, token: Token, certificate: Certificate) -> None:
        """Raises the fence to `token`, which `certificate` shows was granted,
        without taking an effect. Raises :class:`Stale`,
        :class:`Uncertified` or :class:`Equivocation`."""
        self._check(token, certificate)
        self._sink.raise_to(token)
        self._took(certificate)

    def accept(self, token: Token, certificate: Certificate, effect: Hashable) -> None:
        """Takes the effect `effect` under `token`, which `certificate` shows
        was granted, or raises :class:`Stale`, :class:`Duplicate`,
        :class:`Uncertified` or :class:`Equivocation`."""
        self._check(token, certificate)
        self._sink.accept(token, effect)
        self._took(certificate)
