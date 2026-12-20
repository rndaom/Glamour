# Glamour zero-window Steam Launch Option wrapper for Windows.
# Usage in Steam Launch Options:
#   "C:\path\to\glamour-launch.cmd" %command%

$ErrorActionPreference = "SilentlyContinue"

function Remove-WinVerbatimPrefix {
    param([string]$PathValue)
    if ([string]::IsNullOrEmpty($PathValue)) { return $PathValue }
    if ($PathValue -match '^\\\\\?\\[Uu][Nn][Cc]\\(.+)$') {
        return "\\" + $Matches[1]
    }
    if ($PathValue -match '^\\\\\?\\([A-Za-z]:.*)$') {
        return $Matches[1]
    }
    return $PathValue
}

$ScriptDir = Remove-WinVerbatimPrefix (Split-Path -Parent $MyInvocation.MyCommand.Path)
$RepoRoot = Remove-WinVerbatimPrefix (Split-Path -Parent $ScriptDir)

function Format-WinArg {
    param([Parameter(Mandatory = $true)][AllowEmptyString()][string]$Arg)
    if ($Arg.Length -eq 0) { return '""' }
    if ($Arg -notmatch '[\s"&()^|<>]') { return $Arg }
    $sb = New-Object System.Text.StringBuilder
    [void]$sb.Append('"')
    $bs = 0
    for ($i = 0; $i -lt $Arg.Length; $i++) {
        $ch = $Arg[$i]
        if ($ch -eq '\') {
            $bs++
        } elseif ($ch -eq '"') {
            if ($bs -gt 0) { [void]$sb.Append('\', $bs * 2) }
            $bs = 0
            [void]$sb.Append('\"')
        } else {
            if ($bs -gt 0) { [void]$sb.Append('\', $bs) }
            $bs = 0
            [void]$sb.Append($ch)
        }
    }
    if ($bs -gt 0) { [void]$sb.Append('\', $bs * 2) }
    [void]$sb.Append('"')
    return $sb.ToString()
}

function Find-SteamCitadelCandidates {
    $out = New-Object System.Collections.Generic.List[string]
    $steamRoots = New-Object System.Collections.Generic.List[string]
    foreach ($reg in @(
        @{ Path = "HKCU:\Software\Valve\Steam"; Key = "SteamPath" },
        @{ Path = "HKLM:\SOFTWARE\WOW6432Node\Valve\Steam"; Key = "InstallPath" },
        @{ Path = "HKLM:\SOFTWARE\Valve\Steam"; Key = "InstallPath" }
    )) {
        try {
            $val = (Get-ItemProperty -Path $reg.Path -Name $reg.Key -ErrorAction Stop).($reg.Key)
            if ($val) {
                $norm = ($val -replace '/', '\').TrimEnd('\')
                if ($norm -and -not ($steamRoots -contains $norm)) {
                    [void]$steamRoots.Add($norm)
                }
            }
        } catch {}
    }

    foreach ($root in $steamRoots) {
        [void]$out.Add((Join-Path $root "steamapps\common\Deadlock\game\citadel"))
        foreach ($vdfRel in @("steamapps\libraryfolders.vdf", "config\libraryfolders.vdf")) {
            $vdf = Join-Path $root $vdfRel
            if (Test-Path -LiteralPath $vdf) {
                try {
                    foreach ($line in (Get-Content -LiteralPath $vdf -ErrorAction Stop)) {
                        if ($line -match '^\s*"path"\s+"([^"]+)"' -or $line -match '^\s*"\d+"\s+"([A-Za-z]:[^"]+)"') {
                            $libPath = ($Matches[1] -replace '\\\\', '\').TrimEnd('\')
                            if ($libPath) {
                                [void]$out.Add((Join-Path $libPath "steamapps\common\Deadlock\game\citadel"))
                            }
                        }
                    }
                } catch {}
            }
        }
    }
    return $out
}

$SepIdx = [Array]::IndexOf($args, "--")
$GameCmd = @()
if ($SepIdx -ge 0 -and ($SepIdx + 1) -lt $args.Length) {
    $GameCmd = @($args[($SepIdx + 1)..($args.Length - 1)])
} elseif ($SepIdx -lt 0) {
    $GameCmd = @($args)
}
if ($GameCmd.Count -eq 0) {
    Write-Error "glamour-launch.ps1: pass Steam %command% arguments"
    exit 2
}

# Populated by scripts/install.ps1 when installed; overridden by GLAMOUR_* env vars.
$InstalledAgentBin = ""
$InstalledDesktopBin = ""
$InstalledPanoramaDir = ""
$InstalledCitadelDir = ""
$InstalledConfigDir = ""
$InstalledServerUrl = ""
$InstalledBridgeUrl = ""

$InstalledAgentBin = Remove-WinVerbatimPrefix $InstalledAgentBin
$InstalledDesktopBin = Remove-WinVerbatimPrefix $InstalledDesktopBin
$InstalledPanoramaDir = Remove-WinVerbatimPrefix $InstalledPanoramaDir
$InstalledCitadelDir = Remove-WinVerbatimPrefix $InstalledCitadelDir
$InstalledConfigDir = Remove-WinVerbatimPrefix $InstalledConfigDir

$AgentBin = if ($env:GLAMOUR_AGENT_BIN) {
    $env:GLAMOUR_AGENT_BIN
} elseif ($env:SYNCLOCK_AGENT_BIN) {
    $env:SYNCLOCK_AGENT_BIN
} elseif ($InstalledAgentBin) {
    $InstalledAgentBin
} elseif (Test-Path -LiteralPath (Join-Path $ScriptDir "glamour-agent.exe")) {
    Join-Path $ScriptDir "glamour-agent.exe"
} elseif (Test-Path -LiteralPath (Join-Path $RepoRoot "glamour-agent.exe")) {
    Join-Path $RepoRoot "glamour-agent.exe"
} else {
    Join-Path $RepoRoot "target\release\glamour-agent.exe"
}
$AgentBin = Remove-WinVerbatimPrefix $AgentBin

$PanoramaDir = if ($env:GLAMOUR_PANORAMA_DIR) {
    $env:GLAMOUR_PANORAMA_DIR
} elseif ($env:SYNCLOCK_PANORAMA_DIR) {
    $env:SYNCLOCK_PANORAMA_DIR
} elseif ($InstalledPanoramaDir) {
    $InstalledPanoramaDir
} elseif (Test-Path -LiteralPath (Join-Path $ScriptDir "panorama\dist\files")) {
    Join-Path $ScriptDir "panorama\dist\files"
} else {
    Join-Path $RepoRoot "panorama\dist\files"
}
$PanoramaDir = Remove-WinVerbatimPrefix $PanoramaDir

$BridgePort = if ($env:GLAMOUR_BRIDGE_PORT) { $env:GLAMOUR_BRIDGE_PORT } elseif ($env:SYNCLOCK_BRIDGE_PORT) { $env:SYNCLOCK_BRIDGE_PORT } else { "38471" }

function Normalize-CitadelDir {
    param([string]$PathValue)
    $clean = Remove-WinVerbatimPrefix $PathValue
    if ([string]::IsNullOrWhiteSpace($clean)) { return $null }
    $trimmed = $clean.TrimEnd('\', '/')
    $nested = Join-Path $trimmed "game\citadel"
    if (Test-Path -LiteralPath (Join-Path $nested "pak01_dir.vpk")) {
        return $nested
    }
    return $trimmed
}

$EnvCitadelRaw = if ($env:GLAMOUR_CITADEL_DIR) { $env:GLAMOUR_CITADEL_DIR } else { $env:DEADLOCK_CITADEL_DIR }
$CitadelDir = Normalize-CitadelDir $EnvCitadelRaw
if (-not $CitadelDir -or -not (Test-Path -LiteralPath (Join-Path $CitadelDir "pak01_dir.vpk"))) {
    $CitadelDir = $null
    $NormInstalledCitadel = Normalize-CitadelDir $InstalledCitadelDir
    if ($NormInstalledCitadel -and (Test-Path -LiteralPath (Join-Path $NormInstalledCitadel "pak01_dir.vpk"))) {
        $CitadelDir = $NormInstalledCitadel
    }
    if (-not $CitadelDir) {
        foreach ($cand in (Find-SteamCitadelCandidates)) {
            if ($cand -and (Test-Path -LiteralPath (Join-Path $cand "pak01_dir.vpk"))) {
                $CitadelDir = $cand
                break
            }
        }
    }
    if (-not $CitadelDir) {
        foreach ($cand in @(
            "C:\Program Files (x86)\Steam\steamapps\common\Deadlock\game\citadel",
            "D:\SteamLibrary\steamapps\common\Deadlock\game\citadel",
            "E:\SteamLibrary\steamapps\common\Deadlock\game\citadel"
        )) {
            if (Test-Path -LiteralPath (Join-Path $cand "pak01_dir.vpk")) {
                $CitadelDir = $cand
                break
            }
        }
    }
}

$LogDir = if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA "Glamour" } else { $env:TEMP }
if (-not (Test-Path -LiteralPath $LogDir)) {
    New-Item -ItemType Directory -Path $LogDir -Force | Out-Null
}
$AgentLog = Join-Path $LogDir "glamour-agent.log"
$AgentOutLog = Join-Path $LogDir "glamour-agent-out.log"
$LauncherLog = Join-Path $LogDir "glamour-launcher.log"
$ReadyFile = Join-Path $env:TEMP ("glamour-ready-" + $PID + "-" + [guid]::NewGuid().ToString("N") + ".json")
$AgentProc = $null
$AgentOwnedMount = $false
$ExitCode = 0

function Test-GameExitClean([int]$Code) {
    return @(0, 130, 137, 143) -contains $Code
}

function Write-LauncherLog([string]$Message) {
    try {
        $stamp = Get-Date -Format "yyyy-MM-dd HH:mm:ss"
        Add-Content -Path $LauncherLog -Value "$stamp  $Message" -Encoding UTF8
    } catch {}
}

$EffectiveConfigDir = Remove-WinVerbatimPrefix $(if ($env:GLAMOUR_CONFIG_DIR) { $env:GLAMOUR_CONFIG_DIR } elseif ($env:SYNCLOCK_CONFIG_DIR) { $env:SYNCLOCK_CONFIG_DIR } else { $InstalledConfigDir })
$EffectiveServerUrl = if ($env:GLAMOUR_SERVER_URL) { $env:GLAMOUR_SERVER_URL } elseif ($env:SYNCLOCK_SERVER_URL) { $env:SYNCLOCK_SERVER_URL } else { $InstalledServerUrl }
$EffectiveBridgeUrl = if ($env:GLAMOUR_BRIDGE_URL) { $env:GLAMOUR_BRIDGE_URL } elseif ($env:SYNCLOCK_BRIDGE_URL) { $env:SYNCLOCK_BRIDGE_URL } else { $InstalledBridgeUrl }
$Exe = Remove-WinVerbatimPrefix $GameCmd[0]
$Rest = @()
if ($GameCmd.Count -gt 1) {
    $Rest = @($GameCmd[1..($GameCmd.Count - 1)])
}
if (-not ($Rest -contains "-condebug")) {
    $Rest += "-condebug"
}
$RestArgLine = ($Rest | ForEach-Object { Format-WinArg $_ }) -join " "
Write-LauncherLog ("launch | argc={0} | citadel={1} | config={2} | agent={3} | target={4} | rest={5}" -f $args.Length, $CitadelDir, $EffectiveConfigDir, $AgentBin, $Exe, $RestArgLine)

try {
    if ($CitadelDir -and (Test-Path -LiteralPath $AgentBin)) {
        try {
            $AgentArgs = @("--citadel-dir", $CitadelDir, "--bridge-port", $BridgePort, "--ready-file", $ReadyFile)
            if (Test-Path -LiteralPath $PanoramaDir) {
                $AgentArgs += @("--panorama-dir", $PanoramaDir)
            }
            if ($EffectiveConfigDir) {
                $AgentArgs += @("--config-dir", $EffectiveConfigDir)
            }
            if ($EffectiveServerUrl) {
                $AgentArgs += @("--server-url", $EffectiveServerUrl)
            }
            if ($EffectiveBridgeUrl) {
                $AgentArgs += @("--bridge-url", $EffectiveBridgeUrl)
            }
            $AgentArgLine = ($AgentArgs | ForEach-Object { Format-WinArg $_ }) -join " "
            if (Test-Path -LiteralPath $ReadyFile) {
                Remove-Item -LiteralPath $ReadyFile -Force -ErrorAction SilentlyContinue
            }
            $AgentStartWatch = [System.Diagnostics.Stopwatch]::StartNew()
            $AgentProc = Start-Process -FilePath $AgentBin -ArgumentList $AgentArgLine -RedirectStandardOutput $AgentOutLog -RedirectStandardError $AgentLog -NoNewWindow -PassThru -ErrorAction Stop
            # Allow up to 60s on Windows for cold VPK scans + Defender checks + WinFsp mount probe.
            $ReadyTimedOut = $true
            for ($i = 0; $i -lt 1200; $i++) {
                if ((Test-Path -LiteralPath $ReadyFile) -and ((Get-Item -LiteralPath $ReadyFile).Length -gt 0)) {
                    $ReadyTimedOut = $false
                    break
                }
                if (-not $AgentProc -or $AgentProc.HasExited) {
                    $ReadyTimedOut = $false
                    break
                }
                Start-Sleep -Milliseconds 50
            }
            $AgentStartWatch.Stop()
            if ($AgentProc) {
                $isReady = (Test-Path -LiteralPath $ReadyFile) -and ((Get-Item -LiteralPath $ReadyFile).Length -gt 0)
                if ($isReady) { $AgentOwnedMount = $true }
                Write-LauncherLog ("agent_started | pid={0} | exited={1} | ready={2} | timed_out={3} | wait_ms={4}" -f $AgentProc.Id, $AgentProc.HasExited, $isReady, $ReadyTimedOut, $AgentStartWatch.ElapsedMilliseconds)
                if ($env:GLAMOUR_NO_DESKTOP -ne "1" -and -not $AgentProc.HasExited) {
                    $DesktopBin = ""
                    if ($env:GLAMOUR_DESKTOP_BIN) {
                        $DesktopBin = $env:GLAMOUR_DESKTOP_BIN
                    } elseif ($InstalledDesktopBin) {
                        $DesktopBin = $InstalledDesktopBin
                    } else {
                        $DesktopPathFile = Join-Path $ScriptDir "desktop-app-path.txt"
                        if (Test-Path -LiteralPath $DesktopPathFile) {
                            try {
                                $firstLine = (Get-Content -LiteralPath $DesktopPathFile -TotalCount 1 -ErrorAction Stop)
                                if ($firstLine) { $DesktopBin = $firstLine.Trim() }
                            } catch {}
                        }
                    }
                    $DesktopBin = Remove-WinVerbatimPrefix $DesktopBin
                    if ($DesktopBin -and (Test-Path -LiteralPath $DesktopBin)) {
                        try {
                            $DesktopArgs = "--steam-session --minimized --agent-pid $($AgentProc.Id)"
                            Start-Process -FilePath $DesktopBin -ArgumentList $DesktopArgs -WindowStyle Minimized -ErrorAction SilentlyContinue | Out-Null
                            Write-LauncherLog ("desktop_started | bin={0} | agent_pid={1}" -f $DesktopBin, $AgentProc.Id)
                        } catch {
                            Write-LauncherLog ("desktop_start_error | {0}" -f $_.Exception.Message)
                        }
                    }
                }
            }
        } catch {
            Write-LauncherLog ("agent_start_error | {0}" -f $_.Exception.Message)
            $AgentProc = $null
        }
    } else {
        Write-LauncherLog ("agent_skipped | citadel_found={0} | agent_exists={1}" -f ([bool]$CitadelDir), (Test-Path -LiteralPath $AgentBin))
    }

    try {
        $GameProc = $null
        if ($Exe -match '\.(cmd|bat)$') {
            $Inner = (Format-WinArg $Exe) + $(if ($RestArgLine) { " $RestArgLine" } else { "" })
            $GameProc = Start-Process -FilePath "cmd.exe" -ArgumentList "/d /s /c `"$Inner`"" -NoNewWindow -PassThru -Wait -ErrorAction Stop
        } elseif ($Rest.Count -gt 0) {
            $GameProc = Start-Process -FilePath $Exe -ArgumentList $RestArgLine -NoNewWindow -PassThru -Wait -ErrorAction Stop
        } else {
            $GameProc = Start-Process -FilePath $Exe -NoNewWindow -PassThru -Wait -ErrorAction Stop
        }
        $ExitCode = if ($GameProc -and $null -ne $GameProc.ExitCode) { [int]$GameProc.ExitCode } else { 0 }
        Write-LauncherLog ("game_exited | code={0}" -f $ExitCode)
    } catch {
        Write-LauncherLog ("game_start_error | target={0} | err={1}" -f $Exe, $_.Exception.Message)
        $ExitCode = 1
    }
} finally {
    if ($AgentProc -and -not $AgentProc.HasExited) {
        $cleanFlag = if (Test-GameExitClean $ExitCode) { "true" } else { "false" }
        if ((Test-Path -LiteralPath $ReadyFile) -and ((Get-Item -LiteralPath $ReadyFile).Length -gt 0)) {
            try {
                $readyInfo = Get-Content -Raw -LiteralPath $ReadyFile | ConvertFrom-Json
                if ($readyInfo -and $readyInfo.port -and $readyInfo.token) {
                    $shutdownUrl = "http://127.0.0.1:$($readyInfo.port)/api/shutdown?clean=$cleanFlag"
                    Invoke-WebRequest -UseBasicParsing -Method Post -Uri $shutdownUrl -Headers @{ "X-Glamour-Token" = [string]$readyInfo.token } -TimeoutSec 3 | Out-Null
                    $null = $AgentProc.WaitForExit(8000)
                }
            } catch {}
        }
        if (-not $AgentProc.HasExited) {
            Stop-Process -Id $AgentProc.Id -Force -ErrorAction SilentlyContinue
            try { $null = $AgentProc.WaitForExit(5000) } catch {}
        }
    }
    $ReadyFilePopulated = (Test-Path -LiteralPath $ReadyFile) -and ((Get-Item -LiteralPath $ReadyFile).Length -gt 0)
    if (($AgentOwnedMount -or $ReadyFilePopulated) -and $CitadelDir -and (Test-Path -LiteralPath $AgentBin)) {
        $CleanupArgLine = (@("--citadel-dir", $CitadelDir, "--cleanup-gameinfo") | ForEach-Object { Format-WinArg $_ }) -join " "
        Start-Process -FilePath $AgentBin -ArgumentList $CleanupArgLine -NoNewWindow -Wait
    }
    if (Test-Path -LiteralPath $ReadyFile) { Remove-Item -LiteralPath $ReadyFile -Force }
}

exit $ExitCode
