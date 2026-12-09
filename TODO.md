# Synclock TODO

## Verified & Complete

- [x] **Milestone 0 Part B — Live Mid-Match ConVar Sound Hot-Swap (2026-12-08):** Verified live in Deadlock Hero Sandbox with `synclock-spike run --start mod` mounted at `game/citadel/synclock/` and zero `soundstack` / `soundevent` warnings in `console.log` (Abrams: Ed, Edd n Eddy `r0` -> vanilla `1` -> Ed, Edd n Eddy `r2`).
- [x] **Escape-Menu Live Switcher & Roster Sync:** Hero Portrait Grid (`Modded` / `All` filters), independent **Skin** and **Audio / SFX** slots, friendly mod titles, live **Rescan**, TopBar roster filtering, and `hero_confirmed` priority.
- [x] **Headless Panorama Visual QA (`1920×1080` & `1280×800`):** Verified across Escape-menu drawer scenarios via `panorama/tools/preview/render.mjs` with extracted Deadlock hero portraits and fonts.
- [x] **Hardened Source 2 Binary Safety Validation:** `.vtex_c` texture checks, mesh/hitbox bounds, material opacity/z-buffer checks, and audio loudness/CDR validation verified across all 46 stock heroes.
- [x] **Cross-Platform Virtual VFS & Windows Cross-Compile:** Linux FUSE3 `FOPEN_DIRECT_IO` mount, Windows loopback WebDAV server + compact direct materialized fallback, and clean `x86_64-pc-windows-gnu` cross-compile.
- [x] **Installers, Packager & CI/Release Automation:** `scripts/install.sh`, `scripts/install.ps1`, `scripts/package-release.sh`, `.github/workflows/ci.yml`, `.github/workflows/release.yml`, and synced `docs/bridge.html`.
- [x] **GameBanana API v11 Live Hardening:** Hardened `server/src/gb_sync.ts` and live fixture tests for GameBanana API v11 response shapes and NSFW classification.
- [x] **Diagnostics, Patch-Drift Protection & Peer Downloads:** `synclock-agent doctor`, Panorama host-layout patch-drift protection, and GameBanana ZIP peer download with R2 fallback.
- [x] **In-Game Escape Menu & Live Switcher (Verified Live 2026-12-08):** Verified via chained Steam launch (`sbc-launch` -> `deadlock-launch` -> `synclock-launch.sh %command% -condebug`): Escape-menu Hero Portrait Grid connected live via `https://synclock.rndaom.com/bridge.html`; Calico Ed, Edd n Eddy SFX swapped live instantaneously in both Hideout and Hero Sandbox; Swedish Calico 3D skin swapped cleanly across Hideout <-> Hero Sandbox transitions in both directions; closing Deadlock auto-restored `gameinfo.gi` and unmounted `game/citadel/synclock/`.
- [x] **Milestone 0 Part C — Live Bot Match `console.log` Timing (Verified Live 2026-12-08):** Captured Match `151038107` (`17:42:33` `Lobby 174259917027306389 for Match 151038107 created` -> `17:42:35` `Map: "start"` & hero resource loads -> `17:42:36` `MatchIntro`), confirming a ~2s natural window before hero asset opens (covered by `HeroSyncGate` + `3.5s` download cap) and live MatchRoom WebSocket join on `https://synclock.rndaom.com`.
- [x] **Cloudflare Worker Production Deploy (Verified Live 2026-12-08):** Deployed `synclock-server` with R2 (`synclock-slices`), KV (`MOD_INDEX`), and Durable Objects (`MatchRoom`) on custom domain `https://synclock.rndaom.com` (`workers_dev = false`, `preview_urls = false`).
- [x] **Initial GitHub Repository & `v0.1.0` Release Prep:** Root MIT `LICENSE` added, release packaging updated, and `v0.1.0` tagged for `.github/workflows/release.yml`.

## Remaining Live-Hardware Steps

- [ ] **1. 2-Player Live Multiplayer Sync Test:**
  Queue a match or custom lobby with a friend (or second Steam account) running Synclock against `https://synclock.rndaom.com` to confirm live cross-player skin and SFX syncing end-to-end.
- [ ] **2. Real Windows Hardware Smoke Test:**
  Run `.\scripts\install.ps1` on a Windows machine with Deadlock installed and verify loopback WebDAV (`\\127.0.0.1@<port>\DavWWWRoot\...`) against `deadlock.exe` `FioReadAt`, plus clean compact direct fallback when WebClient is unavailable.
