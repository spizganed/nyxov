#!/bin/bash
# memlinux.sh [name]: where the daemon's memory goes on Linux. mpv testsrc2 fullscreen, isolated daemon, 30 s buffer.
# Startup timeline (private kB every 200 ms) + smaps grouped by mapping after 45 s. -> $BENCH/results/mem/
S=$(cd "$(dirname "$0")" && pwd); . "$S/env.sh"
R=$BENCH/results/mem${1:+-$1}; rm -rf "$R"; mkdir -p "$R/clips" "$R/rt" "$R/state" "$R/cfg/revry"; chmod 700 "$R/rt"
sed "s|^save_dir = .*|save_dir = \"$R/clips\"|" "$BENCH/revry-cfg/revry/config.toml" > "$R/cfg/revry/config.toml"
tok=$BENCH/revry-cfg/revry/screencast-restore-token; [ -f "$tok" ] && cp -p "$tok" "$R/cfg/revry/"   # portal restore token: no share dialog
exec 9>/tmp/revry-live.lock; flock 9
"$S/guard.sh" clean >/dev/null || { echo "FAIL guard"; exit 1; }
trap 't="$R/cfg/revry/screencast-restore-token"; [ -f "$t" ] && cp -p "$t" "$BENCH/revry-cfg/revry/screencast-restore-token"; kill $MPV 2>/dev/null; XDG_RUNTIME_DIR=$R/rt "$BENCH/bin/revry" quit >/dev/null 2>&1; "$S/guard.sh" restore >/dev/null' EXIT
mpv --fs --loop=inf --no-audio --really-quiet "$BENCH/testsrc2-1080p60.mkv" & MPV=$!; sleep 3
XDG_CONFIG_HOME=$R/cfg XDG_STATE_HOME=$R/state XDG_RUNTIME_DIR=$R/rt "$BENCH/bin/revry-daemon" >"$R/app.log" 2>&1 & D=$!
echo "ms,private_kb,rss_kb,threads" > "$R/timeline.csv"; t0=$(date +%s%3N)
while [ $(( $(date +%s%3N) - t0 )) -lt 12000 ] && kill -0 $D 2>/dev/null; do
  p=$(awk '/^Private_(Clean|Dirty):/{s+=$2} END{print s}' /proc/$D/smaps_rollup 2>/dev/null)
  echo "$(( $(date +%s%3N) - t0 )),$p,$(awk '/^VmRSS/{print $2}' /proc/$D/status),$(ls /proc/$D/task | wc -l)" >> "$R/timeline.csv"; sleep 0.2; done
echo "start $(date -d @$((t0/1000)) +%T).$((t0%1000))" >> "$R/timeline.csv"
sleep 33
cat /proc/$D/smaps_rollup > "$R/smaps_rollup.txt"
awk '/^[0-9a-f]+-[0-9a-f]+ /{name=($6==""?"[anon]":$6)} /^Pss:/{pss[name]+=$2} /^Private_Dirty:/{pd[name]+=$2}
     END{for(n in pss) printf "%9.1f MB pss %9.1f MB priv_dirty  %s\n", pss[n]/1024, pd[n]/1024, n}' /proc/$D/smaps | sort -rn | head -25 > "$R/by-mapping.txt"
XDG_RUNTIME_DIR=$R/rt "$BENCH/bin/revry" status > "$R/status.txt" 2>&1
echo "done"; head -12 "$R/by-mapping.txt"; grep -E '^(Rss|Pss|Private)' "$R/smaps_rollup.txt"
