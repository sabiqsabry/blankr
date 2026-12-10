#!/usr/bin/env bash
# Builds blankr.app (and, with --dmg, the disk image) into dist/.
#
#   scripts/build-macos.sh                 this Mac's processor only (fast)
#   scripts/build-macos.sh --universal     Apple silicon and Intel
#   scripts/build-macos.sh --universal --dmg
#
# BLANKR_BUNDLE_ID builds a separate test copy that shares nothing with the installed app.
# BLANKR_TEST_HOOKS=1 adds the hooks automated tests use; never for a release.
#
# Signing (see docs/signing.md). macOS ties the Accessibility permission to the code's
# identity, so a build that is signed differently every time is a new app after every
# update and people have to grant the permission again.
#   BLANKR_SIGN_IDENTITY   name or SHA-1 of a code signing certificate. Every build signed
#                          with the same one keeps its permissions. Unset: ad-hoc signing.
#   BLANKR_SIGN_KEYCHAIN   keychain file holding it (default: the keychains in the search list).
#   BLANKR_ADHOC_STABLE_DR=1  ad-hoc builds with a requirement that names only the app id.
#                          Not verified with macOS's permission database and weaker (any ad-hoc
#                          program with that id would match), so it is off unless asked for.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
. scripts/cargo-env.sh
UNIVERSAL=0
DMG=0
for argument in "$@"; do
  case "$argument" in
    --universal) UNIVERSAL=1 ;;
    --dmg) DMG=1 ;;
    *) echo "unknown option: $argument" >&2; exit 2 ;;
  esac
done

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
BUILD="${BLANKR_BUILD:-17}"
BUNDLE_ID="${BLANKR_BUNDLE_ID:-com.blankr.app}"
export MACOSX_DEPLOYMENT_TARGET=13.0
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
DIST="$ROOT/dist"
APP="$DIST/blankr.app"

if [[ $UNIVERSAL == 1 ]]; then
  TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
else
  TARGETS=("$(rustc -vV | sed -n 's/^host: //p')")
fi
FEATURES=()
if [[ ${BLANKR_TEST_HOOKS:-0} == 1 ]]; then
  [[ $BUNDLE_ID == com.blankr.app ]] && { echo "test hooks need a separate BLANKR_BUNDLE_ID" >&2; exit 2; }
  FEATURES=(--features blankr-editor/test-hooks,blankr-panel/test-hooks)
fi
SIGN_IDENTITY="${BLANKR_SIGN_IDENTITY:-}"
SIGN_KEYCHAIN="${BLANKR_SIGN_KEYCHAIN:-}"
if [[ -n $SIGN_IDENTITY ]]; then
  # Without -v: a self-signed certificate is listed as not trusted, and signs all the same.
  # (No grep -q: leaving early would fail the pipeline under pipefail.)
  security find-identity -p codesigning ${SIGN_KEYCHAIN:+"$SIGN_KEYCHAIN"} | grep -F "$SIGN_IDENTITY" >/dev/null ||
    { echo "signing identity \"$SIGN_IDENTITY\" not found; see docs/signing.md" >&2; exit 1; }
  echo "Signing with \"$SIGN_IDENTITY\": permissions macOS has granted survive updates."
else
  echo "Signing ad hoc: macOS will treat every build as a new app and ask for Accessibility again." >&2
  echo "(Set BLANKR_SIGN_IDENTITY to keep permissions across updates: docs/signing.md)" >&2
fi

# sign <path> <identifier>
sign() {
  if [[ -n $SIGN_IDENTITY ]]; then
    # The default requirement is then: identifier "<id>" and certificate leaf = H"<hash>".
    codesign --force --sign "$SIGN_IDENTITY" ${SIGN_KEYCHAIN:+--keychain "$SIGN_KEYCHAIN"} --timestamp=none "$1"
  elif [[ ${BLANKR_ADHOC_STABLE_DR:-0} == 1 ]]; then
    codesign --force --sign - --timestamp=none -r="designated => identifier \"$2\"" "$1"
  else
    codesign --force --sign - --timestamp=none "$1"
  fi
}

for target in "${TARGETS[@]}"; do
  cargo build --release --locked --target "$target" --bins ${FEATURES[@]+"${FEATURES[@]}"}
done

# One executable per program, holding every requested processor type.
combine() {
  local name="$1" output="$2" inputs=()
  for target in "${TARGETS[@]}"; do inputs+=("$TARGET_DIR/$target/release/$name"); done
  lipo -create "${inputs[@]}" -output "$output"
}

# Fills in an Info.plist template.
plist() {
  sed -e "s/__BUNDLE_ID__/$2/" -e "s/__VERSION__/$VERSION/" -e "s/__BUILD__/$BUILD/" "$1" > "$3"
  plutil -lint -s "$3"
}

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
combine blankr "$APP/Contents/MacOS/blankr"
plist packaging/macos/Info.plist "$BUNDLE_ID" "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"
# The name the Finder, Dock and Spotlight show, full stop included.
mkdir -p "$APP/Contents/Resources/en.lproj"
cp packaging/macos/InfoPlist.strings "$APP/Contents/Resources/en.lproj/"
xcrun actool assets/macos/Assets.xcassets --compile "$APP/Contents/Resources" --platform macosx \
  --minimum-deployment-target "$MACOSX_DEPLOYMENT_TARGET" --app-icon AppIcon \
  --output-partial-info-plist "$TARGET_DIR/icon.plist" > /dev/null
[[ -f THIRD_PARTY_NOTICES.md ]] && cp THIRD_PARTY_NOTICES.md "$APP/Contents/Resources/"

# The menu bar panel is an app inside the app with the app's own identifier, so that every
# permission is granted to one program, "blankr." (docs/architecture.md).
HELPER="$APP/Contents/Helpers/blankr.app"
mkdir -p "$HELPER/Contents/MacOS" "$HELPER/Contents/Resources/en.lproj"
combine blankr-panel "$HELPER/Contents/MacOS/blankr-panel"
plist packaging/macos/Panel-Info.plist "$BUNDLE_ID" "$HELPER/Contents/Info.plist"
cp "$APP/Contents/Resources/AppIcon.icns" "$HELPER/Contents/Resources/"
cp packaging/macos/InfoPlist.strings "$HELPER/Contents/Resources/en.lproj/"
sign "$HELPER" "$BUNDLE_ID"
# macOS may read the reasons for the panel's permissions from either bundle, and ends a
# program that asks for one without.
for key in $(grep -o 'NS[A-Za-z]*UsageDescription' "$HELPER/Contents/Info.plist"); do
  plutil -extract "$key" raw "$APP/Contents/Info.plist" >/dev/null ||
    { echo "packaging/macos/Info.plist needs $key, as Panel-Info.plist has" >&2; exit 1; }
done

# The login item, where the panel was up to 2.2.0 and under the identifier it had.
LOGIN="$APP/Contents/Library/LoginItems/blankr. panel.app"
mkdir -p "$LOGIN/Contents/MacOS" "$LOGIN/Contents/Resources"
combine blankr-login "$LOGIN/Contents/MacOS/blankr-login"
plist packaging/macos/Login-Info.plist "$BUNDLE_ID.panel" "$LOGIN/Contents/Info.plist"
cp "$APP/Contents/Resources/AppIcon.icns" "$LOGIN/Contents/Resources/"
sign "$LOGIN" "$BUNDLE_ID.panel"

sign "$APP" "$BUNDLE_ID"
codesign --verify --deep --strict "$APP"
echo "Built $APP ($VERSION)"
echo "Identity macOS will remember: $(codesign -dr - "$HELPER" 2>&1 | sed -n 's/^#* *designated => //p')"

if [[ $DMG == 1 ]]; then
  # The processors the download runs on, as its name says.
  case "$UNIVERSAL ${TARGETS[0]}" in
    1*) ARCH=universal ;;
    *aarch64*) ARCH=arm64 ;;
    *) ARCH=x64 ;;
  esac
  STAGE="$(mktemp -d)"
  trap 'rm -rf "$STAGE"' EXIT
  ditto "$APP" "$STAGE/blankr.app"
  ln -s /Applications "$STAGE/Applications"
  IMAGE="$DIST/blankr-$VERSION-macOS-$ARCH.dmg"
  rm -f "$IMAGE"
  hdiutil create -quiet -volname "blankr." -srcfolder "$STAGE" -ov -format UDZO -imagekey zlib-level=9 "$IMAGE"
  cp "$IMAGE" "$DIST/blankr-macOS-$ARCH.dmg"
  ls -lh "$IMAGE"
fi
