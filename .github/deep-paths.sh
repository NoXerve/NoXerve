#!/bin/sh
# Design principle 16: the list of the hot paths over the depth limit,
# .github/deep-paths.txt, only gets shorter. Compares it with its text at
# the commit given: a path that the list did not have there, or that it
# lists deeper, fails. A list that the commit does not have starts here.
#
#     deep-paths.sh <commit>
set -eu
base=$1
list=.github/deep-paths.txt
now=$(mktemp)
before=$(mktemp)
cp "$list" "$now"
if ! git show "$base:$list" > "$before" 2> /dev/null; then
  echo "$list is not at $base: the list starts here"
  exit 0
fi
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
' "$before" "$now"
