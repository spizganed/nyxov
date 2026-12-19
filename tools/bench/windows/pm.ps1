# pm.ps1: elevated task "nyxovpm". Records cs2.exe frame times with PresentMon for N s into the path in pmout.txt.
$B = "$env:USERPROFILE\nyxov-bench"
$out, $secs = (Get-Content "$B\pmout.txt" -Raw).Trim() -split '\|'
& "$B\tools\PresentMon.exe" --process_name cs2.exe --output_file $out --timed $secs --terminate_after_timed --no_console_stats --v2_metrics --session_name nyxovpm --stop_existing_session 2>&1 | Out-File "$out.log"
