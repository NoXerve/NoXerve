#!/usr/bin/env bash
# Runs the check of a planted bug whose test packs the laws guest of
# cargo-noxerve. It builds the guest with the pinned Rust release first,
# and names it in NOXERVE_LAWS_GUEST. A guest that does not build ends the
# check with 3, as a planted build that does not compile does (fails.sh).
#
#     laws-guest.sh fails.sh cargo test [ARGS] [-- TEST ARGS]
root="$(cd "$(dirname "$0")/../.." && pwd)"
release="$(cat "$root/crates/noxerve-sdk/tests/ui/rustc-version")"
guest="$root/crates/cargo-noxerve/tests/laws-guest"
if ! rustup toolchain install "$release" --profile minimal --target wasm32-wasip2 ||
  ! cargo "+$release" build --locked --release --target wasm32-wasip2 --manifest-path "$guest/Cargo.toml"; then
  echo "laws-guest.sh: the laws guest does not build" >&2
  exit 3
fi
export NOXERVE_LAWS_GUEST="$guest/target/wasm32-wasip2/release/noxerve_laws_guest.wasm"
exec "$@"
