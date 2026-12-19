# setup-tasks.ps1: registers the scheduled tasks the bench scripts expect. Run once, from a normal PowerShell,
# after copying the scripts into $env:USERPROFILE\revry-bench. Tasks run in your interactive session.
#   cs2bench cs2win.ps1 | revryedge edge.ps1 | revryfeat features.ps1 | revrysoak soakwin.ps1
#   revrymem memwin.ps1 | revryui uistart.ps1 | revryshot shot.ps1 | revrypm pm.ps1 (elevated) | revryhdrq hdrapi.ps1 off
# Game tasks must NOT run headless: a game launched from a windowless task loses foreground.
# revryshot, revrypm and revryhdrq use conhost --headless, so they never steal focus mid-run.
$ErrorActionPreference = "Stop"
$B = "$env:USERPROFILE\revry-bench"
$me = "$env:USERDOMAIN\$env:USERNAME"
function Register($name, $script, $scriptArgs = "", $headless = $false, $level = "Limited") {
    $ps = "powershell.exe -NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$B\$script`" $scriptArgs".Trim()
    if ($headless) { $action = New-ScheduledTaskAction -Execute "conhost.exe" -Argument "--headless $ps" }
    else { $action = New-ScheduledTaskAction -Execute "powershell.exe" -Argument ($ps -replace '^powershell\.exe ', '') }
    $principal = New-ScheduledTaskPrincipal -UserId $me -LogonType Interactive -RunLevel $level
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Hours 8)
    Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Settings $settings -Force | Out-Null
    "registered $name"
}
Register "cs2bench"  "cs2win.ps1"
Register "revryedge" "edge.ps1"
Register "revryfeat" "features.ps1"
Register "revrysoak" "soakwin.ps1"
Register "revrymem"  "memwin.ps1"
Register "revryui"   "uistart.ps1"
Register "revryshot" "shot.ps1" "" $true
Register "revrypm"   "pm.ps1" "" $true "Highest"
Register "revryhdrq" "hdrapi.ps1" "off" $true
