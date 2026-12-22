#!/bin/sh
# Design principle 16: the list of the hot paths over the depth limit,
# .github/deep-paths.txt, only gets shorter, and no hot path stops being
# measured. Compares the list and the paths of the test with their text
# at the commit given: a path that the list did not have there, or that
# it lists deeper, fails, and so does a path that the test measured there
# and no longer does. A list that the commit does not have starts here.
#
#     deep-paths.sh <commit>
set -eu
base=$1
list=.github/deep-paths.txt
test=crates/noxerve-runtime/src/sim/tests/depth.rs
if ! git cat-file -e "$base^{commit}" 2> /dev/null; then
  echo "::error::no commit $base to compare with: fetch it, or compare with another"
  exit 1
fi
# The names of the paths that the test measures, from its PATHS.
measured() {
  sed -n 's/^ *("\([a-z-]*\)", &\[.*/\1/p'
}
now=$(mktemp)
paths=$(mktemp)
before=$(mktemp)
paths_before=$(mktemp)
cp "$list" "$now"
measured < "$test" > "$paths"
if ! git show "$base:$list" > "$before" 2> /dev/null; then
  echo "$list is not at $base: the list starts here"
  exit 0
fi
git show "$base:$test" 2> /dev/null | measured > "$paths_before" || true
bad=0
for name in $(cat "$paths_before"); do
  if ! grep -qx "$name" "$paths"; then
    echo "::error::$name: measured at $base and no longer; a hot path stays measured (design principle 16)"
    bad=1
  fi
done
awk -v base="$base" '
  /^#/ || NF == 0 { next }
  FILENAME == ARGV[1] { depth[$1] = $2; next }
  !($1 in depth) {
    printf "::error::%s: not listed at %s; make the path shallower instead (design principle 16)\n", $1, base
    bad = 1
    next
  }
  $2 + 0 > depth[$1] + 0 {
    printf "::error::%s: listed at %s here, at %s at %s; the list only gets shorter\n", $1, $2, depth[$1], base
    bad = 1
  }
  END { exit bad }
' "$before" "$now" || bad=1
exit $bad
