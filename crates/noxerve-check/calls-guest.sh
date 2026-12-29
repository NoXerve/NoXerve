#!/usr/bin/env bash
# Runs the check of a planted bug whose test needs the calls guest. It
# builds the guest with the pinned Rust release first, and names it in
# NOXERVE_CALLS_GUEST. A guest that does not build ends the check with 3,
# as a planted build that does not compile does (fails.sh).
#
#     calls-guest.sh fails.sh cargo test [ARGS] [-- TEST ARGS]
root="$(cd "$(dirname "$0")/../.." && pwd)"
release="$(cat "$root/crates/noxerve-sdk/tests/ui/rustc-version")"
guest="$root/crates/noxerve-runtime/tests/calls-guest"
if ! rustup toolchain install "$release" --profile minimal --target wasm32-wasip2 ||
  ! cargo "+$release" build --locked --release --target wasm32-wasip2 --manifest-path "$guest/Cargo.toml"; then
  echo "calls-guest.sh: the calls guest does not build" >&2
  exit 3
fi
export NOXERVE_CALLS_GUEST="$guest/target/wasm32-wasip2/release/noxerve_calls_guest.wasm"
exec "$@"
