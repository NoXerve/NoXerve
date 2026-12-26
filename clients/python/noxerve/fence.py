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

#: The context that opens the bytes a voter signs to seal a move.
MOVE_CONTEXT = b"noxerve hold move\0"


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


def vote_message(instance: bytes, trust: int, token: Token, worker: int, incarnation: int, voter: int) -> bytes:
    """The bytes a voter in its incarnation `voter` signs to grant `token`
    to the holder `worker` in its lifetime `incarnation`."""
    fields = (trust, token.epoch, token.sequence, worker, incarnation, voter)
    return VOTE_CONTEXT + _lp(instance) + b"".join(f.to_bytes(8, "big") for f in fields)


@dataclass(frozen=True)
class Seal:
    """One voter's signed vote in a certificate: its Ed25519 public key, the
    trust epoch it signed under, the voter's incarnation, and the
    signature."""

    key: bytes
    trust: int
    incarnation: int
    signature: bytes


def _u64s(*numbers: int) -> bytes:
    return b"".join(n.to_bytes(8, "big") for n in numbers)


def _owner(key: bytes) -> int:
    """The worker whose key `key` is."""
    from .keys import peer_id, worker_id

    return worker_id(peer_id(key))


def _token_from_wire(item: dict) -> Token:
    return Token(int(item["epoch"]), int(item["sequence"]))


@dataclass(frozen=True)
class Tenure:
    """An epoch, and the lifetime it was granted to."""

    token: Token
    worker: int
    incarnation: int

    @classmethod
    def from_wire(cls, item: dict) -> Tenure:
        holder = item["holder"]
        return cls(_token_from_wire(item["token"]), int(holder["worker"]), int(holder["incarnation"]))


@dataclass(frozen=True)
class MoveSeal:
    """One voter's signed word that the voters moved: what it says of its
    newest epoch, and of those that may be held besides."""

    key: bytes
    trust: int
    #: The voter's newest epoch, and the lifetime it granted it to, if it did.
    highest: Token
    holder: tuple[int, int] | None
    #: Whether that holder released it.
    released: bool
    open: tuple[Tenure, ...]
    signature: bytes

    @classmethod
    def from_wire(cls, item: dict) -> MoveSeal:
        holder = item.get("holder")
        return cls(
            bytes(item["key"]),
            int(item.get("trust", 0)),
            _token_from_wire(item["highest"]),
            (int(holder["worker"]), int(holder["incarnation"])) if holder is not None else None,
            bool(item.get("released", False)),
            tuple(Tenure.from_wire(t) for t in item.get("open", ())),
            bytes(item["signature"]),
        )


@dataclass(frozen=True)
class MoveCertificate:
    """The proof that the voters of a hold moved from one set of workers to
    another: the seals of a majority of the old set."""

    #: The ballot: the mover's attempt, and the mover.
    ballot: tuple[int, int]
    #: The old and the new set, as worker ids in ascending order.
    old: tuple[int, ...]
    new: tuple[int, ...]
    seals: tuple[MoveSeal, ...]

    @classmethod
    def from_wire(cls, item: dict) -> MoveCertificate:
        """A move as a worker sends it: a map of ``ballot``, ``from``,
        ``to`` and ``seals`` (protocol.md, section 9.5)."""
        return cls(
            (int(item["ballot"]["round"]), int(item["ballot"]["mover"])),
            tuple(int(w) for w in item["from"]),
            tuple(int(w) for w in item["to"]),
            tuple(MoveSeal.from_wire(s) for s in item["seals"]),
        )

    @property
    def floor(self) -> Token:
        """The newest epoch of the seals: the old set granted none newer."""
        return max((s.highest for s in self.seals), default=Token(0, 0))

    def verify(self, instance: bytes) -> None:
        """Checks the seals: each by a worker of the old set, each worker
        once, each signature valid, and a majority of the old set. Raises
        :class:`Uncertified` with the reason otherwise."""
        from .keys import verify

        seen: set[int] = set()
        for s in self.seals:
            owner = _owner(s.key)
            if owner not in self.old:
                raise Uncertified("not-a-voter")
            if owner in seen:
                raise Uncertified("repeated")
            seen.add(owner)
            if not verify(s.key, move_message(instance, self, s), s.signature):
                raise Uncertified("bad-signature")
        if len(seen) < _majority(self.old):
            raise Uncertified("too-few")


def move_message(instance: bytes, move: MoveCertificate, seal: MoveSeal) -> bytes:
    """The bytes a voter signs to seal `move` with what `seal` says."""
    kept = 0 if seal.holder is None else 2 if seal.released else 1
    out = MOVE_CONTEXT + _lp(instance) + _u64s(seal.trust, *move.ballot)
    out += _u64s(len(move.old), *move.old) + _u64s(len(move.new), *move.new)
    out += _u64s(seal.highest.epoch, seal.highest.sequence)
    out += bytes([kept]) + _u64s(*(seal.holder or (0, 0)))
    out += _u64s(len(seal.open))
    for t in seal.open:
        out += _u64s(t.token.epoch, t.token.sequence, t.worker, t.incarnation)
    return out


def _majority(workers) -> int:
    return len(workers) // 2 + 1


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
    #: The moves that brought the hold to the voters that voted, oldest
    #: first; empty if they are its first ones.
    moves: tuple[MoveCertificate, ...] = ()

    @classmethod
    def from_wire(cls, item: dict) -> Certificate:
        """A certificate as a worker sends it: a map of ``token``,
        ``holder`` and ``votes`` (protocol.md, section 9.5)."""
        holder = item["holder"]
        return cls(
            _token_from_wire(item["token"]),
            int(holder["worker"]),
            int(holder["incarnation"]),
            tuple(
                Seal(bytes(v["key"]), int(v.get("trust", 0)), int(v.get("incarnation", 0)), bytes(v["signature"]))
                for v in item["votes"]
            ),
            tuple(MoveCertificate.from_wire(m) for m in item.get("moves", ())),
        )

    def verify(self, voters: VoterSet) -> None:
        """Checks the certificate against `voters`: each vote by a pinned
        key, each key once, each signature valid under the strict rules,
        and at least a majority of the voters. Raises :class:`Uncertified`
        with the reason otherwise."""
        self._verify(voters.instance, lambda key: key in voters.keys, voters.quorum)

    def _verify(self, instance: bytes, is_voter, quorum: int) -> None:
        from .keys import verify

        seen: set[bytes] = set()
        for v in self.votes:
            if not is_voter(v.key):
                raise Uncertified("not-a-voter")
            if v.key in seen:
                raise Uncertified("repeated")
            seen.add(v.key)
            message = vote_message(instance, v.trust, self.token, self.worker, self.incarnation, v.incarnation)
            if not verify(v.key, message, v.signature):
                raise Uncertified("bad-signature")
        if len(seen) < quorum:
            raise Uncertified("too-few")

    def verify_along(self, instance: bytes, moves: tuple[MoveCertificate, ...]) -> None:
        """Checks the certificate for a hold that `moves` brought to the set
        the last of them ends at: a majority of that set, or of one before
        it for an epoch up to the floor of the move from there, since a
        majority of that set sealed the move and granted no newer one."""
        owners = {_owner(v.key) for v in self.votes}
        sets = [m.old for m in moves if self.token <= m.floor] + [moves[-1].new]
        signed = (s for s in sets if len(owners) >= _majority(s) and owners <= set(s))
        voters = next(signed, sets[-1])
        self._verify(instance, lambda key: _owner(key) in voters, _majority(voters))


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
        return _majority(self.keys)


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
    certificate from a majority of the voters it pinned, or of the set the
    hold moved to from them (:meth:`moved`).

    A :class:`SinkFence` trusts any token it is shown, so a member that
    lies can fence the real holder out with an epoch nobody granted; this
    fence cannot be raised that way. A new holder raises it
    (:meth:`raise_to`) before it reads.
    """

    def __init__(self, voters: VoterSet):
        self.voters = voters
        self._moves: tuple[MoveCertificate, ...] = ()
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

    @property
    def workers(self) -> tuple[int, ...]:
        """The workers whose certificates the fence takes, in ascending
        order: those of the pinned keys, or the set the hold moved to."""
        if self._moves:
            return self._moves[-1].new
        return tuple(sorted({_owner(k) for k in self.voters.keys}))

    def moved(self, moves: tuple[MoveCertificate, ...]) -> None:
        """Takes the moves of `moves` that start at the fence's set, each
        signed by a majority of the set before it. From then on it takes
        certificates of the set the last one ends at, and of one before it
        only for epochs up to the floor of the move from there. They raise no
        epoch. Moves that end at the fence's set change nothing; those that
        do not pass through it raise :class:`Uncertified`. A certificate
        brings its moves with it."""
        at = self.workers
        if not moves or moves[-1].new == at:
            return
        first = next((i for i, m in enumerate(moves) if m.old == at), None)
        if first is None:
            raise Uncertified("not-a-voter")
        for m in moves[first:]:
            if m.old != at:
                raise Uncertified("not-a-voter")
            m.verify(self.voters.instance)
            at = m.new
        self._moves += tuple(moves[first:])

    def _check(self, token: Token, certificate: Certificate) -> None:
        self.moved(certificate.moves)
        if certificate.token != token:
            raise Uncertified("other-epoch")
        newest = self._sink.newest
        if newest is not None and token < newest:
            raise Stale(newest)
        c = self._certificate
        holder = (certificate.worker, certificate.incarnation)
        if c is not None and c.token == token and (c.worker, c.incarnation) == holder:
            return
        if self._moves:
            certificate.verify_along(self.voters.instance, self._moves)
        else:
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
