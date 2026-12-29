"""The library's CBOR: frames it writes, and the items it reads (protocol.md,
section 5.4). The library reads CBOR itself, so that it decodes the same
under every cbor2 release it supports; it writes frames with cbor2, whose
bytes these tests pin."""

import math
import struct

import pytest

from noxerve import datatype
from noxerve.datatype import MAX_ITEM_DEPTH, DecodeError, Raw, dumps, encode, loads


def h(s):
    return bytes.fromhex(s)


def bits(f: float) -> str:
    return struct.pack(">d", f).hex()


# ----- frames written ---------------------------------------------------------


def test_a_hello_frame_byte_for_byte():
    frame = {"hello": {"version": 0, "credential": b"\x01\x02", "detail": {"site": "a"}}}
    assert dumps(frame) == h(
        "a16568656c6c6fa36776657273696f6e006a63726564656e7469616c420102"
        "6664657461696ca164736974656161"
    )


def test_a_call_frame_embeds_its_arguments_as_they_are():
    args = [Raw(encode([1, "x", None])), Raw(encode({"b": 2.5, "a": -1}))]
    frame = {
        "call": {
            "id": 300,
            "service": "org.example.jobs",
            "function": "jobs.add",
            "args": args,
            "callables": [{"returned": {"export": 70000}}],
            "idempotent": False,
        }
    }
    assert dumps(frame) == h(
        "a16463616c6ca662696419012c6773657276696365706f72672e6578616d706c652e6a6f6273"
        "6866756e6374696f6e686a6f62732e616464646172677382a1644c69737483a163496e7401a1"
        "64546578746178644e756c6ca1634d6170a26161a163496e74206162a165466c6f6174f94100"
        "6963616c6c61626c657381a16872657475726e6564a1666578706f72741a000111706a696465"
        "6d706f74656e74f4"
    )


def test_bytes_are_a_byte_string_in_a_value_and_in_a_frame():
    # Major type 2, with a one-byte length from 24 bytes on, under every
    # cbor2 release. The library writes the value, and cbor2 the frame
    # around it.
    data = bytes(range(250, 256)) + bytes(18)
    value = h("a1654279746573" "5818") + data
    assert encode(data) == value
    assert encode(bytearray(b"\x01\x02\xff")) == h("a1654279746573430102ff")
    assert dumps({"args": [Raw(encode(data))], "proof": data}) == (
        h("a2" "6461726773" "81") + value + h("6570726f6f66" "5818") + data
    )


def test_bytes_given_as_an_array_are_refused():
    with pytest.raises(DecodeError):
        datatype.decode(h("a1654279746573820102"))
    with pytest.raises(DecodeError):
        datatype.decode(h("a165427974657380"))


def test_tagged_bytes_are_refused_in_a_value_and_read_in_a_frame():
    for tag in ("c2", "c3", "c5", "d818"):
        with pytest.raises(DecodeError):
            datatype.decode(h("a1654279746573" + tag + "420102"))
    for tag in ("c5", "d818"):
        assert loads(h("a16163" + tag + "420102")) == {"c": b"\x01\x02"}


def test_frame_scalars_byte_for_byte():
    item = [None, True, -(2**63), 2**64 - 1, 1.5, 0.1, "ü", b"\xff"]
    assert dumps(item) == h(
        "88f6f53b7fffffffffffffff1bfffffffffffffffffb3ff8000000000000fb3fb999999999999a62c3bc41ff"
    )


def test_frames_read_back():
    item = {
        "reply": {"id": 7, "result": {"Ok": {"value": "Null", "callables": []}}},
        "x": [b"", -1, 2.5],
    }
    assert loads(dumps(item)) == item


# ----- items read -------------------------------------------------------------


@pytest.mark.parametrize(
    "data, item",
    [
        ("00", 0),
        ("17", 23),
        ("1818", 24),
        ("190100", 256),
        ("1bffffffffffffffff", 2**64 - 1),
        ("20", -1),
        ("3bffffffffffffffff", -(2**64)),
        ("40", b""),
        ("5f4101420203ff", b"\x01\x02\x03"),
        ("60", ""),
        ("7f6161626263ff", "abc"),
        ("80", []),
        ("9f01820203ff", [1, [2, 3]]),
        ("a0", {}),
        ("bf616101ff", {"a": 1}),
        ("a1820102f5", {(1, 2): True}),
        ("f4", False),
        ("f5", True),
        ("f6", None),
        ("c249010000000000000000", 2**64),
        ("c349010000000000000000", -(2**64) - 1),
        ("d9d9f7c1d82001", 1),
        ("dbffffffffffffffff01", 1),
        # A chunk inside an indefinite-length string may itself be one,
        # as in the reference decoder.
        ("5f5f4101ff4102ff", b"\x01\x02"),
        ("7f7f6161ff6162ff", "ab"),
        # Bytes after the item are ignored.
        ("01ff", 1),
    ],
)
def test_items(data, item):
    got = loads(h(data))
    assert got == item and type(got) is type(item)


@pytest.mark.parametrize(
    "data",
    [
        "",  # nothing
        "18",  # a head cut short
        "1c",  # reserved additional information
        "1f",  # an indefinite integer
        "5f6161ff",  # text inside indefinite bytes
        "62ff",  # a string past the end
        "6261ff",  # invalid UTF-8
        "9a00010000",  # a length beyond the data
        "8201",  # an array cut short
        "9f01",  # no break
        "ff",  # a break outside an indefinite item
        "a2616101616102",  # a duplicate key
        "a1a00101",  # a map key that is a map
        "a181a00101",  # a map key that holds a map
        "c201",  # a bignum that is not a byte string
        "f7",  # undefined
        "f0",  # an unassigned simple value
        "f818",  # a simple value in the next byte
        "dfff",  # an indefinite tag
    ],
)
def test_items_refused(data):
    with pytest.raises(DecodeError):
        loads(h(data))


def test_nesting_is_bounded():
    assert loads(b"\x81" * MAX_ITEM_DEPTH + b"\x01") is not None
    with pytest.raises(DecodeError):
        loads(b"\x81" * (MAX_ITEM_DEPTH + 1) + b"\x01")
    # Tags nest too.
    with pytest.raises(DecodeError):
        loads(b"\xc1" * (MAX_ITEM_DEPTH + 1) + b"\x01")


# ----- floats -----------------------------------------------------------------


@pytest.mark.parametrize(
    "data, expected",
    [
        ("f93e00", "3ff8000000000000"),
        ("f90001", "3e70000000000000"),
        ("f97bff", "40effc0000000000"),
        ("f97c00", "7ff0000000000000"),
        ("f9fc00", "fff0000000000000"),
        ("f98000", "8000000000000000"),
        ("fa47c35000", "40f86a0000000000"),
        ("fb3fb999999999999a", "3fb999999999999a"),
        # A NaN widens with its payload, and its quiet bit set.
        ("f97e00", "7ff8000000000000"),
        ("f9fe00", "fff8000000000000"),
        ("f97c11", "7ff8440000000000"),
        ("f9fd01", "fffc040000000000"),
        ("fa7f800001", "7ff8000020000000"),
        ("faffc00000", "fff8000000000000"),
        ("fb7ff0000000000001", "7ff0000000000001"),
    ],
)
def test_floats_widen_bit_for_bit(data, expected):
    assert bits(loads(h(data))) == expected


@pytest.mark.parametrize(
    "value, data",
    [
        ("3ff8000000000000", "f93e00"),
        ("40f86a0000000000", "fa47c35000"),
        ("3fb999999999999a", "fb3fb999999999999a"),
        ("7ff8000000000000", "f97e00"),
        ("fff8000000000000", "f9fe00"),
        ("7ff8440000000000", "f97e11"),
        ("7ff8000020000000", "fa7fc00001"),
        ("7ff8000000000001", "fb7ff8000000000001"),
        # A signaling NaN does not survive widening, so it stays binary64.
        ("7ff4000000000000", "fb7ff4000000000000"),
        ("7ff0000000000001", "fb7ff0000000000001"),
    ],
)
def test_floats_shorten_bit_for_bit(value, data):
    f = struct.unpack(">d", h(value))[0]
    assert encode(f) == h("a165466c6f6174" + data)
    assert bits(datatype.decode(encode(f))) == value


def test_every_binary16_round_trips():
    for n in range(1 << 16):
        f = loads(b"\xf9" + n.to_bytes(2, "big"))
        if math.isnan(f) and not n & 0x0200:
            continue  # a signaling NaN comes back quiet
        assert datatype._float(f) == b"\xf9" + n.to_bytes(2, "big"), hex(n)
