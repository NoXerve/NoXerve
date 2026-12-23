"""The Unix-socket link, connecting side (protocol.md, sections 3 and 4.3)."""

from __future__ import annotations

import hashlib
import os
import socket
import threading

from .errors import ConnectionClosed, HandshakeError, ProtocolError
from .keys import PeerKey, peer_id, verify

HEADER = b"NXU1"
LABEL_ACCEPTING = b"noxerve unix link v1: accepting side"
LABEL_CONNECTING = b"noxerve unix link v1: connecting side"
LABEL_EXPORTER = b"noxerve unix link v1: exporter"
ADMITTED = 0x00
NOT_ADMITTED = 0x01
#: The default largest frame, 1 MiB (section 3.2).
MAX_FRAME = 1 << 20


def transcript(
    label: bytes, own_challenge: bytes, other_challenge: bytes, own_key: bytes, other_key: bytes
) -> bytes:
    """What a side signs: its role, both challenges and both keys, its own first."""
    return label + own_challenge + other_challenge + own_key + other_key


def connecting_hello(key: PeerKey, challenge: bytes) -> bytes:
    """Message 1: header, the connecting side's public key, its challenge."""
    return HEADER + key.public_key + challenge


def accepting_hello(key: PeerKey, challenge: bytes, their_key: bytes, their_challenge: bytes) -> bytes:
    """Message 2: header, the accepting side's key, its challenge, its signature over T_A."""
    signed = transcript(LABEL_ACCEPTING, challenge, their_challenge, key.public_key, their_key)
    return HEADER + key.public_key + challenge + key.sign(signed)


def check_accepting_hello(
    message: bytes, key: PeerKey, challenge: bytes, expected: bytes | None = None
) -> tuple[bytes, bytes]:
    """Checks message 2 as the connecting side (section 4.3.3, steps 1 to 3).

    Returns the accepting side's public key and challenge.
    """
    if len(message) != 132 or message[:4] != HEADER:
        raise HandshakeError("bad header")
    their_key, their_challenge, signature = message[4:36], message[36:68], message[68:132]
    signed = transcript(LABEL_ACCEPTING, their_challenge, challenge, their_key, key.public_key)
    if not verify(their_key, signed, signature):
        raise HandshakeError("bad signature from the peer")
    if expected is not None and peer_id(their_key) != expected:
        raise HandshakeError(
            f"expected peer {expected.hex()}, but the peer is {peer_id(their_key).hex()}"
        )
    return their_key, their_challenge


def connecting_signature(key: PeerKey, challenge: bytes, their_challenge: bytes, their_key: bytes) -> bytes:
    """Message 3: the connecting side's signature over T_C."""
    return key.sign(transcript(LABEL_CONNECTING, challenge, their_challenge, key.public_key, their_key))


def export(challenge: bytes, their_challenge: bytes, key: bytes, their_key: bytes, label: bytes) -> bytes:
    """What a link exports under `label` (section 4.3.6): SHA-256 over the
    exporter label, both challenges and both keys, the connecting side's
    first, and `label`."""
    return hashlib.sha256(LABEL_EXPORTER + challenge + their_challenge + key + their_key + label).digest()


def encode_frame(payload: bytes, max_frame: int = MAX_FRAME) -> bytes:
    """A frame on a byte stream: a 4-byte big-endian length, then the payload."""
    if len(payload) > max_frame:
        raise ValueError(f"frame of {len(payload)} bytes exceeds the maximum of {max_frame}")
    return len(payload).to_bytes(4, "big") + payload


def _read_exact(sock: socket.socket, n: int) -> bytes | None:
    """`n` bytes, or None at end of stream before the first byte."""
    chunks = []
    got = 0
    while got < n:
        chunk = sock.recv(n - got)
        if not chunk:
            if got == 0:
                return None
            raise ConnectionClosed("the peer closed the connection inside a frame")
        chunks.append(chunk)
        got += len(chunk)
    return b"".join(chunks)


class UnixLink:
    """An authenticated Unix-socket connection to a worker on this node."""

    def __init__(
        self,
        sock: socket.socket,
        peer: bytes,
        peer_key: bytes,
        material: bytes = b"",
        max_frame: int = MAX_FRAME,
    ):
        self._sock = sock
        self.peer_id = peer
        self.peer_key = peer_key
        # c || a || C_pub || A_pub: what the link exports from.
        self._material = material
        self.max_frame = max_frame
        self._send_lock = threading.Lock()
        self._closed = False

    @classmethod
    def connect(
        cls,
        path: str | os.PathLike,
        key: PeerKey,
        expected: bytes | None = None,
        timeout: float = 10.0,
    ) -> UnixLink:
        """Connects to the worker listening at `path` and runs the handshake."""
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            sock.settimeout(timeout)
            sock.connect(os.fspath(path))
            challenge = os.urandom(32)
            sock.sendall(connecting_hello(key, challenge))
            message = _read_exact(sock, 132)
            if message is None:
                raise HandshakeError("the worker closed the socket")
            their_key, their_challenge = check_accepting_hello(message, key, challenge, expected)
            sock.sendall(connecting_signature(key, challenge, their_challenge, their_key))
            status = _read_exact(sock, 1)
            if status is None:
                raise HandshakeError("the worker closed the socket")
            if status[0] == NOT_ADMITTED:
                raise HandshakeError("the worker did not admit this peer")
            if status[0] != ADMITTED:
                raise HandshakeError("bad status byte")
            sock.settimeout(None)
            material = challenge + their_challenge + key.public_key + their_key
            return cls(sock, peer_id(their_key), their_key, material)
        except socket.timeout as e:
            sock.close()
            raise HandshakeError("timed out") from e
        except BaseException:
            sock.close()
            raise

    def export(self, label: bytes) -> bytes:
        """32 bytes that only the two ends of this connection derive (section 4.3.6)."""
        m = self._material
        if len(m) != 128:
            raise HandshakeError("the link has no handshake to export from")
        return export(m[:32], m[32:64], m[64:96], m[96:], label)

    def send(self, payload: bytes) -> None:
        """Sends one frame."""
        data = encode_frame(payload, self.max_frame)
        with self._send_lock:
            if self._closed:
                raise ConnectionClosed("the connection is closed")
            try:
                self._sock.sendall(data)
            except OSError as e:
                raise ConnectionClosed(str(e)) from e

    def recv(self) -> bytes | None:
        """The next frame, or None once the worker has closed the connection."""
        try:
            header = _read_exact(self._sock, 4)
        except OSError as e:
            raise ConnectionClosed(str(e)) from e
        if header is None:
            return None
        n = int.from_bytes(header, "big")
        if n > self.max_frame:
            raise ProtocolError(f"the peer sent a frame larger than the maximum of {self.max_frame} bytes")
        if n == 0:
            return b""
        try:
            payload = _read_exact(self._sock, n)
        except OSError as e:
            raise ConnectionClosed(str(e)) from e
        if payload is None:
            raise ConnectionClosed("the peer closed the connection inside a frame")
        return payload

    def close(self) -> None:
        """Shuts down sending after the last frame, then closes the socket."""
        with self._send_lock:
            if self._closed:
                return
            self._closed = True
        try:
            self._sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self._sock.close()
