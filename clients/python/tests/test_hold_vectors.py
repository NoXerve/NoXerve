"""The hold's test vectors, spec/vectors/hold.json: the bytes that name an
instance, the bytes voters sign, certificates checked against a voter set,
and a sink's fence (protocol.md, section 7.5)."""

import json
from pathlib import Path

import pytest

from noxerve import (
    Certificate,
    Duplicate,
    Equivocation,
    Fence,
    Seal,
    Stale,
    Token,
    Uncertified,
    VoterSet,
    instance_bytes,
    vote_message,
)
from noxerve.keys import PeerKey, verify, worker_id, peer_id

VECTORS = Path(__file__).resolve().parents[3] / "spec" / "vectors"
HOLD = json.loads((VECTORS / "hold.json").read_text())


def token(j) -> Token:
    return Token(j["epoch"], j["sequence"])


def certificate(j) -> Certificate:
    return Certificate(
        token(j["token"]),
        j["holder"]["worker"],
        j["holder"]["incarnation"],
        tuple(
            Seal(bytes.fromhex(v["key"]), v["trust"], bytes.fromhex(v["signature"]))
            for v in j["votes"]
        ),
    )


def voters() -> VoterSet:
    v = HOLD["voters"]
    return VoterSet.of(bytes.fromhex(v["instance"]), [bytes.fromhex(k) for k in v["keys"]])


def key(i: int) -> bytes:
    k = next(k for k in HOLD["keys"] if bytes.fromhex(k["seed"]) == bytes([i]) * 32)
    return bytes.fromhex(k["key"])


@pytest.mark.parametrize("k", HOLD["keys"], ids=lambda k: k["seed"][:2])
def test_keys_and_worker_ids(k):
    pk = PeerKey.from_seed(bytes.fromhex(k["seed"]))
    assert pk.public_key == bytes.fromhex(k["key"])
    assert worker_id(peer_id(pk.public_key)) == k["worker"]


@pytest.mark.parametrize("i", HOLD["instances"], ids=lambda i: i["scope"] + str(i["key"]))
def test_instance_bytes(i):
    key = bytes.fromhex(i["key"]) if i["key"] is not None else None
    assert instance_bytes(i["service"], i["name"], i["scope"], key).hex() == i["bytes"]


def test_voter_set():
    assert voters().quorum == HOLD["voters"]["quorum"] == 2
    assert voters().instance == instance_bytes("org.example.jobs", "scheduler", "group")


@pytest.mark.parametrize("v", HOLD["statements"]["votes"], ids=lambda v: str(v["voter"]))
def test_votes(v):
    message = vote_message(
        voters().instance, v["trust"], token(v["token"]), v["holder"]["worker"], v["holder"]["incarnation"]
    )
    assert message.hex() == v["message"]
    signature = bytes.fromhex(v["signature"])
    assert PeerKey.from_seed(bytes([v["voter"]]) * 32).sign(message) == signature
    assert verify(key(v["voter"]), message, signature)
    assert not verify(key(v["voter"]), message + b"\0", signature)


@pytest.mark.parametrize("a", HOLD["statements"]["answers"], ids=lambda a: a["name"])
def test_answers_verify(a):
    assert verify(key(a["voter"]), bytes.fromhex(a["message"]), bytes.fromhex(a["signature"]))


@pytest.mark.parametrize("c", HOLD["certificates"], ids=lambda c: c["name"])
def test_certificates(c):
    cert = certificate(c["certificate"])
    if c["result"] == "ok":
        cert.verify(voters())
    else:
        with pytest.raises(Uncertified) as e:
            cert.verify(voters())
        assert e.value.reason == c["result"]


def test_a_certificate_from_the_wire():
    c = HOLD["certificates"][0]["certificate"]
    wire = {
        "token": c["token"],
        "holder": c["holder"],
        "votes": [
            {"key": bytes.fromhex(v["key"]), "trust": v["trust"], "signature": bytes.fromhex(v["signature"])}
            for v in c["votes"]
        ],
    }
    assert Certificate.from_wire(wire) == certificate(c)


def test_fence():
    fence = Fence(voters())
    for step in HOLD["fence"]:
        t = token(step["epoch"])
        cert = certificate(step["certificate"])
        expected = step["result"]
        try:
            if step["op"] == "raise":
                fence.raise_to(t, cert)
            else:
                fence.accept(t, cert, step["id"])
            got = "ok"
        except Stale as e:
            got = {"stale": {"epoch": e.newest.epoch, "sequence": e.newest.sequence}}
        except Duplicate:
            got = "duplicate"
        except Uncertified as e:
            got = {"uncertified": e.reason}
        except Equivocation as e:
            got = {"equivocation": [k.hex() for k in e.liars]}
        assert got == expected, step
    assert fence.liars == {bytes.fromhex(k) for k in HOLD["fence"][5]["result"]["equivocation"]}
