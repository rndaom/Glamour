# Synclock — Project Rules

Global working conventions live in `~/.agents/AGENTS.md`. Shared GameDev rules live in `~/Projects/GameDev/AGENTS.md`.

## What This Repo Is
Synclock is a 100% VAC-safe universal multiplayer cosmetic and audio sync mod for Valve's *Deadlock* (Source 2). Zero DLL injection, zero process memory access, and zero third-party kernel drivers.

## Architecture Constraints
- Mount Synclock under `game/citadel/synclock/` placed above `game/citadel/addons/` in `gameinfo.gi`, preserving Valve's `PGIVersion` token and never modifying user VPKs in `addons/` or conflicting with CompLock HUD++.
- Virtual VPKs (`pak01_dir.vpk`) must use VPK v2 with `ArchiveMD5SectionSize = 0` and `PreloadBytes = 0`, returning exact `EntryLength` bytes (zero-padded after VRF payload + streaming tail) so Source 2 never hits `Plat_FatalError`.
- Keep all sync strictly per-hero (hero models/materials/textures, hero ability/weapon SFX, hero VO, hero particles). Never overwrite global HUD/map/trooper/item/music files from peers.
- Never launch Deadlock automatically from agent sessions; run automated tests headless and ask the user for live in-game verification steps one at a time.

## Commands
- `cargo test --workspace` — run Rust unit and integration tests (including real Deadlock VPK/VRF checks when `/mnt/fast/SteamLibrary/steamapps/common/Deadlock/` is present)
- `cargo build --release -p synclock-vfs --bin synclock-spike` — build Milestone 0 live FUSE verification spike
- `cargo clippy --workspace --all-targets` — lint Rust crates
