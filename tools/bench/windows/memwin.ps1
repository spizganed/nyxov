# memwin.ps1: where the daemon's private memory goes on Windows. Task "revrymem", user session (headless conhost).
# ffplay testsrc2 fullscreen (moving content, realistic bitrate). One isolated daemon per config, one thing changed
# per config; after the buffer is full: private/WS/threads + a VMMap snapshot (.mmp). -> results\mem\
$B = "$env:USERPROFILE\revry-bench"; $R = "$B\results\mem"; $VM = "$B\tools\vmmap\vmmap64.exe"
Remove-Item -Recurse -Force $R -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force $R | Out-Null
$env:PATH = "C:\ffmpeg\bin;" + $env:PATH
function Say($m) { "$(Get-Date -Format HH:mm:ss) $m" | Add-Content "$R\status.txt" }
# name, seconds to wait, config edits (regex -> replacement), env vars, pause after start
$configs = @(
    @{ n = "paused";  wait = 25;  edit = @{}; env = @{}; pause = $true },
    @{ n = "b30";     wait = 45;  edit = @{}; env = @{} },
    @{ n = "b120";    wait = 135; edit = @{ '^buffer_seconds = .*$' = 'buffer_seconds = 120' }; env = @{} },
    @{ n = "mixed";   wait = 45;  edit = @{ '^audio_split = .*$' = 'audio_split = false' }; env = @{} },
    @{ n = "nomic";   wait = 45;  edit = @{ '^record_mic = .*$' = 'record_mic = false' }; env = @{} },
    @{ n = "cpuframes"; wait = 45; edit = @{}; env = @{ REVRY_GPU_FRAMES = "0" } },
    @{ n = "dxgi";    wait = 45;  edit = @{}; env = @{ REVRY_CAPTURE = "dxgi" } },
    @{ n = "surf6";   wait = 45;  edit = @{}; env = @{ REVRY_NVENC = "surfaces=6" } },
    @{ n = "surf4";   wait = 45;  edit = @{}; env = @{ REVRY_NVENC = "surfaces=4" } },
    @{ n = "delay0";  wait = 45;  edit = @{}; env = @{ REVRY_NVENC = "delay=0" } },
    @{ n = "bf0";     wait = 45;  edit = @{}; env = @{ REVRY_NVENC = "bf=0" } }
)
Get-Process revry-ui, revry-daemon -ErrorAction SilentlyContinue | Stop-Process -Force
$vid = Start-Process C:\ffmpeg\bin\ffplay.exe -ArgumentList "-fs -loglevel quiet -f lavfi -i testsrc2=size=1920x1080:rate=60" -PassThru
Start-Sleep 3
"config,private_mb,ws_mb,commit_peak_mb,threads,handles" | Set-Content "$R\mem.csv"
# Startup timeline: private bytes every 200 ms for 12 s, to line up with the daemon log (probe, encoder open, buffer).
$tl = "$R\timeline"; New-Item -ItemType Directory -Force "$tl\appdata\revry", "$tl\local", "$tl\clips" | Out-Null
(Get-Content "$B\bench-config.toml") -replace "^save_dir = .*$", "save_dir = '$tl\clips'" | Set-Content -Encoding ascii "$tl\appdata\revry\config.toml"
$oldApp = $env:APPDATA; $oldLocal = $env:LOCALAPPDATA; $env:APPDATA = "$tl\appdata"; $env:LOCALAPPDATA = "$tl\local"
$sw = [Diagnostics.Stopwatch]::StartNew(); $t0 = Get-Date
$d = Start-Process "$B\bin\revry-daemon.exe" -PassThru -WindowStyle Hidden -RedirectStandardError "$tl\app.log"
"ms,private_mb,ws_mb,threads,modules_nv" | Set-Content "$R\timeline.csv"
while ($sw.ElapsedMilliseconds -lt 12000 -and -not $d.HasExited) {
    $d.Refresh(); $nv = @($d.Modules | Where-Object { $_.ModuleName -match '^nv' }).Count
    "$($sw.ElapsedMilliseconds),$([math]::Round($d.PrivateMemorySize64 / 1MB)),$([math]::Round($d.WorkingSet64 / 1MB)),$($d.Threads.Count),$nv" | Add-Content "$R\timeline.csv"
    Start-Sleep -Milliseconds 200 }
"start $($t0.ToString('HH:mm:ss.fff'))" | Add-Content "$R\timeline.csv"
@($d.Modules | Where-Object { $_.ModuleName -match '^(nv|cu|av|sw)' } | ForEach-Object { "$($_.ModuleName) $([math]::Round($_.ModuleMemorySize / 1MB, 1))MB" }) -join '; ' | Set-Content "$R\modules.txt"
& "$B\bin\revry.exe" quit 2>&1 | Out-Null; if (-not $d.WaitForExit(20000)) { Stop-Process -Id $d.Id -Force }
$env:APPDATA = $oldApp; $env:LOCALAPPDATA = $oldLocal; Start-Sleep 3
Say "timeline done"
try {
    foreach ($c in $configs) {
        $run = "$R\$($c.n)"; New-Item -ItemType Directory -Force "$run\appdata\revry", "$run\local", "$run\clips" | Out-Null
        $cfg = (Get-Content "$B\bench-config.toml") -replace "^save_dir = .*$", "save_dir = '$run\clips'"
        foreach ($k in $c.edit.Keys) { $cfg = $cfg -replace $k, $c.edit[$k] }
        $cfg | Set-Content -Encoding ascii "$run\appdata\revry\config.toml"
        $oldApp = $env:APPDATA; $oldLocal = $env:LOCALAPPDATA
        $env:APPDATA = "$run\appdata"; $env:LOCALAPPDATA = "$run\local"
        foreach ($k in $c.env.Keys) { Set-Item "Env:$k" $c.env[$k] }
        $d = Start-Process "$B\bin\revry-daemon.exe" -PassThru -WindowStyle Hidden -RedirectStandardError "$run\app.log"
        foreach ($k in $c.env.Keys) { Remove-Item "Env:$k" }
        Start-Sleep 6
        if ($c.pause) { & "$B\bin\revry.exe" pause 2>&1 | Out-Null }
        Start-Sleep $c.wait
        $d.Refresh()
        if ($d.HasExited) { Say "FAIL $($c.n): daemon exited"; $env:APPDATA = $oldApp; $env:LOCALAPPDATA = $oldLocal; continue }
        $row = "$($c.n),$([math]::Round($d.PrivateMemorySize64 / 1MB)),$([math]::Round($d.WorkingSet64 / 1MB)),$([math]::Round($d.PeakPagedMemorySize64 / 1MB)),$($d.Threads.Count),$($d.HandleCount)"
        $row | Add-Content "$R\mem.csv"; Say $row
        & $VM -accepteula -p $d.Id "$R\$($c.n).mmp" | Out-Null
        $t = 0; while (-not (Test-Path "$R\$($c.n).mmp") -and $t -lt 60) { Start-Sleep 1; $t++ }; Start-Sleep 3
        & "$B\bin\revry.exe" status 2>&1 | Out-String | Set-Content "$run\status.txt"
        Say "$($c.n) log: $((Get-Content "$run\app.log" | Select-String 'REVRY_NVENC|video: |WARN|ERROR' | ForEach-Object { $_.Line -replace '^.*(INFO|WARN|ERROR) ', '' }) -join ' | ')"
        & "$B\bin\revry.exe" quit 2>&1 | Out-Null
        if (-not $d.WaitForExit(20000)) { Stop-Process -Id $d.Id -Force }
        $env:APPDATA = $oldApp; $env:LOCALAPPDATA = $oldLocal
        Start-Sleep 3
    }
} finally {
    Stop-Process -Id $vid.Id -Force -ErrorAction SilentlyContinue
    Get-Process vmmap64 -ErrorAction SilentlyContinue | Stop-Process -Force
}
$autorun = (Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -ErrorAction SilentlyContinue).PSObject.Properties | Where-Object { $_.Value -match 'revry' } | Select-Object -First 1
if ($autorun) { Start-Process cmd.exe -ArgumentList "/c start `"`" $($autorun.Value)" -WindowStyle Hidden }
Say "end"
