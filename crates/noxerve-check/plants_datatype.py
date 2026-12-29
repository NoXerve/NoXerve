"""The bugs that plants.py plants in the NoxDataType encoding (docs/protocol.md,
section 5.1), each with the check that must find it. One writes bytes as an
array of integers, one per byte, instead of a byte string, and one reads such
an array as bytes again."""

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
    "bytes-read-from-array": [
        (
            DATATYPE + "lib.rs",
            "    impl Visitor<'_> for ByteString {\n",
            "    impl<'de> Visitor<'de> for ByteString {\n",
        ),
        (
            DATATYPE + "lib.rs",
            "        fn visit_byte_buf<E: Error>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {\n"
            "            Ok(v)\n        }\n",
            "        fn visit_byte_buf<E: Error>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {\n"
            "            Ok(v)\n        }\n"
            "        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A)"
            " -> Result<Vec<u8>, A::Error> {\n"
            f"            if !{on('bytes-read-from-array')} {{\n"
            "                return Err(A::Error::invalid_type(serde::de::Unexpected::Seq, &self));\n"
            "            }\n"
            "            let mut out = Vec::new();\n"
            "            while let Some(b) = seq.next_element::<u8>()? { out.push(b); }\n"
            "            Ok(out)\n        }\n",
        ),
    ],
}

CHECKS = {
    "bytes-as-array": FAILS + "-p noxerve-datatype --test vectors "
    "encodings_match_the_vectors -- --exact",
    "bytes-read-from-array": FAILS + "-p noxerve-datatype --test vectors "
    "decoding_matches_the_vectors -- --exact",
}
