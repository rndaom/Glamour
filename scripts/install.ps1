<#
.SYNOPSIS
    Glamour installer / uninstaller for Windows (Steam).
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

$DefaultPrefix = Join-Path $env:LOCALAPPDATA "Glamour"
$DefaultConfigDir = Join-Path $env:APPDATA "Glamour"
$UsingDefaultPrefix = [string]::IsNullOrWhiteSpace($Prefix)
$CustomConfigDir = -not [string]::IsNullOrWhiteSpace($ConfigDir)

if ($UsingDefaultPrefix) { $Prefix = $DefaultPrefix }
if (-not $CustomConfigDir) { $ConfigDir = $DefaultConfigDir }

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
if ((Test-Path (Join-Path $ScriptDir "glamour-agent.exe")) -or (Test-Path (Join-Path $ScriptDir "launcher\glamour-launch.cmd"))) {
    $BundleRoot = $ScriptDir
} else {
    $BundleRoot = Split-Path -Parent $ScriptDir
}

function Normalize-CitadelDir {
    param([string]$RawPath)
    if ([string]::IsNullOrWhiteSpace($RawPath)) { return $null }
    $trimmed = $RawPath.TrimEnd('\', '/')
    $nested = Join-Path $trimmed "game\citadel"
    if (Test-Path (Join-Path $nested "pak01_dir.vpk")) {
        return $nested
    }
    return $trimmed
}

function Resolve-CitadelDir {
    param([string]$ExplicitPath)

    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        return Normalize-CitadelDir $ExplicitPath
    }

    $candidates = New-Object System.Collections.Generic.List[string]
    if (-not [string]::IsNullOrWhiteSpace($env:DEADLOCK_CITADEL_DIR)) {
        $normEnv = Normalize-CitadelDir $env:DEADLOCK_CITADEL_DIR
        if ($normEnv) { $candidates.Add($normEnv) }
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

function Test-WinFspInstalled {
    foreach ($regPath in @(
        "HKLM:\SOFTWARE\WOW6432Node\WinFsp",
        "HKLM:\SOFTWARE\WinFsp"
    )) {
        try {
            if (Test-Path $regPath) {
                $props = Get-ItemProperty -Path $regPath -Name "InstallDir" -ErrorAction SilentlyContinue
                if ($null -ne $props -and -not [string]::IsNullOrWhiteSpace($props.InstallDir)) {
                    $dll = Join-Path $props.InstallDir "bin\winfsp-x64.dll"
                    if (Test-Path $dll) {
                        return $true
                    }
                }
            }
        } catch {
            # ignore inaccessible registry key
        }
    }
    foreach ($fallback in @(
        "C:\Program Files (x86)\WinFsp\bin\winfsp-x64.dll",
        "C:\Program Files\WinFsp\bin\winfsp-x64.dll"
    )) {
        if (Test-Path $fallback) {
            return $true
        }
    }
    return $false
}

$DetectedCitadel = Resolve-CitadelDir -ExplicitPath $CitadelDir

if ($Uninstall) {
    $CleanupBin = Find-FirstPath @(
        (Join-Path $Prefix "glamour-agent.exe"),
        (Join-Path $BundleRoot "glamour-agent.exe"),
        (Join-Path $BundleRoot "target\release\glamour-agent.exe"),
        (Join-Path $ScriptDir "glamour-agent.exe")
    )

    if ($DetectedCitadel) {
        $gameInfoPath = Join-Path $DetectedCitadel "gameinfo.gi"
        if (Test-Path $gameInfoPath) {
            if ($CleanupBin) {
                & $CleanupBin --citadel-dir $DetectedCitadel --cleanup-gameinfo
            } elseif ((Get-Content -Raw -Path $gameInfoPath) -match 'citadel/(glamour|synclock)') {
                Write-Warning "glamour-agent.exe not found, and $gameInfoPath still references citadel/glamour or citadel/synclock. Remove that line manually or verify game files in Steam."
            }
        }
    } else {
        Write-Host "Note: Deadlock game\citadel not detected; pass -CitadelDir <PATH> if gameinfo.gi still needs cleanup."
    }

    $PrefixRemoved = $false
    if (Test-Path $Prefix) {
        Assert-SafeRemoveDir -TargetPath $Prefix
        $HasDesktopApp = (Test-Path (Join-Path $Prefix "Glamour.exe")) -or (Test-Path (Join-Path $Prefix "glamour.exe")) -or (Test-Path (Join-Path $Prefix "uninstall.exe"))
        $HasCacheSubdir = (Test-Path (Join-Path $Prefix "Cache")) -or (Test-Path (Join-Path $Prefix "cache"))
        if ($HasDesktopApp -or ($HasCacheSubdir -and -not $Purge)) {
            # Shared %LOCALAPPDATA%\Glamour holds the desktop app and/or Cache: remove ONLY
            # runtime-owned artifacts so -Uninstall without -Purge never wipes Cache or Glamour.exe.
            foreach ($art in @(
                "glamour-agent.exe",
                "glamour-launch.cmd",
                "glamour-launch.ps1",
                "panorama",
                "glamour-bundle.json",
                "desktop-app-path.txt",
                "glamour-agent.log",
                "glamour-agent-out.log",
                "glamour-launcher.log"
            )) {
                $artPath = Join-Path $Prefix $art
                if (Test-Path -LiteralPath $artPath) {
                    Remove-Item -LiteralPath $artPath -Recurse -Force
                    $PrefixRemoved = $true
                }
            }
            if ($PrefixRemoved) {
                Write-Host "Removed Glamour runtime files from $Prefix"
            }
        } else {
            Remove-Item -Path $Prefix -Recurse -Force
            $PrefixRemoved = $true
            Write-Host "Removed $Prefix"
        }
    } else {
        Write-Host "Install directory already absent: $Prefix"
    }

    if ($Purge) {
        $removedPaths = @{}
        if ($PrefixRemoved -and -not (Test-Path $Prefix)) {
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
    Write-Host "Uninstall complete. Remember to remove glamour-launch.cmd from Deadlock's Steam Launch Options."
    exit 0
}

$AgentSrc = Find-FirstPath @(
    (Join-Path $BundleRoot "glamour-agent.exe"),
    (Join-Path $BundleRoot "target\release\glamour-agent.exe"),
    (Join-Path $ScriptDir "glamour-agent.exe")
)
$PanoramaSrc = Find-FirstPath @(
    (Join-Path $BundleRoot "panorama\dist\files"),
    (Join-Path $ScriptDir "panorama\dist\files")
)
$CmdSrc = Find-FirstPath @(
    (Join-Path $BundleRoot "launcher\glamour-launch.cmd"),
    (Join-Path $BundleRoot "glamour-launch.cmd"),
    (Join-Path $ScriptDir "glamour-launch.cmd")
)
$Ps1Src = Find-FirstPath @(
    (Join-Path $BundleRoot "launcher\glamour-launch.ps1"),
    (Join-Path $BundleRoot "glamour-launch.ps1"),
    (Join-Path $ScriptDir "glamour-launch.ps1")
)

if (-not $AgentSrc) {
    throw "glamour-agent.exe not found. Build it first with: cargo build --release -p glamour-agent --bin glamour-agent"
}
if (-not $PanoramaSrc) {
    throw "Compiled Panorama UI files not found (expected panorama\dist\files\). Build them first with: cd panorama; npm ci; npm run build"
}
if (-not $CmdSrc -or -not $Ps1Src) {
    throw "Launcher scripts (glamour-launch.cmd / glamour-launch.ps1) not found."
}

New-Item -ItemType Directory -Path $Prefix -Force | Out-Null
$Prefix = (Resolve-Path $Prefix).Path

$LibraryDir = Join-Path $ConfigDir "library"
New-Item -ItemType Directory -Path $LibraryDir -Force | Out-Null
$ConfigDir = (Resolve-Path $ConfigDir).Path
$LibraryDir = Join-Path $ConfigDir "library"

$InstalledAgent = Join-Path $Prefix "glamour-agent.exe"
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

Copy-Item -Path $CmdSrc -Destination (Join-Path $Prefix "glamour-launch.cmd") -Force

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

$installedPs1 = Join-Path $Prefix "glamour-launch.ps1"
# Always emit UTF-8 with BOM so Windows PowerShell 5.1 parses non-ASCII usernames/paths cleanly
# even when install.ps1 is executed under PowerShell 7 (pwsh), whose Set-Content defaults to BOM-less UTF-8.
[System.IO.File]::WriteAllText($installedPs1, $ps1Content, [System.Text.UTF8Encoding]::new($true))

$parseErrors = $null
$tokens = $null
$null = [System.Management.Automation.Language.Parser]::ParseFile($installedPs1, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors -and $parseErrors.Count -gt 0) {
    $errList = ($parseErrors | ForEach-Object { "Line $($_.Extent.StartLineNumber): $($_.Message)" }) -join "; "
    throw "Generated glamour-launch.ps1 has PowerShell syntax errors: $errList"
}

Write-Host "Installed Glamour to: $Prefix"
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
    Write-Host "      glamour-agent patches your local pak01_dir.vpk host layout automatically"
    Write-Host "      in memory when Deadlock launches."
}

Write-Host ""
Write-Host "Steam Launch Options (Deadlock -> Properties -> General -> Launch Options):"
Write-Host "  `"$Prefix\glamour-launch.cmd`" %command%"
Write-Host ""
Write-Host "If chaining with Street Brawl Companion on Windows (use ONE %command% at the end):"
Write-Host "  `"C:\...\sbc-launch.cmd`" `"$Prefix\glamour-launch.cmd`" %command%"
Write-Host ""
Write-Host "Drop optional extra solo-switcher .vpk mods into:"
Write-Host "  $LibraryDir"
Write-Host ""
Write-Host "Verify your setup any time with:"
if ($CustomConfigDir) {
    Write-Host "  `"$Prefix\glamour-agent.exe`" doctor --config-dir `"$ConfigDir`""
} else {
    Write-Host "  `"$Prefix\glamour-agent.exe`" doctor"
}

if (-not (Test-WinFspInstalled)) {
    Write-Host ""
    Write-Host "Note: WinFsp (https://winfsp.dev) is not installed yet."
    Write-Host "  Glamour uses WinFsp on Windows for live multiplayer mod sync without Developer Mode."
    Write-Host "  Install WinFsp from https://winfsp.dev/rel/ or use the Glamour Windows installer"
    Write-Host "  (Glamour_*_x64-setup.exe), which bundles and installs WinFsp automatically."
}

exit 0
