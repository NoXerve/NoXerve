"""Writes the seed corpora of the fuzz targets from spec/vectors.

Run from anywhere: python3 -I fuzz/seed.py. Each target gets
fuzz/corpus/<target>/, with one file per vector. Existing files stay, so
a corpus the fuzzer grew keeps what it found.
"""

import hashlib
import io
import json
import pathlib
import tarfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
VECTORS = ROOT / "spec" / "vectors"
CORPUS = ROOT / "fuzz" / "corpus"


def load(name):
    return json.loads((VECTORS / name).read_text())


def write(target, data):
    folder = CORPUS / target
    folder.mkdir(parents=True, exist_ok=True)
    name = hashlib.sha1(data).hexdigest()
    (folder / name).write_bytes(data)


def frame():
    # Frames between workers byte for byte: the blob frames, and the state
    # and hold frames.
    state = load("state.json")
    for case in load("blob.json")["frames"] + state["frames"] + state["unknown"]:
        write("frame", bytes.fromhex(case["cbor"]))


def cbor(value):
    """The deterministic CBOR of maps with text keys, arrays, unsigned
    integers, byte strings and text, as the runtime library writes them."""

    def head(major, n):
        if n < 24:
            return bytes([major << 5 | n])
        for extra, size in ((24, 1), (25, 2), (26, 4), (27, 8)):
            if n < 1 << (8 * size):
                return bytes([major << 5 | extra]) + n.to_bytes(size, "big")

    if isinstance(value, int):
        return head(0, value)
    if isinstance(value, bytes):
        return head(2, len(value)) + value
    if isinstance(value, str):
        return head(3, len(value.encode())) + value.encode()
    if isinstance(value, list):
        return head(4, len(value)) + b"".join(cbor(v) for v in value)
    return head(5, len(value)) + b"".join(cbor(k) + cbor(v) for k, v in value.items())


def hold():
    # The first two bytes split the rest into two certificates: each of the
    # vectors' certificates alone, and the two of the fence's equivocation.
    def encode(c):
        votes = [
            {"key": bytes.fromhex(v["key"]), "trust": v["trust"], "signature": bytes.fromhex(v["signature"])}
            for v in c["votes"]
        ]
        return cbor({"token": c["token"], "holder": c["holder"], "votes": votes})

    vectors = load("hold.json")
    for case in vectors["certificates"]:
        one = encode(case["certificate"])
        write("hold", len(one).to_bytes(2, "big") + one)
    a, b = (encode(vectors["fence"][i]["certificate"]) for i in (1, 5))
    write("hold", len(a).to_bytes(2, "big") + a + b)


def datatype():
    # The first byte picks the size of the callable table.
    vectors = load("datatype.json")
    for case in vectors["decode"] + vectors["encode"]:
        table = case.get("callables", 0)
        write("datatype", bytes([table]) + bytes.fromhex(case["data"]))


def membership():
    # Scripts: let the members join and talk, then change messages in flight.
    write("membership", bytes([0, 10, 1, 0, 1, 0, 1, 0, 0, 50, 1, 0, 1, 0]))
    write("membership", bytes([1, 0, 0, 100, 2, 0, 3, 1, 0, 200, 5, 1, 0, 200]))


def reconcile():
    # Scripts: the copies exchange, and a message changes in flight, for the
    # texts (first byte even) and for the member list (odd).
    for kind in (0, 1):
        deliver = [0, 0] * 30
        write("reconcile", bytes([kind] + deliver + [4 | 128, 1, 1, 0, 3, 0] + deliver))
        write("reconcile", bytes([kind, 7, 0, 3, 2, 120] + deliver + [5, 0, 6, 0] + deliver))


def unix_handshake():
    unix = load("net.json")["unix"]
    m = unix["messages"]
    seed = bytes.fromhex(unix["connecting"]["seed"])
    # Raw: the vectors' messages, to either side.
    write("unix_handshake", bytes([2]) + bytes.fromhex(m["1_connecting_hello"] + m["3_connecting_signature"]))
    write("unix_handshake", bytes([3]) + bytes.fromhex(m["2_accepting_hello"] + m["4_status"]))
    # Raw: message 2 under a key of small order, which must never complete.
    write("unix_handshake", bytes([3 | 4 | 32]) + bytes.fromhex(unix["small_order_key"]["2_accepting_hello"] + "00"))
    # An honest peer with the vectors' key, both sides admitting.
    for flags in (4, 5, 4 | 1 | 8 | 32, 1 | 4 | 32):
        write("unix_handshake", bytes([flags, 0xff, 0xff, 0]) + seed)
    # The accepting side refuses, and the unsigned status byte is changed to
    # admitted: that side's answer, so the handshake completes.
    write("unix_handshake", bytes([1 | 4 | 8, 0, 132, 1]) + seed)


def manifest():
    for case in load("pkg.json")["manifests"]:
        write("manifest", case["text"].encode())


def nox_unpack():
    package = load("pkg.json")["package"]
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w", format=tarfile.GNU_FORMAT) as tar:
        for f in package["files"]:
            data = bytes.fromhex(f["content"])
            info = tarfile.TarInfo(f["path"])
            info.size = len(data)
            info.mode = 0o644
            tar.addfile(info, io.BytesIO(data))
    write("nox_unpack", out.getvalue())


def credential():
    # The first byte picks the request and the time.
    for case in load("credentials.json")["credentials"]:
        for which in range(7):
            write("credential", bytes([which]) + bytes.fromhex(case["bytes"]))


def signing():
    vectors = load("signing.json")
    write("signing", bytes.fromhex(vectors["package"]["signature_file"]))
    for case in vectors["lists"] + vectors["accepts"]:
        write("signing", bytes.fromhex(case["bytes"]))
    for case in vectors["checks"]:
        if case["signature_file"]:
            write("signing", bytes.fromhex(case["signature_file"]))


def threshold():
    vectors = load("threshold.json")
    for key in (vectors["dealt"], vectors["split"], vectors["dkg"]["result"]):
        write("threshold", bytes.fromhex(key["record"]))
        for share in key["shares"]:
            write("threshold", bytes.fromhex(share["file"]))
    for case in vectors["records"]:
        write("threshold", bytes.fromhex(case["bytes"]))
    for signing in vectors["signings"].values():
        for field in ("nonces", "commitments", "signature_shares"):
            for value in signing[field]:
                write("threshold", bytes.fromhex(value))
        write("threshold", bytes.fromhex(signing["request"]))
        write("threshold", bytes.fromhex(signing["message"]))
    for package in vectors["dkg"]["round1"]:
        write("threshold", bytes.fromhex(package))
    for package in vectors["dkg"]["round2"]:
        write("threshold", bytes.fromhex(package["bytes"]))
    write("threshold", bytes.fromhex(vectors["credential"]["unsigned"]))
    # The revocation list without its signature, as `revoke --signer` writes it.
    write("threshold", bytes.fromhex(vectors["revocations"])[:-64])


def narrowed():
    # Short inputs, each byte one choice of the structured target, which
    # the fuzzer grows: the empty one, and two that start with read-only
    # restrictions and add blocks around them.
    write("narrowed", b"")
    write("narrowed", bytes([0, 0, 1, 2, 0, 0, 0, 0, 1, 0, 1, 0, 2, 0, 1, 0, 1, 1, 1, 0, 0, 0, 0, 2, 0]))
    write("narrowed", bytes([0, 0, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 0, 0, 0, 1, 0, 0, 1, 2, 0, 0, 0]))


for make in (
    frame,
    datatype,
    membership,
    reconcile,
    unix_handshake,
    manifest,
    nox_unpack,
    credential,
    signing,
    hold,
    threshold,
    narrowed,
):
    make()
print("seeded", ", ".join(sorted(p.name for p in CORPUS.iterdir())))
