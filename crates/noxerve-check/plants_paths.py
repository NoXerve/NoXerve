"""Where plants.py plants its bugs, and the switch that turns one on."""

import pathlib

ROOT = pathlib.Path(__file__).resolve().parents[2]
REPLICATION = "crates/noxerve-replication/src/"
EPOCH = REPLICATION + "epoch/operation.rs"
HOLD = REPLICATION + "hold.rs"
KEEP = REPLICATION + "hold/keep.rs"
ATTEMPT = REPLICATION + "hold/attempt.rs"
UNRELEASED = REPLICATION + "hold/unreleased.rs"
WAIT = REPLICATION + "hold/wait.rs"
VOTER = REPLICATION + "hold/voter.rs"
SIGNED = REPLICATION + "hold/signed.rs"
NAMED = REPLICATION + "hold/named.rs"
VOTES = REPLICATION + "hold/votes.rs"
REGISTER = REPLICATION + "register.rs"
REACH = "crates/noxerve-runtime/src/mesh/reach.rs"
MEMBERSHIP = "crates/noxerve-membership/src/"
VERDICT = MEMBERSHIP + "verdict.rs"
RUNTIME = "crates/noxerve-runtime/src/"
PLACEMENT = "crates/noxerve-placement/src/"
NET = "crates/noxerve-net/src/"
ISOLATION = RUNTIME + "host/isolation.rs"
TOOL = "crates/cargo-noxerve/src/"
PKG = "crates/noxerve-pkg/src/"
CREDENTIAL = "crates/noxerve-credential/src/"
DATATYPE = "crates/noxerve-datatype/src/"
BENCH = "crates/noxerve-bench/src/"

# The start of a check that a `cargo test` fails. It runs through fails.sh,
# which builds the tests first, so that a planted build that does not
# compile is not counted as found.
FAILS = "crates/noxerve-check/fails.sh cargo test --release --locked "
FAILS_ON_SEED_1 = "NOXERVE_SIM_SEEDS=1 " + FAILS


def on(name):
    return f'crate::planted("{name}")'


def on_runtime(name):
    return f'noxerve_replication::planted("{name}")'
