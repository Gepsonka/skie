#!/usr/bin/env bash
# Packs dist/Skie.app into dist/Skie-<version>-<arch>.dmg (drag-to-Applications layout).
#
# Environment:
#   APP_PATH       app bundle to pack (default dist/Skie.app)
#   DMG_SUFFIX     arch label in the file name (default: derived from the binary)
#   DIST_DIR       output directory
# Sign + notarize the .app first (sign-notarize.sh app), then build the DMG, then
# `sign-notarize.sh dmg` to sign, notarize and staple the disk image itself.
set -euo pipefail
# shellcheck source=SCRIPTDIR/../lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"

need hdiutil "part of macOS"
APP="${APP_PATH:-$DIST_DIR/Skie.app}"
[[ -d "$APP" ]] || die "missing $APP (run build-app.sh first)"

VERSION="$(skie_version)"
archs="$(lipo -archs "$APP/Contents/MacOS/skie" 2>/dev/null || echo unknown)"
case "$archs" in
  *arm64*x86_64*|*x86_64*arm64*) SUFFIX=universal ;;
  arm64) SUFFIX=arm64 ;;
  x86_64) SUFFIX=x86_64 ;;
  *) SUFFIX=unknown ;;
esac
SUFFIX="${DMG_SUFFIX:-$SUFFIX}"
DMG="$DIST_DIR/Skie-$VERSION-$SUFFIX.dmg"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
cp -R "$APP" "$STAGE/Skie.app"
ln -s /Applications "$STAGE/Applications"

rm -f "$DMG"
log "creating $DMG"
hdiutil create -volname "Skie $VERSION" -srcfolder "$STAGE" -fs HFS+ -format UDZO -ov "$DMG" >/dev/null
hdiutil verify "$DMG" >/dev/null
log "built $DMG"
echo "$DMG"
