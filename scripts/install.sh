#!/usr/bin/env bash
# Glamour installer / uninstaller for Linux (Proton / Steam).
# Works both from a git checkout and from an extracted release archive.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -x "$SCRIPT_DIR/glamour-agent" || -f "$SCRIPT_DIR/launcher/glamour-launch.sh" ]]; then
  BUNDLE_ROOT="$SCRIPT_DIR"
else
  BUNDLE_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
fi

PREFIX="${XDG_DATA_HOME:-$HOME/.local/share}/glamour"
CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/glamour"
CACHE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/glamour"
STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/glamour"
CUSTOM_CONFIG_DIR=0
CITADEL_DIR=""
SERVER_URL=""
BRIDGE_URL=""
UNINSTALL=0
PURGE=0

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Install Glamour into ~/.local/share/glamour/ (or --prefix) and print the
Steam Launch Option for Deadlock.

Options:
  --prefix <DIR>        Install directory (default: ~/.local/share/glamour)
  --config-dir <DIR>    Config/library directory (default: ~/.config/glamour)
  --citadel-dir <PATH>  Path to Deadlock's game/citadel (or Deadlock root)
  --server-url <URL>    Embed custom sync server URL in installed launcher
  --bridge-url <URL>    Embed custom Panorama bridge URL in installed launcher
  --uninstall           Remove installed Glamour files and clean gameinfo.gi
  --purge               With --uninstall, also remove config, cache, logs, and library/
  -h, --help            Show this help and exit
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --prefix)
      [[ $# -ge 2 ]] || { echo "Error: --prefix requires a path" >&2; exit 2; }
      PREFIX="$2"
      shift 2
      ;;
    --config-dir)
      [[ $# -ge 2 ]] || { echo "Error: --config-dir requires a path" >&2; exit 2; }
      CONFIG_DIR="$2"
      CUSTOM_CONFIG_DIR=1
      shift 2
      ;;
    --citadel-dir)
      [[ $# -ge 2 ]] || { echo "Error: --citadel-dir requires a path" >&2; exit 2; }
      CITADEL_DIR="$2"
      shift 2
      ;;
    --server-url)
      [[ $# -ge 2 ]] || { echo "Error: --server-url requires a URL" >&2; exit 2; }
      SERVER_URL="$2"
      shift 2
      ;;
    --bridge-url)
      [[ $# -ge 2 ]] || { echo "Error: --bridge-url requires a URL" >&2; exit 2; }
      BRIDGE_URL="$2"
      shift 2
      ;;
    --uninstall)
      UNINSTALL=1
      shift
      ;;
    --purge)
      PURGE=1
      shift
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

if [[ "$PURGE" -eq 1 && "$UNINSTALL" -eq 0 ]]; then
  echo "Error: --purge can only be used together with --uninstall" >&2
  exit 2
fi

normalize_citadel_dir() {
  local raw="$1"
  raw="${raw%/}"
  if [[ -d "$raw/game/citadel" && -f "$raw/game/citadel/pak01_dir.vpk" ]]; then
    printf '%s\n' "$raw/game/citadel"
  else
    printf '%s\n' "$raw"
  fi
}

parse_libraryfolders_vdf() {
  local vdf="$1"
  [[ -f "$vdf" ]] || return 0
  awk -F'"' '
    $2 == "path" && $4 != "" { print $4 }
    $2 ~ /^[0-9]+$/ && $4 ~ /^\// { print $4 }
  ' "$vdf" | sed 's|\\\\|/|g'
}

detect_citadel_dir() {
  if [[ -n "$CITADEL_DIR" ]]; then
    normalize_citadel_dir "$CITADEL_DIR"
    return 0
  fi

  local candidates=()
  if [[ -n "${DEADLOCK_CITADEL_DIR:-}" ]]; then
    candidates+=("$(normalize_citadel_dir "$DEADLOCK_CITADEL_DIR")")
  fi
  candidates+=(
    "$HOME/.local/share/Steam/steamapps/common/Deadlock/game/citadel"
    "$HOME/.steam/steam/steamapps/common/Deadlock/game/citadel"
    "$HOME/.steam/root/steamapps/common/Deadlock/game/citadel"
    "$HOME/.var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/Deadlock/game/citadel"
  )

  local vdf_files=(
    "$HOME/.local/share/Steam/steamapps/libraryfolders.vdf"
    "$HOME/.local/share/Steam/config/libraryfolders.vdf"
    "$HOME/.steam/steam/steamapps/libraryfolders.vdf"
    "$HOME/.steam/steam/config/libraryfolders.vdf"
    "$HOME/.steam/root/steamapps/libraryfolders.vdf"
    "$HOME/.steam/root/config/libraryfolders.vdf"
    "$HOME/.var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/libraryfolders.vdf"
    "$HOME/.var/app/com.valvesoftware.Steam/.local/share/Steam/config/libraryfolders.vdf"
  )

  local vdf lib
  for vdf in "${vdf_files[@]}"; do
    while IFS= read -r lib; do
      [[ -n "$lib" ]] || continue
      candidates+=("${lib%/}/steamapps/common/Deadlock/game/citadel")
    done < <(parse_libraryfolders_vdf "$vdf")
  done

  local cand
  for cand in "${candidates[@]}"; do
    if [[ -d "$cand" && -f "$cand/pak01_dir.vpk" ]]; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  return 1
}

find_agent_src() {
  local cand
  for cand in \
    "$BUNDLE_ROOT/glamour-agent" \
    "$BUNDLE_ROOT/target/release/glamour-agent" \
    "$SCRIPT_DIR/glamour-agent"; do
    if [[ -x "$cand" ]]; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  return 1
}

find_panorama_src() {
  local cand
  for cand in \
    "$BUNDLE_ROOT/panorama/dist/files" \
    "$SCRIPT_DIR/panorama/dist/files"; do
    if [[ -d "$cand" ]]; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  return 1
}

find_launcher_src() {
  local cand
  for cand in \
    "$BUNDLE_ROOT/launcher/glamour-launch.sh" \
    "$BUNDLE_ROOT/glamour-launch.sh" \
    "$SCRIPT_DIR/glamour-launch.sh"; do
    if [[ -f "$cand" ]]; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  return 1
}

is_mounted() {
  local target="$1"
  if command -v mountpoint >/dev/null 2>&1; then
    if mountpoint -q "$target" 2>/dev/null; then
      return 0
    fi
  fi
  # Fall back to /proc/mounts (with octal space escaping) because `mountpoint -q` returns false
  # on stale ENOTCONN FUSE mounts whose entry still remains in /proc/mounts.
  local escaped_target="${target// /\\040}"
  [[ -r /proc/mounts ]] && grep -Fq " $escaped_target " /proc/mounts
}

guard_safe_rm_dir() {
  local dir="$1"
  if [[ -z "$dir" || "$dir" == "/" || "$dir" == "$HOME" || "$dir" == "$HOME/" ]]; then
    echo "Refusing to remove unsafe path: '$dir'" >&2
    exit 1
  fi
}

quote_if_needed() {
  local s="$1"
  if [[ "$s" == *[[:space:]\"\']* ]]; then
    printf '"%s"' "${s//\"/\\\"}"
  else
    printf '%s' "$s"
  fi
}

DETECTED_CITADEL="$(detect_citadel_dir || true)"

if [[ "$UNINSTALL" -eq 1 ]]; then
  if [[ -d "$PREFIX" ]]; then
    PREFIX="$(cd "$PREFIX" && pwd)"
  fi
  if [[ -d "$CONFIG_DIR" ]]; then
    CONFIG_DIR="$(cd "$CONFIG_DIR" && pwd)"
  fi

  CLEANUP_BIN=""
  if [[ -x "$PREFIX/glamour-agent" ]]; then
    CLEANUP_BIN="$PREFIX/glamour-agent"
  else
    CLEANUP_BIN="$(find_agent_src || true)"
  fi

  if [[ -n "$DETECTED_CITADEL" ]]; then
    for mp_sub in glamour synclock; do
      if is_mounted "$DETECTED_CITADEL/$mp_sub"; then
        if command -v fusermount3 >/dev/null 2>&1; then
          fusermount3 -uz "$DETECTED_CITADEL/$mp_sub" 2>/dev/null || true
        elif command -v fusermount >/dev/null 2>&1; then
          fusermount -uz "$DETECTED_CITADEL/$mp_sub" 2>/dev/null || true
        fi
      fi
    done

    if [[ -f "$DETECTED_CITADEL/gameinfo.gi" ]]; then
      if [[ -n "$CLEANUP_BIN" && -x "$CLEANUP_BIN" ]]; then
        "$CLEANUP_BIN" --citadel-dir "$DETECTED_CITADEL" --cleanup-gameinfo
      elif grep -qE "citadel/(glamour|synclock)" "$DETECTED_CITADEL/gameinfo.gi"; then
        echo "Warning: glamour-agent binary not found, and $DETECTED_CITADEL/gameinfo.gi still references citadel/glamour or citadel/synclock." >&2
        echo "         Remove that line manually or verify game files in Steam." >&2
      fi
    fi
  else
    echo "Note: Deadlock game/citadel not detected; pass --citadel-dir <PATH> if gameinfo.gi still needs cleanup."
  fi

  if [[ -d "$PREFIX" ]]; then
    guard_safe_rm_dir "$PREFIX"
    rm -rf "$PREFIX"
    echo "Removed $PREFIX"
  else
    echo "Install directory already absent: $PREFIX"
  fi

  if [[ "$PURGE" -eq 1 ]]; then
    if [[ -d "$CONFIG_DIR" ]]; then
      guard_safe_rm_dir "$CONFIG_DIR"
      rm -rf "$CONFIG_DIR"
      echo "Purged config and mod library: $CONFIG_DIR"
    fi
    if [[ "$CUSTOM_CONFIG_DIR" -eq 0 && -d "$CACHE_DIR" ]]; then
      guard_safe_rm_dir "$CACHE_DIR"
      rm -rf "$CACHE_DIR"
      echo "Purged download cache: $CACHE_DIR"
    fi
    if [[ "$CUSTOM_CONFIG_DIR" -eq 0 && -d "$STATE_DIR" ]]; then
      guard_safe_rm_dir "$STATE_DIR"
      rm -rf "$STATE_DIR"
      echo "Purged agent logs: $STATE_DIR"
    fi
  else
    if [[ -d "$CONFIG_DIR/library" ]]; then
      echo "Kept your solo library and settings in: $CONFIG_DIR"
      echo "Run with --uninstall --purge to remove config, cache, and library mods."
    fi
  fi

  echo ""
  echo "Uninstall complete. Remember to remove glamour-launch.sh from Deadlock's Steam Launch Options."
  exit 0
fi

AGENT_SRC="$(find_agent_src || true)"
PANORAMA_SRC="$(find_panorama_src || true)"
LAUNCHER_SRC="$(find_launcher_src || true)"

if [[ -z "$AGENT_SRC" ]]; then
  echo "Error: glamour-agent binary not found." >&2
  echo "Build it first with: cargo build --release -p glamour-agent --bin glamour-agent" >&2
  exit 1
fi

if [[ -z "$PANORAMA_SRC" ]]; then
  echo "Error: compiled Panorama UI files not found (expected panorama/dist/files/)." >&2
  echo "Build them first with: (cd panorama && npm ci && npm run build)" >&2
  exit 1
fi

if [[ -z "$LAUNCHER_SRC" ]]; then
  echo "Error: launcher/glamour-launch.sh not found." >&2
  exit 1
fi

mkdir -p "$PREFIX"
PREFIX="$(cd "$PREFIX" && pwd)"

mkdir -p "$CONFIG_DIR/library"
CONFIG_DIR="$(cd "$CONFIG_DIR" && pwd)"

install -m 0755 "$AGENT_SRC" "$PREFIX/glamour-agent"

rm -rf "$PREFIX/panorama/dist/files"
mkdir -p "$PREFIX/panorama/dist/files"
cp -R "$PANORAMA_SRC"/. "$PREFIX/panorama/dist/files/"

PANORAMA_MANIFEST_SRC="$(dirname "$PANORAMA_SRC")/manifest.json"
if [[ -f "$PANORAMA_MANIFEST_SRC" ]]; then
  install -m 0644 "$PANORAMA_MANIFEST_SRC" "$PREFIX/panorama/dist/manifest.json"
else
  rm -f "$PREFIX/panorama/dist/manifest.json"
fi

INSTALLED_CONFIG_VAL=""
if [[ "$CUSTOM_CONFIG_DIR" -eq 1 ]]; then
  INSTALLED_CONFIG_VAL="$CONFIG_DIR"
fi

GLAMOUR_SET_AGENT_BIN="$PREFIX/glamour-agent" \
GLAMOUR_SET_PANORAMA_DIR="$PREFIX/panorama/dist/files" \
GLAMOUR_SET_CITADEL_DIR="$DETECTED_CITADEL" \
GLAMOUR_SET_CONFIG_DIR="$INSTALLED_CONFIG_VAL" \
GLAMOUR_SET_SERVER_URL="$SERVER_URL" \
GLAMOUR_SET_BRIDGE_URL="$BRIDGE_URL" \
awk '
  function sh_quote(val,    out) {
    out = val
    gsub(/\047/, "\047\"\047\"\047", out)
    return "\047" out "\047"
  }
  $0 == "INSTALLED_AGENT_BIN=\"\"" && ENVIRON["GLAMOUR_SET_AGENT_BIN"] != "" {
    print "INSTALLED_AGENT_BIN=" sh_quote(ENVIRON["GLAMOUR_SET_AGENT_BIN"])
    next
  }
  $0 == "INSTALLED_PANORAMA_DIR=\"\"" && ENVIRON["GLAMOUR_SET_PANORAMA_DIR"] != "" {
    print "INSTALLED_PANORAMA_DIR=" sh_quote(ENVIRON["GLAMOUR_SET_PANORAMA_DIR"])
    next
  }
  $0 == "INSTALLED_CITADEL_DIR=\"\"" && ENVIRON["GLAMOUR_SET_CITADEL_DIR"] != "" {
    print "INSTALLED_CITADEL_DIR=" sh_quote(ENVIRON["GLAMOUR_SET_CITADEL_DIR"])
    next
  }
  $0 == "INSTALLED_CONFIG_DIR=\"\"" && ENVIRON["GLAMOUR_SET_CONFIG_DIR"] != "" {
    print "INSTALLED_CONFIG_DIR=" sh_quote(ENVIRON["GLAMOUR_SET_CONFIG_DIR"])
    next
  }
  $0 == "INSTALLED_SERVER_URL=\"\"" && ENVIRON["GLAMOUR_SET_SERVER_URL"] != "" {
    print "INSTALLED_SERVER_URL=" sh_quote(ENVIRON["GLAMOUR_SET_SERVER_URL"])
    next
  }
  $0 == "INSTALLED_BRIDGE_URL=\"\"" && ENVIRON["GLAMOUR_SET_BRIDGE_URL"] != "" {
    print "INSTALLED_BRIDGE_URL=" sh_quote(ENVIRON["GLAMOUR_SET_BRIDGE_URL"])
    next
  }
  { print }
' "$LAUNCHER_SRC" > "$PREFIX/glamour-launch.sh"
chmod 0755 "$PREFIX/glamour-launch.sh"
bash -n "$PREFIX/glamour-launch.sh"

echo "Installed Glamour to: $PREFIX"
echo "Solo mod library dir:  $CONFIG_DIR/library"
if [[ "$CUSTOM_CONFIG_DIR" -eq 1 ]]; then
  echo "Config dir (embedded): $CONFIG_DIR"
fi
if [[ -n "$SERVER_URL" ]]; then
  echo "Sync server URL:       $SERVER_URL"
fi
if [[ -n "$BRIDGE_URL" ]]; then
  echo "Bridge URL:            $BRIDGE_URL"
fi

if [[ -n "$DETECTED_CITADEL" ]]; then
  echo "Deadlock citadel dir:  $DETECTED_CITADEL"
else
  echo "Warning: Deadlock game/citadel directory was not auto-detected." >&2
  echo "         Re-run with --citadel-dir <PATH> or set DEADLOCK_CITADEL_DIR in Steam Launch Options." >&2
fi

if ! command -v fusermount3 >/dev/null 2>&1; then
  echo "" >&2
  echo "Warning: fusermount3 was not found in PATH. Glamour requires FUSE3 on Linux." >&2
  echo "Install fuse3 for your distribution before launching Deadlock:" >&2
  echo "  Arch / Omarchy / CachyOS / SteamOS: sudo pacman -S fuse3" >&2
  echo "  Debian / Ubuntu / Pop!_OS:          sudo apt install fuse3" >&2
  echo "  Fedora / Nobara / Bazzite:          sudo dnf install fuse3" >&2
  echo "  openSUSE:                           sudo zypper install fuse3" >&2
fi

if [[ ! -f "$PREFIX/panorama/dist/files/panorama/layout/hud_personal_best.vxml_c" ]]; then
  echo ""
  echo "Note: This bundle omits Deadlock's proprietary hud_personal_best.vxml_c on disk;"
  echo "      glamour-agent patches your local pak01_dir.vpk host layout automatically"
  echo "      in memory when Deadlock launches."
fi

LAUNCHER_CMD="$(quote_if_needed "$PREFIX/glamour-launch.sh")"
DOCTOR_CMD="$(quote_if_needed "$PREFIX/glamour-agent") doctor"
if [[ "$CUSTOM_CONFIG_DIR" -eq 1 ]]; then
  DOCTOR_CMD+=" --config-dir $(quote_if_needed "$CONFIG_DIR")"
fi

echo ""
echo "Steam Launch Options (Deadlock -> Properties -> General -> Launch Options):"
echo "  ${LAUNCHER_CMD} %command%"
echo ""
echo "Chaining with CompLock or Street Brawl Companion:"
echo "  ${LAUNCHER_CMD} /path/to/sbc-launch.sh %command%"
echo "  ${LAUNCHER_CMD} /path/to/deadlock-launch %command%"
echo ""
echo "Drop optional extra solo-switcher .vpk mods into:"
echo "  $CONFIG_DIR/library"
echo ""
echo "Verify your setup any time with:"
echo "  $DOCTOR_CMD"
