#!/usr/bin/env bash
# Builds dist/skie_<version>_<arch>.deb and dist/skie-<version>-1.<arch>.rpm with nfpm.
#
#   packaging/linux/build-packages.sh
#
# Environment: SKIP_BUILD=1 reuses target/release/skie; DIST_DIR overrides the output dir.
# Needs: cargo, nfpm (https://nfpm.goreleaser.com/install/).
set -euo pipefail
# shellcheck source=SCRIPTDIR/../lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"

[[ "$(uname -s)" == "Linux" ]] || die "build Linux packages on Linux"
need nfpm "https://nfpm.goreleaser.com/install/"

VERSION="$(skie_version)"
export VERSION
case "$(uname -m)" in
  x86_64) export ARCH=amd64 ;;
  aarch64) export ARCH=arm64 ;;
  *) die "unsupported architecture $(uname -m)" ;;
esac

cd "$REPO_ROOT"
[[ -n "${SKIP_BUILD:-}" ]] || { log "cargo build --release"; cargo build --release --locked -p skie-app; }
[[ -x target/release/skie ]] || die "missing target/release/skie"

mkdir -p "$DIST_DIR"
for packager in deb rpm; do
  log "nfpm package --packager $packager"
  nfpm package --config packaging/linux/nfpm.yaml --packager "$packager" --target "$DIST_DIR/"
done
ls -1 "$DIST_DIR"
