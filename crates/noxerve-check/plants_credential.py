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
            ".below_floor(&verified.subject, verified.subject_epoch())\n        {",
            f".below_floor(&verified.subject, verified.subject_epoch()) && !{on('floor-ignored')}\n        {{",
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
# or a floor, every credential its scope covers, and its scope changes only
# to one that covers all the scope held covered (docs/protocol.md, section
# 14.5).
PLANTS |= {
    "uncovered-lift": [
        (
            CREDENTIAL + "check.rs",
            "self.refuses_all(held) || scope.is_some_and(|s| held.within(s))",
            f"self.refuses_all(held) || scope.is_some_and(|s| held.within(s)) || {on('uncovered-lift')}",
        )
    ],
}

# A scope covers another only if it is of the same subject with a subject
# epoch and an epoch at least the other's, so that a revocation or a trust
# set may widen a scope and never narrow it (docs/protocol.md, section
# 14.5).
PLANTS |= {
    "within-reversed": [
        (
            CREDENTIAL + "check.rs",
            "other.holds(&self.subject, self.subject_epoch, self.epoch)",
            f"if {on('within-reversed')} {{ self.holds(&other.subject, other.subject_epoch, other.epoch) }} "
            "else { other.holds(&self.subject, self.subject_epoch, self.epoch) }",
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
            ".strip_suffix(';')?.parse::<u64>().ok()).min().unwrap_or(u64::MAX) } "
            "else { issued_epoch(issued) }))",
        )
    ],
}

# A string of an issued block that holds a control character or a `"`
# makes the block malformed, since the text the token library prints of it
# would not read as what it is (docs/protocol.md, section 14.7).
PLANTS |= {
    "unplain-accepted": [
        (
            CREDENTIAL + "check.rs",
            "if issued.unplain().is_some() {",
            f"if issued.unplain().is_some() && !{on('unplain-accepted')} {{",
        )
    ],
}

# Only the checker states the request, so a block of any kind that states
# a request predicate, by a fact or a rule, is malformed, and an issued
# block's own epoch fact cannot pass its epoch check (docs/protocol.md,
# section 14.7).
PLANTS |= {
    "request-facts": [
        (
            CREDENTIAL + "check.rs",
            "if read.iter().any(blocks::Block::states_request) {",
            f"if read.iter().any(blocks::Block::states_request) && !{on('request-facts')} {{",
        )
    ],
}

# A hello asks one action of the receiver's own service. One that names
# that service asks `admit`, to join its group, and every other, a
# client's or a worker's of another service, asks `connect`. So a
# credential that lets a peer connect never lets it join, and one to join
# connects only where a rule grants `connect` (docs/protocol.md, section
# 14.8). The first plant asks every hello `admit`, the second asks a
# worker of the group `connect`.
PLANTS |= {
    "client-asked-admit": [
        (
            RUNTIME + "joining/gate.rs",
            "let joins = hello.service.as_deref() == Some(self.service);",
            f"let joins = hello.service.as_deref() == Some(self.service) || {on('client-asked-admit')};",
        )
    ],
    "worker-asked-connect": [
        (
            RUNTIME + "joining/gate.rs",
            "let ask: fn(&str) -> Request = if joins {",
            f"let ask: fn(&str) -> Request = if joins && !{on('worker-asked-connect')} {{",
        )
    ],
}

# A grant holds its action to its own targets, so that a worker that may
# join its own group and connect to other services joins none of theirs
# (docs/protocol.md, section 14.3). The plant checks grants as the product
# of their actions and targets.
PLANTS |= {
    "restrictions-checked-as-product": [
        (
            CREDENTIAL + "credential.rs",
            "let targets: Vec<&Target> = grant.targets.iter().collect();",
            f"let targets: Vec<&Target> = if {on('restrictions-checked-as-product')} "
            "{ grants.iter().flat_map(|g| &g.targets).collect() } else { grant.targets.iter().collect() };",
        )
    ],
}

# A service reads whether a block is a third-party block, and whether a
# credential is narrowed to some restrictions, from the crate, so that
# one rule says both. The first plant reports no external signature on a
# third-party block, the second counts a block with the restrictions'
# checks whatever it trusts (docs/protocol.md, section 14.4).
PLANTS |= {
    "external-signature-unseen": [
        (
            CREDENTIAL + "credential.rs",
            "let external_signature = self.0.block_external_key(index).ok()?.is_some();",
            "let external_signature = self.0.block_external_key(index).ok()?.is_some()"
            f" && !{on('external-signature-unseen')};",
        )
    ],
    "narrowed-trusting-more": [
        (
            CREDENTIAL + "credential.rs",
            "&& plain(index)",
            f"&& ({on('narrowed-trusting-more')} || plain(index))",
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
    "within-reversed": FAILS + "-p noxerve-runtime --lib "
    "credentials::tests::a_revocation_and_a_trust_set_change_a_scope_by_one_rule -- --exact",
    "scope-unchecked": FAILS + "-p noxerve-credential --test revoked "
    "a_scope_of_another_subject_lifts_nothing -- --exact",
    "printed-epoch": FAILS + "-p noxerve-credential --test revoked "
    "an_epoch_is_read_from_the_encoding_not_the_print -- --exact",
    "unplain-accepted": FAILS + "-p noxerve-credential --test revoked "
    "a_string_that_prints_as_more_is_malformed -- --exact",
    "request-facts": FAILS + "-p noxerve-credential --test revoked "
    "only_the_checker_states_a_request_fact -- --exact",
    "client-asked-admit": FAILS + "-p noxerve-runtime --lib "
    "mesh::admitted::tests::an_admit_credential_connects_only_where_the_policy_grants_connect -- --exact",
    "worker-asked-connect": FAILS + "-p noxerve-runtime --lib "
    "mesh::admitted::tests::a_client_credential_cannot_join_as_a_worker -- --exact",
    "restrictions-checked-as-product": FAILS + "-p noxerve-credential --test credentials "
    "a_grant_holds_its_action_to_its_own_targets -- --exact",
    "external-signature-unseen": FAILS + "-p noxerve-credential --test credentials "
    "a_third_party_block_narrows_nothing -- --exact",
    "narrowed-trusting-more": FAILS + "-p noxerve-credential --test credentials "
    "a_block_that_trusts_more_narrows_nothing -- --exact",
}
