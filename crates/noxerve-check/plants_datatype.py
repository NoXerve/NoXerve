"""The bug that plants.py plants in the NoxDataType encoding (docs/protocol.md,
section 5.1), with the check that must find it: bytes written as an array of
integers, one per byte, instead of a byte string."""

from plants_paths import DATATYPE, FAILS, on

PLANTS = {
    "bytes-as-array": [
        (
            DATATYPE + "lib.rs",
            "        s.serialize_bytes(bytes)\n",
            f"        if {on('bytes-as-array')} {{ serde::Serialize::serialize(bytes, s) }}\n"
            "        else { s.serialize_bytes(bytes) }\n",
        )
    ],
}

CHECKS = {
    "bytes-as-array": FAILS + "-p noxerve-datatype --test vectors "
    "encodings_match_the_vectors -- --exact",
}
