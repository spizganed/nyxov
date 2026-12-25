# Sets OBS to match Nyxov: replay buffer 30 s, H.264 NVENC CBR 25 Mbit/s p3 bf2,
# Opus on 3 tracks (1 all, 2 desktop, 3 mic), MKV, save on Alt+Home.
$o = "$env:APPDATA\obs-studio"
$ini = "$o\basic\profiles\Untitled\basic.ini"
Get-Process obs64 -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep 2
Copy-Item $ini "$ini.bak-nyxovbench" -Force
function Set-Ini([string[]]$lines, $section, $key, $value) {
    $out = New-Object System.Collections.Generic.List[string]
    $in = $false; $done = $false
    foreach ($l in $lines) {
        if ($l -match '^\[(.+)\]$') {
            if ($in -and -not $done) { $out.Add("$key=$value"); $done = $true }
            $in = ($matches[1] -eq $section)
        } elseif ($in -and $l -match "^$([regex]::Escape($key))=") {
            $out.Add("$key=$value"); $done = $true; continue
        }
        $out.Add($l)
    }
    if ($in -and -not $done) { $out.Add("$key=$value"); $done = $true }
    if (-not $done) { $out.Add("[$section]"); $out.Add("$key=$value") }
    return ,$out.ToArray()
}
$l = Get-Content $ini
$vid = "$env:USERPROFILE\Videos\OBS"
$dir = $vid -replace '\\', '\\'
New-Item -ItemType Directory -Force $vid | Out-Null
foreach ($kv in @(
    @("Output", "Mode", "Advanced"),
    @("AdvOut", "RecType", "Standard"),
    @("AdvOut", "RecFilePath", $dir),
    @("AdvOut", "RecFormat2", "mkv"),
    @("AdvOut", "RecTracks", "7"),
    @("AdvOut", "RecEncoder", "obs_nvenc_h264_tex"),
    @("AdvOut", "RecAudioEncoder", "ffmpeg_opus"),
    @("AdvOut", "RecUseRescale", "false"),
    @("AdvOut", "RecRB", "true"),
    @("AdvOut", "RecRBTime", "30"),
    @("AdvOut", "RecRBSize", "4096"),
    @("AdvOut", "RecRBPrefix", "Replay"),
    @("Video", "FPSType", "0"),
    @("Video", "FPSCommon", "60"),
    @("Video", "OutputCX", "1920"),
    @("Video", "OutputCY", "1080"),
    @("Hotkeys", "OBSBasic.SaveReplayBuffer", '{"bindings":[{"alt":true,"key":"OBS_KEY_HOME"}]}')
)) { $l = Set-Ini $l $kv[0] $kv[1] $kv[2] }
Set-Content $ini $l -Encoding UTF8
'{"rate_control":"CBR","bitrate":25000,"preset":"p3","tune":"hq","multipass":"disabled","profile":"high","bf":2,"keyint_sec":2,"adaptive_quantization":false,"lookahead":false}' |
    Set-Content "$o\basic\profiles\Untitled\recordEncoder.json" -Encoding UTF8
$sc = "$o\basic\scenes\Untitled.json"
Copy-Item $sc "$sc.bak-nyxovbench" -Force
$j = Get-Content $sc -Raw | ConvertFrom-Json
$j.DesktopAudioDevice1.mixers = 3
$j.AuxAudioDevice1.mixers = 5
$j | ConvertTo-Json -Depth 100 | Set-Content $sc -Encoding UTF8
"configured"
Select-String -Path $ini -Pattern "^(Mode|RecEncoder|RecRB|RecRBTime|RecTracks|RecFormat2|RecAudioEncoder|OBSBasic.SaveReplayBuffer)="
