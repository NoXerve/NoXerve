#!/usr/bin/env bash
# Runs the checks of planted bugs that `plants.py --checks` prints, from the
# file given, one per line as a bug's name and its command, each with its
# bug turned on in NOXERVE_PLANTED. A check ends with 3 when the planted
# build it runs does not compile (fails.sh), and this says so apart from the
# checks that ran and missed their bug. It ends well only if every check
# found its bug, with 3 if any build did not compile, and with 1 otherwise.
#
#     found.sh <file>
blind=
unbuilt=
while read -r bug check <&3; do
  echo "== $bug: $check"
  status=0
  NOXERVE_PLANTED=$bug bash -c "$check" < /dev/null || status=$?
  case $status in
    0) ;;
    3) unbuilt="$unbuilt $bug" ;;
    *) blind="$blind $bug" ;;
  esac
done 3< "${1:?found.sh <file>}"
[[ -z $unbuilt ]] || echo "::error::the planted build does not compile, so these checks prove nothing:$unbuilt"
[[ -z $blind ]] || echo "::error::blind to the bug planted for them:$blind"
[[ -z $unbuilt ]] || exit 3
[[ -z $blind ]] || exit 1
