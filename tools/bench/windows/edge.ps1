# edge.ps1 <res|audio|hdr|alttab|state>: real-metal edge checks for the Nyxov daemon on Windows. Run in the user session
# (scheduled task "nyxovedge"); the arg comes from $env:USERPROFILE\nyxov-bench\edgeorder.
#   res:   buffer 15 s, switch the monitor to a 4:3 mode for 15 s, switch back, buffer 10 s, save.
#   audio: loop a sound, buffer 10 s, swap the default output device for 10 s, swap back, 10 s, save.
# Then: ffprobe streams, ffmpeg decode error count, silence ranges, daemon log tail -> results\edge-<test>.txt
$ErrorActionPreference = "Continue"
$B = "$env:USERPROFILE\nyxov-bench"
$test = (Get-Content "$B\edgeorder" -Raw).Trim()
$RUN = "$B\results\edge-$test"; $OUT = "$RUN\clips"; $REP = "$B\results\edge-$test.txt"
Remove-Item -Recurse -Force $RUN -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $OUT, "$RUN\appdata\nyxov", "$RUN\local" | Out-Null
Start-Transcript "$RUN\transcript.txt" | Out-Null
$env:PATH = "C:\ffmpeg\bin;" + $env:PATH
function Say($m) { "$(Get-Date -Format HH:mm:ss.fff) $m" | Tee-Object -Append $REP }
function InRun($cmd) { $a = $env:APPDATA; $l = $env:LOCALAPPDATA
    $env:APPDATA = "$RUN\appdata"; $env:LOCALAPPDATA = "$RUN\local"
    try { & $cmd } finally { $env:APPDATA = $a; $env:LOCALAPPDATA = $l } }
Remove-Item $REP -ErrorAction SilentlyContinue

Add-Type @"
using System; using System.Runtime.InteropServices;
public static class K {
  [DllImport("user32.dll")] static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  public static void WinAltB() { keybd_event(0x5B,0,0,UIntPtr.Zero); keybd_event(0x12,0,0,UIntPtr.Zero); keybd_event(0x42,0,0,UIntPtr.Zero);
    System.Threading.Thread.Sleep(80); keybd_event(0x42,0,2,UIntPtr.Zero); keybd_event(0x12,0,2,UIntPtr.Zero); keybd_event(0x5B,0,2,UIntPtr.Zero); }
}
public static class T {
  [DllImport("user32.dll")] static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  public static void AltTab() { keybd_event(0x12,0,0,UIntPtr.Zero); keybd_event(0x09,0,0,UIntPtr.Zero); System.Threading.Thread.Sleep(80);
    keybd_event(0x09,0,2,UIntPtr.Zero); System.Threading.Thread.Sleep(200); keybd_event(0x12,0,2,UIntPtr.Zero); }
}
public static class Hdr {
  [DllImport("user32.dll")] static extern int GetDisplayConfigBufferSizes(uint flags, out uint nPath, out uint nMode);
  [DllImport("user32.dll")] static extern int QueryDisplayConfig(uint flags, ref uint nPath, byte[] paths, ref uint nMode, byte[] modes, IntPtr topo);
  [DllImport("user32.dll")] static extern int DisplayConfigGetDeviceInfo(byte[] packet);
  [DllImport("user32.dll")] static extern int DisplayConfigSetDeviceInfo(byte[] packet);
  const int PATH = 72, MODE = 64;
  static byte[] Header(int type, int size, byte[] paths, int i) {
    var b = new byte[size]; BitConverter.GetBytes(type).CopyTo(b, 0); BitConverter.GetBytes(size).CopyTo(b, 4);
    Array.Copy(paths, i * PATH + 20, b, 8, 8);   // targetInfo.adapterId (LUID)
    Array.Copy(paths, i * PATH + 28, b, 16, 4);  // targetInfo.id
    return b; }
  static byte[] Paths(out int n) {
    uint np, nm; GetDisplayConfigBufferSizes(2, out np, out nm);
    var p = new byte[np * PATH]; var m = new byte[nm * MODE];
    int r = QueryDisplayConfig(2, ref np, p, ref nm, m, IntPtr.Zero); n = r == 0 ? (int)np : 0; return p; }
  // per active target: "supported,enabled"
  public static string State() { int n; var p = Paths(out n); var s = "";
    for (int i = 0; i < n; i++) { var b = Header(9, 32, p, i); int r = DisplayConfigGetDeviceInfo(b);
      uint v = BitConverter.ToUInt32(b, 20); s += (r == 0 ? ((v & 1) + "," + ((v >> 1) & 1)) : "err" + r) + " "; }
    return s.Trim(); }
  // type 15 (Win11 24H2+): bits = supported, active, _, limitedByPolicy, hdrSupported, hdrUserEnabled, wcgSupported, wcgUserEnabled; mode 0 SDR, 1 WCG, 2 HDR
  public static string State2() { int n; var p = Paths(out n); var s = "";
    for (int i = 0; i < n; i++) { var b = Header(15, 36, p, i); int r = DisplayConfigGetDeviceInfo(b);
      uint v = BitConverter.ToUInt32(b, 20); int mode = BitConverter.ToInt32(b, 32);
      s += (r == 0 ? ("bits=" + Convert.ToString(v & 0xFF, 2).PadLeft(8, '0') + " mode=" + (mode == 2 ? "HDR" : mode == 1 ? "WCG" : mode == 0 ? "SDR" : mode.ToString())) : "err" + r) + " "; }
    return s.Trim(); }
  public static string Set(bool on) { int n; var p = Paths(out n); var s = "";
    for (int i = 0; i < n; i++) { var g = Header(9, 32, p, i); DisplayConfigGetDeviceInfo(g);
      if ((BitConverter.ToUInt32(g, 20) & 1) == 0) continue;
      var b = Header(10, 24, p, i); BitConverter.GetBytes(on ? 1u : 0u).CopyTo(b, 20); s += DisplayConfigSetDeviceInfo(b) + " "; }
    return s.Trim(); }
}
public static class D {
  [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)] public struct DM {
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst=32)] public string n; public short a,b,size,extra; public int fields,x,y,orient,fixedout;
    public short color,duplex,yres,tt,collate; [MarshalAs(UnmanagedType.ByValTStr, SizeConst=32)] public string form;
    public short lp; public int bpp,w,h,flags,freq; }
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern bool EnumDisplaySettings(string d, int i, ref DM m);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int ChangeDisplaySettings(ref DM m, int flags);
  public static DM Cur() { var m = new DM(); m.size = (short)Marshal.SizeOf(m); EnumDisplaySettings(null, -1, ref m); return m; }
  public static string[] Modes() { var l = new System.Collections.Generic.List<string>(); var m = new DM(); m.size = (short)Marshal.SizeOf(m);
    for (int i = 0; EnumDisplaySettings(null, i, ref m); i++) if (m.bpp == 32) { var k = m.w + "x" + m.h; if (!l.Contains(k)) l.Add(k); } return l.ToArray(); }
  public static int Set(int w, int h, int f) { var m = Cur(); m.w = w; m.h = h; m.freq = f; m.fields = 0x80000 | 0x100000 | 0x400000; return ChangeDisplaySettings(ref m, 0); }
}
"@

Import-Module AudioDeviceCmdlets
$outs = @(Get-AudioDevice -List | Where-Object Type -eq Playback)
function Vol($id) { Set-AudioDevice -ID $id | Out-Null; [math]::Round((Get-AudioDevice -PlaybackVolume) -replace '%', '') }
if ($test -eq "state") {
    $def = (Get-AudioDevice -Playback).ID
    $outs | ForEach-Object { Say "$(if ($_.ID -eq $def) {'DEFAULT '})$($_.Name) $($_.ID)" }
    Say "end"; exit 0
}
# The owner's Nyxov would fight over the hotkey and the socket; the bench restarts it at the end.
Get-Process nyxov-ui, nyxov-daemon -ErrorAction SilentlyContinue | Stop-Process -Force
(Get-Content "$B\bench-config.toml") -replace "^save_dir = .*$", "save_dir = '$OUT'" | Set-Content -Encoding ascii "$RUN\appdata\nyxov\config.toml"
$proc = InRun { Start-Process "$B\bin\nyxov-daemon.exe" -PassThru -WindowStyle Hidden -RedirectStandardError "$RUN\app.log" }
Start-Sleep 5
if ($proc.HasExited) { Say "FAIL daemon exited"; exit 1 }
Say "daemon up (pid $($proc.Id)), test $test"

if ($test -eq "res") {
    $c = [D]::Cur(); Say "mode $($c.w)x$($c.h)@$($c.freq)"
    $modes = [D]::Modes()
    $pick = @("1280x960", "1280x1024", "1024x768", "1600x900") | Where-Object { $modes -contains $_ } | Select-Object -First 1
    Say "4:3 pick: $pick (modes: $($modes -join ' '))"
    if (-not $pick) { Say "FAIL no 4:3 mode" }
    Start-Sleep 15
    $w, $h = $pick -split 'x'; Say "switch to $pick -> $([D]::Set([int]$w, [int]$h, $c.freq))"
    Start-Sleep 15
    Say "switch back -> $([D]::Set($c.w, $c.h, $c.freq))"
    Start-Sleep 10
} elseif ($test -eq "audio") {
    # Every output at 5 % while the test sound plays; the old levels and default come back in the finally.
    $orig = (Get-AudioDevice -Playback).ID; $vols = @{}
    try {
    foreach ($o in $outs) { $vols[$o.ID] = Vol $o.ID; Set-AudioDevice -PlaybackVolume 5 | Out-Null }
    Set-AudioDevice -ID $orig | Out-Null
    $other = ($outs | Where-Object ID -ne $orig | Select-Object -First 1).ID
    Say "default $orig; other $other; old volumes $(($vols.Values) -join '/')%; all at 5%"
    # A normal app session (SDL/WASAPI), a steady tone, so silence in the clip means lost audio.
    $wav = Start-Process C:\ffmpeg\bin\ffplay.exe -ArgumentList "-nodisp -loglevel quiet -f lavfi -i sine=frequency=440:sample_rate=48000" -PassThru -WindowStyle Hidden
    Start-Sleep 10
    Set-AudioDevice -ID $other | Out-Null; Say "swapped -> default now $((Get-AudioDevice -Playback).Name)"
    Start-Sleep 10
    Set-AudioDevice -ID $orig | Out-Null; Say "swapped back -> default now $((Get-AudioDevice -Playback).Name)"
    Start-Sleep 10
    } finally {
        if ($wav) { Stop-Process -Id $wav.Id -Force -ErrorAction SilentlyContinue }
        foreach ($id in $vols.Keys) { Set-AudioDevice -ID $id | Out-Null; Set-AudioDevice -PlaybackVolume $vols[$id] | Out-Null }
        Set-AudioDevice -ID $orig | Out-Null
        Say "restored default $((Get-AudioDevice -Playback).Name) and volumes $(($vols.Values) -join '/')%"
    }
} elseif ($test -eq "alttab") {
    # CS2 fullscreen on the bench map, then Alt+Tab out for 8 s and back.
    $G = "C:\Program Files (x86)\Steam\steamapps\common\Counter-Strike Global Offensive"; $CLOG = "$G\game\csgo\console.log"
    Remove-Item $CLOG -ErrorAction SilentlyContinue
    $env:SteamAppId = "730"; $env:SteamGameId = "730"
    Start-Process "$G\game\bin\win64\cs2.exe" -WorkingDirectory "$G\game\bin\win64" -ArgumentList "-steam -console -condebug -novid +volume 0.05 +map_workshop 3240880604 de_dust2" | Out-Null
    $until = (Get-Date).AddSeconds(240)
    while ((Get-Date) -lt $until -and -not ((Get-Content $CLOG -Raw -ErrorAction SilentlyContinue) -match 'VProfLite started')) { Start-Sleep 1 }
    Say "map running: $((Get-Content $CLOG -Raw -ErrorAction SilentlyContinue) -match 'VProfLite started')"
    Start-Sleep 10; [T]::AltTab(); Say "alt-tab out"; Start-Sleep 8; [T]::AltTab(); Say "alt-tab back"; Start-Sleep 10
} elseif ($test -eq "hdr") {
    # HDR via the display config API (DisplayConfigSetDeviceInfo, advanced color state); state from ADVANCED_COLOR_INFO_2.
    # Turned on only if it was off; turned off in finally and checked with the same API.
    $before = [Hdr]::State2(); Say "HDR before: $before"
    if ($before -match 'mode=HDR') { Say "FAIL HDR already on; not touching it" } else {
        Start-Sleep 12
        try { Say "set on: $([Hdr]::Set($true))"; Start-Sleep 4; Say "HDR now: $([Hdr]::State2())"; Start-Sleep 15 }
        finally { Say "set off: $([Hdr]::Set($false))"; Start-Sleep 4; $after = [Hdr]::State2(); Say "HDR after restore: $after"
            if ($after -match 'mode=HDR') { Start-Sleep 2; [Hdr]::Set($false) | Out-Null; Say "HDR second restore: $([Hdr]::State2())" } }
    }
}

InRun { & "$B\bin\nyxov.exe" clip 2>&1 | Out-Null }; Say "clip rc=$LASTEXITCODE"
Start-Sleep 12
Get-Process cs2 -ErrorAction SilentlyContinue | Stop-Process -Force
InRun { & "$B\bin\nyxov.exe" quit 2>&1 | Out-Null }
if (-not $proc.WaitForExit(20000)) { Stop-Process -Id $proc.Id -Force; Say "daemon did not quit; killed" }

$clip = Get-ChildItem $OUT -File | Select-Object -First 1
if (-not $clip) { Say "FAIL no clip" } else {
    Say "clip $($clip.Name) $([math]::Round($clip.Length / 1MB, 1)) MB"
    & ffprobe -v error -show_entries stream=index,codec_type,codec_name,width,height,duration -show_entries format=duration -of compact $clip.FullName 2>&1 | ForEach-Object { Say "probe $_" }
    $errs = & ffmpeg -v error -i $clip.FullName -map 0 -f null - 2>&1
    Say "decode errors: $(@($errs).Count)"; @($errs) | Select-Object -First 5 | ForEach-Object { Say "  $_" }
    $na = [int](& ffprobe -v error -select_streams a -show_entries stream=index -of csv=p=0 $clip.FullName | Measure-Object).Count
    for ($k = 0; $k -lt $na; $k++) {
        $sil = & ffmpeg -v info -i $clip.FullName -map "0:a:$k" -af silencedetect=n=-50dB:d=2 -f null - 2>&1 | Select-String 'silence_(start|end)'
        Say "audio $k silence: $(@($sil | ForEach-Object { ($_ -split '\] ')[1] }) -join '; ')"
    }
    if ($test -eq "hdr") { foreach ($t in 5, 24) {
        & ffmpeg -v error -y -ss $t -i $clip.FullName -frames:v 1 "$RUN\frame-$t.png"
        $st = & ffmpeg -v info -ss $t -i $clip.FullName -t 1 -vf signalstats,metadata=print:key=lavfi.signalstats.YAVG -f null - 2>&1 | Select-String 'YAVG=' | Select-Object -First 1
        Say "t=$t s $(($st -split ' ')[-1])" } }
    & ffprobe -v error -select_streams v -show_entries frame=width,height -of csv=p=0 $clip.FullName | Group-Object | ForEach-Object { Say "frames $($_.Name): $($_.Count)" }
}
Get-Content "$RUN\app.log" | Select-String -Pattern 'WARN|ERROR|size|restart|device|default' | Select-Object -Last 25 | ForEach-Object { Say "log $_" }
$autorun = (Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -ErrorAction SilentlyContinue).PSObject.Properties | Where-Object { $_.Value -match 'nyxov' } | Select-Object -First 1
if ($autorun) { Start-Process cmd.exe -ArgumentList "/c start `"`" $($autorun.Value)" -WindowStyle Hidden }
Say "end"
