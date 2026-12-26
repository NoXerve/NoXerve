#!/usr/bin/env bash
# Builds the components that the tests run, from source, and names each
# file in $GITHUB_ENV for the steps after: no component is checked in. The
# examples build on the stable release, whatever release the job tests
# with, into one target directory under the workspace's, which the job's
# cache keeps. `make testdata` does the same on a developer's machine.
set -euo pipefail

root="$(pwd)"
# A Windows runner's bash names its paths its own way; the tests are native.
if command -v cygpath > /dev/null; then
  root="$(cygpath -m "$root")"
fi
target="$root/target/testdata"

rustup toolchain install stable --profile minimal --target wasm32-wasip2
for example in hello files pi; do
  CARGO_TARGET_DIR="$target" cargo +stable build --locked --release --target wasm32-wasip2 \
    --manifest-path "examples/$example/Cargo.toml"
done

release="$target/wasm32-wasip2/release"
{
  echo "NOXERVE_HELLO_WASM=$release/noxerve_example_hello.wasm"
  echo "NOXERVE_FILES_WASM=$release/noxerve_example_files.wasm"
  echo "NOXERVE_PI_WASM=$release/noxerve_example_pi.wasm"
} >> "${GITHUB_ENV:?}"
