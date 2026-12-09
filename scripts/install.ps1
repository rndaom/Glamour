<#
.SYNOPSIS
    Synclock installer / uninstaller for Windows (Steam).
    Works both from a git checkout and from an extracted release archive.

.EXAMPLE
    .\scripts\install.ps1
    .\scripts\install.ps1 -CitadelDir "D:\SteamLibrary\steamapps\common\Deadlock\game\citadel"
    .\scripts\install.ps1 -Uninstall
    .\scripts\install.ps1 -Uninstall -Purge
#>

[CmdletBinding()]
param(
    [string]$Prefix = "",
    [string]$ConfigDir = "",
    [string]$CitadelDir = "",
    [string]$ServerUrl = "",
    [string]$BridgeUrl = "",
    [switch]$Uninstall,
    [switch]$Purge
)

$ErrorActionPreference = "Stop"

if ($Purge -and -not $Uninstall) {
    throw "-Purge can only be used together with -Uninstall."
}

$DefaultPrefix = Join-Path $env:LOCALAPPDATA "Synclock"
$DefaultConfigDir = Join-Path $env:APPDATA "Synclock"
$UsingDefaultPrefix = [string]::IsNullOrWhiteSpace($Prefix)
$CustomConfigDir = -not [string]::IsNullOrWhiteSpace($ConfigDir)

if ($UsingDefaultPrefix) { $Prefix = $DefaultPrefix }
if (-not $CustomConfigDir) { $ConfigDir = $DefaultConfigDir }

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
if ((Test-Path (Join-Path $ScriptDir "synclock-agent.exe")) -or (Test-Path (Join-Path $ScriptDir "launcher\synclock-launch.cmd"))) {
    $BundleRoot = $ScriptDir
} else {
    $BundleRoot = Split-Path -Parent $ScriptDir
}

function Resolve-CitadelDir {
    param([string]$ExplicitPath)

    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        $trimmed = $ExplicitPath.TrimEnd('\', '/')
        $nested = Join-Path $trimmed "game\citadel"
        if (Test-Path (Join-Path $nested "pak01_dir.vpk")) {
            return $nested
        }
        return $trimmed
    }

    $candidates = New-Object System.Collections.Generic.List[string]
    if (-not [string]::IsNullOrWhiteSpace($env:DEADLOCK_CITADEL_DIR)) {
        $candidates.Add($env:DEADLOCK_CITADEL_DIR)
    }

    $steamRoots = New-Object System.Collections.Generic.List[string]
    foreach ($regSpec in @(
        @{ Path = "HKCU:\Software\Valve\Steam"; Name = "SteamPath" },
        @{ Path = "HKLM:\SOFTWARE\WOW6432Node\Valve\Steam"; Name = "InstallPath" },
        @{ Path = "HKLM:\SOFTWARE\Valve\Steam"; Name = "InstallPath" }
    )) {
        try {
            $props = Get-ItemProperty -Path $regSpec.Path -Name $regSpec.Name -ErrorAction SilentlyContinue
            if ($props) {
                $val = $props.($regSpec.Name)
                if (-not [string]::IsNullOrWhiteSpace($val)) {
                    $steamRoots.Add(($val -replace '/', '\').TrimEnd('\'))
                }
            }
        } catch {
            # ignore inaccessible registry key
        }
    }

    foreach ($defaultRoot in @("C:\Program Files (x86)\Steam", "C:\Program Files\Steam")) {
        if (Test-Path $defaultRoot) {
            $steamRoots.Add($defaultRoot)
        }
    }

    foreach ($root in ($steamRoots | Select-Object -Unique)) {
        $candidates.Add((Join-Path $root "steamapps\common\Deadlock\game\citadel"))
        foreach ($vdfRel in @("steamapps\libraryfolders.vdf", "config\libraryfolders.vdf")) {
            $vdfPath = Join-Path $root $vdfRel
            if (Test-Path $vdfPath) {
                foreach ($line in (Get-Content -Path $vdfPath -ErrorAction SilentlyContinue)) {
                    if ($line -match '^\s*"path"\s+"([^"]+)"' -or $line -match '^\s*"\d+"\s+"([A-Za-z]:[^"]+)"') {
                        $libPath = ($Matches[1] -replace '\\\\', '\').TrimEnd('\')
                        $candidates.Add((Join-Path $libPath "steamapps\common\Deadlock\game\citadel"))
                    }
                }
            }
        }
    }

    foreach ($fallback in @(
        "C:\Program Files (x86)\Steam\steamapps\common\Deadlock\game\citadel",
        "D:\SteamLibrary\steamapps\common\Deadlock\game\citadel",
        "E:\SteamLibrary\steamapps\common\Deadlock\game\citadel"
    )) {
        $candidates.Add($fallback)
    }

    foreach ($cand in ($candidates | Select-Object -Unique)) {
        if ($cand -and (Test-Path (Join-Path $cand "pak01_dir.vpk"))) {
            return $cand
        }
    }
    return $null
}

function Find-FirstPath {
    param([string[]]$Paths)
    foreach ($p in $Paths) {
        if ($p -and (Test-Path $p)) {
            return $p
        }
    }
    return $null
}

function Assert-SafeRemoveDir {
    param([string]$TargetPath)
    if ([string]::IsNullOrWhiteSpace($TargetPath)) {
        throw "Refusing to remove empty path."
    }
    $full = [System.IO.Path]::GetFullPath($TargetPath).TrimEnd('\')
    $root = [System.IO.Path]::GetPathRoot($full).TrimEnd('\')
    $userProfile = if ($env:USERPROFILE) { [System.IO.Path]::GetFullPath($env:USERPROFILE).TrimEnd('\') } else { "" }
    if ($full -eq $root -or ($userProfile -and $full -eq $userProfile)) {
        throw "Refusing to remove unsafe path: $full"
    }
}

function Escape-PsSingleQuoted {
    param([string]$Value)
    return $Value -replace "'", "''"
}

function Test-WindowsDeveloperMode {
    try {
        $regPath = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock"
        if (-not (Test-Path $regPath)) {
            return $false
        }
        $props = Get-ItemProperty -Path $regPath -Name "AllowDevelopmentWithoutDevLicense" -ErrorAction SilentlyContinue
        if ($null -ne $props -and $props.AllowDevelopmentWithoutDevLicense -eq 1) {
            return $true
        }
    } catch {
        # ignore inaccessible registry key
    }
    return $false
}

function Test-IsAdministrator {
    try {
        $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
        if ($null -eq $identity) {
            return $false
        }
        $principal = New-Object Security.Principal.WindowsPrincipal($identity)
        return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    } catch {
        return $false
    }
}

function Get-WebClientServiceStatus {
    try {
        $svc = Get-Service -Name "WebClient" -ErrorAction SilentlyContinue
        if ($null -eq $svc) {
            return @{ Present = $false; Status = "Missing"; Disabled = $false }
        }
        $disabled = $false
        try {
            if ($null -ne $svc.StartType -and $svc.StartType.ToString() -eq "Disabled") {
                $disabled = $true
            }
        } catch {
            # StartType may be unavailable on older .NET runtimes
        }
        $statusText = if ($null -ne $svc.Status) { $svc.Status.ToString() } else { "Unknown" }
        return @{ Present = $true; Status = $statusText; Disabled = $disabled }
    } catch {
        return @{ Present = $false; Status = "Unknown"; Disabled = $false }
    }
}

$DetectedCitadel = Resolve-CitadelDir -ExplicitPath $CitadelDir

if ($Uninstall) {
    $CleanupBin = Find-FirstPath @(
        (Join-Path $Prefix "synclock-agent.exe"),
        (Join-Path $BundleRoot "synclock-agent.exe"),
        (Join-Path $BundleRoot "target\release\synclock-agent.exe"),
        (Join-Path $ScriptDir "synclock-agent.exe")
    )

    if ($DetectedCitadel) {
        $gameInfoPath = Join-Path $DetectedCitadel "gameinfo.gi"
        if (Test-Path $gameInfoPath) {
            if ($CleanupBin) {
                & $CleanupBin --citadel-dir $DetectedCitadel --cleanup-gameinfo
            } elseif ((Get-Content -Raw -Path $gameInfoPath) -match 'citadel/synclock') {
                Write-Warning "synclock-agent.exe not found, and $gameInfoPath still references citadel/synclock. Remove that line manually or verify game files in Steam."
            }
        }
    } else {
        Write-Host "Note: Deadlock game\citadel not detected; pass -CitadelDir <PATH> if gameinfo.gi still needs cleanup."
    }

    $PrefixRemoved = $false
    if (Test-Path $Prefix) {
        Assert-SafeRemoveDir -TargetPath $Prefix
        Remove-Item -Path $Prefix -Recurse -Force
        $PrefixRemoved = $true
        Write-Host "Removed $Prefix"
    } else {
        Write-Host "Install directory already absent: $Prefix"
    }

    if ($Purge) {
        $removedPaths = @{}
        if ($PrefixRemoved) {
            $removedPaths[[System.IO.Path]::GetFullPath($Prefix).TrimEnd('\')] = $true
        }

        $fullConfig = [System.IO.Path]::GetFullPath($ConfigDir).TrimEnd('\')
        if (-not $removedPaths.ContainsKey($fullConfig) -and (Test-Path $ConfigDir)) {
            Assert-SafeRemoveDir -TargetPath $ConfigDir
            Remove-Item -Path $ConfigDir -Recurse -Force
            $removedPaths[$fullConfig] = $true
            Write-Host "Purged config and mod library: $ConfigDir"
        }

        if (-not $CustomConfigDir) {
            foreach ($cacheCand in @(
                (Join-Path $DefaultPrefix "Cache"),
                (Join-Path $DefaultPrefix "cache")
            )) {
                $fullCache = [System.IO.Path]::GetFullPath($cacheCand).TrimEnd('\')
                if ($removedPaths.ContainsKey($fullCache)) {
                    continue
                }
                if (Test-Path $cacheCand) {
                    Assert-SafeRemoveDir -TargetPath $cacheCand
                    Remove-Item -Path $cacheCand -Recurse -Force
                    $removedPaths[$fullCache] = $true
                    Write-Host "Purged download cache: $cacheCand"
                }
            }
        }
    } elseif (Test-Path (Join-Path $ConfigDir "library")) {
        Write-Host "Kept your solo library and settings in: $ConfigDir"
        Write-Host "Run with -Uninstall -Purge to remove config, cache, and library mods."
    }

    Write-Host ""
    Write-Host "Uninstall complete. Remember to remove synclock-launch.cmd from Deadlock's Steam Launch Options."
    exit 0
}

$AgentSrc = Find-FirstPath @(
    (Join-Path $BundleRoot "synclock-agent.exe"),
    (Join-Path $BundleRoot "target\release\synclock-agent.exe"),
    (Join-Path $ScriptDir "synclock-agent.exe")
)
$PanoramaSrc = Find-FirstPath @(
    (Join-Path $BundleRoot "panorama\dist\files"),
    (Join-Path $ScriptDir "panorama\dist\files")
)
$CmdSrc = Find-FirstPath @(
    (Join-Path $BundleRoot "launcher\synclock-launch.cmd"),
    (Join-Path $BundleRoot "synclock-launch.cmd"),
    (Join-Path $ScriptDir "synclock-launch.cmd")
)
$Ps1Src = Find-FirstPath @(
    (Join-Path $BundleRoot "launcher\synclock-launch.ps1"),
    (Join-Path $BundleRoot "synclock-launch.ps1"),
    (Join-Path $ScriptDir "synclock-launch.ps1")
)

if (-not $AgentSrc) {
    throw "synclock-agent.exe not found. Build it first with: cargo build --release -p synclock-agent --bin synclock-agent"
}
if (-not $PanoramaSrc) {
    throw "Compiled Panorama UI files not found (expected panorama\dist\files\). Build them first with: cd panorama; npm ci; npm run build"
}
if (-not $CmdSrc -or -not $Ps1Src) {
    throw "Launcher scripts (synclock-launch.cmd / synclock-launch.ps1) not found."
}

New-Item -ItemType Directory -Path $Prefix -Force | Out-Null
$Prefix = (Resolve-Path $Prefix).Path

$LibraryDir = Join-Path $ConfigDir "library"
New-Item -ItemType Directory -Path $LibraryDir -Force | Out-Null
$ConfigDir = (Resolve-Path $ConfigDir).Path
$LibraryDir = Join-Path $ConfigDir "library"

$InstalledAgent = Join-Path $Prefix "synclock-agent.exe"
Copy-Item -Path $AgentSrc -Destination $InstalledAgent -Force

$PanoramaDest = Join-Path $Prefix "panorama\dist\files"
if (Test-Path $PanoramaDest) {
    Remove-Item -Path $PanoramaDest -Recurse -Force
}
New-Item -ItemType Directory -Path $PanoramaDest -Force | Out-Null
Copy-Item -Path (Join-Path $PanoramaSrc "*") -Destination $PanoramaDest -Recurse -Force

$ManifestSrc = Join-Path (Split-Path -Parent $PanoramaSrc) "manifest.json"
$ManifestDest = Join-Path (Split-Path -Parent $PanoramaDest) "manifest.json"
if (Test-Path $ManifestSrc) {
    Copy-Item -Path $ManifestSrc -Destination $ManifestDest -Force
} elseif (Test-Path $ManifestDest) {
    Remove-Item -Path $ManifestDest -Force
}

Copy-Item -Path $CmdSrc -Destination (Join-Path $Prefix "synclock-launch.cmd") -Force

$ps1Content = Get-Content -Raw -Path $Ps1Src
$escapedAgent = Escape-PsSingleQuoted $InstalledAgent
$ps1Content = $ps1Content.Replace(
    '$InstalledAgentBin = ""',
    "`$InstalledAgentBin = '$escapedAgent'"
)
$escapedPanorama = Escape-PsSingleQuoted $PanoramaDest
$ps1Content = $ps1Content.Replace(
    '$InstalledPanoramaDir = ""',
    "`$InstalledPanoramaDir = '$escapedPanorama'"
)

if ($DetectedCitadel) {
    $escapedCitadel = Escape-PsSingleQuoted $DetectedCitadel
    $ps1Content = $ps1Content.Replace(
        '$InstalledCitadelDir = ""',
        "`$InstalledCitadelDir = '$escapedCitadel'"
    )
}

if ($CustomConfigDir) {
    $escapedConfig = Escape-PsSingleQuoted $ConfigDir
    $ps1Content = $ps1Content.Replace(
        '$InstalledConfigDir = ""',
        "`$InstalledConfigDir = '$escapedConfig'"
    )
}

if (-not [string]::IsNullOrWhiteSpace($ServerUrl)) {
    $escapedServer = Escape-PsSingleQuoted $ServerUrl
    $ps1Content = $ps1Content.Replace(
        '$InstalledServerUrl = ""',
        "`$InstalledServerUrl = '$escapedServer'"
    )
}

if (-not [string]::IsNullOrWhiteSpace($BridgeUrl)) {
    $escapedBridge = Escape-PsSingleQuoted $BridgeUrl
    $ps1Content = $ps1Content.Replace(
        '$InstalledBridgeUrl = ""',
        "`$InstalledBridgeUrl = '$escapedBridge'"
    )
}

$installedPs1 = Join-Path $Prefix "synclock-launch.ps1"
Set-Content -Path $installedPs1 -Value $ps1Content -Encoding UTF8

$parseErrors = $null
$tokens = $null
$null = [System.Management.Automation.Language.Parser]::ParseFile($installedPs1, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors -and $parseErrors.Count -gt 0) {
    $errList = ($parseErrors | ForEach-Object { "Line $($_.Extent.StartLineNumber): $($_.Message)" }) -join "; "
    throw "Generated synclock-launch.ps1 has PowerShell syntax errors: $errList"
}

Write-Host "Installed Synclock to: $Prefix"
Write-Host "Solo mod library dir:  $LibraryDir"
if ($CustomConfigDir) {
    Write-Host "Config dir (embedded): $ConfigDir"
}
if (-not [string]::IsNullOrWhiteSpace($ServerUrl)) {
    Write-Host "Sync server URL:       $ServerUrl"
}
if (-not [string]::IsNullOrWhiteSpace($BridgeUrl)) {
    Write-Host "Bridge URL:            $BridgeUrl"
}

if ($DetectedCitadel) {
    Write-Host "Deadlock citadel dir:  $DetectedCitadel"
} else {
    Write-Warning "Deadlock game\citadel directory was not auto-detected. Re-run with -CitadelDir <PATH> or set DEADLOCK_CITADEL_DIR."
}

$hostLayoutPath = Join-Path $PanoramaDest "panorama\layout\hud_personal_best.vxml_c"
if (-not (Test-Path $hostLayoutPath)) {
    Write-Host ""
    Write-Host "Note: This bundle omits Deadlock's proprietary hud_personal_best.vxml_c on disk;"
    Write-Host "      synclock-agent patches your local pak01_dir.vpk host layout automatically"
    Write-Host "      in memory when Deadlock launches."
}

Write-Host ""
Write-Host "Steam Launch Options (Deadlock -> Properties -> General -> Launch Options):"
Write-Host "  `"$Prefix\synclock-launch.cmd`" %command%"
Write-Host ""
Write-Host "If chaining with Street Brawl Companion on Windows (use ONE %command% at the end):"
Write-Host "  `"C:\...\sbc-launch.cmd`" `"$Prefix\synclock-launch.cmd`" %command%"
Write-Host ""
Write-Host "Drop optional extra solo-switcher .vpk mods into:"
Write-Host "  $LibraryDir"
Write-Host ""
Write-Host "Verify your setup any time with:"
if ($CustomConfigDir) {
    Write-Host "  `"$Prefix\synclock-agent.exe`" doctor --config-dir `"$ConfigDir`""
} else {
    Write-Host "  `"$Prefix\synclock-agent.exe`" doctor"
}

$DevModeEnabled = Test-WindowsDeveloperMode
$IsElevated = Test-IsAdministrator
$WebClientInfo = Get-WebClientServiceStatus

if (-not $DevModeEnabled -and -not $IsElevated) {
    Write-Host ""
    Write-Host "Notice: Synclock installed cleanly; Windows Developer Mode is currently OFF."
    Write-Host "  Synclock will use live-refreshed DirectMaterialized VPK mode (no Developer Mode"
    Write-Host "  required; solo swaps and peer skins refresh on disk and apply on next map reload"
    Write-Host "  or Deadlock restart)."
    Write-Host "  To allow Synclock to probe loopback WebDAV mount mode, enable Developer Mode:"
    Write-Host "  Windows Settings -> System -> For developers -> Developer Mode -> On"
    Write-Host "  Quick open:     Press Win+R and run: ms-settings:developers"
}

if ($WebClientInfo.Present -and $WebClientInfo.Disabled) {
    Write-Host ""
    Write-Host "Note: Windows WebClient service is Disabled; Synclock will use live-refreshed DirectMaterialized VPK mode."
    Write-Host "  (Windows WebClient also enforces a default 50 MB file-size cap; Synclock probes a real"
    Write-Host "  chunk read at launch and falls back to DirectMaterialized automatically if rejected.)"
} elseif (-not $WebClientInfo.Present -and $WebClientInfo.Status -eq "Missing") {
    Write-Host ""
    Write-Host "Note: Windows WebClient service was not found; Synclock will use live-refreshed DirectMaterialized VPK mode."
}

exit 0
