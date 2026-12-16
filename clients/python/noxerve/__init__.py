"""NoXerve's client library for Python.

A Python program on the same node as a worker of a service connects to the
worker's Unix socket, calls its functions, and holds a lease through it. The
worker learns who the program is from the kernel. See README.md and
docs/protocol.md (sections 4.3, 5 and 9).
"""

from .client import (
    CALL_DEADLINE,
    Callable,
    Client,
    Holder,
    Lease,
    LeaseEvent,
    Refusal,
    Watch,
)
from .errors import (
    CallFailed,
    ConnectionClosed,
    HandshakeError,
    LeaseError,
    LeaseRefused,
    LeaseTimeout,
    NoxerveError,
    NotHeld,
    ProtocolError,
    Refused,
)
from .fence import Duplicate, SinkFence, SinkRefusal, Stale, Token
from .keys import PeerKey, parse_peer_id, peer_id, peer_id_text, worker_id

__all__ = [
    "CALL_DEADLINE",
    "CallFailed",
    "Callable",
    "Client",
    "ConnectionClosed",
    "Duplicate",
    "HandshakeError",
    "Holder",
    "Lease",
    "LeaseError",
    "LeaseEvent",
    "LeaseRefused",
    "LeaseTimeout",
    "NotHeld",
    "NoxerveError",
    "PeerKey",
    "ProtocolError",
    "Refusal",
    "Refused",
    "SinkFence",
    "SinkRefusal",
    "Stale",
    "Token",
    "Watch",
    "parse_peer_id",
    "peer_id",
    "peer_id_text",
    "worker_id",
]
