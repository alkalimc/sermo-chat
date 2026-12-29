#!/bin/bash
# Package a signed Sermo.app without mutating or re-signing it.
set -euo pipefail
if [[ $# != 2 || ! -d "$1" || "$2" != *.dmg ]]; then
  echo "Usage: $0 path/to/Sermo.app output.dmg" >&2
  exit 2
fi
app="$1"
out="$2"
if [[ -e "$out" || -L "$out" ]]; then
  echo "Output exists: $out" >&2
  exit 1
fi
codesign --verify --deep --strict "$app"
signature=$(codesign -dv --verbose=4 "$app" 2>&1)
if ! grep -Eq 'flags=.*\(.*runtime.*\)' <<<"$signature"; then
  echo "Expected a hardened runtime signature" >&2
  exit 1
fi
# Both interfaces must be supplied by the same executable in the bundle.
if [[ ! -x "$app/Contents/MacOS/sermo" || -n $(find "$app/Contents/MacOS" -mindepth 1 ! -name sermo -print -quit) ]]; then
  echo "Expected a single combined Sermo executable" >&2
  exit 1
fi
for name in Sermo Core Relay Lucide; do
  test -s "$app/Contents/Resources/Licenses/$name.txt" || { echo "Missing notice: $name" >&2; exit 1; }
done
stage=$(mktemp -d "${TMPDIR:-/tmp}/sermo-dmg.XXXXXXXX")
mounted=0
cleanup() {
  if (( mounted )); then
    hdiutil detach "$stage/check" >/dev/null || return 1
  fi
  rm -rf "$stage"
}
trap cleanup EXIT
mkdir "$stage/source" "$stage/check"
ditto "$app" "$stage/source/Sermo.app"
ln -s /Applications "$stage/source/Applications"
hdiutil create -quiet -srcfolder "$stage/source" -volname Sermo -fs HFS+ -format UDZO "$stage/Sermo.dmg"
hdiutil verify -quiet "$stage/Sermo.dmg"
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$stage/check" "$stage/Sermo.dmg"
mounted=1
test "$(readlink "$stage/check/Applications")" = /Applications
codesign --verify --deep --strict "$stage/check/Sermo.app"
cmp "$app/Contents/MacOS/sermo" "$stage/check/Sermo.app/Contents/MacOS/sermo"
hdiutil detach "$stage/check" >/dev/null
mounted=0
mv -n "$stage/Sermo.dmg" "$out"
test ! -e "$stage/Sermo.dmg"
shasum -a 256 "$out"
