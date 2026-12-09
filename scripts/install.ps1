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
                    if ($line -match '^\s*"path"\s+"([^"]+)"') {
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

    if (Test-Path $Prefix) {
        Assert-SafeRemoveDir -TargetPath $Prefix
        Remove-Item -Path $Prefix -Recurse -Force
        Write-Host "Removed $Prefix"
    } else {
        Write-Host "Install directory already absent: $Prefix"
    }

    if ($Purge) {
        if (Test-Path $ConfigDir) {
            Assert-SafeRemoveDir -TargetPath $ConfigDir
            Remove-Item -Path $ConfigDir -Recurse -Force
            Write-Host "Purged config and mod library: $ConfigDir"
        }
        $cacheDir = Join-Path $DefaultPrefix "Cache"
        if (-not $CustomConfigDir -and (Test-Path $cacheDir)) {
            Assert-SafeRemoveDir -TargetPath $cacheDir
            Remove-Item -Path $cacheDir -Recurse -Force
            Write-Host "Purged download cache: $cacheDir"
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

Copy-Item -Path $AgentSrc -Destination (Join-Path $Prefix "synclock-agent.exe") -Force

$PanoramaDest = Join-Path $Prefix "panorama\dist\files"
if (Test-Path $PanoramaDest) {
    Remove-Item -Path $PanoramaDest -Recurse -Force
}
New-Item -ItemType Directory -Path $PanoramaDest -Force | Out-Null
Copy-Item -Path (Join-Path $PanoramaSrc "*") -Destination $PanoramaDest -Recurse -Force

Copy-Item -Path $CmdSrc -Destination (Join-Path $Prefix "synclock-launch.cmd") -Force

$ps1Content = Get-Content -Raw -Path $Ps1Src
$ps1Content = $ps1Content.Replace(
    '$PanoramaDir = Join-Path $RepoRoot "panorama\dist\files"',
    '$PanoramaDir = if ($env:SYNCLOCK_PANORAMA_DIR) { $env:SYNCLOCK_PANORAMA_DIR } else { Join-Path $ScriptDir "panorama\dist\files" }'
)

if ($DetectedCitadel) {
    $escapedCitadel = Escape-PsSingleQuoted $DetectedCitadel
    $ps1Content = $ps1Content.Replace(
        "foreach (`$cand in @(",
        "foreach (`$cand in @(`r`n        '$escapedCitadel',"
    )
}

if (-not [string]::IsNullOrWhiteSpace($ServerUrl)) {
    $escapedServer = Escape-PsSingleQuoted $ServerUrl
    $oldServerBlock = "if (`$env:SYNCLOCK_SERVER_URL) {`r`n            `$AgentArgs += @(`"--server-url`", `$env:SYNCLOCK_SERVER_URL)`r`n        }"
    $oldServerBlockLf = "if (`$env:SYNCLOCK_SERVER_URL) {`n            `$AgentArgs += @(`"--server-url`", `$env:SYNCLOCK_SERVER_URL)`n        }"
    $newServerBlock = "`$SynclockServerUrl = if (`$env:SYNCLOCK_SERVER_URL) { `$env:SYNCLOCK_SERVER_URL } else { '$escapedServer' }`r`n        if (`$SynclockServerUrl) {`r`n            `$AgentArgs += @(`"--server-url`", `$SynclockServerUrl)`r`n        }"
    if ($ps1Content.Contains($oldServerBlock)) {
        $ps1Content = $ps1Content.Replace($oldServerBlock, $newServerBlock)
    } else {
        $ps1Content = $ps1Content.Replace($oldServerBlockLf, $newServerBlock)
    }
}

if (-not [string]::IsNullOrWhiteSpace($BridgeUrl)) {
    $escapedBridge = Escape-PsSingleQuoted $BridgeUrl
    $oldBridgeBlock = "if (`$env:SYNCLOCK_BRIDGE_URL) {`r`n            `$AgentArgs += @(`"--bridge-url`", `$env:SYNCLOCK_BRIDGE_URL)`r`n        }"
    $oldBridgeBlockLf = "if (`$env:SYNCLOCK_BRIDGE_URL) {`n            `$AgentArgs += @(`"--bridge-url`", `$env:SYNCLOCK_BRIDGE_URL)`n        }"
    $newBridgeBlock = "`$SynclockBridgeUrl = if (`$env:SYNCLOCK_BRIDGE_URL) { `$env:SYNCLOCK_BRIDGE_URL } else { '$escapedBridge' }`r`n        if (`$SynclockBridgeUrl) {`r`n            `$AgentArgs += @(`"--bridge-url`", `$SynclockBridgeUrl)`r`n        }"
    if ($ps1Content.Contains($oldBridgeBlock)) {
        $ps1Content = $ps1Content.Replace($oldBridgeBlock, $newBridgeBlock)
    } else {
        $ps1Content = $ps1Content.Replace($oldBridgeBlockLf, $newBridgeBlock)
    }
}

Set-Content -Path (Join-Path $Prefix "synclock-launch.ps1") -Value $ps1Content -Encoding UTF8

Write-Host "Installed Synclock to: $Prefix"
Write-Host "Solo mod library dir:  $LibraryDir"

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
if ($UsingDefaultPrefix) {
    Write-Host '  "%LOCALAPPDATA%\Synclock\synclock-launch.cmd" %command%'
    Write-Host "  (Expanded path: `"$Prefix\synclock-launch.cmd`" %command%)"
} else {
    Write-Host "  `"$Prefix\synclock-launch.cmd`" %command%"
}
Write-Host ""
Write-Host "Drop optional extra solo-switcher .vpk mods into:"
Write-Host "  $LibraryDir"
