# Security Policy

## Supported Versions

Security fixes are released on the latest `v0.x` tag. Older releases are not backported.

| Version | Supported |
|---|---|
| Latest `v0.x` release | Yes |
| Older `v0.x` releases | No |

## Reporting a Vulnerability

Please report security vulnerabilities privately using [GitHub Security Advisories](https://github.com/rndaom/glamour/security/advisories/new).

Do **not** open a public GitHub Issue for unpatched vulnerabilities—especially parser bugs in `glamour-vrf`, safety-validator bypasses in `glamour-safety`, path-traversal issues, sync-server auth bugs, or installer/signing issues.

When submitting a report, include:

- Glamour version and OS (Windows or Linux)
- Affected component (`apps/glamour`, `glamour-agent`, `glamour-vfs`, `glamour-vrf`, `glamour-safety`, `panorama`, `server`, or installers)
- Reproduction steps and expected vs. actual behavior
- Proof-of-concept input or log excerpt (if available)

Maintainers aim to acknowledge private reports within **72 hours** and coordinate public disclosure once a patched release is available.

## VAC-Safety & Non-Invasive Architecture

Glamour is engineered to operate strictly outside *Deadlock*'s process and anti-cheat boundary:

- **Zero DLL injection:** No DLLs or shared libraries are injected into `deadlock.exe` or Steam.
- **Zero process memory access:** `ReadProcessMemory`, `WriteProcessMemory`, `ptrace`, and memory scanning are never used.
- **Zero custom kernel drivers:** Linux mounts via userspace FUSE3 (`FOPEN_DIRECT_IO`); Windows mounts via signed open-source [WinFsp](https://winfsp.dev) (no Administrator privileges or Developer Mode needed at runtime) with automatic zero-driver fallback to disk-backed `DirectMaterialized` VPKs when WinFsp is absent.
- **Non-destructive VPK overlay:** Glamour mounts a read-only virtual overlay directory at `game/citadel/glamour/` placed above `game/citadel/addons/` in `gameinfo.gi`, preserves Valve's `PGIVersion` token, restores `gameinfo.gi` cleanly on exit, and never modifies or deletes user `.vpk` mods in `addons/`.
- **No proprietary Valve files redistributed:** Public builds compile standalone Panorama assets with `--no-game`. At launch, `glamour-agent` patches the player's local `pak01_dir.vpk` host layout in memory only.

## Defense-in-Depth for Remote Community Mods

Because Glamour syncs cosmetics and audio from other players during matches, incoming remote content passes through multiple independent safety gates before *Deadlock* ever sees it:

1. **Strict Per-Hero Isolation:** Only hero models, materials, textures, hero ability/weapon SFX, hero VO, and hero particles are accepted. Global HUD, map, trooper, item, and music files are stripped before upload and rejected on receive.
2. **Source 2 Binary Safety Validator (`glamour-safety`):** Inspects incoming VPK/VRF/KV3 payloads at the binary level to reject:
   - Invisible, microscopic, or oversized hero meshes/hitboxes
   - Wallhack / `F_DISABLE_Z_BUFFERING` or near-zero-opacity materials
   - Excessive audio loudness and broken loop metadata
   - Oversized hero slices exceeding the `160 MiB` sync cap
3. **Audio Content Disarm & Reconstruction (CDR):** Untrusted remote audio files are decoded and re-encoded cleanly before mounting so crafted audio containers cannot reach Source 2's decoder directly.
4. **Public Safe Defaults:** `Hide NSFW Mods` is enabled by default, `Auto-Load Custom Uploads` is disabled by default (custom non-GameBanana uploads remain `Needs Approval` until explicitly allowed per player), and `Streamer Mode (Verified Safe Only)` restricts auto-sync strictly to verified-SFW GameBanana mods.
5. **Automatic Crash Quarantine:** If *Deadlock* exits uncleanly while remote peer slices are mounted, those peer slices are automatically quarantined on the next launch.
6. **Authenticated Sync Protocol:** Match descriptors are signed with per-client Ed25519 keys, and server-side NSFW/moderation/source flags cannot be downgraded by clients.

## Code Signing & Release Integrity

For details on official release signing, key protection, privacy guarantees, and incident response, see [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md).

Every official GitHub Release ships a unified `SHA256SUMS.txt` file generated directly on GitHub-hosted runners so users can verify download integrity before installation.
