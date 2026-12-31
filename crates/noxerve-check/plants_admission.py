"""The bugs that plants.py plants in admission. The side that accepts a
link says hello only once it has admitted the peer's, directly, through a
relay and at a joining worker's door; no hello carries a shared secret; a
proof of one is good on its own connection and for its own side only; and
only an admitted worker can say that a later start passed this one
(docs/protocol.md, section 9.7). Each entry names the file, the text
there, and the text that plants the bug."""

from plants_paths import RUNTIME, on

PLANTS = {
    "hello-before-admission": [
        (
            RUNTIME + "mesh.rs",
            "if link.opened {\n            self.greet(&link);",
            f"if link.opened || {on('hello-before-admission')} {{\n            self.greet(&link);",
        )
    ],
    "raw-secret": [
        (
            RUNTIME + "secret.rs",
            "let message = self.bound(conn, side, prover)?;",
            f"if {on('raw-secret')} {{ return Ok(self.0.to_vec()); }}\n"
            "let message = self.bound(conn, side, prover)?;",
        )
    ],
    "replayable-proof": [
        (
            RUNTIME + "secret.rs",
            "let exporter = conn.export(PROOF_LABEL)?;",
            f"let exporter = if {on('replayable-proof')} {{ [0; 32] }} "
            "else { conn.export(PROOF_LABEL)? };",
        )
    ],
    "hello-before-admission-door": [
        (
            RUNTIME + "joining.rs",
            "        self.read(link);\n    }\n\n    /// Reads the next frame of a link",
            f"        self.read(link);\n        if {on('hello-before-admission-door')} {{\n"
            "            self.greet(link);\n        }\n    }\n\n    /// Reads the next frame of a link",
        )
    ],
    "hello-before-admission-relayed": [
        (
            RUNTIME + "mesh/relay/onward.rs",
            "let _ = self.adopt_with(conn, hop.opened, Some(hop));",
            "let link = self.adopt_with(conn, hop.opened, Some(hop));\n"
            f"if {on('hello-before-admission-relayed')} {{ self.greet(&link); }}",
        )
    ],
    "superseded-from-anyone": [
        (
            RUNTIME + "joining.rs",
            "RefusedReason::Superseded && from.is_none() =>",
            f"RefusedReason::Superseded && from.is_none() && !{on('superseded-from-anyone')} =>",
        )
    ],
    "start-gone-from-anyone": [
        (
            RUNTIME + "joining.rs",
            "Frame::StartGone(_) if from.is_none() =>",
            f"Frame::StartGone(_) if from.is_none() && !{on('start-gone-from-anyone')} =>",
        )
    ],
    "proof-without-side": [
        (
            RUNTIME + "secret.rs",
            "    let side = side.label();",
            f"    let side: &[u8] = if {on('proof-without-side')} {{ b\"\" }} else {{ side.label() }};",
        )
    ],
    "proof-without-prover": [
        (
            RUNTIME + "secret.rs",
            "    let prover = &prover.0[..];",
            f"    let prover: &[u8] = if {on('proof-without-prover')} {{ &[] }} else {{ &prover.0[..] }};",
        )
    ],
}
