#!/usr/bin/env bash
# Code signing + notarization, driven entirely by environment variables. It never needs, asks
# for or stores credentials on its own: with nothing set it falls back to an ad-hoc signature
# (runs locally, not distributable) and skips notarization.
#
#   sign-notarize.sh app [path/to/Skie.app]   sign (hardened runtime), notarize, staple
#   sign-notarize.sh dmg [path/to/Skie.dmg]   sign, notarize, staple the disk image
#   sign-notarize.sh pkg [path/to/Skie.pkg]   sign (Developer ID Installer), notarize, staple
#
# Signing
#   APPLE_SIGNING_IDENTITY     e.g. "Developer ID Application: Example Inc (TEAMID1234)".
#                              Unset or "-" => ad-hoc signature.
#   APPLE_CERTIFICATE          (CI) base64 of the exported Developer ID .p12
#   APPLE_CERTIFICATE_PASSWORD (CI) password of that .p12
#                              When both are set a throw-away keychain is created, the
#                              certificate imported, and (if unset) APPLE_SIGNING_IDENTITY is
#                              auto-detected from it.
#   APPLE_INSTALLER_IDENTITY   (pkg) e.g. "Developer ID Installer: Example Inc (TEAMID1234)".
#                              Auto-detected from the imported certificates when unset; with
#                              none available the .pkg stays unsigned and is not notarized.
#   APPLE_INSTALLER_CERTIFICATE, APPLE_INSTALLER_CERTIFICATE_PASSWORD
#                              (CI, optional) base64 .p12 of the Developer ID Installer
#                              certificate, when it is not in APPLE_CERTIFICATE already.
# Notarization (pick ONE credential set; skipped when none is complete)
#   APPLE_API_KEY_PATH, APPLE_API_KEY_ID, APPLE_API_ISSUER   App Store Connect API key (.p8)
#   APPLE_ID, APPLE_TEAM_ID, APPLE_APP_PASSWORD              Apple ID + app-specific password
# Other
#   NOTARIZE=0                 sign only
set -euo pipefail
# shellcheck source=SCRIPTDIR/../lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"

[[ "$(uname -s)" == "Darwin" ]] || die "macOS only"
need codesign "Xcode command line tools"

MODE="${1:-app}"
# shellcheck disable=SC2012 # newest .dmg by mtime; the names come from our own build
case "$MODE" in
  app) TARGET="${2:-$DIST_DIR/Skie.app}" ;;
  dmg) TARGET="${2:-$(ls -t "$DIST_DIR"/Skie-*.dmg 2>/dev/null | head -1)}" ;;
  pkg) TARGET="${2:-$(ls -t "$DIST_DIR"/Skie-*.pkg 2>/dev/null | head -1)}" ;;
  *) die "usage: sign-notarize.sh app|dmg|pkg [path]" ;;
esac
[[ -e "${TARGET:-}" ]] || die "nothing to sign at '${TARGET:-}'"
ENTITLEMENTS="$REPO_ROOT/packaging/macos/entitlements.plist"

KEYCHAIN=""
cleanup() {
  if [[ -n "$KEYCHAIN" ]]; then
    security delete-keychain "$KEYCHAIN" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

if [[ -n "${APPLE_CERTIFICATE:-}" && -n "${APPLE_CERTIFICATE_PASSWORD:-}" ]]; then
  need security "part of macOS"
  log "importing signing certificate into a temporary keychain"
  KEYCHAIN="$(mktemp -u "${TMPDIR:-/tmp}/skie-sign.XXXXXX").keychain-db"
  KC_PASS="$(uuidgen)"
  P12="$(mktemp)"
  printf '%s' "$APPLE_CERTIFICATE" | base64 --decode > "$P12"
  security create-keychain -p "$KC_PASS" "$KEYCHAIN"
  security set-keychain-settings -lut 3600 "$KEYCHAIN"
  security unlock-keychain -p "$KC_PASS" "$KEYCHAIN"
  security import "$P12" -k "$KEYCHAIN" -P "$APPLE_CERTIFICATE_PASSWORD" \
    -T /usr/bin/codesign -T /usr/bin/productsign >/dev/null
  rm -f "$P12"
  if [[ -n "${APPLE_INSTALLER_CERTIFICATE:-}" && -n "${APPLE_INSTALLER_CERTIFICATE_PASSWORD:-}" ]]; then
    P12="$(mktemp)"
    printf '%s' "$APPLE_INSTALLER_CERTIFICATE" | base64 --decode > "$P12"
    security import "$P12" -k "$KEYCHAIN" -P "$APPLE_INSTALLER_CERTIFICATE_PASSWORD" \
      -T /usr/bin/productsign >/dev/null
    rm -f "$P12"
  fi
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$KC_PASS" "$KEYCHAIN" >/dev/null
  read -r -a EXISTING_KEYCHAINS <<<"$(security list-keychains -d user | tr -d '"' | xargs)"
  security list-keychains -d user -s "$KEYCHAIN" "${EXISTING_KEYCHAINS[@]}"
  if [[ -z "${APPLE_SIGNING_IDENTITY:-}" ]]; then
    APPLE_SIGNING_IDENTITY="$(security find-identity -v -p codesigning "$KEYCHAIN" \
      | awk -F'"' '/Developer ID Application/{print $2; exit}')"
  fi
  if [[ -z "${APPLE_INSTALLER_IDENTITY:-}" ]]; then
    # Installer identities are not code-signing identities, so list them all.
    APPLE_INSTALLER_IDENTITY="$(security find-identity -v "$KEYCHAIN" \
      | awk -F'"' '/Developer ID Installer/{print $2; exit}')"
  fi
fi

if [[ "$MODE" == "pkg" ]]; then
  if [[ -z "${APPLE_INSTALLER_IDENTITY:-}" ]]; then
    log "no Developer ID Installer identity: leaving $TARGET unsigned (and not notarized)"
    exit 0
  fi
  need productsign "part of macOS"
  SIGNED="$(mktemp -d)/$(basename "$TARGET")"
  productsign --timestamp --sign "$APPLE_INSTALLER_IDENTITY" "$TARGET" "$SIGNED"
  mv -f "$SIGNED" "$TARGET"
  pkgutil --check-signature "$TARGET"
  log "signed $TARGET with '${APPLE_INSTALLER_IDENTITY}'"
  IDENTITY="$APPLE_INSTALLER_IDENTITY"
fi

if [[ "$MODE" != "pkg" ]]; then
  IDENTITY="${APPLE_SIGNING_IDENTITY:--}"
  SIGN=(codesign --force --timestamp --sign "$IDENTITY")
  if [[ "$IDENTITY" == "-" ]]; then
    log "no APPLE_SIGNING_IDENTITY: using an ad-hoc signature (local use only)"
    SIGN=(codesign --force --sign -)
  elif [[ "$MODE" == "app" ]]; then
    SIGN+=(--options runtime --entitlements "$ENTITLEMENTS")
  fi

  if [[ "$MODE" == "app" ]]; then
    # Sign nested code first (none today, but frameworks/helpers may appear), then the bundle.
    while IFS= read -r nested; do "${SIGN[@]}" "$nested"; done < <(
      find "$TARGET/Contents" \( -name '*.dylib' -o -name '*.framework' -o -name '*.xpc' \) 2>/dev/null)
  fi
  "${SIGN[@]}" "$TARGET"
  codesign --verify --deep --strict --verbose=1 "$TARGET"
  log "signed $TARGET with '${IDENTITY}'"
fi

# ---- notarization -----------------------------------------------------------
if [[ "$IDENTITY" == "-" || "${NOTARIZE:-1}" == "0" ]]; then
  log "skipping notarization"
  exit 0
fi

NOTARY=()
if [[ -n "${APPLE_API_KEY_PATH:-}" && -n "${APPLE_API_KEY_ID:-}" && -n "${APPLE_API_ISSUER:-}" ]]; then
  NOTARY=(--key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER")
elif [[ -n "${APPLE_ID:-}" && -n "${APPLE_TEAM_ID:-}" && -n "${APPLE_APP_PASSWORD:-}" ]]; then
  NOTARY=(--apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD")
else
  log "no complete notarization credentials in the environment: skipping notarization"
  exit 0
fi

need xcrun "Xcode command line tools"
SUBMIT="$TARGET"
if [[ "$MODE" == "app" ]]; then
  SUBMIT="$(mktemp -d)/Skie.zip"
  ditto -c -k --keepParent "$TARGET" "$SUBMIT"
fi
log "submitting to the Apple notary service (this can take a few minutes)"
xcrun notarytool submit "$SUBMIT" "${NOTARY[@]}" --wait
xcrun stapler staple "$TARGET"
xcrun stapler validate "$TARGET"
if [[ "$MODE" == "app" ]]; then
  spctl --assess --type execute --verbose=2 "$TARGET" || true
fi
log "notarized and stapled $TARGET"
