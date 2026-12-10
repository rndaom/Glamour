#!/usr/bin/env bash
# Package a self-contained Linux x86_64 release archive for Glamour.
# Output: dist-release/glamour-linux-x86_64.tar.gz (+ .sha256)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

OUT_DIR="$REPO_ROOT/dist-release"
SKIP_BUILD=0
NO_GAME=0

usage() {
  cat <<'EOF'
Usage: package-release.sh [OPTIONS]

Build and package Glamour into dist-release/glamour-linux-x86_64.tar.gz with
a SHA-256 checksum file.

Options:
  --skip-build       Skip cargo build and panorama npm build; use existing outputs
  --no-game          Build Panorama assets with --no-game (no Valve host layout)
  --out-dir <DIR>    Output directory (default: dist-release)
  -h, --help         Show this help and exit
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    --no-game)
      NO_GAME=1
      shift
      ;;
    --out-dir)
      [[ $# -ge 2 ]] || { echo "Error: --out-dir requires a path" >&2; exit 2; }
      OUT_DIR="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  echo "Building glamour-agent (release)..."
  (cd "$REPO_ROOT" && cargo build --release -p glamour-agent --bin glamour-agent)

  echo "Building Panorama UI assets..."
  (
    cd "$REPO_ROOT/panorama"
    if [[ ! -d node_modules ]]; then
      npm ci
    fi
    if [[ "$NO_GAME" -eq 1 ]]; then
      npm run build -- --no-game
    else
      npm run build
    fi
  )
fi

AGENT_BIN="$REPO_ROOT/target/release/glamour-agent"
PANORAMA_FILES="$REPO_ROOT/panorama/dist/files"
PANORAMA_MANIFEST="$REPO_ROOT/panorama/dist/manifest.json"
LAUNCHER_SH="$REPO_ROOT/launcher/glamour-launch.sh"
INSTALL_SH="$REPO_ROOT/scripts/install.sh"
README_MD="$REPO_ROOT/README.md"
LICENSE_FILE="$REPO_ROOT/LICENSE"

for req in "$AGENT_BIN" "$LAUNCHER_SH" "$INSTALL_SH" "$README_MD"; do
  if [[ ! -f "$req" ]]; then
    echo "Error: missing required file: $req" >&2
    exit 1
  fi
done

if [[ ! -d "$PANORAMA_FILES" || ! -f "$PANORAMA_FILES/panorama/scripts/glamour.vjs_c" ]]; then
  echo "Error: missing compiled Panorama files in $PANORAMA_FILES" >&2
  exit 1
fi

ARCHIVE_NAME="glamour-linux-x86_64.tar.gz"
PKG_DIR_NAME="glamour-linux-x86_64"

STAGE_PARENT="$(mktemp -d "${TMPDIR:-/tmp}/glamour-release.XXXXXX")"
trap 'rm -rf "$STAGE_PARENT"' EXIT

STAGE_DIR="$STAGE_PARENT/$PKG_DIR_NAME"
mkdir -p "$STAGE_DIR/panorama/dist/files" "$STAGE_DIR/launcher" "$STAGE_DIR/scripts"

install -m 0755 "$AGENT_BIN" "$STAGE_DIR/glamour-agent"
cp -R "$PANORAMA_FILES"/. "$STAGE_DIR/panorama/dist/files/"
if [[ "$NO_GAME" -eq 1 ]]; then
  rm -f "$STAGE_DIR/panorama/dist/files/panorama/layout/hud_personal_best.vxml_c"
fi
if [[ -f "$PANORAMA_MANIFEST" ]]; then
  install -m 0644 "$PANORAMA_MANIFEST" "$STAGE_DIR/panorama/dist/manifest.json"
fi
install -m 0755 "$LAUNCHER_SH" "$STAGE_DIR/launcher/glamour-launch.sh"
install -m 0755 "$INSTALL_SH" "$STAGE_DIR/scripts/install.sh"
cp "$README_MD" "$STAGE_DIR/README.md"
if [[ -f "$LICENSE_FILE" ]]; then
  cp "$LICENSE_FILE" "$STAGE_DIR/LICENSE"
fi

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

ARCHIVE_PATH="$OUT_DIR/$ARCHIVE_NAME"
CHECKSUM_PATH="$OUT_DIR/$ARCHIVE_NAME.sha256"

tar -C "$STAGE_PARENT" -czf "$ARCHIVE_PATH" "$PKG_DIR_NAME"

if command -v sha256sum >/dev/null 2>&1; then
  (cd "$OUT_DIR" && sha256sum "$ARCHIVE_NAME" > "$ARCHIVE_NAME.sha256")
elif command -v shasum >/dev/null 2>&1; then
  (cd "$OUT_DIR" && shasum -a 256 "$ARCHIVE_NAME" > "$ARCHIVE_NAME.sha256")
else
  echo "Error: neither sha256sum nor shasum found" >&2
  exit 1
fi

HOST_PATCHED="no (--no-game standalone UI assets)"
if [[ -f "$STAGE_DIR/panorama/dist/files/panorama/layout/hud_personal_best.vxml_c" ]]; then
  HOST_PATCHED="yes (includes patched hud_personal_best.vxml_c)"
fi

echo "Packaged: $ARCHIVE_PATH"
echo "Checksum: $CHECKSUM_PATH"
cat "$CHECKSUM_PATH"
echo "Host layout included: $HOST_PATCHED"
