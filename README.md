# Synclock

In-game hero mod switcher and multiplayer cosmetic/audio sync mod for Valve's *Deadlock*. Synclock runs in the background through Steam Launch Options without DLL injection, memory access, or a separate window, and puts all controls inside Deadlock's Escape menu.

## Quick Start

### Linux / Proton

1. Make sure `fuse3` is installed:
   - Arch / Omarchy / CachyOS / SteamOS: `sudo pacman -S fuse3`
   - Debian / Ubuntu / Pop!_OS: `sudo apt install fuse3`
   - Fedora / Nobara / Bazzite: `sudo dnf install fuse3`
   - openSUSE: `sudo zypper install fuse3`
2. Extract `synclock-linux-x86_64.tar.gz` (or build from source) and run:
   ```bash
   ./scripts/install.sh
   ```
   The installer auto-detects Deadlock across Steam libraries (`libraryfolders.vdf`), installs to `~/.local/share/synclock/`, creates `~/.config/synclock/library/`, and prints your Steam Launch Option. Pass `--citadel-dir <PATH>` if Deadlock is in a non-standard location.
3. In Steam, open **Deadlock -> Properties -> General -> Launch Options** and paste the printed line:
   ```bash
   /home/<you>/.local/share/synclock/synclock-launch.sh %command%
   ```

### Windows

1. Extract `synclock-windows-x86_64.zip` (or build from source) and run in PowerShell:
   ```powershell
   .\scripts\install.ps1
   ```
   The installer auto-detects Deadlock from Steam's registry and `libraryfolders.vdf`, installs to `%LOCALAPPDATA%\Synclock\`, and creates `%APPDATA%\Synclock\library\`. Pass `-CitadelDir <PATH>` if needed.
2. In Steam, open **Deadlock -> Properties -> General -> Launch Options** and paste the expanded path printed by the installer (Steam on Windows does not always expand `%LOCALAPPDATA%`):
   ```bat
   "C:\Users\<you>\AppData\Local\Synclock\synclock-launch.cmd" %command%
   ```

### Adding Extra Solo Skins & Sound Packs

Synclock automatically scans every `.vpk` mod already installed in `game/citadel/addons/` (whether added by Deadlock Mod Manager, GameBanana, or manually).

If you want multiple skins or sound packs available per hero in the switcher without leaving all of them active in `addons/`, drop extra `.vpk` files into:
- **Linux:** `~/.config/synclock/library/`
- **Windows:** `%APPDATA%\Synclock\library\`

### Uninstall

- **Linux:** `./scripts/install.sh --uninstall` (leaves `~/.config/synclock/library/` intact; add `--purge` to delete settings, cache, and library mods).
- **Windows:** `.\scripts\install.ps1 -Uninstall` (leaves `%APPDATA%\Synclock\library\` intact; add `-Purge` to delete settings, cache, and library mods).
- Remove Synclock from Deadlock's Steam Launch Options. On clean game exit, Synclock also automatically removes its `Game citadel/synclock` entry from `gameinfo.gi`.

## Using Synclock In-Game

Press **Escape** in Hideout, Hero Sandbox, or a match and click **SYNCLOCK**.

### My Mods

- Opens a hero portrait grid filtered to **Modded** heroes by default (switch to **All** to browse every hero). Portrait badges indicate active slots (`SKIN`, `SFX`, or `BOTH`).
- Click any hero portrait to configure two independent slots:
  - **Skin (3D Model):** Replaces the hero's 3D model, materials, textures, and hero particles. Applies on the next match or map reload (in Hero Sandbox, return to Hideout and re-enter).
  - **Audio & Voice (SFX):** Replaces hero ability SFX, weapon SFX, and voice lines. Switches live immediately in Hero Sandbox or mid-match without reloading or restarting.
- Mix any Skin with any Audio pack, or revert either slot independently to **Default Skin** / **Default Sounds**.
- Use **Share Mine** and **Keep Mine** on a hero to control whether other Synclock players receive your mod for that hero and whether your local mod overrides peers on that hero.

### This Match

- Shows other Synclock users in your current match with their hero, active mod name, and status (`Active`, `Downloading...`, `Needs Approval`, `Hidden (NSFW)`, `Blocked (Unsafe)`, `Auto-Disabled`).
- Per-player controls:
  - **Allow / Allowed:** Approve a friend's custom (non-GameBanana) upload so it downloads and stays trusted across matches.
  - **Hide Skin / Show Skin:** Hide a specific player's skin locally.
  - **Mute SFX / Unmute SFX:** Mute a specific player's custom sounds live mid-match.
  - **Report NSFW:** Flag an unlabelled adult mod.
- If a remote mod finishes downloading after the map has already loaded, an inline **Disconnect & Reload Skins** button (two-click confirm) lets you reconnect to load their 3D skin.

### Settings

- **Enable Synclock:** Master on/off toggle.
- **Safety & Privacy:** **Hide NSFW Mods**, **Streamer Mode (Verified Safe Only)**, and **Auto-Load Custom Uploads**.
- **Match Behavior:** Behavior when another player has no mod (**Show My Mod** or **Show Default**), **Pre-Match Download Wait** limit, **Download Cache Limit**, and **Per-Hero Sharing** controls.

## Safety & Default Public Safe Privacy Model

Synclock ships in **Public Safe** mode by default:
- **Hide NSFW Mods** is **ON** by default; flagged NSFW mods fall back to the default hero.
- **Auto-Load Custom Uploads** is **OFF** by default: mods indexed from GameBanana sync automatically, while custom/personal uploads from strangers stay blocked (`Needs Approval`) until you click **Allow** on that player or opt in under Settings.
- **Streamer Mode (Verified Safe Only)** restricts auto-sync strictly to GameBanana mods verified SFW.
- **Per-hero isolation:** Only hero models/materials/textures, hero ability/weapon SFX, hero VO, and hero particles are synced. Global HUD, map, trooper, item, and music files are stripped before sharing and ignored on receive.
- **Binary validation & quarantine:** Incoming slices are checked at the Source 2 binary level to reject invisible/tiny/giant hitboxes, `F_DISABLE_Z_BUFFERING` or near-zero-opacity materials, excessive audio loudness, broken loops, and oversized packs. Untrusted remote audio is re-encoded before mounting, and any peer slice present during an unclean Deadlock exit is automatically quarantined on next launch.

## Compatibility

- **Deadlock Mod Manager (DMM) & `addons/`:** Synclock mounts a virtual read-only directory at `game/citadel/synclock/` above `game/citadel/addons/` in `gameinfo.gi`, preserving `PGIVersion` and restoring `gameinfo.gi` when Deadlock exits. Your `.vpk` files in `addons/` are never edited or deleted.
- **CompLock HUD++ & Street Brawl Companion:** Synclock injects its Escape-menu button without replacing `hud_escape_menu.vxml_c` or colliding with CompLock / SBC layouts. Chain launch wrappers in Steam Launch Options with **one** `%command%` at the end:
  ```bash
  # Linux
  /home/<you>/.local/share/synclock/synclock-launch.sh /path/to/sbc-launch.sh %command%
  /home/<you>/.local/share/synclock/synclock-launch.sh /path/to/deadlock-launch %command%
  ```
  ```bat
  :: Windows
  "C:\...\sbc-launch.cmd" "C:\Users\<you>\AppData\Local\Synclock\synclock-launch.cmd" %command%
  ```

## Developer & Self-Hosting

### Repository Layout

- `crates/synclock-vrf/` — VPK v2 reader/writer, Source 2 Resource v12 (`VRF`) and KV3 v5 parser/serializer, `RERL` re-hasher, `heroes.vdata_c` catalog, transitive hero remapper, and ConVar-driven 8-track audio switcher.
- `crates/synclock-safety/` — Automatic `addons/` per-hero splitter and binary anti-cheat/loudness validator.
- `crates/synclock-vfs/` — Pre-slotted virtual VPK bank, Linux FUSE3 `FOPEN_DIRECT_IO` mount, Windows loopback WebDAV server, bounded map-load sync gate, and `gameinfo.gi` patcher.
- `crates/synclock-agent/` — Background agent: Ed25519 identity, `addons/` + `library/` scanner, `console.log` match detector, Cloudflare Workers sync client, LRU cache, and Escape-menu loopback bridge.
- `panorama/` — CompLock-safe Deadlock Panorama Escape-menu UI, TopBar roster reader, `CitadelHTMLPanel` HTTPS bridge, and Source 2 Panorama/VPK compiler.
- `server/` — Cloudflare Workers + Durable Objects (`MatchRoom`) + R2 + KV (`MOD_INDEX`) + GameBanana API v11 NSFW indexer.
- `launcher/` — Steam Launch Option wrappers for Linux (`synclock-launch.sh`) and Windows (`synclock-launch.cmd`, `synclock-launch.ps1`).
- `scripts/` — One-command installers (`install.sh`, `install.ps1`) and local Linux packager (`package-release.sh`).

### Build & Test From Source

```bash
# Rust workspace (requires libfuse3-dev on Linux)
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p synclock-agent --bin synclock-agent

# Panorama UI & Source 2 VPK compiler (Node 22+)
# Use `npm run build -- --no-game` when Deadlock is not installed locally.
cd panorama && npm ci && npm run typecheck && npm test && npm run build

# Cloudflare Workers sync server (Node 22+)
cd server && npm ci && npm run typecheck && npm test && npx wrangler deploy --dry-run
```

> **Note on Panorama host layout:** Public CI release archives compile `panorama/dist/files/` with `--no-game` so proprietary Valve files are never redistributed. When `hud_personal_best.vxml_c` is absent on disk, `synclock-agent` automatically patches your local `pak01_dir.vpk` host layout in memory at launch so the Escape-menu button works with zero manual rebuild.

### Local Linux Release Packaging

```bash
./scripts/package-release.sh
```

Produces `dist-release/synclock-linux-x86_64.tar.gz` and `dist-release/synclock-linux-x86_64.tar.gz.sha256` containing `synclock-agent`, `panorama/dist/files/`, `launcher/synclock-launch.sh`, `scripts/install.sh`, `LICENSE`, and `README.md`. Pass `--no-game` to omit the pre-patched host layout file (patched in memory at runtime) or `--skip-build` to reuse existing build artifacts.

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
