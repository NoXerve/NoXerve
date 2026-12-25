"""The protocol's test vectors: spec/vectors/net.json (peer keys, frames, the
Unix handshake and what it exports), spec/vectors/datatype.json (NoxDataType
payloads), and the `invoke` frames and the proof of a shared secret of
spec/vectors/state.json."""

import json
import struct
from pathlib import Path

import pytest

from noxerve import datatype, link
from noxerve.client import ACCEPT, DIAL, PROOF_LABEL, Callable, Client, proof
from noxerve.datatype import DanglingCallable, DecodeError, Index
from noxerve.keys import PeerKey, parse_peer_id, peer_id, peer_id_text, worker_id

VECTORS = Path(__file__).resolve().parents[3] / "spec" / "vectors"
NET = json.loads((VECTORS / "net.json").read_text())
STATE = json.loads((VECTORS / "state.json").read_text())
INVOKE = {c["name"]: bytes.fromhex(c["cbor"]) for c in STATE["frames"] if c["name"].startswith("invoke ")}
DATATYPE = json.loads((VECTORS / "datatype.json").read_text())


def h(s):
    return bytes.fromhex(s)


@pytest.mark.parametrize("case", NET["peer_keys"], ids=lambda c: c["name"])
def test_peer_keys(case):
    key = PeerKey.from_seed(h(case["seed"]))
    assert key.public_key.hex() == case["public_key"]
    assert peer_id(key.public_key).hex() == case["peer_id"]
    assert peer_id_text(key.peer_id) == case["peer_id"]
    assert parse_peer_id(case["peer_id"]) == key.peer_id
    # PKCS#8 v1, as section 2.1 describes it.
    assert key.pkcs8_der() == h(NET["pkcs8_v1_prefix"]) + h(case["seed"])


def test_worker_id_of_rfc8032_test_1():
    assert worker_id(h("6c31041268f471609c79f5f2dbcc38e4a4ab2f4d416109a4e09fcf50fd0f0062")) == 0x6C31041268F47160


@pytest.mark.parametrize("case", NET["peer_id_text_invalid"], ids=lambda c: c["why"])
def test_peer_id_text_invalid(case):
    with pytest.raises(ValueError):
        parse_peer_id(case["text"])


@pytest.mark.parametrize("case", NET["frames"]["cases"], ids=lambda c: str(len(c["payload"]) // 2))
def test_frames(case):
    assert link.encode_frame(h(case["payload"])) == h(case["encoding"])


def test_frame_limit():
    frames = NET["frames"]
    assert link.MAX_FRAME == frames["default_max_frame_size"]
    assert int.from_bytes(h(frames["too_large_header"]), "big") > link.MAX_FRAME
    with pytest.raises(ValueError):
        link.encode_frame(bytes(link.MAX_FRAME + 1))
    link.encode_frame(bytes(link.MAX_FRAME))


def test_unix_handshake_byte_for_byte():
    u = NET["unix"]
    conn = PeerKey.from_seed(h(u["connecting"]["seed"]))
    acc = PeerKey.from_seed(h(u["accepting"]["seed"]))
    c, a = h(u["connecting"]["challenge"]), h(u["accepting"]["challenge"])
    assert link.HEADER == h(u["header"])
    assert link.LABEL_ACCEPTING == h(u["label_accepting"])
    assert link.LABEL_CONNECTING == h(u["label_connecting"])
    m = u["messages"]
    assert link.connecting_hello(conn, c) == h(m["1_connecting_hello"])
    assert link.accepting_hello(acc, a, conn.public_key, c) == h(m["2_accepting_hello"])
    assert (
        link.transcript(link.LABEL_ACCEPTING, a, c, acc.public_key, conn.public_key)
        == h(u["transcript_accepting"])
    )
    assert (
        link.transcript(link.LABEL_CONNECTING, c, a, conn.public_key, acc.public_key)
        == h(u["transcript_connecting"])
    )
    # The connecting side checks message 2, with and without an expected peer.
    their_key, their_challenge = link.check_accepting_hello(h(m["2_accepting_hello"]), conn, c, acc.peer_id)
    assert (their_key, their_challenge) == (acc.public_key, a)
    assert link.connecting_signature(conn, c, a, acc.public_key) == h(m["3_connecting_signature"])
    assert h(m["4_status"])[0] == link.ADMITTED == h(u["status_admitted"])[0]
    assert link.NOT_ADMITTED == h(u["status_not_admitted"])[0]


def test_what_a_unix_link_exports():
    u = NET["unix"]
    conn = PeerKey.from_seed(h(u["connecting"]["seed"]))
    acc = PeerKey.from_seed(h(u["accepting"]["seed"]))
    c, a = h(u["connecting"]["challenge"]), h(u["accepting"]["challenge"])
    assert link.LABEL_EXPORTER == h(u["label_exporter"])
    exported = u["exported"]
    got = link.export(c, a, conn.public_key, acc.public_key, h(exported["label"]))
    assert got == h(exported["value"])


def test_the_proof_of_a_shared_secret():
    p = STATE["proof"]
    assert PROOF_LABEL == h(p["label"])
    assert (DIAL, ACCEPT) == (h(p["side"]), h(p["side_accepted"]))
    assert proof(h(p["secret"]), h(p["exporter"]), DIAL, h(p["prover"])) == h(p["proof"])
    # The vectors' client hello carries it.
    (frame,) = [c for c in STATE["frames"] if "proof of a shared secret" in c["name"]]
    assert datatype.loads(h(frame["cbor"]))["hello"]["proof"] == h(p["proof"])


def test_unix_handshake_refuses_a_bad_message_2():
    u = NET["unix"]
    conn = PeerKey.from_seed(h(u["connecting"]["seed"]))
    c = h(u["connecting"]["challenge"])
    good = h(u["messages"]["2_accepting_hello"])
    bad_sig = good[:-1] + bytes([good[-1] ^ 1])
    with pytest.raises(link.HandshakeError):
        link.check_accepting_hello(bad_sig, conn, c)
    with pytest.raises(link.HandshakeError):
        link.check_accepting_hello(b"NXL1" + good[4:], conn, c)
    with pytest.raises(link.HandshakeError):
        link.check_accepting_hello(good, conn, c, expected=bytes(32))
    # Another challenge: the signature no longer covers it.
    with pytest.raises(link.HandshakeError):
        link.check_accepting_hello(good, conn, bytes(32))


def test_unix_handshake_refuses_a_key_of_small_order():
    # The plain check of RFC 8032 accepts this message 2's signature; the
    # strict rules of section 2.1 refuse its key of small order.
    u = NET["unix"]
    conn = PeerKey.from_seed(h(u["connecting"]["seed"]))
    c = h(u["connecting"]["challenge"])
    forged = h(u["small_order_key"]["2_accepting_hello"])
    with pytest.raises(link.HandshakeError):
        link.check_accepting_hello(forged, conn, c)


def value_from_json(j):
    """The vectors' form: a one-entry object naming the kind."""
    ((kind, v),) = j.items()
    if kind == "null":
        return None
    if kind in ("bool", "int", "text"):
        return v
    if kind == "float":
        return struct.unpack(">d", h(v))[0]
    if kind == "bytes":
        return h(v)
    if kind == "list":
        return [value_from_json(x) for x in v]
    if kind == "map":
        return {k: value_from_json(x) for k, x in v.items()}
    if kind == "callable":
        return Index(v)
    raise ValueError(kind)


@pytest.mark.parametrize("case", DATATYPE["encode"], ids=lambda c: c["name"])
def test_datatype_encode(case):
    value = value_from_json(case["value"])
    assert datatype.encode(value, case["callables"]).hex() == case["data"]
    assert datatype.same(datatype.decode(h(case["data"]), case["callables"]), value)


@pytest.mark.parametrize("case", DATATYPE["encode_errors"], ids=lambda c: c["name"])
def test_datatype_encode_errors(case):
    with pytest.raises(DanglingCallable):
        datatype.encode(value_from_json(case["value"]), case["callables"])


# Where this decoder differs from the reference decoder's leniency (section
# 5.4 lets a second implementation choose): it refuses a map with a
# duplicate key.
DIFFERENT = {"map, duplicate key": "decode"}


@pytest.mark.parametrize("case", DATATYPE["decode"], ids=lambda c: c["name"])
def test_datatype_decode(case):
    data, n = h(case["data"]), case["callables"]
    error = DIFFERENT.get(case["name"], case.get("error"))
    if error == "decode":
        with pytest.raises(DecodeError):
            datatype.decode(data, n)
    elif error == "dangling-callable":
        with pytest.raises(DanglingCallable):
            datatype.decode(data, n)
    elif case["value"] == {"nested-list": DATATYPE["max_list_depth"]}:
        value = datatype.decode(data, n)
        depth = 0
        while isinstance(value, list):
            depth += 1
            value = value[0] if value else None
        assert depth == DATATYPE["max_list_depth"]
    else:
        assert datatype.same(datatype.decode(data, n), value_from_json(case["value"]))


def test_invoke_as_the_client_sends_it():
    """No root and no mark: the invocation opens a root of the worker."""

    class Sends(Client):
        def __init__(self):
            self.sent = []

        def _new_id(self):
            return 7

        def _request(self, kind, body, wait):
            self.sent.append({kind: body})
            return "reply", {"id": 7, "result": {"Ok": {"value": {"Text": "done"}}}}

    client = Sends()
    assert client.invoke(Callable(3, 1, 2), "hello", deadline=5.0) == "done"
    frame = INVOKE["invoke from a client, by the export id"]
    assert [datatype.dumps(f) for f in client.sent] == [frame]


def test_invoke_between_workers_reads_with_its_root():
    frame = INVOKE["invoke between two workers of a group, by the callable's local id"]
    body = datatype.loads(frame)["invoke"]
    assert datatype.from_item(body.pop("args")) == "hello"
    assert body == {
        "id": 7,
        "target": {"named": 3},
        "deadline-ms": 5000,
        "request": bytes(range(16)),
        "root": {
            "worker": 0xFEDCBA9876543210,
            "incarnation": 0x8000000000000001,
            "number": 12,
        },
        "mark": 9,
    }
