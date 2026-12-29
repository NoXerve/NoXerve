#!/usr/bin/env bash
# Builds the components that the tests run, from source, and names each
# file in $GITHUB_ENV for the steps after: no component is checked in. They
# build on the Rust release pinned in crates/noxerve-sdk/tests/ui/
# rustc-version, as the calls guest does, whatever release the job tests
# with, into one target directory under the workspace's, which the job's
# cache keeps. `make testdata` does the same on a developer's machine.
set -euo pipefail

root="$(pwd)"
# A Windows runner's bash names its paths its own way; the tests are native.
if command -v cygpath > /dev/null; then
  root="$(cygpath -m "$root")"
fi
target="$root/target/testdata"

pinned="$(cat crates/noxerve-sdk/tests/ui/rustc-version)"
rustup toolchain install "$pinned" --profile minimal --target wasm32-wasip2
for manifest in examples/hello examples/files examples/pi crates/noxerve-runtime/tests/level-one-guest \
  crates/cargo-noxerve/tests/laws-guest; do
  CARGO_TARGET_DIR="$target" cargo "+$pinned" build --locked --release --target wasm32-wasip2 \
    --manifest-path "$manifest/Cargo.toml"
done

built="$target/wasm32-wasip2/release"
{
  echo "NOXERVE_HELLO_WASM=$built/noxerve_example_hello.wasm"
  echo "NOXERVE_FILES_WASM=$built/noxerve_example_files.wasm"
  echo "NOXERVE_PI_WASM=$built/noxerve_example_pi.wasm"
  echo "NOXERVE_LEVEL_ONE_WASM=$built/noxerve_level_one_guest.wasm"
  echo "NOXERVE_LAWS_GUEST=$built/noxerve_laws_guest.wasm"
} >> "${GITHUB_ENV:?}"
