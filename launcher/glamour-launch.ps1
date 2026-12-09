# Glamour zero-window Steam Launch Option wrapper for Windows.
# Usage in Steam Launch Options:
#   "C:\path\to\glamour-launch.cmd" %command%

$ErrorActionPreference = "SilentlyContinue"
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Split-Path -Parent $ScriptDir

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
            if (Test-Path $vdf) {
                try {
                    foreach ($line in (Get-Content -Path $vdf -ErrorAction Stop)) {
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

$AgentBin = if ($env:GLAMOUR_AGENT_BIN) {
    $env:GLAMOUR_AGENT_BIN
} elseif ($env:SYNCLOCK_AGENT_BIN) {
    $env:SYNCLOCK_AGENT_BIN
} elseif ($InstalledAgentBin) {
    $InstalledAgentBin
} elseif (Test-Path (Join-Path $ScriptDir "glamour-agent.exe")) {
    Join-Path $ScriptDir "glamour-agent.exe"
} elseif (Test-Path (Join-Path $RepoRoot "glamour-agent.exe")) {
    Join-Path $RepoRoot "glamour-agent.exe"
} else {
    Join-Path $RepoRoot "target\release\glamour-agent.exe"
}

$PanoramaDir = if ($env:GLAMOUR_PANORAMA_DIR) {
    $env:GLAMOUR_PANORAMA_DIR
} elseif ($env:SYNCLOCK_PANORAMA_DIR) {
    $env:SYNCLOCK_PANORAMA_DIR
} elseif ($InstalledPanoramaDir) {
    $InstalledPanoramaDir
} elseif (Test-Path (Join-Path $ScriptDir "panorama\dist\files")) {
    Join-Path $ScriptDir "panorama\dist\files"
} else {
    Join-Path $RepoRoot "panorama\dist\files"
}

$BridgePort = if ($env:GLAMOUR_BRIDGE_PORT) { $env:GLAMOUR_BRIDGE_PORT } elseif ($env:SYNCLOCK_BRIDGE_PORT) { $env:SYNCLOCK_BRIDGE_PORT } else { "38471" }

$CitadelDir = $env:DEADLOCK_CITADEL_DIR
if (-not $CitadelDir -or -not (Test-Path (Join-Path $CitadelDir "pak01_dir.vpk"))) {
    $CitadelDir = $null
    if ($InstalledCitadelDir -and (Test-Path (Join-Path $InstalledCitadelDir "pak01_dir.vpk"))) {
        $CitadelDir = $InstalledCitadelDir
    }
    if (-not $CitadelDir) {
        foreach ($cand in (Find-SteamCitadelCandidates)) {
            if ($cand -and (Test-Path (Join-Path $cand "pak01_dir.vpk"))) {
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
            if (Test-Path (Join-Path $cand "pak01_dir.vpk")) {
                $CitadelDir = $cand
                break
            }
        }
    }
}

$LogDir = if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA "Glamour" } else { $env:TEMP }
if (-not (Test-Path $LogDir)) {
    New-Item -ItemType Directory -Path $LogDir -Force | Out-Null
}
$AgentLog = Join-Path $LogDir "glamour-agent.log"
$AgentOutLog = Join-Path $LogDir "glamour-agent-out.log"
$LauncherLog = Join-Path $LogDir "glamour-launcher.log"
$ReadyFile = Join-Path $env:TEMP ("glamour-ready-" + $PID + ".json")
$AgentProc = $null
$ExitCode = 0

function Write-LauncherLog([string]$Message) {
    try {
        $stamp = Get-Date -Format "yyyy-MM-dd HH:mm:ss"
        Add-Content -Path $LauncherLog -Value "$stamp  $Message" -Encoding UTF8
    } catch {}
}

$EffectiveConfigDir = if ($env:GLAMOUR_CONFIG_DIR) { $env:GLAMOUR_CONFIG_DIR } elseif ($env:SYNCLOCK_CONFIG_DIR) { $env:SYNCLOCK_CONFIG_DIR } else { $InstalledConfigDir }
$EffectiveServerUrl = if ($env:GLAMOUR_SERVER_URL) { $env:GLAMOUR_SERVER_URL } elseif ($env:SYNCLOCK_SERVER_URL) { $env:SYNCLOCK_SERVER_URL } else { $InstalledServerUrl }
$EffectiveBridgeUrl = if ($env:GLAMOUR_BRIDGE_URL) { $env:GLAMOUR_BRIDGE_URL } elseif ($env:SYNCLOCK_BRIDGE_URL) { $env:SYNCLOCK_BRIDGE_URL } else { $InstalledBridgeUrl }
$Exe = $GameCmd[0]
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
    if ($CitadelDir -and (Test-Path $AgentBin)) {
        try {
            $AgentArgs = @("--citadel-dir", $CitadelDir, "--bridge-port", $BridgePort, "--ready-file", $ReadyFile)
            if (Test-Path $PanoramaDir) {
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
            $AgentProc = Start-Process -FilePath $AgentBin -ArgumentList $AgentArgLine -RedirectStandardOutput $AgentOutLog -RedirectStandardError $AgentLog -NoNewWindow -PassThru -ErrorAction Stop
            for ($i = 0; $i -lt 300; $i++) {
                if ((Test-Path $ReadyFile) -and ((Get-Item $ReadyFile).Length -gt 0)) { break }
                if (-not $AgentProc -or $AgentProc.HasExited) { break }
                Start-Sleep -Milliseconds 50
            }
            if ($AgentProc) {
                Write-LauncherLog ("agent_started | pid={0} | exited={1} | ready={2}" -f $AgentProc.Id, $AgentProc.HasExited, (Test-Path $ReadyFile))
                if ($env:GLAMOUR_NO_DESKTOP -ne "1" -and -not $AgentProc.HasExited) {
                    $DesktopBin = ""
                    if ($env:GLAMOUR_DESKTOP_BIN) {
                        $DesktopBin = $env:GLAMOUR_DESKTOP_BIN
                    } elseif ($InstalledDesktopBin) {
                        $DesktopBin = $InstalledDesktopBin
                    } else {
                        $DesktopPathFile = Join-Path $ScriptDir "desktop-app-path.txt"
                        if (Test-Path $DesktopPathFile) {
                            try {
                                $firstLine = (Get-Content -Path $DesktopPathFile -TotalCount 1 -ErrorAction Stop)
                                if ($firstLine) { $DesktopBin = $firstLine.Trim() }
                            } catch {}
                        }
                    }
                    if ($DesktopBin -and (Test-Path $DesktopBin)) {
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
        Write-LauncherLog ("agent_skipped | citadel_found={0} | agent_exists={1}" -f ([bool]$CitadelDir), (Test-Path $AgentBin))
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
        $ExitCode = if ($GameProc) { $GameProc.ExitCode } else { 0 }
        Write-LauncherLog ("game_exited | code={0}" -f $ExitCode)
    } catch {
        Write-LauncherLog ("game_start_error | target={0} | err={1}" -f $Exe, $_.Exception.Message)
        $ExitCode = 1
    }
} finally {
    if ($AgentProc -and -not $AgentProc.HasExited) {
        $cleanFlag = if ($ExitCode -eq 0) { "true" } else { "false" }
        if ((Test-Path $ReadyFile) -and ((Get-Item $ReadyFile).Length -gt 0)) {
            try {
                $readyInfo = Get-Content -Raw -Path $ReadyFile | ConvertFrom-Json
                if ($readyInfo -and $readyInfo.port -and $readyInfo.token) {
                    $shutdownUrl = "http://127.0.0.1:$($readyInfo.port)/api/shutdown?token=$($readyInfo.token)&clean=$cleanFlag"
                    Invoke-WebRequest -UseBasicParsing -Method Post -Uri $shutdownUrl -TimeoutSec 2 | Out-Null
                    $null = $AgentProc.WaitForExit(3000)
                }
            } catch {}
        }
        if (-not $AgentProc.HasExited) {
            Stop-Process -Id $AgentProc.Id -Force
        }
    }
    if ($CitadelDir -and (Test-Path $AgentBin)) {
        $CleanupArgLine = (@("--citadel-dir", $CitadelDir, "--cleanup-gameinfo") | ForEach-Object { Format-WinArg $_ }) -join " "
        Start-Process -FilePath $AgentBin -ArgumentList $CleanupArgLine -NoNewWindow -Wait
    }
    if (Test-Path $ReadyFile) { Remove-Item $ReadyFile -Force }
}

exit $ExitCode
