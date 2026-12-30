#!/bin/sh
# A published WIT version never changes (docs/packages.md, "API levels").
# Each line of .github/wit-published.txt names a WIT file, the package
# version it holds and the SHA-256 of the text it was published with. The
# file must still hold that version with that text, and a change of any
# kind, a comment too, goes into a new version instead. The list only
# grows, so every line of the list at the commit given must still be there
# as it was. A list that the commit does not have starts here.
#
#     wit-frozen.sh <commit>
set -eu
base=$1
list=.github/wit-published.txt
if ! git cat-file -e "$base^{commit}" 2> /dev/null; then
  echo "::error::no commit $base to compare with; fetch it, or compare with another"
  exit 1
fi
sha256() {
  if command -v sha256sum > /dev/null; then sha256sum; else shasum -a 256; fi | cut -d ' ' -f 1
}
entries() {
  sed '/^#/d; /^$/d' "$@"
}
bad=0
now=$(mktemp)
before=$(mktemp)
text=$(mktemp)
entries "$list" > "$now"
if git show "$base:$list" > "$before" 2> /dev/null; then
  gone=$(entries "$before" | grep -vxF -f "$now" || true)
  if [ -n "$gone" ]; then
    echo "$gone"
    echo "::error::these lines of $list at $base are gone or changed, and the list only grows"
    bad=1
  fi
else
  echo "$list is not at $base, so the list starts here"
fi
while read -r path version sum; do
  if [ ! -f "$path" ]; then
    echo "::error::$path held the published $version and is gone, though it stays while its level is served"
    bad=1
    continue
  fi
  cp "$path" "$text"
  if ! grep -qxF "package $version;" "$text"; then
    echo "::error::$path is listed with $version and its package line names another version"
    bad=1
  fi
  found=$(sha256 < "$text")
  if [ "$found" != "$sum" ]; then
    echo "::error::$path holds $version, published with SHA-256 $sum, and its text now has $found; a published version never changes, so the change goes into a new version"
    bad=1
  fi
done < "$now"
exit $bad
