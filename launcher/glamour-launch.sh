#!/usr/bin/env bash
# Glamour zero-window Steam Launch Option wrapper for Linux / Proton.
#
# Usage in Steam Launch Options for Deadlock:
#   /path/to/glamour-launch.sh %command%
#
# Chains cleanly with CompLock's deadlock-launch and Street Brawl Companion's sbc-launch.sh:
#   /path/to/glamour-launch.sh /path/to/sbc-launch.sh %command%

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Populated by scripts/install.sh when installed; overridden by GLAMOUR_* env vars.
INSTALLED_AGENT_BIN=""
INSTALLED_DESKTOP_BIN=""
INSTALLED_PANORAMA_DIR=""
INSTALLED_CITADEL_DIR=""
INSTALLED_CONFIG_DIR=""
INSTALLED_SERVER_URL=""
INSTALLED_BRIDGE_URL=""

if [[ -n "${GLAMOUR_AGENT_BIN:-}" ]]; then
  AGENT_BIN="$GLAMOUR_AGENT_BIN"
elif [[ -n "${SYNCLOCK_AGENT_BIN:-}" ]]; then
  AGENT_BIN="$SYNCLOCK_AGENT_BIN"
elif [[ -n "$INSTALLED_AGENT_BIN" ]]; then
  AGENT_BIN="$INSTALLED_AGENT_BIN"
elif [[ -x "$SCRIPT_DIR/glamour-agent" ]]; then
  AGENT_BIN="$SCRIPT_DIR/glamour-agent"
elif [[ -x "$REPO_ROOT/glamour-agent" ]]; then
  AGENT_BIN="$REPO_ROOT/glamour-agent"
else
  AGENT_BIN="$REPO_ROOT/target/release/glamour-agent"
fi

if [[ -n "${GLAMOUR_PANORAMA_DIR:-}" ]]; then
  PANORAMA_DIR="$GLAMOUR_PANORAMA_DIR"
elif [[ -n "${SYNCLOCK_PANORAMA_DIR:-}" ]]; then
  PANORAMA_DIR="$SYNCLOCK_PANORAMA_DIR"
elif [[ -n "$INSTALLED_PANORAMA_DIR" ]]; then
  PANORAMA_DIR="$INSTALLED_PANORAMA_DIR"
elif [[ -d "$SCRIPT_DIR/panorama/dist/files" ]]; then
  PANORAMA_DIR="$SCRIPT_DIR/panorama/dist/files"
else
  PANORAMA_DIR="$REPO_ROOT/panorama/dist/files"
fi

EFFECTIVE_CONFIG_DIR="${GLAMOUR_CONFIG_DIR:-${SYNCLOCK_CONFIG_DIR:-$INSTALLED_CONFIG_DIR}}"
EFFECTIVE_SERVER_URL="${GLAMOUR_SERVER_URL:-${SYNCLOCK_SERVER_URL:-$INSTALLED_SERVER_URL}}"
EFFECTIVE_BRIDGE_URL="${GLAMOUR_BRIDGE_URL:-${SYNCLOCK_BRIDGE_URL:-$INSTALLED_BRIDGE_URL}}"
BRIDGE_PORT="${GLAMOUR_BRIDGE_PORT:-${SYNCLOCK_BRIDGE_PORT:-38471}}"

if [[ $# -eq 0 ]]; then
  echo "glamour-launch.sh: pass Steam %command% as arguments" >&2
  exit 2
fi

normalize_citadel_dir() {
  local raw="${1%/}"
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
  ' "$vdf" 2>/dev/null | sed 's|\\\\|/|g'
}

detect_citadel_dir() {
  local env_citadel="${GLAMOUR_CITADEL_DIR:-${DEADLOCK_CITADEL_DIR:-}}"
  if [[ -n "$env_citadel" ]]; then
    local env_dir
    env_dir="$(normalize_citadel_dir "$env_citadel")"
    if [[ -d "$env_dir" ]]; then
      printf '%s\n' "$env_dir"
      return 0
    fi
  fi
  if [[ -n "$INSTALLED_CITADEL_DIR" && -d "$INSTALLED_CITADEL_DIR" && -f "$INSTALLED_CITADEL_DIR/pak01_dir.vpk" ]]; then
    printf '%s\n' "$INSTALLED_CITADEL_DIR"
    return 0
  fi
  local candidates=(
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
  local c
  for c in "${candidates[@]}"; do
    if [[ -d "$c" && -f "$c/pak01_dir.vpk" ]]; then
      printf '%s\n' "$c"
      return 0
    fi
  done
  return 1
}

CITADEL_DIR="$(detect_citadel_dir || true)"

STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/glamour"
if [[ ! -d "$STATE_DIR" ]]; then
  mkdir -p "$STATE_DIR"
  chmod 700 "$STATE_DIR" 2>/dev/null || true
fi
AGENT_LOG="$STATE_DIR/glamour-agent.log"

RUNTIME_TMP="${XDG_RUNTIME_DIR:-/tmp}"
if [[ ! -d "$RUNTIME_TMP" || ! -w "$RUNTIME_TMP" ]]; then
  RUNTIME_TMP="/tmp"
fi
READY_FILE="$(mktemp "$RUNTIME_TMP/glamour-ready.XXXXXX")"
chmod 600 "$READY_FILE" 2>/dev/null || true

AGENT_PID=""
GAME_EXIT=0
CLEANUP_DONE=0

game_exit_clean() {
  # Proton can return only the low byte of a Windows exception code.
  case "$1" in
    0|130|137|143) printf true ;;
    *) printf false ;;
  esac
}

cleanup() {
  if [[ "$CLEANUP_DONE" -eq 1 ]]; then
    return
  fi
  CLEANUP_DONE=1

  if [[ -n "$AGENT_PID" ]] && kill -0 "$AGENT_PID" 2>/dev/null; then
    local clean_flag
    clean_flag="$(game_exit_clean "$GAME_EXIT")"

    local shutdown_sent=0
    if [[ -s "$READY_FILE" ]] && command -v curl >/dev/null 2>&1; then
      local ready_json ready_port ready_token
      ready_json="$(tr -d '\r\n' < "$READY_FILE" 2>/dev/null || true)"
      ready_port="$(printf '%s' "$ready_json" | sed -nE 's/.*"port"[[:space:]]*:[[:space:]]*([0-9]+).*/\1/p')"
      ready_token="$(printf '%s' "$ready_json" | sed -nE 's/.*"token"[[:space:]]*:[[:space:]]*"([^"]+)".*/\1/p')"
      if [[ -n "$ready_port" && -n "$ready_token" ]]; then
        if printf 'header = "X-Glamour-Token: %s"\n' "$ready_token" | \
          LD_PRELOAD= env -u LD_LIBRARY_PATH -u LD_PRELOAD curl -fsS --max-time 2 -X POST -K - \
          "http://127.0.0.1:${ready_port}/api/shutdown?clean=${clean_flag}" \
          >/dev/null 2>&1; then
          shutdown_sent=1
        fi
      fi
    fi

    if [[ "$shutdown_sent" -eq 0 ]]; then
      # Fallback only when HTTP shutdown is unavailable or failed.
      kill -TERM "$AGENT_PID" 2>/dev/null || true
    fi

    for _ in $(seq 1 30); do
      kill -0 "$AGENT_PID" 2>/dev/null || break
      sleep 0.1
    done
    if kill -0 "$AGENT_PID" 2>/dev/null; then
      kill -TERM "$AGENT_PID" 2>/dev/null || true
      for _ in $(seq 1 10); do
        kill -0 "$AGENT_PID" 2>/dev/null || break
        sleep 0.1
      done
      kill -KILL "$AGENT_PID" 2>/dev/null || true
    fi
  fi
  if [[ ("${AGENT_OWNED_MOUNT:-0}" -eq 1 || -s "$READY_FILE") && -n "$CITADEL_DIR" ]]; then
    if [[ -x "$AGENT_BIN" ]]; then
      LD_PRELOAD= env -u LD_LIBRARY_PATH -u LD_PRELOAD "$AGENT_BIN" --citadel-dir "$CITADEL_DIR" --cleanup-gameinfo >/dev/null 2>&1 || true
    fi
    for mp_sub in glamour synclock; do
      # Invoke fusermount unconditionally on the mountpoint path because `[[ -d ]]` returns
      # false on stale ENOTCONN FUSE mounts; fusermount -uz is a silent no-op if not mounted.
      if command -v fusermount3 >/dev/null 2>&1; then
        LD_PRELOAD= env -u LD_LIBRARY_PATH -u LD_PRELOAD fusermount3 -uz "$CITADEL_DIR/$mp_sub" 2>/dev/null || true
      elif command -v fusermount >/dev/null 2>&1; then
        LD_PRELOAD= env -u LD_LIBRARY_PATH -u LD_PRELOAD fusermount -uz "$CITADEL_DIR/$mp_sub" 2>/dev/null || true
      fi
    done
  fi
  rm -f "$READY_FILE"
}
trap cleanup EXIT
trap 'GAME_EXIT=130; exit 130' INT
trap 'GAME_EXIT=143; exit 143' TERM

# Shield glamour-agent, the desktop companion, and Proton's Python runtime if Steam was ever
# launched from a Linux AppImage that leaked PYTHONHOME/PYTHONPATH pointing into /tmp/.mount_*.
if [[ "${PYTHONHOME:-}" == /tmp/.mount_* ]]; then
  unset PYTHONHOME
fi
if [[ "${PYTHONPATH:-}" == *"/tmp/.mount_"* ]]; then
  unset PYTHONPATH
fi

if [[ -n "$CITADEL_DIR" && -x "$AGENT_BIN" ]]; then
  AGENT_ARGS=(
    --citadel-dir "$CITADEL_DIR"
    --bridge-port "$BRIDGE_PORT"
    --ready-file "$READY_FILE"
  )
  if [[ -d "$PANORAMA_DIR" ]]; then
    AGENT_ARGS+=(--panorama-dir "$PANORAMA_DIR")
  fi
  if [[ -n "$EFFECTIVE_CONFIG_DIR" ]]; then
    AGENT_ARGS+=(--config-dir "$EFFECTIVE_CONFIG_DIR")
  fi
  if [[ -n "$EFFECTIVE_SERVER_URL" ]]; then
    AGENT_ARGS+=(--server-url "$EFFECTIVE_SERVER_URL")
  fi
  if [[ -n "$EFFECTIVE_BRIDGE_URL" ]]; then
    AGENT_ARGS+=(--bridge-url "$EFFECTIVE_BRIDGE_URL")
  fi

  LD_PRELOAD= env -u LD_LIBRARY_PATH -u LD_PRELOAD "$AGENT_BIN" "${AGENT_ARGS[@]}" >"$AGENT_LOG" 2>&1 &
  AGENT_PID=$!
  AGENT_OWNED_MOUNT=0

  # Wait up to 30 seconds for FUSE mount readiness; never block Deadlock launch on failure.
  for _ in $(seq 1 600); do
    if [[ -s "$READY_FILE" ]]; then
      AGENT_OWNED_MOUNT=1
      break
    fi
    kill -0 "$AGENT_PID" 2>/dev/null || break
    sleep 0.05
  done

  # Start the Glamour desktop companion silently in the tray/minimized alongside Deadlock
  # (auto-closes when AGENT_PID exits). Automatically skipped in Steam Deck Game Mode / headless.
  if [[ "${GLAMOUR_NO_DESKTOP:-0}" != "1" ]] \
    && [[ -z "${GAMESCOPE_WAYLAND_DISPLAY:-}" ]] \
    && [[ "${SteamGamepadUI:-0}" != "1" ]] \
    && [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] \
    && kill -0 "$AGENT_PID" 2>/dev/null; then
    DESKTOP_BIN=""
    if [[ -n "${GLAMOUR_DESKTOP_BIN:-}" ]]; then
      DESKTOP_BIN="$GLAMOUR_DESKTOP_BIN"
    elif [[ -n "$INSTALLED_DESKTOP_BIN" ]]; then
      DESKTOP_BIN="$INSTALLED_DESKTOP_BIN"
    elif [[ -f "$SCRIPT_DIR/desktop-app-path.txt" ]]; then
      DESKTOP_BIN="$(head -n 1 "$SCRIPT_DIR/desktop-app-path.txt" 2>/dev/null | tr -d '\r')"
    fi
    if [[ -n "$DESKTOP_BIN" && -x "$DESKTOP_BIN" ]]; then
      LD_PRELOAD= env -u LD_LIBRARY_PATH -u LD_PRELOAD "$DESKTOP_BIN" --steam-session --minimized --agent-pid "$AGENT_PID" >/dev/null 2>&1 &
    fi
  fi
fi

# Ensure -condebug is present so glamour-agent detects Match Found before map load.
HAS_CONDEBUG=0
for arg in "$@"; do
  if [[ "$arg" == "-condebug" ]]; then
    HAS_CONDEBUG=1
    break
  fi
done

GAME_EXIT=0
if [[ "$HAS_CONDEBUG" -eq 0 ]]; then
  "$@" -condebug || GAME_EXIT=$?
else
  "$@" || GAME_EXIT=$?
fi
exit "$GAME_EXIT"
