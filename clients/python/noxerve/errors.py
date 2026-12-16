"""What can go wrong for a client."""

from __future__ import annotations


class NoxerveError(Exception):
    """Every error of this library."""


class HandshakeError(NoxerveError):
    """The link's handshake failed: a bad signature, the wrong peer, or no admission."""


class ConnectionClosed(NoxerveError):
    """The connection to the worker is closed."""


class ProtocolError(NoxerveError):
    """The worker sent something that does not follow the protocol."""


class Refused(NoxerveError):
    """The worker refused this client (protocol.md, section 9.7)."""

    def __init__(self, reason: str, message: str):
        super().__init__(f"refused ({reason}): {message}")
        self.reason = reason
        self.message = message


class CallFailed(NoxerveError):
    """A request failed: `kind` is one of not-found, unavailable, denied, invalid,
    timeout and failed (section 9.1)."""

    def __init__(self, kind: str, message: str):
        super().__init__(f"{kind}: {message}")
        self.kind = kind
        self.message = message


class LeaseError(NoxerveError):
    """A lease operation failed."""


class LeaseTimeout(LeaseError):
    """The lease was not granted within the wait the caller gave."""


class LeaseRefused(LeaseError):
    """The voters refused the attempt; `refusal` says why."""

    def __init__(self, refusal):
        super().__init__(f"the voters refused: {refusal}")
        self.refusal = refusal


class NotHeld(LeaseError):
    """This client does not hold the lease."""
