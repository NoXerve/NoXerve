"""The bugs that plants.py plants in credentials, their check and what a
change of the trust set lifts (docs/security.md). Each entry names the
file, the text there, and the text that plants the bug, and each check
ends well only if a test finds it."""

from plants_paths import CREDENTIAL, FAILS, RUNTIME, on

PLANTS = {}

# A credential whose subject epoch is below its subject's floor is
# revoked, also one without a subject epoch, whose issued block
# holds no check that a floor fails (docs/protocol.md, section 14.7).
PLANTS |= {
    "floor-ignored": [
        (
            CREDENTIAL + "check.rs",
            "if self.trust.floor(&verified.subject) > verified.subject_epoch() {",
            f"if self.trust.floor(&verified.subject) > verified.subject_epoch() && !{on('floor-ignored')} {{",
        )
    ],
}

# A worker checks again, at its next use, a credential it checked before
# once a raised floor or a revoked id touches it (docs/protocol.md, section
# 14.10).
PLANTS |= {
    "stale-results": [
        (
            RUNTIME + "credentials/change.rs",
            "        after(self.floors.get(verified.subject()))\n            || verified",
            f"        !{on('stale-results')} && after(self.floors.get(verified.subject()))\n            || !{on('stale-results')} && verified",
        )
    ],
}

# A revoked issuer key never leaves the trust set, since a key may come
# back among the issuers (docs/protocol.md, section 14.5).
PLANTS |= {
    "unrevoke-allowed": [
        (
            CREDENTIAL + "check.rs",
            "return Some(Lifted::IssuerKey(*key));",
            f"if !{on('unrevoke-allowed')} {{ return Some(Lifted::IssuerKey(*key)); }}",
        )
    ],
}

# A revoked id leaves the trust set only once the set refuses, by its epoch
# or a floor, every credential its scope covers (docs/protocol.md, section
# 14.5).
PLANTS |= {
    "uncovered-lift": [
        (
            CREDENTIAL + "check.rs",
            "offered.revoked.get(*id) != Some(*scope) && !offered.refuses_all(scope)",
            f"offered.revoked.get(*id) != Some(*scope) && !offered.refuses_all(scope) && !{on('uncovered-lift')}",
        )
    ],
}

# A revoked id refuses only the credentials its scope covers, so that a
# scope naming another subject can lift nothing (docs/protocol.md, section
# 14.7).
PLANTS |= {
    "scope-unchecked": [
        (
            CREDENTIAL + "check.rs",
            ".is_some_and(|entry| entry.covers(verified))",
            f".is_some_and(|entry| entry.covers(verified) || {on('scope-unchecked')})",
        )
    ],
}

# The checker reads the epoch of an issued block from its encoding, never
# from the text the token library prints, which writes strings as they are
# (docs/protocol.md, section 14.7).
PLANTS |= {
    "printed-epoch": [
        (
            CREDENTIAL + "check.rs",
            "Ok((subject, epoch, issued_epoch(issued)))",
            f"Ok((subject, epoch, if {on('printed-epoch')} {{ token.print_block_source(0).unwrap_or_default()"
            ".lines().filter_map(|l| l.trim().strip_prefix(\"check if epoch($e), $e <= \")?"
            ".strip_suffix(';')?.parse::<u64>().ok()).min().unwrap_or(u64::MAX) }} "
            "else { issued_epoch(issued) }))",
        )
    ],
}

CHECKS = {
    "floor-ignored": FAILS + "-p noxerve-credential --test floors "
    "a_credential_below_its_subjects_floor_is_revoked -- --exact",
    "stale-results": FAILS + "-p noxerve-runtime --lib "
    "credentials::tests::a_raised_floor_revokes_its_subject_at_the_next_use -- --exact",
    "unrevoke-allowed": FAILS + "-p noxerve-runtime --lib "
    "credentials::tests::a_revoked_issuer_key_never_leaves -- --exact",
    "uncovered-lift": FAILS + "-p noxerve-runtime --lib "
    "credentials::tests::a_revoked_id_leaves_once_its_scope_is_refused -- --exact",
    "scope-unchecked": FAILS + "-p noxerve-credential --test revoked "
    "a_scope_of_another_subject_lifts_nothing -- --exact",
    "printed-epoch": FAILS + "-p noxerve-credential --test revoked "
    "an_epoch_is_read_from_the_encoding_not_the_print -- --exact",
}
