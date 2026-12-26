# Glamour

Desktop mod manager, in-game hero mod switcher, and multiplayer cosmetic/audio sync companion for Valve's *Deadlock*. Glamour provides a 1-click desktop installer and runs cleanly through Steam Launch Options with zero DLL injection, zero process memory access, and all in-game controls inside Deadlock's Escape menu.

> [!IMPORTANT]
> **Glamour is retired.** Its server is offline, so sharing mods with other players and the in-game menu no longer work. There will be no more updates. To remove it, delete `glamour-launch` from Deadlock's Launch Options in Steam, then uninstall the app. Your mods in `game/citadel/addons` are not affected.

## Glamour Desktop App (Recommended — 1-Click Setup)

Download the latest 1-click installer from [GitHub Releases](https://github.com/rndaom/glamour/releases):

- **Windows (x64):**
  - **Recommended:** `Glamour_<version>_x64-setup.exe` (1-click NSIS installer)
  - **MSI / Enterprise:** `Glamour_<version>_x64_en-US.msi` (WiX Windows Installer)
  - Installs Glamour, bundled `glamour-agent.exe`, and standalone Panorama UI assets, then guides you through Deadlock detection, Steam Launch Options, mod library management, and safety settings.
- **Linux / SteamOS (x64):**
  - **Universal (SteamOS / Arch / Omarchy / CachyOS / Fedora / Ubuntu):** `Glamour_<version>_amd64.AppImage` (`chmod +x Glamour_*.AppImage && ./Glamour_*.AppImage`)
  - **Debian / Ubuntu / Pop!_OS:** `Glamour_<version>_amd64.deb` (`sudo apt install ./Glamour_*.deb`)
  - **Fedora / Nobara / openSUSE:** `Glamour_<version>_x86_64.rpm` (`sudo dnf install ./Glamour_*.rpm`)
  - Make sure `fuse3` is installed (`sudo pacman -S fuse3`, `sudo apt install fuse3`, `sudo dnf install fuse3`, or `sudo zypper install fuse3`) for live FUSE3 mounting.
- **Verify Downloads:** Every release includes a unified `SHA256SUMS.txt` checksum file (`sha256sum -c SHA256SUMS.txt --ignore-missing` on Linux, or `Get-FileHash <file> -Algorithm SHA256` in PowerShell).

## Quick Start (CLI / Manual Install)

### Linux / Proton

1. Make sure `fuse3` is installed:
   - Arch / Omarchy / CachyOS / SteamOS: `sudo pacman -S fuse3`
   - Debian / Ubuntu / Pop!_OS: `sudo apt install fuse3`
   - Fedora / Nobara / Bazzite: `sudo dnf install fuse3`
   - openSUSE: `sudo zypper install fuse3`
2. Extract `glamour-linux-x86_64.tar.gz` (or build from source) and run:
   ```bash
   ./scripts/install.sh
   ```
   The installer auto-detects Deadlock across Steam libraries (`libraryfolders.vdf`), installs to `~/.local/share/glamour/`, creates `~/.config/glamour/library/`, and prints your Steam Launch Option. Pass `--citadel-dir <PATH>` if Deadlock is in a non-standard location, or `--config-dir <DIR>` to use a custom settings/library directory (custom `--config-dir`, `--server-url`, and `--bridge-url` values are embedded directly into the installed `glamour-launch.sh` and passed to `glamour-agent`; override at runtime with `GLAMOUR_CONFIG_DIR`, `GLAMOUR_SERVER_URL`, or `GLAMOUR_BRIDGE_URL`).
3. In Steam, open **Deadlock -> Properties -> General -> Launch Options** and paste the printed line:
   ```bash
   /home/<you>/.local/share/glamour/glamour-launch.sh %command%
   ```

### Windows

1. Extract `glamour-windows-x86_64.zip` (or build from source) and run in PowerShell:
   ```powershell
   .\scripts\install.ps1
   ```
   The installer auto-detects Deadlock from Steam's registry and `libraryfolders.vdf`, installs to `%LOCALAPPDATA%\Glamour\`, creates `%APPDATA%\Glamour\library\`, and checks for [WinFsp](https://winfsp.dev). Pass `-CitadelDir <PATH>` or `-ConfigDir <DIR>` if needed (custom `-ConfigDir`, `-ServerUrl`, and `-BridgeUrl` values are embedded directly into the installed `glamour-launch.ps1` and passed to `glamour-agent.exe`; override at runtime with `GLAMOUR_CONFIG_DIR`, `GLAMOUR_SERVER_URL`, or `GLAMOUR_BRIDGE_URL`).
2. **Windows mount behavior (`WinFsp` vs `DirectMaterialized`):** Glamour uses **[WinFsp](https://winfsp.dev)** (free, signed open-source Windows filesystem driver) as its live Windows virtual filesystem backend, giving exact parity with Linux `FUSE3` (live peer mod swaps, zero file-size cap, and no Windows Developer Mode or Administrator privileges required at runtime). Install it in one click from the Glamour desktop app's **Health** screen (or download directly from [winfsp.dev](https://winfsp.dev)). If WinFsp is not installed, Glamour automatically falls back to **`DirectMaterialized`** local-only VPK mode (your own hero swaps refresh on disk and apply on the next map reload or Deadlock restart).
3. In Steam, open **Deadlock -> Properties -> General -> Launch Options** and paste the expanded path printed by the installer (Steam on Windows does not always expand `%LOCALAPPDATA%`):
   ```bat
   :: Standalone
   "C:\Users\<you>\AppData\Local\Glamour\glamour-launch.cmd" %command%

   :: Chaining with Street Brawl Companion or another wrapper (keep ONE %command% total)
   "C:\...\sbc-launch.cmd" "C:\Users\<you>\AppData\Local\Glamour\glamour-launch.cmd" %command%
   ```
   When using **Deadlock Mod Manager (DMM)**, keep a single `%command%` in Steam Launch Options and put any extra game flags after `%command%` (DMM's `.vpk` mods in `game/citadel/addons/` are scanned automatically without an extra wrapper).

### Adding Extra Solo Skins & Sound Packs

Glamour automatically scans every `.vpk` mod already installed in `game/citadel/addons/` (whether added by Deadlock Mod Manager, GameBanana, or manually) and persists classification and safety results in a disk scan cache (`scan_cache.json`) for `~5 ms` warm startups without re-reading unchanged `.vpk` payloads.

If you want multiple skins or sound packs available per hero in the switcher without leaving all of them active in `addons/`, drop extra `.vpk` files into:
- **Linux:** `~/.config/glamour/library/`
- **Windows:** `%APPDATA%\Glamour\library\`

### Diagnostics (`glamour-agent doctor`)

Run the read-only environment check at any time without launching Deadlock:

```bash
# Linux (offline check; add --check-network to probe bridge.html and the sync server)
~/.local/share/glamour/glamour-agent doctor
~/.local/share/glamour/glamour-agent doctor --check-network
```

```powershell
# Windows (add --json for machine-readable output)
& "$env:LOCALAPPDATA\Glamour\glamour-agent.exe" doctor
& "$env:LOCALAPPDATA\Glamour\glamour-agent.exe" doctor --check-network
```

`doctor` verifies the Deadlock install and `pak01_dir.vpk` (including stock-layout patch-drift checks via `panorama/dist/manifest.json` and whether the stock sound stack can still be patched for sound switching), mount backend (`FUSE3` on Linux; `WinFsp` with automatic `DirectMaterialized` fallback on Windows), `gameinfo.gi`, Panorama assets, local mods, and cache storage. Pass `--config-dir <DIR>` (or set `GLAMOUR_CONFIG_DIR`) when inspecting a custom config/library directory.

Background logs are stored in user-private directories:
- **Linux:** `~/.local/state/glamour/glamour-agent.log` (or `$XDG_STATE_HOME/glamour/glamour-agent.log`)
- **Windows:** `%LOCALAPPDATA%\Glamour\glamour-agent.log` and `%LOCALAPPDATA%\Glamour\glamour-launcher.log`

### Uninstall

- **Linux:** `./scripts/install.sh --uninstall` (leaves `~/.config/glamour/library/` intact; add `--purge` to delete settings, cache, and library mods).
- **Windows:** `.\scripts\install.ps1 -Uninstall` (leaves `%APPDATA%\Glamour\library\` intact; add `-Purge` to delete settings, cache, and library mods).
- Remove Glamour from Deadlock's Steam Launch Options. On clean game exit, Glamour also automatically removes its `Game citadel/glamour` entry from `gameinfo.gi`.

## Using Glamour In-Game

Press **Escape** in Hideout, Hero Sandbox, or a match and click **GLAMOUR**.

### My Mods

- Opens a hero portrait grid with **Global** (universal packs across all heroes), **Modded** (default when hero mods are present), and **All** filters, plus a **Rescan** button. Portrait badges indicate active slots (`SKIN`, `SFX`, or `BOTH`).
- In **My Mods -> All**, use the live search bar to filter heroes and installed mod names as you type.
- Click any hero portrait to configure two independent slots:
  - **Skin (3D Model):** Replaces the hero's 3D model, materials, textures, and hero particles. Applies on the next match or map reload (in Hero Sandbox, return to Hideout and re-enter).
  - **Audio & Voice (SFX):** Replaces hero ability SFX, weapon SFX, and voice lines. Switches live immediately in Hero Sandbox or mid-match without reloading or restarting.
- Mix any Skin with any Audio pack, or revert either slot independently to **Default Skin** / **Default Sounds**.
- Use **Show mine to others** and **See others' mods** on a hero's page to control whether other Glamour players receive your mod for that hero and whether other players' mods override yours on that hero.
- Mods that cannot sync online show a **`LOCAL ONLY`** reason badge (such as exact slice size above the `160 MiB` online sync cap or a safety validation reason) with a hover explanation while remaining usable locally.
- The drawer footer displays live upload progress (`Syncing X/Y · ...`) while personal hero slices sync to the server.

### This Match

- Shows shared hero mods from everyone in the match, including mods for heroes nobody picked. Glamour queues heroes in the match first.
- One player supplies each hero's shared loadout. Among allowed sources, the player using that hero takes priority, followed by trusted players. Your own pick keeps its local mods when a shared loadout conflicts. A shared sound pack can play alongside a local skin.
- Per-player controls:
  - **Allow / Allowed:** Approve a friend's custom (non-GameBanana) upload so it downloads and stays trusted across matches.
  - **Hide Skin / Show Skin:** Hide a specific player's skin locally.
  - **Mute SFX / Unmute SFX:** Mute a specific player's custom sounds live mid-match.
  - **Report NSFW:** Flag an unlabelled adult mod.
- If a remote mod finishes downloading after the map has already loaded, an inline **Disconnect & Reload Skins** button (two-click confirm) lets you reconnect to load their 3D skin.

### Settings

- **Enable Glamour:** Master on/off toggle.
- **Safety & Privacy:** **Hide NSFW Mods**, **Streamer Mode (Verified Safe Only)**, and **Auto-Load Custom Uploads**.
- **Match Behavior:** Behavior when another player has no mod (**Show My Mod** or **Show Default**), **Pre-Match Download Wait** limit, and **Download Cache Limit**.

## Safety & Default Public Safe Privacy Model

Glamour ships in **Public Safe** mode by default:
- **Hide NSFW Mods** is **ON** by default; flagged NSFW mods fall back to the default hero.
- **Auto-Load Custom Uploads** is **OFF** by default: mods indexed from GameBanana sync automatically, while custom/personal uploads from strangers stay blocked (`Needs Approval`) until you click **Allow** on that player or opt in under Settings.
- **Streamer Mode (Verified Safe Only)** restricts auto-sync strictly to GameBanana mods verified SFW.
- **Per-hero isolation:** Only hero models/materials/textures, hero ability/weapon SFX, hero VO, and hero particles are synced. Global HUD, map, trooper, item, and music files are stripped before sharing and ignored on receive.
- **Large hero slice sync (`<= 160 MiB`):** Supports 4K hero skins and large audio packs up to `160 MiB` per hero slice. Slices over `32 MiB` use deterministic Zstd (`SYNC` v1) compression and chunked R2 multipart upload/download.
- **Binary validation & quarantine:** Incoming slices are checked at the Source 2 binary level to reject invisible/tiny/giant hitboxes, `F_DISABLE_Z_BUFFERING` or near-zero-opacity materials, excessive audio loudness, broken loops, and packs over `160 MiB`. Untrusted remote audio is re-encoded before mounting, and any peer slice present during an unclean Deadlock exit is automatically quarantined on next launch.

## Compatibility

- **Deadlock Mod Manager (DMM) & `addons/`:** Glamour mounts a virtual read-only directory at `game/citadel/glamour/` above `game/citadel/addons/` in `gameinfo.gi`, preserving `PGIVersion` and restoring `gameinfo.gi` when Deadlock exits. Your `.vpk` files in `addons/` are never edited or deleted.
- **Windows Mount Modes:** With **[WinFsp](https://winfsp.dev)** installed (1-click install from Glamour's **Health** screen; no Developer Mode or Admin needed at runtime), Glamour mounts `game/citadel/glamour/` as a live virtual filesystem with exact parity to Linux `FUSE3`. When WinFsp is not installed, Glamour automatically falls back to local-only `DirectMaterialized` VPK mode (solo swaps refresh on disk and apply on the next map reload or restart).
- **CompLock HUD++ & Street Brawl Companion:** Glamour injects its Escape-menu button without replacing `hud_escape_menu.vxml_c` or colliding with CompLock / SBC layouts. Chain launch wrappers in Steam Launch Options with **one** `%command%` total (extra Deadlock / DMM flags go after `%command%`):
  ```bash
  # Linux
  /home/<you>/.local/share/glamour/glamour-launch.sh /path/to/sbc-launch.sh %command%
  /home/<you>/.local/share/glamour/glamour-launch.sh /path/to/deadlock-launch %command%
  ```
  ```bat
  :: Windows
  "C:\...\sbc-launch.cmd" "C:\Users\<you>\AppData\Local\Glamour\glamour-launch.cmd" %command%
  ```

## Developer & Self-Hosting

### Repository Layout

- `apps/glamour/` — Glamour Tauri v2 + React desktop application (1-click setup, library manager, diagnostics, and Windows/Linux installers).
- `crates/glamour-vrf/` — VPK v2 reader/writer, Source 2 Resource v12 (`VRF`) and KV3 v5 parser/serializer, `RERL` re-hasher, `SYNC` v1 Zstd slice codec, `heroes.vdata_c` catalog, transitive hero remapper, and ConVar-driven 8-track audio switcher.
- `crates/glamour-safety/` — Automatic `addons/` per-hero splitter and binary anti-cheat/loudness validator (`<= 160 MiB` hero slices).
- `crates/glamour-vfs/` — Pre-slotted virtual VPK bank, Linux FUSE3 `FOPEN_DIRECT_IO` mount, Windows WinFsp virtual filesystem mount with automatic `DirectMaterialized` fallback, bounded map-load sync gate, and `gameinfo.gi` patcher.
- `crates/glamour-agent/` — Background agent: Ed25519 identity, persistent `scan_cache.json` `addons/` + `library/` scanner, `console.log` match detector, Cloudflare Workers + chunked R2 multipart sync client, LRU cache, Escape-menu loopback bridge, and `glamour-agent doctor`.
- `panorama/` — CompLock-safe Deadlock Panorama Escape-menu UI, TopBar roster reader, `CitadelHTMLPanel` HTTPS bridge, and Source 2 Panorama/VPK compiler.
- `server/` — Cloudflare Workers + Durable Objects (`MatchRoom`) + R2 + KV (`MOD_INDEX`) + GameBanana API v11 NSFW indexer.
- `launcher/` — Steam Launch Option wrappers for Linux (`glamour-launch.sh`) and Windows (`glamour-launch.cmd`, `glamour-launch.ps1`).
- `scripts/` — One-command installers (`install.sh`, `install.ps1`), local Linux CLI packager (`package-release.sh`), and local Linux desktop bundler (`build-desktop-linux.sh`).

### Build & Test From Source

```bash
# Rust workspace (requires libfuse3-dev on Linux)
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p glamour-agent --bin glamour-agent

# Panorama UI & Source 2 VPK compiler (Node 22+)
# Use `npm run build -- --no-game` when Deadlock is not installed locally.
cd panorama && npm ci && npm run typecheck && npm test && npm run build

# Cloudflare Workers sync server (Node 22+)
cd server && npm ci && npm run typecheck && npm test && npx wrangler deploy --dry-run
```

> **Note on Panorama host layout:** Public CI release archives compile `panorama/dist/files/` with `--no-game` so proprietary Valve files are never redistributed. When `hud_personal_best.vxml_c` is absent on disk, `glamour-agent` automatically patches your local `pak01_dir.vpk` host layout in memory at launch so the Escape-menu button works with zero manual rebuild.

### Local Linux Release Packaging

```bash
# CLI archive (dist-release/glamour-linux-x86_64.tar.gz)
./scripts/package-release.sh

# Glamour desktop AppImage (falls back to portable .tar.gz + .desktop if linuxdeploy is offline)
./scripts/build-desktop-linux.sh
```

`package-release.sh` produces `dist-release/glamour-linux-x86_64.tar.gz` and `dist-release/glamour-linux-x86_64.tar.gz.sha256` containing `glamour-agent`, `panorama/dist/files/`, `panorama/dist/manifest.json`, `launcher/glamour-launch.sh`, `scripts/install.sh`, `LICENSE`, and `README.md`. Pass `--no-game` to omit the pre-patched host layout file (patched in memory at runtime) or `--skip-build` to reuse existing build artifacts.

`build-desktop-linux.sh` stages the Linux runtime resources into `apps/glamour/src-tauri/resources/runtime/`, builds the Glamour desktop app, and outputs `Glamour_*.AppImage` (or `--bundles appimage,deb,rpm`, with a portable `.tar.gz` fallback) plus `.sha256` checksums in `dist-release/`.

### Self-Hosting the Sync Server & HTTPS Bridge

See [server/DEPLOY.md](server/DEPLOY.md) for Cloudflare Workers, Durable Objects, R2, KV, and `bridge.html` deployment steps. Point the installer at your own worker with:

```bash
# Linux
./scripts/install.sh \
  --server-url "https://<your-worker>.workers.dev" \
  --bridge-url "https://<your-worker>.workers.dev/bridge.html"
```

```powershell
# Windows
.\scripts\install.ps1 `
  -ServerUrl "https://<your-worker>.workers.dev" `
  -BridgeUrl "https://<your-worker>.workers.dev/bridge.html"
```

## Code Signing & Trust

> Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

- **Signing Status:** Preparing / pending SignPath Foundation onboarding. Official tagged release workflows (`.github/workflows/release.yml`) build exclusively on GitHub-hosted runners and automatically switch to Authenticode signing upon approval.
- **Code Signing Policy:** [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md) — covers artifact scope, roles, HSM key protection, zero-telemetry privacy guarantees, verification commands, and incident response.
- **Security Policy:** [SECURITY.md](SECURITY.md) — covers private vulnerability reporting via GitHub Security Advisories, VAC-safety architecture guarantees, and Source 2 binary safety validation.

## Third-Party Attribution

- WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos (https://github.com/winfsp/winfsp)
