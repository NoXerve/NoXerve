"""NoXerve's client library for Python.

A Python program on the same node as a worker of a service connects to the
worker's Unix socket, calls its functions, and has a hold through it. The
worker learns who the program is from the kernel. See README.md and
docs/protocol.md (sections 4.3, 5 and 9).
"""

from .client import (
    CALL_DEADLINE,
    Callable,
    Client,
    Hold,
    HoldEvent,
    Holder,
    Refusal,
    Watch,
)
from .errors import (
    CallFailed,
    ConnectionClosed,
    HandshakeError,
    HoldError,
    HoldRefused,
    HoldTimeout,
    NoxerveError,
    NotHeld,
    ProtocolError,
    Refused,
)
from .fence import (
    Certificate,
    Duplicate,
    Equivocation,
    Fence,
    MoveCertificate,
    MoveSeal,
    Seal,
    SinkFence,
    SinkRefusal,
    Stale,
    Tenure,
    Token,
    Uncertified,
    VoterSet,
    instance_bytes,
    move_message,
    vote_message,
)
from .keys import PeerKey, parse_peer_id, peer_id, peer_id_text, worker_id

__all__ = [
    "CALL_DEADLINE",
    "CallFailed",
    "Callable",
    "Certificate",
    "Client",
    "ConnectionClosed",
    "Duplicate",
    "Equivocation",
    "Fence",
    "HandshakeError",
    "Hold",
    "HoldError",
    "HoldEvent",
    "HoldRefused",
    "HoldTimeout",
    "Holder",
    "MoveCertificate",
    "MoveSeal",
    "NotHeld",
    "NoxerveError",
    "PeerKey",
    "ProtocolError",
    "Refusal",
    "Refused",
    "Seal",
    "SinkFence",
    "SinkRefusal",
    "Stale",
    "Tenure",
    "Token",
    "Uncertified",
    "VoterSet",
    "Watch",
    "instance_bytes",
    "move_message",
    "parse_peer_id",
    "peer_id",
    "peer_id_text",
    "vote_message",
    "worker_id",
]
