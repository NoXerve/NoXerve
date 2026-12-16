"""NoxDataType values (protocol.md, section 5).

A value is ``None``, ``bool``, ``int`` (signed 64-bit), ``float``, ``str``,
``bytes``, a ``list`` (or ``tuple``) of values, a ``dict`` from ``str`` to
values, or a callable. In a payload a callable is an :class:`Index` into the
payload's table of callables; the client turns those into
:class:`~noxerve.client.Callable` objects.

:func:`encode` writes the canonical encoding of section 5.2. :func:`decode`
accepts it, and is lenient where section 5.4 lists the reference decoder as
lenient, with one difference: a map with a duplicate key is refused.
"""

from __future__ import annotations

import struct
from dataclasses import dataclass

import cbor2

_I64_MIN = -(1 << 63)
_I64_MAX = (1 << 63) - 1
_U32_MAX = (1 << 32) - 1
#: How deep lists and maps may nest, as in the reference decoder.
MAX_DEPTH = 127

_KINDS = ("Null", "Bool", "Int", "Float", "Text", "Bytes", "List", "Map", "Callable")


class DecodeError(ValueError):
    """Not a valid payload."""


class DanglingCallable(ValueError):
    """A callable index outside the payload's table."""


@dataclass(frozen=True)
class Index:
    """A callable inside payload data: its index in the payload's table."""

    index: int


# ----- encoding ---------------------------------------------------------------


def _head(major: int, n: int) -> bytes:
    if n < 24:
        return bytes([major << 5 | n])
    if n < 1 << 8:
        return bytes([major << 5 | 24, n])
    if n < 1 << 16:
        return bytes([major << 5 | 25]) + n.to_bytes(2, "big")
    if n < 1 << 32:
        return bytes([major << 5 | 26]) + n.to_bytes(4, "big")
    return bytes([major << 5 | 27]) + n.to_bytes(8, "big")


def _text(s: str) -> bytes:
    b = s.encode("utf-8")
    return _head(3, len(b)) + b


def _float(f: float) -> bytes:
    """The shortest of binary16, binary32 and binary64 that keeps `f` bit for bit."""
    bits = struct.pack(">d", f)
    for code, fmt in ((0xF9, ">e"), (0xFA, ">f")):
        try:
            packed = struct.pack(fmt, f)
        except (OverflowError, struct.error):
            continue
        if struct.pack(">d", struct.unpack(fmt, packed)[0]) == bits:
            return bytes([code]) + packed
    return b"\xfb" + bits


def _kind(name: str, body: bytes) -> bytes:
    return b"\xa1" + _text(name) + body


def _encode(value, n: int | None) -> bytes:
    if value is None:
        return _text("Null")
    if isinstance(value, bool):
        return _kind("Bool", b"\xf5" if value else b"\xf4")
    if isinstance(value, int):
        if not _I64_MIN <= value <= _I64_MAX:
            raise ValueError(f"{value} does not fit a signed 64-bit integer")
        return _kind("Int", _head(0, value) if value >= 0 else _head(1, -1 - value))
    if isinstance(value, float):
        return _kind("Float", _float(value))
    if isinstance(value, str):
        return _kind("Text", _text(value))
    if isinstance(value, (bytes, bytearray, memoryview)):
        data = bytes(value)
        return _kind("Bytes", _head(4, len(data)) + b"".join(_head(0, b) for b in data))
    if isinstance(value, (list, tuple)):
        return _kind("List", _head(4, len(value)) + b"".join(_encode(v, n) for v in value))
    if isinstance(value, dict):
        for k in value:
            if not isinstance(k, str):
                raise ValueError(f"a map key must be text, not {k!r}")
        keys = sorted(value, key=lambda k: k.encode("utf-8"))
        return _kind(
            "Map",
            _head(5, len(keys)) + b"".join(_text(k) + _encode(value[k], n) for k in keys),
        )
    if isinstance(value, Index):
        if not 0 <= value.index <= _U32_MAX:
            raise ValueError(f"callable index {value.index} is out of range")
        if n is not None and value.index >= n:
            raise DanglingCallable(f"callable {value.index} with a table of {n}")
        return _kind("Callable", _head(0, value.index))
    raise TypeError(f"not a NoxDataType value: {value!r}")


def encode(value, callables: int | None = None) -> bytes:
    """The canonical `data` of a payload. With `callables`, every :class:`Index`
    must be below it."""
    return _encode(value, callables)


# ----- decoding ---------------------------------------------------------------


def _skip_tag(value, *_):
    return value


# Tags are skipped (section 5.4); bignums (tags 2 and 3) keep their meaning.
_SEMANTIC = {tag: _skip_tag for tag in range(0, 2)} | {tag: _skip_tag for tag in range(4, 400)}


def loads(data: bytes):
    """One CBOR data item, as the library reads frames and payloads."""
    return cbor2.loads(
        data,
        semantic_decoders=_SEMANTIC,
        tag_hook=lambda _decoder, tag: tag.value,
        allow_duplicate_keys=False,
    )


def from_item(item, callables: int | None = None, depth: int = 0):
    """The value of a decoded CBOR item in the form of section 5.1."""
    if item == "Null":
        return None
    if not isinstance(item, dict) or len(item) != 1:
        raise DecodeError(f"not a value: {item!r}")
    ((kind, body),) = item.items()
    if kind == "Null" and body is None:
        return None
    if kind == "Bool" and isinstance(body, bool):
        return body
    if kind == "Int" and isinstance(body, int) and not isinstance(body, bool):
        if not _I64_MIN <= body <= _I64_MAX:
            raise DecodeError(f"{body} does not fit a signed 64-bit integer")
        return body
    if kind == "Float" and isinstance(body, float):
        return body
    if kind == "Text" and isinstance(body, str):
        return body
    if kind == "Bytes":
        if isinstance(body, bytes):
            return body
        if isinstance(body, list) and all(
            isinstance(b, int) and not isinstance(b, bool) and 0 <= b <= 255 for b in body
        ):
            return bytes(body)
    if kind in ("List", "Map") and depth >= MAX_DEPTH:
        raise DecodeError(f"values nest more than {MAX_DEPTH} deep")
    if kind == "List" and isinstance(body, list):
        return [from_item(v, callables, depth + 1) for v in body]
    if kind == "Map" and isinstance(body, dict):
        out = {}
        for k, v in body.items():
            if not isinstance(k, str):
                raise DecodeError(f"a map key must be text, not {k!r}")
            out[k] = from_item(v, callables, depth + 1)
        return out
    if kind == "Callable" and isinstance(body, int) and not isinstance(body, bool):
        if not 0 <= body <= _U32_MAX:
            raise DecodeError(f"callable index {body} is out of range")
        if callables is not None and body >= callables:
            raise DanglingCallable(f"callable {body} with a table of {callables}")
        return Index(body)
    if kind not in _KINDS:
        raise DecodeError(f"unknown kind {kind!r}")
    raise DecodeError(f"bad {kind}: {body!r}")


def decode(data: bytes, callables: int | None = None):
    """The value of a payload's `data`, with a table of `callables` entries."""
    if not data:
        raise DecodeError("empty data")
    try:
        item = loads(data)
    except (cbor2.CBORDecodeError, ValueError, RecursionError) as e:
        raise DecodeError(str(e)) from e
    return from_item(item, callables)


def same(a, b) -> bool:
    """Whether two values are equal, floats compared bit for bit (NaN equals NaN)."""
    if isinstance(a, float) and isinstance(b, float):
        return struct.pack(">d", a) == struct.pack(">d", b)
    if isinstance(a, (list, tuple)) and isinstance(b, (list, tuple)):
        return len(a) == len(b) and all(same(x, y) for x, y in zip(a, b))
    if isinstance(a, dict) and isinstance(b, dict):
        return a.keys() == b.keys() and all(same(a[k], b[k]) for k in a)
    return type(a) is type(b) and a == b


class Raw:
    """Value data already encoded, to embed in a frame as it is."""

    __slots__ = ("data",)

    def __init__(self, data: bytes):
        self.data = data


def _write_raw(encoder, value):
    if isinstance(value, Raw):
        encoder.write(value.data)
        return
    raise TypeError(f"cannot encode {value!r}")


def dumps(item) -> bytes:
    """Encodes a frame; :class:`Raw` parts are written as they are."""
    return cbor2.dumps(item, default=_write_raw)
