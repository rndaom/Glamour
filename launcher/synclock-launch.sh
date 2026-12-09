#!/usr/bin/env bash
# Synclock zero-window Steam Launch Option wrapper for Linux / Proton.
#
# Usage in Steam Launch Options for Deadlock:
#   /path/to/synclock-launch.sh %command%
#
# Chains cleanly with CompLock's deadlock-launch and Street Brawl Companion's sbc-launch.sh:
#   /path/to/synclock-launch.sh /path/to/sbc-launch.sh %command%

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

AGENT_BIN="${SYNCLOCK_AGENT_BIN:-$REPO_ROOT/target/release/synclock-agent}"
if [[ ! -x "$AGENT_BIN" && -x "$SCRIPT_DIR/synclock-agent" ]]; then
  AGENT_BIN="$SCRIPT_DIR/synclock-agent"
fi

PANORAMA_DIR="${SYNCLOCK_PANORAMA_DIR:-$REPO_ROOT/panorama/dist/files}"
BRIDGE_PORT="${SYNCLOCK_BRIDGE_PORT:-38471}"

detect_citadel_dir() {
  if [[ -n "${DEADLOCK_CITADEL_DIR:-}" && -d "$DEADLOCK_CITADEL_DIR" ]]; then
    printf '%s\n' "$DEADLOCK_CITADEL_DIR"
    return 0
  fi
  local candidates=(
    "/mnt/fast/SteamLibrary/steamapps/common/Deadlock/game/citadel"
    "$HOME/.local/share/Steam/steamapps/common/Deadlock/game/citadel"
    "$HOME/.steam/steam/steamapps/common/Deadlock/game/citadel"
    "$HOME/.var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/Deadlock/game/citadel"
  )
  local vdf_files=(
    "$HOME/.local/share/Steam/steamapps/libraryfolders.vdf"
    "$HOME/.steam/steam/steamapps/libraryfolders.vdf"
    "$HOME/.var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/libraryfolders.vdf"
  )
  local vdf
  for vdf in "${vdf_files[@]}"; do
    if [[ -f "$vdf" ]]; then
      while IFS= read -r lib; do
        [[ -n "$lib" ]] && candidates+=("$lib/steamapps/common/Deadlock/game/citadel")
      done < <(sed -nE 's/^[[:space:]]*"path"[[:space:]]+"([^"]+)".*/\1/p' "$vdf" 2>/dev/null)
    fi
  done
  for c in "${candidates[@]}"; do
    if [[ -d "$c" && -f "$c/pak01_dir.vpk" ]]; then
      printf '%s\n' "$c"
      return 0
    fi
  done
  return 1
}

CITADEL_DIR="$(detect_citadel_dir || true)"
READY_FILE="$(mktemp /tmp/synclock-ready.XXXXXX)"
AGENT_PID=""

cleanup() {
  if [[ -n "$AGENT_PID" ]] && kill -0 "$AGENT_PID" 2>/dev/null; then
    kill -TERM "$AGENT_PID" 2>/dev/null || true
    for _ in $(seq 1 30); do
      kill -0 "$AGENT_PID" 2>/dev/null || break
      sleep 0.1
    done
    kill -KILL "$AGENT_PID" 2>/dev/null || true
  fi
  if [[ -n "$CITADEL_DIR" ]]; then
    if [[ -x "$AGENT_BIN" ]]; then
      LD_PRELOAD= env -u LD_LIBRARY_PATH -u LD_PRELOAD "$AGENT_BIN" --citadel-dir "$CITADEL_DIR" --cleanup-gameinfo >/dev/null 2>&1 || true
    fi
    if [[ -d "$CITADEL_DIR/synclock" ]]; then
      LD_PRELOAD= env -u LD_LIBRARY_PATH -u LD_PRELOAD fusermount3 -uz "$CITADEL_DIR/synclock" 2>/dev/null || true
    fi
  fi
  rm -f "$READY_FILE"
}
trap cleanup EXIT INT TERM

if [[ -n "$CITADEL_DIR" && -x "$AGENT_BIN" ]]; then
  AGENT_ARGS=(
    --citadel-dir "$CITADEL_DIR"
    --bridge-port "$BRIDGE_PORT"
    --ready-file "$READY_FILE"
  )
  if [[ -d "$PANORAMA_DIR" ]]; then
    AGENT_ARGS+=(--panorama-dir "$PANORAMA_DIR")
  fi
  if [[ -n "${SYNCLOCK_SERVER_URL:-}" ]]; then
    AGENT_ARGS+=(--server-url "$SYNCLOCK_SERVER_URL")
  fi
  if [[ -n "${SYNCLOCK_BRIDGE_URL:-}" ]]; then
    AGENT_ARGS+=(--bridge-url "$SYNCLOCK_BRIDGE_URL")
  fi

  LD_PRELOAD= env -u LD_LIBRARY_PATH -u LD_PRELOAD "$AGENT_BIN" "${AGENT_ARGS[@]}" >/tmp/synclock-agent.log 2>&1 &
  AGENT_PID=$!

  # Wait up to 12 seconds for FUSE mount readiness; never block Deadlock launch on failure.
  for _ in $(seq 1 240); do
    if [[ -s "$READY_FILE" ]]; then
      break
    fi
    kill -0 "$AGENT_PID" 2>/dev/null || break
    sleep 0.05
  done
fi

# Ensure -condebug is present so synclock-agent detects Match Found before map load.
HAS_CONDEBUG=0
for arg in "$@"; do
  if [[ "$arg" == "-condebug" ]]; then
    HAS_CONDEBUG=1
    break
  fi
done

if [[ $# -eq 0 ]]; then
  echo "synclock-launch.sh: pass Steam %command% as arguments" >&2
  exit 2
fi

if [[ "$HAS_CONDEBUG" -eq 0 ]]; then
  "$@" -condebug
else
  "$@"
fi
