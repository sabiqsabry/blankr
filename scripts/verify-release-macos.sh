#!/usr/bin/env bash
# Checks the macOS download of a published release the way a visitor gets it:
#   scripts/verify-release-macos.sh v2.0.0
# On a build machine (CI) it also starts the downloaded app; elsewhere it only inspects it,
# so that it never runs beside, or touches the data of, an installed copy.
set -euo pipefail

TAG="${1:?usage: scripts/verify-release-macos.sh vX.Y.Z}"
VERSION="${TAG#v}"
RELEASES="https://github.com/sabiqsabry/blankr/releases"
WORK="$(mktemp -d)"
MOUNT="$WORK/image"
cleanup() {
  hdiutil detach "$MOUNT" -quiet 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
fetch() { curl -fsSL --retry 5 --retry-delay 5 -o "$WORK/$1" "$RELEASES/download/$TAG/$1"; }

fetch SHA256SUMS.txt
for file in blankr-macOS-universal.dmg "blankr-$VERSION-macOS-universal.dmg" blankr-macOS.dmg; do
  fetch "$file"
  (cd "$WORK" && grep " $file\$" SHA256SUMS.txt | shasum -a 256 -c -)
  curl -fsSIL --retry 5 -o /dev/null "$RELEASES/latest/download/$file" || fail "the latest link for $file"
done

hdiutil attach "$WORK/blankr-macOS-universal.dmg" -nobrowse -readonly -quiet -mountpoint "$MOUNT"
[[ -L "$MOUNT/Applications" ]] || fail "the disk image has no shortcut to Applications"
ditto "$MOUNT/blankr.app" "$WORK/blankr.app"
APP="$WORK/blankr.app"
PANEL="$APP/Contents/Helpers/blankr.app"
LOGIN="$APP/Contents/Library/LoginItems/blankr. panel.app"
codesign --verify --deep --strict "$APP"
[[ $(plutil -extract CFBundleShortVersionString raw "$APP/Contents/Info.plist") == "$VERSION" ]] || fail "wrong version"
[[ $(plutil -extract CFBundleIdentifier raw "$APP/Contents/Info.plist") == com.blankr.app ]] || fail "wrong app id"
# One identity for every permission: the panel answers to the app's own identifier.
[[ $(plutil -extract CFBundleIdentifier raw "$PANEL/Contents/Info.plist") == com.blankr.app ]] || fail "the panel has another id"
[[ $(plutil -extract CFBundleIdentifier raw "$LOGIN/Contents/Info.plist") == com.blankr.app.panel ]] || fail "wrong login item id"
# macOS reads the reasons for the panel's permissions from the outer app, and ends a
# program that asks for one without.
for key in $(plutil -convert xml1 -o - "$PANEL/Contents/Info.plist" | grep -o 'NS[A-Za-z]*UsageDescription'); do
  plutil -extract "$key" raw "$APP/Contents/Info.plist" >/dev/null || fail "the app doesn't say why it needs $key"
done
for program in "$APP/Contents/MacOS/blankr" "$PANEL/Contents/MacOS/blankr-panel" "$LOGIN/Contents/MacOS/blankr-login"; do
  processors="$(lipo -archs "$program")"
  [[ $processors == *x86_64* && $processors == *arm64* ]] || fail "$program is only for $processors"
  if grep -qa BLANKR_TEST_ "$program"; then fail "$program carries test hooks"; fi
done
echo "The download is complete, signed, version $VERSION, for Apple silicon and Intel."

# macOS keeps permissions across updates only for a requirement that names the signing
# certificate (docs/signing.md). A warning, not a failure: older releases are ad hoc.
for bundle in "$APP" "$PANEL"; do
  requirement="$(codesign -dr - "$bundle" 2>/dev/null | sed -n 's/^#* *designated => //p')"
  echo "Identity macOS will remember for $(basename "$bundle"): $requirement"
  if [[ $requirement != *"certificate leaf"* ]]; then
    warning="$(basename "$bundle") is not signed with the certificate: an update loses its permissions"
    if [[ -n ${GITHUB_ACTIONS:-} ]]; then echo "::warning::$warning"; else echo "WARNING: $warning" >&2; fi
  fi
done

if [[ -n ${CI:-} ]]; then
  "$APP/Contents/MacOS/blankr" &
  editor=$!
  # Opened the way a person opens it: started unasked on a new Mac, where running in the
  # menu bar hasn't been switched on, the panel leaves again.
  "$PANEL/Contents/MacOS/blankr-panel" --show notes &
  panel=$!
  sleep 10
  kill -0 "$editor" || fail "the editor stopped by itself"
  kill -0 "$panel" || fail "the panel stopped by itself"
  kill "$editor" "$panel"
  echo "The editor and the panel run on this $(uname -m) Mac with macOS $(sw_vers -productVersion)."
fi
