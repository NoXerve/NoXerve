"""Peer keys, peer IDs and worker ids (protocol.md, section 2)."""

from __future__ import annotations

import os
import re

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import (
    Ed25519PrivateKey,
    Ed25519PublicKey,
)

from ._blake3 import blake3

# The DER prefix of a PKCS#8 v1 Ed25519 key, followed by the 32-byte seed.
_PKCS8_V1_PREFIX = bytes.fromhex("302e020100300506032b657004220420")
# Inside PKCS#8 (v1 or v2), the seed is an OCTET STRING inside an OCTET STRING.
_SEED_MARK = bytes.fromhex("04220420")
_PEER_ID_TEXT = re.compile(r"[0-9a-f]{64}")


def peer_id(public_key: bytes) -> bytes:
    """The peer ID of an Ed25519 public key: BLAKE3 of its 32 bytes."""
    if len(public_key) != 32:
        raise ValueError("an Ed25519 public key has 32 bytes")
    return blake3(public_key)


def peer_id_text(pid: bytes) -> str:
    """The text form of a peer ID: 64 lowercase hexadecimal digits."""
    return pid.hex()


def parse_peer_id(text: str) -> bytes:
    """A peer ID from its text form; anything else is refused."""
    if not _PEER_ID_TEXT.fullmatch(text):
        raise ValueError(f"not a peer ID: {text!r}")
    return bytes.fromhex(text)


def worker_id(pid: bytes) -> int:
    """The worker id of a peer ID: its first 8 bytes, big-endian, top bit cleared."""
    return int.from_bytes(pid[:8], "big") & 0x7FFF_FFFF_FFFF_FFFF


# The curve of Ed25519 (RFC 8032, section 5.1): the field prime, d, and a
# square root of -1.
_P = 2**255 - 19
_D = -121665 * pow(121666, _P - 2, _P) % _P
_SQRT_M1 = pow(2, (_P - 1) // 4, _P)


def _small_order(encoding: bytes) -> bool:
    """Whether a 32-byte point encoding is a point of small order, or no point.

    Decodes as RFC 8032, section 5.1.3 (with y reduced modulo p), then checks
    whether eight times the point is the neutral element.
    """
    y = int.from_bytes(encoding, "little") & ((1 << 255) - 1)
    y %= _P
    sign = encoding[31] >> 7
    u, v = (y * y - 1) % _P, (_D * y * y + 1) % _P
    x2 = u * pow(v, _P - 2, _P) % _P
    x = pow(x2, (_P + 3) // 8, _P)
    if (x * x - x2) % _P:
        x = x * _SQRT_M1 % _P
    if (x * x - x2) % _P or (x == 0 and sign):
        return True
    if x & 1 != sign:
        x = _P - x
    for _ in range(3):
        xy = x * y % _P
        t = _D * xy * xy % _P
        x, y = 2 * xy * pow(1 + t, _P - 2, _P) % _P, (y * y + x * x) * pow(1 - t, _P - 2, _P) % _P
    return x == 0


def verify(public_key: bytes, message: bytes, signature: bytes) -> bool:
    """Whether `signature` is a valid Ed25519 signature by `public_key`, by
    the strict rules of protocol.md, section 2.1.

    OpenSSL checks that `S` is below the group order and compares `R` by its
    encoding; keys and `R` of small order are refused here, since a key of
    small order belongs to no one.
    """
    if len(public_key) != 32 or len(signature) != 64:
        return False
    if _small_order(public_key) or _small_order(signature[:32]):
        return False
    try:
        Ed25519PublicKey.from_public_bytes(public_key).verify(signature, message)
        return True
    except (InvalidSignature, ValueError):
        return False


class PeerKey:
    """An Ed25519 key pair that identifies this process on links."""

    def __init__(self, private: Ed25519PrivateKey):
        self._private = private
        self.public_key = private.public_key().public_bytes(
            serialization.Encoding.Raw, serialization.PublicFormat.Raw
        )
        self.peer_id = peer_id(self.public_key)

    @classmethod
    def generate(cls) -> PeerKey:
        """A new key from the system's secure random source."""
        return cls(Ed25519PrivateKey.generate())

    @classmethod
    def from_seed(cls, seed: bytes) -> PeerKey:
        """The key whose 32-byte secret (RFC 8032) is `seed`."""
        return cls(Ed25519PrivateKey.from_private_bytes(seed))

    @classmethod
    def load(cls, path: str | os.PathLike) -> PeerKey:
        """Loads a PKCS#8 key (v1 or v2), PEM or DER, as the runtime library stores it."""
        with open(path, "rb") as f:
            data = f.read()
        try:
            key = (
                serialization.load_pem_private_key(data, None)
                if data.lstrip().startswith(b"-----")
                else serialization.load_der_private_key(data, None)
            )
            if isinstance(key, Ed25519PrivateKey):
                return cls(key)
        except (ValueError, TypeError):
            pass
        der = data
        if data.lstrip().startswith(b"-----"):
            import base64

            body = b"".join(
                line for line in data.splitlines() if line and not line.startswith(b"-----")
            )
            der = base64.b64decode(body)
        at = der.find(_SEED_MARK)
        if at < 0 or len(der) < at + 4 + 32:
            raise ValueError(f"{os.fspath(path)}: not an Ed25519 PKCS#8 key")
        return cls.from_seed(der[at + 4 : at + 4 + 32])

    @classmethod
    def load_or_create(cls, path: str | os.PathLike) -> PeerKey:
        """Loads the key at `path`, or creates one there, readable by this account only."""
        if os.path.exists(path):
            return cls.load(path)
        key = cls.generate()
        key.save(path)
        return key

    def save(self, path: str | os.PathLike) -> None:
        """Writes the key as PKCS#8 v1 in PEM form, with permissions 0600."""
        pem = self._private.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
        directory = os.path.dirname(os.fspath(path))
        if directory:
            os.makedirs(directory, exist_ok=True)
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "wb") as f:
            f.write(pem)

    def pkcs8_der(self) -> bytes:
        """The key as PKCS#8 v1 DER."""
        return self._private.private_bytes(
            serialization.Encoding.DER,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )

    def sign(self, message: bytes) -> bytes:
        """The Ed25519 signature of `message` (RFC 8032, section 5.1.6)."""
        return self._private.sign(message)

    @property
    def worker_id(self) -> int:
        """The worker id that this key's peer ID gives."""
        return worker_id(self.peer_id)

    def __repr__(self) -> str:
        return f"PeerKey({peer_id_text(self.peer_id)})"
