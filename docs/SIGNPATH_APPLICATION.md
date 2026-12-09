# SignPath Foundation Open-Source Application Package

Pre-filled, copy-paste-ready application details for the **SignPath Foundation** free open-source code signing program:

- **Application URL:** https://signpath.org/apply.html
- **Program Guidelines:** https://signpath.org/terms

---

## Pre-Submission Checklist

> **Repository Rename Prerequisite:**
> Ensure the GitHub repository is renamed to `https://github.com/rndaom/glamour` *before* clicking submit so SignPath's GitHub App connector and project metadata bind cleanly to the final repository URL without requiring re-verification later.

Also verify before submitting:
- At least one public GitHub Release already ships the Windows installer formats you intend to sign (`Glamour_*_x64-setup.exe`, `Glamour_*_x64_en-US.msi`, `glamour-windows-x86_64.zip`).
- `CODE_SIGNING_POLICY.md`, `SECURITY.md`, and `README.md` with the SignPath Foundation attribution notice are pushed to the default branch (`main`).

---

## Copy-Paste Application Form Answers

### 1. Project Identity & Links

| Form Field | Copy-Paste Value |
|---|---|
| **Project Name** | `Glamour` *(open-source Deadlock cosmetic & audio sync desktop companion and engine)* |
| **Project Website / Download Page** | `https://github.com/rndaom/glamour` |
| **Public Releases Page** | `https://github.com/rndaom/glamour/releases` |
| **Source Code Repository** | `https://github.com/rndaom/glamour` |
| **Open Source License** | `MIT License` (`https://github.com/rndaom/glamour/blob/main/LICENSE`) — OSI-approved, single license, no commercial dual-licensing |
| **Code Signing Policy URL** | `https://github.com/rndaom/glamour/blob/main/CODE_SIGNING_POLICY.md` |
| **Security Policy URL** | `https://github.com/rndaom/glamour/blob/main/SECURITY.md` |
| **Applicant / Maintainer** | `Random` (`https://github.com/rndaom`) |
| **Contact Email** | `<your-maintainer-email>` *(use your monitored email for SignPath review follow-ups and MFA account creation)* |

---

### 2. Project Description & Purpose (Copy-Paste)

```text
Glamour is a free, MIT-licensed desktop application and multiplayer
cosmetic/audio sync companion for Valve's PC game Deadlock.

Players install community-made 3D hero skins and sound packs locally and can
optionally sync approved per-hero cosmetics with other Glamour users
in the same match. The Glamour desktop app provides a 1-click installer, local
mod library management, Steam Launch Option setup, environment diagnostics, and
safety controls (Public Safe defaults, NSFW filtering, Streamer Mode, and
per-player approval).

Everything in this repository is 100% open-source under the MIT License with
zero telemetry, zero ads, zero analytics, and zero proprietary code. Valve
Deadlock game files are never committed, bundled, or redistributed—release
builds compile standalone UI assets (`--no-game`) and reference user-owned
game assets strictly at runtime on the user's own machine.
```

---

### 3. Why Code Signing Is Needed & Legitimacy / Anti-Malware Statement (Copy-Paste)

```text
Windows Defender SmartScreen displays a "Windows protected your PC" warning for
unsigned NSIS (.exe) and WiX (.msi) installers distributed by indie open-source
projects without Authenticode reputation. Signing official GitHub Actions
release builds with the SignPath Foundation certificate gives players
cryptographic verification that installers match our public GitHub source tree
and reduces friction for non-technical desktop users.

Architectural safety and legitimacy guarantees:
- Zero DLL injection into Deadlock or Steam.
- Zero process memory reading/writing (`ReadProcessMemory`, `WriteProcessMemory`,
  or debugging APIs are never used).
- Zero third-party kernel drivers. On Windows, Glamour mounts a strictly
  read-only Source 2 VPK overlay via userspace loopback WebDAV (Windows built-in
  WebClient) with automatic fallback to disk-backed materialized VPKs, and
  cleanly restores `gameinfo.gi` on exit.
- Multi-layer safety for untrusted remote mods: strict per-hero asset isolation
  (no global HUD/map/gameplay overrides), Source 2 binary validation rejecting
  wallhack/invisible materials and abnormal hitboxes, audio re-encoding (CDR),
  Public Safe defaults (Hide NSFW ON, Auto-Load Custom Uploads OFF), and
  automatic crash quarantine.
- Zero telemetry, zero adware/PUP components, zero credential collection.
```

---

### 4. Build System, Release Process & Signed Artifacts (Copy-Paste)

```text
Build system:
- Exclusively GitHub Actions on GitHub-hosted runners (`windows-latest` and
  `ubuntu-latest`), defined publicly in `.github/workflows/release.yml`.
- Signing requests are gated strictly to official release tags (`refs/tags/v*`)
  and are never triggered by pull requests, forks, untagged branches, or local
  developer builds.

Artifacts submitted for signing (defined in `docs/signpath/artifact-configuration.xml`):
1. `Glamour_*_x64-setup.exe` — Windows NSIS 1-click installer (Tauri v2)
2. `Glamour_*_x64_en-US.msi` — Windows WiX MSI installer (deep-signed: bundled
   `glamour.exe`/`glamour-desktop.exe` and `glamour-agent.exe` plus outer MSI)
3. `glamour-windows-x86_64.zip` — Legacy CLI archive (deep-signed inner
   `glamour-windows-x86_64/glamour-agent.exe`)

Approvals & key protection:
- Single maintainer team (`rndaom`) owning both the GitHub repository and the
  SignPath configuration.
- GitHub MFA and SignPath MFA enforced.
- Manual approval required in SignPath on the `release-signing` policy before
  any tagged release artifact is signed.
- Private keys remain exclusively inside SignPath HSMs; CI uses a scoped
  `SIGNPATH_API_TOKEN` secret that can only submit requests.
```

---

### 5. Eligibility Self-Check

- [x] OSI-approved open-source license (`MIT`), no commercial dual-licensing.
- [x] Publicly accessible source repository on GitHub.
- [x] Zero proprietary code or redistributed Valve game files (`--no-game` release builds; documented in `ASSET_PROVENANCE.md`).
- [x] Actively maintained with public releases (`v0.1.0`–`v0.1.3`+) and clear public documentation (`README.md`).
- [x] Free of malware, adware, telemetry, and security-control bypasses.
- [x] `CODE_SIGNING_POLICY.md` published with exact SignPath Foundation attribution, artifact scope, roles, privacy policy, and incident response.
- [x] `SECURITY.md` published with private vulnerability reporting and architecture guarantees.
- [x] `.github/workflows/release.yml` uses GitHub-hosted runners only and restricts SignPath submission strictly to `refs/tags/v*`.

---

## Post-Approval Setup Checklist

Complete these steps in order after SignPath Foundation approves the application:

1. **Install the SignPath GitHub App:**
   - In SignPath.io, open **Configuration -> Build Systems -> GitHub Actions** and install the SignPath GitHub App on your repository (`rndaom/glamour` or `rndaom/glamour`).
   - Confirm the trusted repository URL and workflow path (`.github/workflows/release.yml`) match your repository.

2. **Create the SignPath Project (`glamour`):**
   - Create project slug `glamour` (or choose another slug and set the optional GitHub Variable `SIGNPATH_PROJECT_SLUG`).

3. **Import the Artifact Configuration:**
   - Open **Projects -> `glamour` -> Artifact Configurations**.
   - Create or update the `default` artifact configuration by importing [`docs/signpath/artifact-configuration.xml`](signpath/artifact-configuration.xml).
   - Confirm SignPath's XML validator accepts the configuration with zero errors.

4. **Configure the `release-signing` Policy:**
   - Create signing policy slug `release-signing` under project `glamour`.
   - Bind it to the SignPath Foundation open-source code signing certificate.
   - Require **manual approval** by `rndaom` (with MFA enabled).
   - Restrict allowed origins to GitHub Actions runs on tagged release commits (`refs/tags/v*`).
   - Create a dedicated CI submitter user/API token authorized **only** to submit signing requests to `glamour` / `release-signing`.

5. **Configure GitHub Actions Secret & Variables:**
   In GitHub, open **Settings -> Secrets and variables -> Actions**:
   - **Repository Secret (required):**
     - `SIGNPATH_API_TOKEN` = CI submitter API token from SignPath
   - **Repository Variables:**
     - `SIGNPATH_ORGANIZATION_ID` *(required — setting this activates SignPath signing in `.github/workflows/release.yml`)*
     - `SIGNPATH_PROJECT_SLUG` *(optional — defaults to `glamour`)*
     - `SIGNPATH_SIGNING_POLICY_SLUG` *(optional — defaults to `release-signing`)*
     - `SIGNPATH_ARTIFACT_CONFIGURATION_SLUG` *(optional — defaults to `default`)*

6. **Update Policy Status Docs:**
   - Update the **Current Status** section in `CODE_SIGNING_POLICY.md` and `README.md` from pending onboarding to active signing.

7. **Cut a Verification Release Tag & Verify Authenticode Signatures:**
   - Push a release tag (for example `v0.2.0`):
     ```bash
     git tag v0.2.0
     git push origin v0.2.0
     ```
   - Watch the `sign-windows` job in GitHub Actions pause at `wait-for-completion: true`, inspect the provenance in SignPath.io, and manually approve the signing request.
   - After `publish` finishes, download the Windows release files and verify Authenticode signatures on Windows:
     ```powershell
     signtool verify /pa /v .\Glamour_0.2.0_x64-setup.exe
     signtool verify /pa /v .\Glamour_0.2.0_x64_en-US.msi
     Get-AuthenticodeSignature .\Glamour_0.2.0_x64-setup.exe | Format-List Status, SignerCertificate, TimeStamperCertificate
     ```
   - Also extract `glamour-windows-x86_64.zip` and verify:
     ```powershell
     signtool verify /pa /v .\glamour-windows-x86_64\glamour-agent.exe
     ```
   - Confirm the signer subject displays **SignPath Foundation**, status is `Valid`, and a RFC 3161 timestamp is present.
