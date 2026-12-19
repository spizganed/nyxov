# soakwin.ps1: 2 h Revry daemon soak on Windows (port of linux/soak.sh). Task "revrysoak", user session.
# Bench daemon (split tracks), ffplay testsrc2 fullscreen + 2 ffplay audio apps (pink noise, tremolo tone),
# every output at 5 % for the run. Save every 10 min: clip + daemon memory/handles/threads.
# End: integrity.py --freeze on every clip, WARN/ERROR summary -> results\soak\.
$B = "$env:USERPROFILE\revry-bench"; $MIN = 120; $EVERY = 10
if (Test-Path "$B\soakargs") { $MIN, $EVERY = (Get-Content "$B\soakargs").Trim() -split '\s+' | ForEach-Object { [int]$_ } }
$R = "$B\results\soak-$MIN"; $OUT = "$R\clips"
Remove-Item -Recurse -Force $R -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $OUT, "$R\appdata\revry", "$R\local" | Out-Null
$env:PATH = "C:\ffmpeg\bin;" + $env:PATH
$PY = "$env:LOCALAPPDATA\Programs\Python\Python313\python.exe"
function Say($m) { "$(Get-Date -Format HH:mm:ss) $m" | Add-Content "$R\status.txt" }
function InRun($cmd) { $a = $env:APPDATA; $l = $env:LOCALAPPDATA
    $env:APPDATA = "$R\appdata"; $env:LOCALAPPDATA = "$R\local"
    try { & $cmd } finally { $env:APPDATA = $a; $env:LOCALAPPDATA = $l } }
Import-Module AudioDeviceCmdlets

Get-Process revry-ui, revry-daemon, Discord, Spotify -ErrorAction SilentlyContinue | Stop-Process -Force
$outs = @(Get-AudioDevice -List | Where-Object Type -eq Playback); $orig = (Get-AudioDevice -Playback).ID; $vols = @{}
$apps = @()
try {
    foreach ($o in $outs) { Set-AudioDevice -ID $o.ID | Out-Null; $vols[$o.ID] = [math]::Round((Get-AudioDevice -PlaybackVolume) -replace '%', ''); Set-AudioDevice -PlaybackVolume 5 | Out-Null }
    Set-AudioDevice -ID $orig | Out-Null
    Say "volumes $(($vols.Values) -join '/')% -> 5%"
    $ff = "C:\ffmpeg\bin\ffplay.exe"
    $apps += Start-Process $ff -ArgumentList "-fs -loglevel quiet -f lavfi -i testsrc2=size=1920x1080:rate=60" -PassThru
    $apps += Start-Process $ff -ArgumentList "-nodisp -loglevel quiet -f lavfi -i anoisesrc=c=pink:a=0.3" -PassThru -WindowStyle Hidden
    $apps += Start-Process $ff -ArgumentList "-nodisp -loglevel quiet -f lavfi -i sine=f=220,tremolo=f=4:d=0.9" -PassThru -WindowStyle Hidden
    Start-Sleep 3
    (Get-Content "$B\bench-config.toml") -replace "^save_dir = .*$", "save_dir = '$OUT'" -replace "^audio_split = .*$", "audio_split = true" |
        Set-Content -Encoding ascii "$R\appdata\revry\config.toml"
    $d = InRun { Start-Process "$B\bin\revry-daemon.exe" -PassThru -WindowStyle Hidden -RedirectStandardError "$R\app.log" }
    Start-Sleep 15
    "time,ws_mb,priv_mb,handles,threads,clip" | Set-Content "$R\samples.csv"
    $end = (Get-Date).AddMinutes($MIN)
    while ((Get-Date) -lt $end -and -not $d.HasExited) {
        Start-Sleep ($EVERY * 60)
        InRun { & "$B\bin\revry.exe" clip 2>&1 | Out-Null }
        $d.Refresh(); $clip = Get-ChildItem $OUT -File | Sort-Object LastWriteTime | Select-Object -Last 1
        $row = "$(Get-Date -Format HH:mm:ss),$([math]::Round($d.WorkingSet64 / 1MB)),$([math]::Round($d.PrivateMemorySize64 / 1MB)),$($d.HandleCount),$($d.Threads.Count),$($clip.Name)"
        $row | Add-Content "$R\samples.csv"; Say $row
    }
    if ($d.HasExited) { Say "DAEMON DIED" }
    InRun { & "$B\bin\revry.exe" quit 2>&1 | Out-Null }
    if (-not $d.WaitForExit(20000)) { Stop-Process -Id $d.Id -Force }
} finally {
    $apps | ForEach-Object { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue }
    foreach ($id in $vols.Keys) { Set-AudioDevice -ID $id | Out-Null; Set-AudioDevice -PlaybackVolume $vols[$id] | Out-Null }
    Set-AudioDevice -ID $orig | Out-Null
    Say "restored volumes and default $((Get-AudioDevice -Playback).Name)"
}
Get-Content "$R\app.log" | Select-String 'frames dropped|WARN|ERROR|panic' | Group-Object { $_.Line } | Sort-Object Count -Descending |
    Select-Object -First 20 | ForEach-Object { "$($_.Count) $($_.Name)" } | Set-Content "$R\log-summary.txt"
& $PY -I "$B\integrity.py" --freeze @((Get-ChildItem $OUT -Filter *.mkv).FullName) *> "$R\integrity.txt"
$autorun = (Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -ErrorAction SilentlyContinue).PSObject.Properties | Where-Object { $_.Value -match 'revry' } | Select-Object -First 1
if ($autorun) { Start-Process cmd.exe -ArgumentList "/c start `"`" $($autorun.Value)" -WindowStyle Hidden }
Say "end"
