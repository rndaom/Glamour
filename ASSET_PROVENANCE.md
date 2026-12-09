# Asset Provenance

Tracks all player-facing assets compiled, shipped, or referenced at runtime by Synclock.

## Shipped & Local-Build Assets

| Asset Path | Origin | License / Rights | Redistribution / Notes |
|---|---|---|---|
| `panorama/layout/synclock_drawer.vxml_c` | Original layout AST in `panorama/tools/build.mjs` | MIT (project-owned) | Standalone Escape-menu drawer compiled into `panorama/dist/files/` and embedded inline in the virtual VPK. |
| `panorama/styles/synclock_drawer.css` -> `panorama/styles/synclock_drawer.vcss_c` | Original Synclock Panorama stylesheet | MIT (project-owned) | Compiled into `panorama/dist/files/`; contains no embedded Valve bitmaps or fonts. |
| `panorama/src/synclock_ui.ts` (and `panorama/src/*.ts`) -> `panorama/scripts/synclock.vjs_c`, `panorama/scripts/synclock_config.vjs_c` | Original Synclock Panorama TypeScript client | MIT (project-owned) | Bundled via `esbuild` and compiled into `panorama/dist/files/`. |
| `panorama/bridge-page/bridge.html`, `docs/bridge.html` (and `server/src/bridge_html.ts`) | Original HTML/JS bridge page for `CitadelHTMLPanel` | MIT (project-owned) | Relays JSON state and commands between Panorama and local `synclock-agent`; kept in sync via `server/scripts/sync_bridge.mjs`. |
| `panorama/layout/hud_personal_best.vxml_c` | Derived host-layout overlay injecting `synclock_config.vjs` and `synclock.vjs` includes into Valve Deadlock's stock `CitadelHudPersonalBest` layout | Valve game asset (derived locally) | **Not committed to git and omitted from `--no-game` CI/public release archives.** Built locally from the player's own Deadlock `pak01_dir.vpk` via `panorama/tools/build.mjs` or patched automatically in memory at runtime by `synclock-agent` so no proprietary Valve files are redistributed. |

## Runtime-Referenced Deadlock Assets (Not Redistributed)

The assets below belong to Valve's *Deadlock* and are **referenced strictly at runtime from the player's local Deadlock installation** — they are **never** committed to git or redistributed in Synclock bundles:

| Runtime Reference | Usage in Synclock | Notes |
|---|---|---|
| `s2r://panorama/images/heroes/*_card_psd.vtex` (fallbacks: `*_vertical_psd.vtex`, `*_sm_psd.vtex`, `generic_vertical_psd.vtex`) | Hero Portrait Grid & hero detail header (`panorama/src/heroes.ts`, `crates/synclock-vrf/src/hero_catalog.rs`) | Loaded directly by Source 2 Panorama from the local Deadlock install. |
| `s2r://panorama/images/icons/icon_x.vsvg` | Drawer close button (`panorama/styles/synclock_drawer.css`) | Loaded directly by Source 2 Panorama from the local Deadlock install. |
| `panorama/styles/citadel_base_styles.vcss` | Base style include in `synclock_drawer.vxml_c` | Loaded directly by Source 2 Panorama from the local Deadlock install. |
| `VALVEOracle` (`oracle`), `VALVEPulp` (`block`), `Radiance` (`sans`) | Drawer typography (`panorama/styles/synclock_drawer.css`) | Deadlock built-in font families resolved locally by Panorama. |
| `soundMainMenuHover`, `soundMainMenuActivate` | Drawer button hover/click feedback (`panorama/styles/synclock_drawer.css`) | Deadlock built-in Panorama UI sound events. |
| `panorama/images/main_menu/city_never_sleeps_png.vtex_c` | Headless visual QA preview backdrop only (`panorama/tools/preview/vtex.mjs`) | Optional dev-only local extraction to system temp; never shipped or committed. |
