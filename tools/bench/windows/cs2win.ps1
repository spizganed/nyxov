# cs2win.ps1: hands-off CS2 Dust2 bench on Windows. Runs as the interactive task "cs2bench" (user session).
# Reads the order from $env:USERPROFILE\nyxov-bench\cs2order (e.g. "none nyxov obs"), one pass per item.
# Each pass: start the recorder, launch CS2 on the benchmark map, sample recorder CPU/memory and GPU between
# "VProfLite started" and "FPS: Avg=", save a clip, stop everything, append a CSV row.
# Closes Discord/Spotify and the owner's Nyxov first; restarts the owner's Nyxov daemon at the end.
$ErrorActionPreference = "Continue"
$B = "$env:USERPROFILE\nyxov-bench"
$G = "C:\Program Files (x86)\Steam\steamapps\common\Counter-Strike Global Offensive"
$LOG = "$G\game\csgo\console.log"
$ORDER = (Get-Content "$B\cs2order" -Raw).Trim() -split '\s+'
$CSV = "$B\results\cs2-$(Get-Date -Format MMdd-HHmm).csv"
$STATUS = "$B\results\cs2status.txt"
# Window mode: PresentMon frame times from map start + W0 for WL s (same piece of the fixed flythrough every pass).
# "full" keeps the run to the end too (CS2's own result), else CS2 closes after the window.
$W0 = 0; $WL = 0; $WFULL = $false
if (Test-Path "$B\cs2window") { $wp = (Get-Content "$B\cs2window" -Raw).Trim() -split '\s+'; $W0 = [int]$wp[0]; $WL = [int]$wp[1]; $WFULL = $wp -contains "full" }
function WinStats($pmFile) {   # avg FPS and 1% low (FPS at the 99th percentile frame time) from a PresentMon v2 CSV
    $ft = @(Import-Csv $pmFile -ErrorAction SilentlyContinue | Where-Object { $_.FrameTime -match '^[\d.]+$' } | ForEach-Object { [double]$_.FrameTime } | Sort-Object)
    if ($ft.Count -lt 100) { return @("", "", $ft.Count) }
    $mean = ($ft | Measure-Object -Average).Average; $p99 = $ft[[int][math]::Floor(0.99 * ($ft.Count - 1))]
    return @([math]::Round(1000 / $mean, 1), [math]::Round(1000 / $p99, 1), $ft.Count) }
$env:PATH = "C:\ffmpeg\bin;" + $env:PATH
New-Item -ItemType Directory -Force "$B\results" | Out-Null
Start-Transcript "$B\results\cs2win-transcript.txt" -Append | Out-Null
function Say($m) { "$(Get-Date -Format HH:mm:ss) $m" | Add-Content $STATUS }
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class K {
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  public static uint FgPid() { uint p; GetWindowThreadProcessId(GetForegroundWindow(), out p); return p; }
  public static void AltHome() { keybd_event(0x12,0x38,0,UIntPtr.Zero); keybd_event(0x24,0x47,1,UIntPtr.Zero);
    System.Threading.Thread.Sleep(80); keybd_event(0x24,0x47,3,UIntPtr.Zero); keybd_event(0x12,0x38,2,UIntPtr.Zero); }
}
"@
function Tree($ids) {  # process ids of $ids and all their descendants
    $all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId
    $out = [System.Collections.Generic.HashSet[int]]::new(); $todo = [System.Collections.Generic.List[int]]::new([int[]]$ids)
    while ($todo.Count) { $p = $todo[0]; $todo.RemoveAt(0)
        if ($out.Add($p)) { $all | Where-Object ParentProcessId -eq $p | ForEach-Object { $todo.Add([int]$_.ProcessId) } } }
    return $out
}
# Runs $cmd with APPDATA/LOCALAPPDATA pointed at the pass folder, then restores them so CS2 never inherits them.
function InRun($cmd) { $a = $env:APPDATA; $l = $env:LOCALAPPDATA
    $env:APPDATA = "$RUN\appdata"; $env:LOCALAPPDATA = "$RUN\local"
    try { & $cmd } finally { $env:APPDATA = $a; $env:LOCALAPPDATA = $l } }
function Gpu { (& C:\Windows\System32\nvidia-smi.exe --query-gpu=temperature.gpu,utilization.gpu,utilization.encoder --format=csv,noheader,nounits) -split ',' | ForEach-Object { [double]$_ } }

Say "start: $($ORDER -join ' ')"
Get-Process Discord, Spotify, nyxov-ui, nyxov-daemon, obs64, cs2 -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep 3
$n = @{}
foreach ($app in $ORDER) {
    $n[$app] = 1 + [int]$n[$app]; $tag = "cs2-$app-$($n[$app])"
    $RUN = "$B\results\$tag"; $OUT = "$RUN\clips"; New-Item -ItemType Directory -Force $OUT | Out-Null
    Say "$tag"
    Start-Sleep 5
    $proc = $null
    if ($app -like "nyxov*") {
        $cfg = "$RUN\appdata\nyxov"; New-Item -ItemType Directory -Force $cfg, "$RUN\local" | Out-Null
        (Get-Content "$B\bench-config.toml") -replace "^save_dir = .*$", "save_dir = '$OUT'" | Set-Content -Encoding ascii "$cfg\config.toml"
        # Variants: nyxovdxgi = Desktop Duplication capture, nyxovp4 = lighter NVENC (debug switches, env vars read by the daemon).
        $vars = @{ nyxovdxgi = @{ NYXOV_CAPTURE = "dxgi" }; nyxovp4 = @{ NYXOV_NVENC = "preset=p4,temporal-aq=0,spatial-aq=0,bf=0,rc-lookahead=0" }
            nyxovnotaq = @{ NYXOV_NVENC = "temporal-aq=0" }; nyxovnosaq = @{ NYXOV_NVENC = "spatial-aq=0" }
            nyxovp4only = @{ NYXOV_NVENC = "preset=p4" }; nyxovbf0 = @{ NYXOV_NVENC = "bf=0" }
            nyxovdelay0 = @{ NYXOV_NVENC = "delay=0" } }
        foreach ($k in @("NYXOV_CAPTURE", "NYXOV_NVENC")) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
        if ($vars[$app]) { foreach ($kv in $vars[$app].GetEnumerator()) { Set-Item "Env:$($kv.Key)" $kv.Value } }
        $proc = InRun { Start-Process "$B\bin\nyxov-daemon.exe" -PassThru -WindowStyle Hidden -RedirectStandardError "$RUN\app.log" }
        foreach ($k in @("NYXOV_CAPTURE", "NYXOV_NVENC")) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
    } elseif ($app -eq "obs") {
        # A force-killed OBS leaves .sentinel\run_* and the next start shows "Crash Detected" over the game.
        Remove-Item "$env:APPDATA\obs-studio\.sentinel\run_*" -Force -ErrorAction SilentlyContinue
        $obsOut = "$env:USERPROFILE\Videos\OBS"; $before = @(Get-ChildItem $obsOut -File -ErrorAction SilentlyContinue | ForEach-Object FullName)
        $proc = Start-Process "C:\Program Files\obs-studio\bin\64bit\obs64.exe" -WorkingDirectory "C:\Program Files\obs-studio\bin\64bit" `
            -ArgumentList "--startreplaybuffer --minimize-to-tray --disable-shutdown-check --disable-updater" -PassThru
    }
    if ($proc) { Start-Sleep 8; if ($proc.HasExited) { Say "FAIL $tag recorder exited"; continue } }

    Say "$tag recorder up, launching cs2"
    Remove-Item $LOG -ErrorAction SilentlyContinue
    $env:SteamAppId = "730"; $env:SteamGameId = "730"
    Start-Process "$G\game\bin\win64\cs2.exe" -WorkingDirectory "$G\game\bin\win64" `
        -ArgumentList "-steam -console -condebug -novid +volume 0.05 +map_workshop 3240880604 de_dust2" | Out-Null
    $res = $null; $started = $null; $midsave = $null; $focuslost = $null; $pmStarted = $null; $wres = $null; $last = @{}; $acc = 0.0; $priv = @(); $ws = @(); $temps = @(); $gu = @(); $enc = @(); $i = 0
    $deadline = (Get-Date).AddSeconds(480)
    while ((Get-Date) -lt $deadline) {
        Start-Sleep 1
        $txt = Get-Content $LOG -Raw -ErrorAction SilentlyContinue
        if ($txt -match 'FPS: Avg=([\d.]+), P1=([\d.]+)') { $res = @([double]$matches[1], [double]$matches[2]); break }
        if (-not $started -and $txt -match 'VProfLite started') { $started = Get-Date }
        if (-not $started) { continue }
        if ($WL -and -not $pmStarted -and ((Get-Date) - $started).TotalSeconds -ge $W0) {
            "$RUN\pm.csv|$WL" | Set-Content "$B\pmout.txt"; Remove-Item "$RUN\pm.csv" -ErrorAction SilentlyContinue
            Start-ScheduledTask nyxovpm; $pmStarted = Get-Date }
        if ($pmStarted -and -not $wres -and ((Get-Date) - $pmStarted).TotalSeconds -ge $WL + 3) {
            $wres = WinStats "$RUN\pm.csv"; if (-not $WFULL) { break } }
        if ($app -eq "nyxovsave" -and -not $midsave -and ((Get-Date) - $started).TotalSeconds -ge 40) {
            $midsave = Get-Date; InRun { & "$B\bin\nyxov.exe" clip 2>&1 | Out-Null } }
        if ($proc) {
            $ps = Get-Process -Id @(Tree @($proc.Id)) -ErrorAction SilentlyContinue
            foreach ($p in $ps) { $v = $p.TotalProcessorTime.TotalSeconds; if ($last.ContainsKey($p.Id)) { $acc += $v - $last[$p.Id] }; $last[$p.Id] = $v }
            if ($i % 10 -eq 0) { $priv += ($ps | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB; $ws += ($ps | Measure-Object WorkingSet64 -Sum).Sum / 1MB }
        }
        if ($i % 5 -eq 0 -and -not $focuslost) { $fg = [K]::FgPid(); $c = Get-Process -Id $fg -ErrorAction SilentlyContinue
            if ($c -and $c.ProcessName -ne "cs2") { $focuslost = $c.ProcessName; Say "$tag focus lost to $focuslost" } }
        $gs = Gpu; $temps += $gs[0]; $gu += $gs[1]; $enc += $gs[2]; $i++
    }
    $win = if ($started) { ((Get-Date) - $started).TotalSeconds } else { 0 }
    $save = ""
    if ($proc -and ($res -or $wres)) {
        if ($app -like "nyxov*") { InRun { & "$B\bin\nyxov.exe" clip 2>&1 | Out-Null }; $save = "rc=$LASTEXITCODE" }
        else { [K]::AltHome(); $save = "althome" }
        Start-Sleep 12
        if ($app -eq "obs") { Get-ChildItem $obsOut -File | Where-Object { $before -notcontains $_.FullName } | Move-Item -Destination $OUT }
    }
    Copy-Item $LOG "$RUN\console.log" -ErrorAction SilentlyContinue
    Stop-Process -Name cs2 -Force -ErrorAction SilentlyContinue
    if ($proc) {
        if ($app -like "nyxov*") { InRun { & "$B\bin\nyxov.exe" quit 2>&1 | Out-Null } } else { & taskkill.exe /PID $proc.Id 2>&1 | Out-Null; if (-not $proc.WaitForExit(10000)) { Stop-Process -Id $proc.Id -ErrorAction SilentlyContinue } }
        if (-not $proc.WaitForExit(20000)) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
    }
    $avg = { param($a) if ($a.Count) { [math]::Round(($a | Measure-Object -Average).Average, 1) } else { "" } }
    $row = [pscustomobject]@{
        tag = $tag; app = $app; time = (Get-Date -Format "yyyy-MM-dd HH:mm:ss")
        avg = if ($res) { $res[0] } else { "" }; p1 = if ($res) { $res[1] } else { "" }
        app_cpu_pct = if ($proc -and $win) { [math]::Round(100 * $acc / $win, 1) } else { "" }
        priv_mb = if ($priv.Count) { [math]::Round(($priv | Measure-Object -Maximum).Maximum) } else { "" }
        ws_mb = if ($ws.Count) { [math]::Round(($ws | Measure-Object -Maximum).Maximum) } else { "" }
        gpu_util = & $avg $gu; nvenc_util = & $avg $enc; temp_max = if ($temps.Count) { ($temps | Measure-Object -Maximum).Maximum } else { "" }
        window_s = [math]::Round($win, 1); focus_lost = $focuslost; w_avg = $(if ($wres) { $wres[0] }); w_p1 = $(if ($wres) { $wres[1] }); w_frames = $(if ($wres) { $wres[2] }); clips = @(Get-ChildItem $OUT -File).Count; save = $save
    }
    $row | Export-Csv $CSV -Append -NoTypeInformation
    Say ("done $tag avg=$($row.avg) p1=$($row.p1) w_avg=$($row.w_avg) w_p1=$($row.w_p1) w_frames=$($row.w_frames) cpu=$($row.app_cpu_pct) priv=$($row.priv_mb) clips=$($row.clips)")
}
# Restore the owner's Nyxov (its autostart entry).
$autorun = (Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -ErrorAction SilentlyContinue).PSObject.Properties | Where-Object { $_.Value -match 'nyxov' } | Select-Object -First 1
if ($autorun) { Start-Process cmd.exe -ArgumentList "/c start `"`" $($autorun.Value)" -WindowStyle Hidden }
Say "end: $CSV"
