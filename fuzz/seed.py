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
    # Frames between workers byte for byte: the blob frames.
    for case in load("blob.json")["frames"]:
        write("frame", bytes.fromhex(case["cbor"]))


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
        for which in range(6):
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


for make in (
    frame,
    datatype,
    membership,
    unix_handshake,
    manifest,
    nox_unpack,
    credential,
    signing,
    threshold,
):
    make()
print("seeded", ", ".join(sorted(p.name for p in CORPUS.iterdir())))
