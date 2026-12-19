# uistart.ps1: Revry UI startup time and RAM, installed build vs the new build. Runs in the user session
# (task "revryui"). Per build, 5 launches: ms until the main window exists, RAM 8 s after launch, then
# close the window and, if the process stays (tray), RAM 5 s later. -> results\uistart.txt
$B = "$env:USERPROFILE\revry-bench"; $REP = "$B\results\uistart.txt"
Remove-Item $REP -ErrorAction SilentlyContinue
function Say($m) { "$(Get-Date -Format HH:mm:ss) $m" | Add-Content $REP }
function Mem($p) { $p.Refresh(); "ws=$([math]::Round($p.WorkingSet64 / 1MB))MB priv=$([math]::Round($p.PrivateMemorySize64 / 1MB))MB" }
$builds = [ordered]@{ installed = "$env:LOCALAPPDATA\Programs\Revry\revry-ui.exe"; new = "$B\bin\revry-ui.exe" }
foreach ($name in $builds.Keys) {
    $exe = $builds[$name]; Say "$name $exe $((Get-Item $exe).VersionInfo.ProductVersion)"
    for ($i = 1; $i -le 5; $i++) {
        Get-Process revry-ui, revry-daemon -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 3
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $p = Start-Process $exe -WorkingDirectory (Split-Path $exe) -PassThru
        while ($sw.ElapsedMilliseconds -lt 20000) { $p.Refresh(); if ($p.MainWindowHandle -ne 0) { break }; Start-Sleep -Milliseconds 20 }
        $ms = if ($p.MainWindowHandle -ne 0) { $sw.ElapsedMilliseconds } else { "timeout" }
        Start-Sleep 8; $open = Mem $p
        $p.CloseMainWindow() | Out-Null; Start-Sleep 5
        $tray = if ($p.HasExited) { "exited on close" } else { "tray " + (Mem $p) }
        Say "$name run $i window=${ms}ms open $open | $tray"
    }
}
Get-Process revry-ui, revry-daemon -ErrorAction SilentlyContinue | Stop-Process -Force
$autorun = (Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -ErrorAction SilentlyContinue).PSObject.Properties | Where-Object { $_.Value -match 'revry' } | Select-Object -First 1
if ($autorun) { Start-Process cmd.exe -ArgumentList "/c start `"`" $($autorun.Value)" -WindowStyle Hidden }
Say "end"
