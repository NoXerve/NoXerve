#!/usr/bin/env bash
# Runs a `cargo test` that must fail, for the check of a planted bug
# (plants.py), and ends well only if its tests build and one of them fails.
# A planted build that does not compile proves nothing, and `! cargo test`
# would count it as found, since cargo fails either way. So this builds
# the tests first, and ends with 3 when they do not build, with 1 when
# they build and pass, and well when they build and one fails.
#
#     fails.sh cargo test [ARGS] [-- TEST ARGS]
if [[ ${1:-} != cargo || ${2:-} != test ]]; then
  echo "usage: fails.sh cargo test [ARGS] [-- TEST ARGS]" >&2
  exit 2
fi
shift 2
build=()
for arg in "$@"; do
  [[ $arg == -- ]] && break
  build+=("$arg")
done
if ! cargo test "${build[@]}" --no-run; then
  echo "fails.sh: the planted build does not compile: cargo test ${build[*]}" >&2
  exit 3
fi
if cargo test "$@"; then
  echo "fails.sh: every test passed: cargo test $*" >&2
  exit 1
fi
