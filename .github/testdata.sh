#!/usr/bin/env bash
# Builds the components that the tests run, from source, and names each
# file in $GITHUB_ENV for the steps after: no component is checked in. The
# examples build on the stable release, whatever release the job tests
# with. `make testdata` does the same on a developer's machine.
set -euo pipefail

rustup toolchain install stable --profile minimal --target wasm32-wasip2
for example in hello files pi; do
  cargo +stable build --locked --release --target wasm32-wasip2 \
    --manifest-path "examples/$example/Cargo.toml"
done

root="$(pwd)"
# A Windows runner's bash names its paths its own way; the tests are native.
if command -v cygpath > /dev/null; then
  root="$(cygpath -m "$root")"
fi
release="target/wasm32-wasip2/release"
{
  echo "NOXERVE_HELLO_WASM=$root/examples/hello/$release/noxerve_example_hello.wasm"
  echo "NOXERVE_FILES_WASM=$root/examples/files/$release/noxerve_example_files.wasm"
  echo "NOXERVE_PI_WASM=$root/examples/pi/$release/noxerve_example_pi.wasm"
} >> "${GITHUB_ENV:?}"
