# setup-tasks.ps1: registers the scheduled tasks the bench scripts expect. Run once, from a normal PowerShell,
# after copying the scripts into $env:USERPROFILE\nyxov-bench. Tasks run in your interactive session.
#   cs2bench cs2win.ps1 | nyxovedge edge.ps1 | nyxovfeat features.ps1 | nyxovsoak soakwin.ps1
#   nyxovmem memwin.ps1 | nyxovui uistart.ps1 | nyxovshot shot.ps1 | nyxovpm pm.ps1 (elevated) | nyxovhdrq hdrapi.ps1 off
# Game tasks must NOT run headless: a game launched from a windowless task loses foreground.
# nyxovshot, nyxovpm and nyxovhdrq use conhost --headless, so they never steal focus mid-run.
$ErrorActionPreference = "Stop"
$B = "$env:USERPROFILE\nyxov-bench"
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
Register "nyxovedge" "edge.ps1"
Register "nyxovfeat" "features.ps1"
Register "nyxovsoak" "soakwin.ps1"
Register "nyxovmem"  "memwin.ps1"
Register "nyxovui"   "uistart.ps1"
Register "nyxovshot" "shot.ps1" "" $true
Register "nyxovpm"   "pm.ps1" "" $true "Highest"
Register "nyxovhdrq" "hdrapi.ps1" "off" $true
