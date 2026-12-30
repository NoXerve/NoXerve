#!/bin/sh
# Draws the graphs of the examples again, with `cargo noxerve graph`, from
# each example's folder as its author has it, without its source and build
# output, and with the component CI built for it. It fails unless the
# folder imgs/graphs holds exactly the graphs drawn, byte for byte, and no
# other file. A graph is drawn from what a package declares and from
# nothing else, so it changes only when its example or the drawing does.
# The components come from .github/testdata.sh, which names them in the
# environment. On a failure, imgs/graphs is left holding the graphs drawn,
# which a failed run in CI uploads, ready to commit.
#
#     NOXERVE_HELLO_WASM=<component> graphs.sh
set -eu
: "${NOXERVE_HELLO_WASM:?names no component, and .github/testdata.sh builds it}"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

# The folder of an example, without src and target, and with its
# component where its manifest names it.
example() {
  mkdir "$scratch/$1"
  for f in "examples/$1"/* "examples/$1"/.[!.]*; do
    [ -e "$f" ] || continue
    case "${f##*/}" in
      src | target) ;;
      *) cp -R "$f" "$scratch/$1/" ;;
    esac
  done
  component=$(sed -n 's/^component *= *"\(.*\)"/\1/p' "examples/$1/manifest.toml")
  cp "$2" "$scratch/$1/${component:-service.wasm}"
}

example hello "$NOXERVE_HELLO_WASM"
cargo run --locked -q -p cargo-noxerve -- noxerve graph "$scratch/hello" -o "$scratch/graphs"

if ! diff -r "$scratch/graphs" imgs/graphs >/dev/null 2>&1; then
  diff -rq "$scratch/graphs" imgs/graphs || true
  rm -rf imgs/graphs
  cp -R "$scratch/graphs" imgs/graphs
  echo "::error::imgs/graphs is not what cargo noxerve graph draws for the examples, so commit the graphs it drew and remove any other file there"
  exit 1
fi
