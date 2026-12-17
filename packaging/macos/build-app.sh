#!/usr/bin/env bash
# Builds dist/Skie.app from a release build.
#
#   packaging/macos/build-app.sh                 # arm64 (native) build
#   ARCH=universal packaging/macos/build-app.sh  # arm64 + x86_64 merged with lipo
#   ARCH=x86_64    packaging/macos/build-app.sh
#
# Environment:
#   ARCH           arm64 (default) | x86_64 | universal
#   BUNDLE_ID      CFBundleIdentifier (default io.github.skie.Skie)
#   SKIP_BUILD=1   reuse existing target/<triple>/release/skie binaries
#   DIST_DIR       output directory (default <repo>/dist)
#
# The bundle is NOT signed here; run packaging/macos/sign-notarize.sh afterwards.
set -euo pipefail
# shellcheck source=SCRIPTDIR/../lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"

[[ "$(uname -s)" == "Darwin" ]] || die "macOS only"
need cargo "install rustup"
need iconutil "part of macOS"

ARCH="${ARCH:-arm64}"
BUNDLE_ID="${BUNDLE_ID:-io.github.skie.Skie}"
VERSION="$(skie_version)"
[[ -n "$VERSION" ]] || die "could not read the workspace version"
BUILD="${BUILD_NUMBER:-$(git -C "$REPO_ROOT" rev-list --count HEAD 2>/dev/null || echo 1)}"

case "$ARCH" in
  arm64)     TRIPLES=(aarch64-apple-darwin) ;;
  x86_64)    TRIPLES=(x86_64-apple-darwin) ;;
  universal) TRIPLES=(aarch64-apple-darwin x86_64-apple-darwin) ;;
  *) die "ARCH must be arm64, x86_64 or universal (got '$ARCH')" ;;
esac

BINS=()
for triple in "${TRIPLES[@]}"; do
  if [[ -z "${SKIP_BUILD:-}" ]]; then
    log "cargo build --release ($triple)"
    rustup target add "$triple" >/dev/null 2>&1 || true
    (cd "$REPO_ROOT" && MACOSX_DEPLOYMENT_TARGET=12.0 cargo build --release --locked -p skie-app --target "$triple")
  fi
  bin="$REPO_ROOT/target/$triple/release/skie"
  [[ -x "$bin" ]] || die "missing $bin"
  BINS+=("$bin")
done

APP="$DIST_DIR/Skie.app"
log "assembling $APP ($ARCH, version $VERSION)"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

if [[ ${#BINS[@]} -gt 1 ]]; then
  need lipo "part of Xcode command line tools"
  lipo -create "${BINS[@]}" -output "$APP/Contents/MacOS/skie"
else
  cp "${BINS[0]}" "$APP/Contents/MacOS/skie"
fi
chmod 755 "$APP/Contents/MacOS/skie"

sed -e "s|@VERSION@|$VERSION|g" -e "s|@BUILD@|$BUILD|g" -e "s|@BUNDLE_ID@|$BUNDLE_ID|g" \
  "$REPO_ROOT/packaging/macos/Info.plist.in" > "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"

# Icon: resize the checked-in 1024px placeholder into an .iconset and compile it to .icns.
need sips "part of macOS"
ICONSET="$(mktemp -d)/Skie.iconset"
mkdir -p "$ICONSET"
SRC_ICON="$REPO_ROOT/packaging/assets/skie-1024.png"
for s in 16 32 128 256 512; do
  sips -z "$s" "$s" "$SRC_ICON" --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z "$((s * 2))" "$((s * 2))" "$SRC_ICON" --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/Skie.icns"
rm -rf "$(dirname "$ICONSET")"

plutil -lint "$APP/Contents/Info.plist" >/dev/null
log "architectures: $(lipo -archs "$APP/Contents/MacOS/skie")"
log "built $APP"
