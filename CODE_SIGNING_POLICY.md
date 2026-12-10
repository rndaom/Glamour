# Code Signing Policy

> Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

## Current Status

**Pending SignPath Foundation onboarding.** This repository is preparing its SignPath Foundation open-source code signing application and already ships the automated GitHub Actions signing pipeline (`.github/workflows/release.yml`) and artifact configuration (`docs/signpath/artifact-configuration.xml`).

- **Before approval:** Official tagged releases build exclusively on GitHub-hosted runners (`windows-latest` and `ubuntu-latest`) and publish a unified `SHA256SUMS.txt` checksum manifest for integrity verification.
- **Upon approval:** Official tagged Windows release binaries and installers automatically switch to Authenticode signing with the SignPath Foundation open-source certificate without changing release workflows.

## Scope of Signed Artifacts

Code signing applies **strictly** to official tagged release builds (`refs/tags/v*`) built by GitHub Actions on GitHub-hosted runners (`windows-latest`) from this public repository.

### Covered Windows Release Artifacts

- **Glamour Desktop Application:** `Glamour.exe` (`glamour-desktop.exe` / `glamour.exe`)
- **Bundled Background Agent:** `glamour-agent.exe`
- **Windows 1-Click NSIS Installer:** `Glamour_*_x64-setup.exe`
- **Windows WiX MSI Installer:** `Glamour_*_x64_en-US.msi` (deep-signed: bundled executables plus outer MSI container)
- **Legacy Windows CLI Archive:** `glamour-windows-x86_64/glamour-agent.exe` inside `glamour-windows-x86_64.zip`

### Explicitly Excluded Artifacts

The following builds are **never** submitted for code signing:

- Pull request builds
- Fork builds
- Nightly, development, or untagged branch builds (including untagged `workflow_dispatch` dry runs)
- Local developer builds
- Third-party executables or proprietary game files (no Valve *Deadlock* assets or binaries are ever bundled or redistributed)

## Roles & Responsibilities

This project is developed, maintained, and released by a single maintainer team owning both the source repository and the SignPath signing configuration:

| Role | GitHub Handle | Responsibilities |
|---|---|---|
| Maintainer / Committer | [`rndaom`](https://github.com/rndaom) | Develops source code, reviews dependencies, and creates signed release tags (`v*`) |
| Reviewer / Approver | [`rndaom`](https://github.com/rndaom) | Audits CI build provenance and manually approves SignPath release signing requests |

Any future maintainers, reviewers, or approvers will be documented in this table before being granted GitHub write access or SignPath signing roles.

### Operational Controls

- **Multi-Factor Authentication (MFA):** Enforced on both GitHub and SignPath.io accounts for all roles.
- **Manual Approval Gate:** The `release-signing` policy in SignPath requires explicit manual approval before any artifact is signed with the production SignPath Foundation certificate.
- **Build Provenance Verification:** The SignPath GitHub App connector validates that every submitted `github-artifact-id` originates from an authentic GitHub Actions run of `.github/workflows/release.yml` on a tagged commit (`refs/tags/v*`) in this repository on GitHub-hosted runners.

## Key Protection

- Private signing keys are generated, stored, and used exclusively inside SignPath Hardware Security Modules (HSMs).
- Project maintainers never possess, export, or touch private key material.
- GitHub Actions authenticates to SignPath with a least-privilege API token stored as the encrypted GitHub Actions secret `SIGNPATH_API_TOKEN`. This token is scoped only to submitting signing requests and cannot approve requests or export key material.

## Privacy Policy

Glamour is free, MIT-licensed open-source software with a strict no-tracking guarantee:

- **Zero telemetry, zero analytics, zero ads, and zero tracking SDKs.**
- **Zero Steam credential collection.** Steam login tokens, passwords, and private account files are never read or transmitted.
- **Zero memory access or DLL injection.** Glamour never injects DLLs into *Deadlock*, never reads or writes *Deadlock* process memory, and installs no custom kernel drivers (Windows live virtual mounting uses signed open-source WinFsp, with an automatic zero-driver `DirectMaterialized` fallback when WinFsp is absent).

### Complete Inventory of Network Connections

Glamour and `glamour-agent` make external network requests **only** to the following endpoints:

1. **Sync Server (`https://glamour.rndaom.com`, or a user-configured self-hosted worker):**
   - Active during *Deadlock* matches to exchange Ed25519-authenticated per-hero mod descriptors and transfer approved per-hero cosmetic/audio slices (`<= 160 MiB`) via Cloudflare Workers and R2.
   - Serves the lightweight `bridge.html` relay page used by Deadlock's Panorama `CitadelHTMLPanel` to communicate with local `glamour-agent`.
2. **GameBanana API & CDN (`https://gamebanana.com`, `https://files.gamebanana.com`):**
   - Used when browsing, downloading, or verifying indexed community *Deadlock* mods.
3. **GitHub Releases API (`https://api.github.com/repos/rndaom/glamour/releases`, `https://github.com`):**
   - Used only for optional update checks when enabled or requested by the user.

All local configuration, downloaded mod caches, local mod libraries, and logs remain on the user's device in user-private directories (`%APPDATA%\Glamour` and `%LOCALAPPDATA%\Glamour` on Windows; `~/.config/glamour`, `~/.local/share/glamour`, `~/.cache/glamour`, and `~/.local/state/glamour` on Linux).

## Verifying Releases

Once SignPath Foundation signing is active, verify Windows installers and executables before running them:

```powershell
# Verify Authenticode signature via PowerShell
Get-AuthenticodeSignature .\Glamour_0.2.4_x64-setup.exe | Format-List Status, SignerCertificate, TimeStamperCertificate

# Or verify via Windows SDK signtool
signtool verify /pa /v .\Glamour_0.2.4_x64-setup.exe
```

Verify the SHA-256 checksum of any release download against `SHA256SUMS.txt`:

```bash
sha256sum -c SHA256SUMS.txt --ignore-missing
```

```powershell
Get-FileHash .\Glamour_0.2.4_x64-setup.exe -Algorithm SHA256
```

## Incident Response

If a signing token, GitHub account, CI workflow, or released binary is ever suspected to be compromised, maintainers will execute the following response immediately:

1. **Revoke Credentials:** Immediately revoke `SIGNPATH_API_TOKEN` in SignPath and delete the corresponding secret from GitHub Actions.
2. **Freeze Signing Policy:** Disable or freeze the `release-signing` policy in SignPath and notify SignPath Support (`support@signpath.io`) to coordinate certificate revocation if any compromised artifact was signed.
3. **Quarantine Release Artifacts:** Mark or pull affected GitHub Release assets and publish a transparent [GitHub Security Advisory](https://github.com/rndaom/glamour/security/advisories) documenting affected versions, SHA-256 hashes, root cause, and remediation steps.

To report a security vulnerability or suspicious release artifact, see [SECURITY.md](SECURITY.md).
