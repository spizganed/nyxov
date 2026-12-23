# features.ps1: every Nyxov CLI command, the save and buffer hotkeys, and the UI launch, against an isolated daemon.
# Task "nyxovfeat", user session (headless conhost). Outputs at 5 % for the run. -> results\features.txt (PASS/FAIL lines)
$B = "$env:USERPROFILE\nyxov-bench"; $R = "$B\results\features"; $OUT = "$R\clips"; $REP = "$B\results\features.txt"
Remove-Item -Recurse -Force $R -ErrorAction SilentlyContinue; Remove-Item $REP -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $OUT, "$R\appdata\nyxov", "$R\local" | Out-Null
$env:PATH = "C:\ffmpeg\bin;" + $env:PATH
function Say($m) { "$(Get-Date -Format HH:mm:ss) $m" | Add-Content $REP }
function Check($name, $ok, $detail) { Say "$(if ($ok) {'PASS'} else {'FAIL'}) $name $detail" }
function InRun($cmd) { $oldApp = $env:APPDATA; $oldLocal = $env:LOCALAPPDATA
    $env:APPDATA = "$R\appdata"; $env:LOCALAPPDATA = "$R\local"
    try { & $cmd } finally { $env:APPDATA = $oldApp; $env:LOCALAPPDATA = $oldLocal } }
function NyxovCli { $rvArgs = $args; InRun { & "$B\bin\nyxov.exe" @rvArgs 2>&1 | Out-String } }
function St { $s = @{}; (NyxovCli status) -split "`r?`n" | ForEach-Object { if ($_ -match '^(\w+): (.*)$') { $s[$matches[1]] = $matches[2].Trim() } }; $s }
function Dur($f) { [double](& ffprobe -v error -show_entries format=duration -of csv=p=0 $f) }
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class Kb {
  [DllImport("user32.dll")] static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  public static void Press(params byte[] keys) { foreach (var k in keys) keybd_event(k,0,0,UIntPtr.Zero); System.Threading.Thread.Sleep(80);
    for (int i = keys.Length - 1; i >= 0; i--) keybd_event(keys[i],0,2,UIntPtr.Zero); }
}
"@
Import-Module AudioDeviceCmdlets
$outs = @(Get-AudioDevice -List | Where-Object Type -eq Playback); $orig = (Get-AudioDevice -Playback).ID; $vols = @{}
Get-Process nyxov-ui, nyxov-daemon -ErrorAction SilentlyContinue | Stop-Process -Force
try {
    foreach ($o in $outs) { Set-AudioDevice -ID $o.ID | Out-Null; $vols[$o.ID] = [math]::Round((Get-AudioDevice -PlaybackVolume) -replace '%', ''); Set-AudioDevice -PlaybackVolume 5 | Out-Null }
    Set-AudioDevice -ID $orig | Out-Null
    (Get-Content "$B\bench-config.toml") -replace "^save_dir = .*$", "save_dir = '$OUT'" | Set-Content -Encoding ascii "$R\appdata\nyxov\config.toml"
    $d = InRun { Start-Process "$B\bin\nyxov-daemon.exe" -PassThru -WindowStyle Hidden -RedirectStandardError "$R\app.log" }
    Start-Sleep 8
    $s = St; Check "status after start" ($s.buffering -eq "true" -and $s.paused -eq "false") "buffering=$($s.buffering) paused=$($s.paused)"
    NyxovCli pause | Out-Null; $s = St; Check "pause" ($s.paused -eq "true") "paused=$($s.paused)"
    $resp = NyxovCli clip; Check "clip while paused (answer, no hang)" ($true) ($resp.Trim())
    NyxovCli resume | Out-Null; $s = St; Check "resume" ($s.paused -eq "false") "paused=$($s.paused)"
    NyxovCli toggle | Out-Null; $a1 = (St).paused; NyxovCli toggle | Out-Null; $a2 = (St).paused
    Check "toggle twice" ($a1 -eq "true" -and $a2 -eq "false") "$a1 -> $a2"
    Start-Sleep 15
    $before = @(Get-ChildItem $OUT -File).Count
    $c = (NyxovCli clip).Trim(); Start-Sleep 3
    Check "clip" ((Test-Path $c) -and (Dur $c) -gt 10) "$c $(if (Test-Path $c) { '{0:N1} s' -f (Dur $c) })"
    $s = St; Check "buffer kept after clip" ([double]$s.buffer_seconds -gt 10) "buffer=$($s.buffer_seconds)"
    NyxovCli record start | Out-Null; Start-Sleep 10; $s = St
    Check "record start" ($s.recording -eq "true") "recording=$($s.recording) seconds=$($s.recording_seconds) path=$($s.recording_path)"
    $rp = $s.recording_path; NyxovCli record stop | Out-Null; Start-Sleep 4; $s = St
    Check "record stop" ($s.recording -eq "false" -and $rp -and (Test-Path $rp) -and (Dur $rp) -gt 8) "file $rp $(if ($rp -and (Test-Path $rp)) { '{0:N1} s' -f (Dur $rp) })"
    NyxovCli record toggle | Out-Null; Start-Sleep 4; $t1 = (St).recording; NyxovCli record toggle | Out-Null; Start-Sleep 3; $t2 = (St).recording
    Check "record toggle" ($t1 -eq "true" -and $t2 -eq "false") "$t1 -> $t2"
    if (Test-Path $c) {
        $sw = [Diagnostics.Stopwatch]::StartNew(); $sh = (NyxovCli shrink $c --target 1).Trim()
        $ok = (Test-Path $sh) -and (Get-Item $sh).Length -le 1MB -and (Dur $sh) -gt 5
        Check "shrink to 1 MB" $ok "$sh $(if (Test-Path $sh) { '{0:N0} KB' -f ((Get-Item $sh).Length / 1KB) }) in $([math]::Round($sw.Elapsed.TotalSeconds)) s"
        $errs = @(& ffmpeg -v error -i $sh -f null - 2>&1); Check "shrunk file decodes" ($errs.Count -eq 0) "errors=$($errs.Count)"
    }
    $resp = NyxovCli chime soft_pop; Check "chime soft_pop" ($LASTEXITCODE -eq 0) $resp.Trim()
    $resp = NyxovCli chime nonsense; Check "chime bad preset is refused" ($resp -match 'error|unknown|invalid') $resp.Trim()
    $n0 = @(Get-ChildItem $OUT -File -Filter *.mkv).Count; [Kb]::Press(0x24); Start-Sleep 6
    $n1 = @(Get-ChildItem $OUT -File -Filter *.mkv).Count; Check "hotkey Home saves a clip" ($n1 -gt $n0) "$n0 -> $n1"
    [Kb]::Press(0x12, 0x77); Start-Sleep 2; $h1 = (St).paused; [Kb]::Press(0x12, 0x77); Start-Sleep 2; $h2 = (St).paused
    Check "hotkey Alt+F8 toggles buffer" ($h1 -eq "true" -and $h2 -eq "false") "$h1 -> $h2"
    [Kb]::Press(0x12, 0x76); Start-Sleep 5; $k1 = (St).recording; [Kb]::Press(0x12, 0x76); Start-Sleep 3; $k2 = (St).recording
    Check "hotkey Alt+F7 toggles recording" ($k1 -eq "true" -and $k2 -eq "false") "$k1 -> $k2"
    $doc = InRun { & "$B\bin\nyxov.exe" doctor env 2>&1 | Out-String }; $doc | Set-Content "$R\doctor.txt"
    Check "doctor" ($LASTEXITCODE -eq 0 -and $doc.Length -gt 200) "$($doc.Length) chars"
    $rp = (InRun { & "$B\bin\nyxov.exe" doctor report 2>&1 | Out-String }).Trim().Split("`n")[-1].Trim() -replace '^Report written to ', ''
    $leak = if (Test-Path $rp) { @(Select-String -Path $rp -Pattern ([regex]::Escape($env:USERNAME)), ([regex]::Escape($env:COMPUTERNAME))).Count } else { -1 }
    if (Test-Path $rp) { Copy-Item $rp $R }
    Check "doctor --report file (no user or host name inside)" ((Test-Path $rp) -and (Get-Item $rp).Length -gt $doc.Length -and $leak -eq 0) "$rp $(if (Test-Path $rp) { (Get-Item $rp).Length }) bytes, name hits=$leak"
    Remove-Item $rp -ErrorAction SilentlyContinue
    $ui = InRun { Start-Process "$B\bin\nyxov-ui.exe" -WorkingDirectory "$B\bin" -PassThru }
    $sw = [Diagnostics.Stopwatch]::StartNew(); while ($sw.ElapsedMilliseconds -lt 15000) { $ui.Refresh(); if ($ui.MainWindowHandle -ne 0) { break }; Start-Sleep -Milliseconds 50 }
    Start-Sleep 5; & powershell -NoProfile -ExecutionPolicy Bypass -File "$B\shot.ps1"; Copy-Item "$B\shot.png" "$R\ui.png" -ErrorAction SilentlyContinue
    Check "UI opens with daemon" ($ui.MainWindowHandle -ne 0 -and -not $ui.HasExited) "window after $($sw.ElapsedMilliseconds) ms"
    $ui.CloseMainWindow() | Out-Null; Start-Sleep 3; if (-not $ui.HasExited) { Stop-Process -Id $ui.Id -Force }
    $resp = NyxovCli quit; $gone = $d.WaitForExit(20000); Check "quit" $gone "exit code $(if ($gone) { $d.ExitCode })"
    $errs = @(Get-ChildItem $OUT -File -Filter *.mkv | ForEach-Object { $e = @(& ffmpeg -v error -i $_.FullName -f null - 2>&1); if ($e.Count) { "$($_.Name): $($e.Count)" } })
    Check "all saved files decode" ($errs.Count -eq 0) ($errs -join '; ')
} finally {
    Get-Process nyxov-ui -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$B*" } | Stop-Process -Force
    foreach ($id in $vols.Keys) { Set-AudioDevice -ID $id | Out-Null; Set-AudioDevice -PlaybackVolume $vols[$id] | Out-Null }
    Set-AudioDevice -ID $orig | Out-Null
}
Get-Content "$R\app.log" -ErrorAction SilentlyContinue | Select-String 'WARN|ERROR|panic' | Select-Object -Last 15 | ForEach-Object { Say "log $_" }
$autorun = (Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -ErrorAction SilentlyContinue).PSObject.Properties | Where-Object { $_.Value -match 'nyxov' } | Select-Object -First 1
if ($autorun) { Start-Process cmd.exe -ArgumentList "/c start `"`" $($autorun.Value)" -WindowStyle Hidden }
Say "end"
