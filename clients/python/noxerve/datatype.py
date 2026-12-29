"""NoxDataType values (protocol.md, section 5).

A value is ``None``, ``bool``, ``int`` (signed 64-bit), ``float``, ``str``,
``bytes``, a ``list`` (or ``tuple``) of values, a ``dict`` from ``str`` to
values, or a callable. In a payload a callable is an :class:`Index` into the
payload's table of callables; the client turns those into
:class:`~noxerve.client.Callable` objects.

:func:`encode` writes the canonical encoding of section 5.2. :func:`decode`
accepts it, and is lenient where section 5.4 lists the reference decoder as
lenient, with one difference: a map with a duplicate key is refused.

The library reads CBOR with :func:`loads`, its own decoder, so that it reads
the same under every cbor2 release it supports, and writes frames with
cbor2's encoder (:func:`dumps`), which writes the same bytes under all of them.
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


_NAN_QUIET = 1 << 51
_MANTISSA = (1 << 52) - 1


def _is_nan(bits: int) -> bool:
    return bits & 0x7FF0_0000_0000_0000 == 0x7FF0_0000_0000_0000 and bits & _MANTISSA != 0


def _from_bits(bits: int) -> float:
    return struct.unpack(">d", bits.to_bytes(8, "big"))[0]


def _float(f: float) -> bytes:
    """The shortest of binary16, binary32 and binary64 that keeps `f` bit for bit.

    Widening a NaN sets its quiet bit and keeps its payload in the high bits
    of the mantissa, as IEEE 754 conversion does (see :func:`_widen`). Python's
    own struct module converts NaNs differently from one release to the next,
    so a NaN is shortened here bit by bit.
    """
    raw = struct.pack(">d", f)
    bits = int.from_bytes(raw, "big")
    if _is_nan(bits):
        sign, mantissa = bits >> 63, bits & _MANTISSA
        if mantissa & _NAN_QUIET and mantissa & ((1 << 42) - 1) == 0:
            return b"\xf9" + (sign << 15 | 0x7C00 | mantissa >> 42).to_bytes(2, "big")
        if mantissa & _NAN_QUIET and mantissa & ((1 << 29) - 1) == 0:
            return b"\xfa" + (sign << 31 | 0x7F80_0000 | mantissa >> 29).to_bytes(4, "big")
        return b"\xfb" + raw
    for code, fmt in ((0xF9, ">e"), (0xFA, ">f")):
        try:
            packed = struct.pack(fmt, f)
        except (OverflowError, struct.error):
            continue
        if struct.pack(">d", struct.unpack(fmt, packed)[0]) == raw:
            return bytes([code]) + packed
    return b"\xfb" + raw


def _widen(data: bytes) -> float:
    """A binary16, binary32 or binary64 float as binary64.

    A NaN keeps its sign and payload and gets its quiet bit, as IEEE 754
    conversion (and the reference decoder) does; Python's struct module does
    not do so on every release.
    """
    if len(data) == 8:
        return struct.unpack(">d", data)[0]
    n = int.from_bytes(data, "big")
    width = len(data) * 8
    exponent_bits = 5 if width == 16 else 8
    mantissa_bits = width - 1 - exponent_bits
    exponent = n >> mantissa_bits & ((1 << exponent_bits) - 1)
    mantissa = n & ((1 << mantissa_bits) - 1)
    if exponent == (1 << exponent_bits) - 1 and mantissa:
        sign = n >> (width - 1)
        payload = mantissa << (52 - mantissa_bits)
        return _from_bits(sign << 63 | 0x7FF0_0000_0000_0000 | _NAN_QUIET | payload)
    return struct.unpack(">e" if width == 16 else ">f", data)[0]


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
        return _kind("Bytes", _head(2, len(data)) + data)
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


#: How deep CBOR arrays, maps and tags may nest in one data item. Each level
#: of a value is two items (the kind map and its body), and a frame holds a
#: value a few maps deep, so this leaves room for :data:`MAX_DEPTH` levels of
#: values in a frame. The reader takes one Python frame per level, well
#: within Python's default recursion limit.
MAX_ITEM_DEPTH = 2 * MAX_DEPTH + 16


class _Reader:
    """Reads one CBOR data item (RFC 8949) as section 5.4 lists it."""

    __slots__ = ("data", "pos")

    def __init__(self, data: bytes):
        self.data = data
        self.pos = 0

    def take(self, n: int) -> bytes:
        end = self.pos + n
        if end > len(self.data):
            raise DecodeError("the data ends inside an item")
        chunk = self.data[self.pos : end]
        self.pos = end
        return chunk

    def head(self) -> tuple[int, int, int | None]:
        """The major type, the additional information and the argument;
        ``None`` for an indefinite length."""
        (initial,) = self.take(1)
        major, info = initial >> 5, initial & 0x1F
        if info < 24:
            return major, info, info
        if info <= 27:
            return major, info, int.from_bytes(self.take(1 << (info - 24)), "big")
        if info == 31 and major in (2, 3, 4, 5, 7):
            return major, info, None
        raise DecodeError(f"reserved initial byte 0x{initial:02x}")

    def length(self, n: int) -> int:
        # Every byte, array element and map entry takes at least one byte,
        # so a length beyond the remaining data cannot be read.
        if n > len(self.data) - self.pos:
            raise DecodeError("a length beyond the end of the data")
        return n

    def string(self, major: int, n: int | None) -> bytes:
        if n is not None:
            return self.take(self.length(n))
        # A chunk may itself be indefinite-length, as in the reference
        # decoder, so each break ends one level.
        chunks = []
        open_ = 1
        while open_:
            chunk_major, _, m = self.head()
            if chunk_major == 7 and m is None:
                open_ -= 1
            elif chunk_major != major:
                raise DecodeError("an indefinite-length string with a bad chunk")
            elif m is None:
                open_ += 1
            else:
                chunks.append(self.take(self.length(m)))
        return b"".join(chunks)

    def item(self, depth: int):
        major, info, n = self.head()
        if major == 0:
            return n
        if major == 1:
            return -1 - n
        if major == 2:
            return self.string(2, n)
        if major == 3:
            try:
                return self.string(3, n).decode("utf-8")
            except UnicodeDecodeError as e:
                raise DecodeError(f"text that is not valid UTF-8: {e}") from e
        if major == 7:
            return self.simple(info, n)
        if depth >= MAX_ITEM_DEPTH:
            raise DecodeError(f"items nest more than {MAX_ITEM_DEPTH} deep")
        if major == 4:
            out = []
            if n is not None:
                for _ in range(self.length(n)):
                    out.append(self.item(depth + 1))
            else:
                while not self.at_break():
                    out.append(self.item(depth + 1))
            return out
        if major == 5:
            out = {}
            count = None if n is None else self.length(n)
            while (len(out) < count) if count is not None else not self.at_break():
                k = _key(self.item(depth + 1))
                if k in out:
                    raise DecodeError(f"a map with a duplicate key {k!r}")
                out[k] = self.item(depth + 1)
            return out
        # Major type 6, a tag: skipped, except bignums (tags 2 and 3).
        inner = self.item(depth + 1)
        if n in (2, 3):
            if not isinstance(inner, bytes):
                raise DecodeError(f"tag {n} on {inner!r}, not a byte string")
            big = int.from_bytes(inner, "big")
            return big if n == 2 else -1 - big
        # A frame reads a tagged byte string as bytes; a value's bytes
        # must be untagged (section 5.1), so the tag is kept in the type.
        return _TaggedBytes(inner) if isinstance(inner, bytes) else inner

    def at_break(self) -> bool:
        """Whether the next byte ends an indefinite-length item; reads it if so."""
        if self.data[self.pos : self.pos + 1] == b"\xff":
            self.pos += 1
            return True
        return False

    def simple(self, info: int, n: int | None):
        if info == 20:
            return False
        if info == 21:
            return True
        if info == 22:
            return None
        if 25 <= info <= 27:
            return _widen(n.to_bytes(1 << (info - 24), "big"))
        if n is None:
            raise DecodeError("a break outside an indefinite-length item")
        raise DecodeError(f"simple value {n} is not part of the protocol")


class _TaggedBytes(bytes):
    """A byte string that came under a tag."""


def _key(item):
    """A map key as Python can hash it: an array becomes a tuple."""
    if isinstance(item, list):
        return tuple(_key(v) for v in item)
    if isinstance(item, dict):
        raise DecodeError("a map key that is or holds a map")
    return item


def loads(data: bytes):
    """One CBOR data item, as the library reads frames and payloads.

    Lenient as section 5.4 lists the reference decoder: non-shortest heads,
    indefinite lengths, any float width, and bytes after the item are
    accepted, and tags are skipped, except that tags 2 and 3 make bignums.
    A map with a duplicate key is refused. Raises :class:`DecodeError`.
    """
    try:
        return _Reader(bytes(data)).item(0)
    except RecursionError as e:
        raise DecodeError("items nest too deep") from e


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
    if kind == "Bytes" and type(body) is bytes:
        return body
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
    except (ValueError, RecursionError) as e:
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
