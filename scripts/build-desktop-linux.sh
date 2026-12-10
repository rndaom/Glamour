#!/usr/bin/env bash
# Build and package the Glamour desktop application for Linux (x86_64).
# Stages glamour-agent + standalone Panorama runtime assets into
# apps/glamour/src-tauri/resources/runtime/, runs Tauri bundling (AppImage by
# default), and falls back cleanly to a portable .tar.gz + .desktop launcher
# archive if linuxdeploy/AppImage tooling is unavailable offline.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

OUT_DIR="$REPO_ROOT/dist-release"
BUNDLES="appimage"
SKIP_AGENT=0
SKIP_PANORAMA=0

usage() {
  cat <<'EOF'
Usage: build-desktop-linux.sh [OPTIONS]

Build the Glamour desktop app for Linux and write release artifacts plus
.sha256 checksums into dist-release/.

Options:
  --skip-agent         Reuse existing target/release/glamour-agent
  --skip-panorama      Do not rebuild missing Panorama assets (fail if absent)
  --bundles <LIST>     Tauri bundle targets (default: appimage; e.g. appimage,deb,rpm)
  --out-dir <DIR>      Output directory (default: dist-release)
  -h, --help           Show this help and exit
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-agent)
      SKIP_AGENT=1
      shift
      ;;
    --skip-panorama)
      SKIP_PANORAMA=1
      shift
      ;;
    --bundles)
      [[ $# -ge 2 ]] || { echo "Error: --bundles requires a comma-separated list" >&2; exit 2; }
      BUNDLES="$2"
      shift 2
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

APP_DIR="$REPO_ROOT/apps/glamour"
TAURI_DIR="$APP_DIR/src-tauri"
RUNTIME_DIR="$TAURI_DIR/resources/runtime"

if [[ ! -f "$APP_DIR/package.json" || ! -f "$TAURI_DIR/Cargo.toml" ]]; then
  echo "Error: Glamour Tauri app not found under $APP_DIR" >&2
  exit 1
fi

write_sha256() {
  local target_file="$1"
  local dir base
  dir="$(dirname "$target_file")"
  base="$(basename "$target_file")"
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$dir" && sha256sum "$base" > "$base.sha256")
  elif command -v shasum >/dev/null 2>&1; then
    (cd "$dir" && shasum -a 256 "$base" > "$base.sha256")
  else
    echo "Error: neither sha256sum nor shasum found" >&2
    exit 1
  fi
}

normalize_name() {
  local base="$1"
  case "$base" in
    glamour_*) echo "Glamour_${base#glamour_}" ;;
    glamour-*) echo "Glamour_${base#glamour-}" ;;
    Glamour-*) echo "Glamour_${base#Glamour-}" ;;
    *) echo "$base" ;;
  esac
}

# 1. Build glamour-agent unless --skip-agent was passed
if [[ "$SKIP_AGENT" -eq 0 ]]; then
  echo "Building glamour-agent (release)..."
  (cd "$REPO_ROOT" && cargo build --release -p glamour-agent --bin glamour-agent)
fi

AGENT_BIN="$REPO_ROOT/target/release/glamour-agent"
if [[ ! -f "$AGENT_BIN" ]]; then
  echo "Error: missing $AGENT_BIN (omit --skip-agent or build glamour-agent first)" >&2
  exit 1
fi

# 2. Build standalone Panorama UI assets (--no-game) unless --skip-panorama was passed
PANORAMA_FILES="$REPO_ROOT/panorama/dist/files"
PANORAMA_MANIFEST="$REPO_ROOT/panorama/dist/manifest.json"
if [[ "$SKIP_PANORAMA" -eq 0 ]]; then
  echo "Building standalone Panorama UI assets (--no-game)..."
  (
    cd "$REPO_ROOT/panorama"
    if [[ ! -d node_modules ]]; then
      npm ci
    fi
    npm run build -- --no-game
  )
fi
if [[ ! -f "$PANORAMA_FILES/panorama/scripts/glamour.vjs_c" || ! -f "$PANORAMA_MANIFEST" ]]; then
  echo "Error: missing Panorama dist assets in $REPO_ROOT/panorama/dist" >&2
  exit 1
fi

LAUNCHER_SH="$REPO_ROOT/launcher/glamour-launch.sh"
if [[ ! -f "$LAUNCHER_SH" ]]; then
  echo "Error: missing $LAUNCHER_SH" >&2
  exit 1
fi

# 3. Stage runtime bundle into apps/glamour/src-tauri/resources/runtime/
echo "Staging runtime resources into $RUNTIME_DIR..."
rm -rf "$RUNTIME_DIR"
mkdir -p "$RUNTIME_DIR/panorama/dist/files" "$RUNTIME_DIR/launcher"
install -m 0755 "$AGENT_BIN" "$RUNTIME_DIR/glamour-agent"
cp -R "$PANORAMA_FILES"/. "$RUNTIME_DIR/panorama/dist/files/"
# Never ship Valve's proprietary host layout inside distributable desktop bundles.
rm -f "$RUNTIME_DIR/panorama/dist/files/panorama/layout/hud_personal_best.vxml_c"
install -m 0644 "$PANORAMA_MANIFEST" "$RUNTIME_DIR/panorama/dist/manifest.json"
install -m 0755 "$LAUNCHER_SH" "$RUNTIME_DIR/launcher/glamour-launch.sh"

# 4. Install frontend dependencies if needed and build frontend
echo "Building Glamour frontend..."
(
  cd "$APP_DIR"
  if [[ ! -d node_modules ]]; then
    if [[ -f package-lock.json ]]; then
      npm ci
    else
      npm install
    fi
  fi
  npm run typecheck
  npm run build
)

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

APP_VERSION="$(node -e 'console.log(require(process.argv[1]).version || "0.0.0")' "$APP_DIR/package.json")"

# 5. Build Tauri bundles (AppImage / deb / rpm) with offline portable fallback
BUILT_FILES=()
BUILD_MODE="tauri-bundles"

echo "Running Tauri Linux build (--bundles $BUNDLES)..."
if (cd "$APP_DIR" && NO_STRIP=true npx tauri build --bundles "$BUNDLES"); then
  # Guard against Tauri resource-glob flattening regressions: verify nested runtime files
  # were preserved inside the built AppImage staging tree / .deb archive.
  for bundle_root in "$TAURI_DIR/target/release/bundle" "$REPO_ROOT/target/release/bundle"; do
    appdir_runtime="$bundle_root/appimage/Glamour.AppDir/usr/lib/Glamour/runtime"
    if [[ -d "$bundle_root/appimage/Glamour.AppDir" ]]; then
      for req in \
        "$appdir_runtime/glamour-agent" \
        "$appdir_runtime/launcher/glamour-launch.sh" \
        "$appdir_runtime/panorama/dist/manifest.json" \
        "$appdir_runtime/panorama/dist/files/panorama/scripts/glamour.vjs_c"; do
        if [[ ! -f "$req" ]]; then
          echo "Error: packaged AppImage missing expected nested runtime file: $req" >&2
          exit 1
        fi
      done
    fi
  done

  shopt -s nullglob
  for bundle_root in "$TAURI_DIR/target/release/bundle" "$REPO_ROOT/target/release/bundle"; do
    for artifact in "$bundle_root"/appimage/*.AppImage "$bundle_root"/deb/*.deb "$bundle_root"/rpm/*.rpm; do
      dest_name="$(normalize_name "$(basename "$artifact")")"
      dest_path="$OUT_DIR/$dest_name"
      cp -f "$artifact" "$dest_path"
      if [[ "$dest_name" == *.AppImage ]]; then
        chmod 0755 "$dest_path"
      fi
      write_sha256 "$dest_path"
      BUILT_FILES+=("$dest_path")
    done
  done
  shopt -u nullglob
else
  echo "Warning: Tauri bundler ($BUNDLES) failed (for example, linuxdeploy unavailable offline)." >&2
  echo "Falling back to portable Linux .tar.gz + .desktop package..." >&2
fi

if [[ ${#BUILT_FILES[@]} -eq 0 ]]; then
  BUILD_MODE="portable-fallback"
  echo "Building Glamour Linux release binary..."
  (cd "$REPO_ROOT" && cargo build --release --manifest-path "$TAURI_DIR/Cargo.toml")

  GLAMOUR_BIN=""
  for candidate in \
    "$TAURI_DIR/target/release/glamour" \
    "$TAURI_DIR/target/release/glamour-desktop" \
    "$TAURI_DIR/target/release/Glamour" \
    "$REPO_ROOT/target/release/glamour" \
    "$REPO_ROOT/target/release/glamour-desktop" \
    "$REPO_ROOT/target/release/Glamour"; do
    if [[ -f "$candidate" && -x "$candidate" ]]; then
      GLAMOUR_BIN="$candidate"
      break
    fi
  done

  if [[ -z "$GLAMOUR_BIN" ]]; then
    echo "Error: compiled Glamour binary not found after cargo build --release" >&2
    exit 1
  fi

  PKG_DIR_NAME="Glamour_${APP_VERSION}_x86_64-linux"
  ARCHIVE_NAME="${PKG_DIR_NAME}-portable.tar.gz"
  STAGE_PARENT="$(mktemp -d "${TMPDIR:-/tmp}/glamour-linux-portable.XXXXXX")"
  trap 'rm -rf "$STAGE_PARENT"' EXIT

  STAGE_DIR="$STAGE_PARENT/$PKG_DIR_NAME"
  mkdir -p "$STAGE_DIR/bin" "$STAGE_DIR/resources"
  install -m 0755 "$GLAMOUR_BIN" "$STAGE_DIR/bin/glamour"
  cp -R "$RUNTIME_DIR" "$STAGE_DIR/resources/runtime"
  cp "$REPO_ROOT/README.md" "$STAGE_DIR/README.md"
  if [[ -f "$REPO_ROOT/LICENSE" ]]; then
    cp "$REPO_ROOT/LICENSE" "$STAGE_DIR/LICENSE"
  fi

  cat > "$STAGE_DIR/glamour.desktop" <<'EOF'
[Desktop Entry]
Name=Glamour
Comment=VAC-safe multiplayer cosmetic & audio mod sync for Deadlock
Exec=glamour
Terminal=false
Type=Application
Categories=Game;Utility;
EOF

  cat > "$STAGE_DIR/install-desktop-entry.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
mkdir -p "$APP_DIR"
EXEC_PATH="$HERE/bin/glamour" awk '
  /^Exec=/ { printf "Exec=\"%s\"\n", ENVIRON["EXEC_PATH"]; next }
  { print }
' "$HERE/glamour.desktop" > "$APP_DIR/glamour.desktop"
chmod 0644 "$APP_DIR/glamour.desktop"
echo "Installed desktop launcher: $APP_DIR/glamour.desktop"
EOF
  chmod 0755 "$STAGE_DIR/install-desktop-entry.sh"

  ARCHIVE_PATH="$OUT_DIR/$ARCHIVE_NAME"
  tar -C "$STAGE_PARENT" -czf "$ARCHIVE_PATH" "$PKG_DIR_NAME"
  write_sha256 "$ARCHIVE_PATH"
  BUILT_FILES+=("$ARCHIVE_PATH")
fi

echo ""
echo "=== Glamour Linux Build Summary ($BUILD_MODE) ==="
for f in "${BUILT_FILES[@]}"; do
  echo "Artifact: $f"
  echo "Checksum: $(cat "$f.sha256")"
done
