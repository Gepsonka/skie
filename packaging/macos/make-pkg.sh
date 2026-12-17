#!/usr/bin/env bash
# Packs dist/Skie.app into dist/Skie-<version>-<arch>.pkg, an installer that puts Skie.app in
# /Applications. The package is built unsigned; `sign-notarize.sh pkg` signs it with a
# "Developer ID Installer" identity (when one is available), notarizes and staples it.
#
# Environment:
#   APP_PATH       app bundle to pack (default dist/Skie.app)
#   PKG_SUFFIX     arch label in the file name (default: derived from the binary)
#   BUNDLE_ID      package identifier (default io.github.skie.Skie, as in build-app.sh)
#   DIST_DIR       output directory
# Sign + notarize the .app first (sign-notarize.sh app): the installer carries the bundle as is.
set -euo pipefail
# shellcheck source=SCRIPTDIR/../lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"

[[ "$(uname -s)" == "Darwin" ]] || die "macOS only"
need pkgbuild "part of macOS"
need productbuild "part of macOS"
APP="${APP_PATH:-$DIST_DIR/Skie.app}"
[[ -d "$APP" ]] || die "missing $APP (run build-app.sh first)"
BUNDLE_ID="${BUNDLE_ID:-io.github.skie.Skie}"

VERSION="$(skie_version)"
archs="$(lipo -archs "$APP/Contents/MacOS/skie" 2>/dev/null || echo unknown)"
case "$archs" in
  *arm64*x86_64*|*x86_64*arm64*) SUFFIX=universal ;;
  arm64) SUFFIX=arm64 ;;
  x86_64) SUFFIX=x86_64 ;;
  *) SUFFIX=unknown ;;
esac
SUFFIX="${PKG_SUFFIX:-$SUFFIX}"
PKG="$DIST_DIR/Skie-$VERSION-$SUFFIX.pkg"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/root/Applications"
# ditto keeps the code signature, extended attributes and symlinks intact.
ditto "$APP" "$STAGE/root/Applications/Skie.app"

# Install to /Applications even if another copy of the bundle exists elsewhere on disk
# (relocatable bundles would otherwise be "upgraded" in place, wherever they are).
pkgbuild --analyze --root "$STAGE/root" "$STAGE/components.plist" >/dev/null
plutil -replace 0.BundleIsRelocatable -bool NO "$STAGE/components.plist"

log "creating $PKG"
pkgbuild --root "$STAGE/root" \
  --component-plist "$STAGE/components.plist" \
  --identifier "$BUNDLE_ID" \
  --version "$VERSION" \
  --install-location / \
  "$STAGE/Skie-component.pkg" >/dev/null
payload="$(pkgutil --payload-files "$STAGE/Skie-component.pkg")"
[[ "$payload" == *"Applications/Skie.app/Contents/MacOS/skie"* ]] || die "the package does not contain Skie.app"

cat > "$STAGE/distribution.xml" <<EOF
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
  <title>Skie $VERSION</title>
  <options customize="never" require-scripts="false" hostArchitectures="arm64,x86_64"/>
  <domains enable_localSystem="true"/>
  <choices-outline><line choice="default"/></choices-outline>
  <choice id="default" title="Skie"><pkg-ref id="$BUNDLE_ID"/></choice>
  <pkg-ref id="$BUNDLE_ID" version="$VERSION" onConclusion="none">Skie-component.pkg</pkg-ref>
</installer-gui-script>
EOF

rm -f "$PKG"
productbuild --distribution "$STAGE/distribution.xml" --package-path "$STAGE" "$PKG" >/dev/null
log "built $PKG"
echo "$PKG"
