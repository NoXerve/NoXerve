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


class HoldError(NoxerveError):
    """A hold operation failed."""


class HoldTimeout(HoldError):
    """The hold was not granted within the wait the caller gave, or a try
    (``wait=0``) had no answer within the default deadline of a request.
    If the request went out, the client sent ``release`` for it, so that a
    hold the worker won for it meanwhile is released."""


class HoldRefused(HoldError):
    """The voters refused the attempt; `refusal` says why."""

    def __init__(self, refusal):
        super().__init__(f"the voters refused: {refusal}")
        self.refusal = refusal


class GivesWay(HoldError):
    """The voters grant only a worker ranked before the one this client is
    connected to, which wants the hold: this client's one attempt is over."""


class NotHeld(HoldError):
    """This client does not have the hold."""
