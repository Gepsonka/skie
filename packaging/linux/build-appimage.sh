#!/usr/bin/env bash
# Builds dist/Skie-<version>-<arch>.AppImage.
#
#   packaging/linux/build-appimage.sh
#
# Needs `appimagetool` on PATH (or APPIMAGETOOL=/path/to/appimagetool). Nothing is downloaded
# for you: get it from https://github.com/AppImage/appimagetool/releases.
#
# The AppImage bundles only the Skie binary; GPU/windowing libraries (Vulkan loader, Wayland,
# xkbcommon, fontconfig) come from the host because they must match the host's graphics drivers.
# Environment: SKIP_BUILD=1 reuses target/release/skie.
set -euo pipefail
# shellcheck source=SCRIPTDIR/../lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"

[[ "$(uname -s)" == "Linux" ]] || die "build the AppImage on Linux"
TOOL="${APPIMAGETOOL:-appimagetool}"
need "$TOOL" "https://github.com/AppImage/appimagetool/releases"

VERSION="$(skie_version)"
ARCH="$(uname -m)"   # appimagetool uses x86_64 / aarch64

cd "$REPO_ROOT"
[[ -n "${SKIP_BUILD:-}" ]] || { log "cargo build --release"; cargo build --release --locked -p skie-app; }
[[ -x target/release/skie ]] || die "missing target/release/skie"

APPDIR="$DIST_DIR/Skie.AppDir"
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" "$APPDIR/usr/share/metainfo" \
         "$APPDIR/usr/share/icons/hicolor/512x512/apps"
install -m755 target/release/skie "$APPDIR/usr/bin/skie"
install -m644 packaging/linux/skie.desktop "$APPDIR/usr/share/applications/skie.desktop"
install -m644 packaging/linux/skie.desktop "$APPDIR/skie.desktop"
install -m644 packaging/linux/io.github.skie.Skie.metainfo.xml "$APPDIR/usr/share/metainfo/"
install -m644 packaging/assets/skie-512.png "$APPDIR/usr/share/icons/hicolor/512x512/apps/skie.png"
install -m644 packaging/assets/skie-512.png "$APPDIR/skie.png"
cat > "$APPDIR/AppRun" <<'RUN'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/skie" "$@"
RUN
chmod +x "$APPDIR/AppRun"

OUT="$DIST_DIR/Skie-$VERSION-$ARCH.AppImage"
log "appimagetool -> $OUT"
ARCH="$ARCH" "$TOOL" "$APPDIR" "$OUT"
log "built $OUT"
