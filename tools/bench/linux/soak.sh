#!/bin/bash
# soak.sh [minutes] [save_every_min]: Revry daemon soak on the Linux PC (Perf D).
# Isolated daemon (bench config), mpv testsrc2 on screen + 2 named audio apps into a null sink.
# Every save: clip, PSS/FDs/threads, drop lines. End: integrity check of all clips.
S=$(cd "$(dirname "$0")" && pwd); . "$S/env.sh"
MIN=${1:-120}; EVERY=${2:-10}
R=$BENCH/results/soak-$(date +%m%d-%H%M); OUT=$R/clips; mkdir -p "$OUT" "$R/rt" "$R/state"; chmod 700 "$R/rt"
CFG=$BENCH/revry-cfg/revry/config.toml
sed -i "s|^save_dir = .*|save_dir = \"$OUT\"|; s|^audio_split = .*|audio_split = true|" "$CFG"
exec 9>/tmp/revry-live.lock; flock 9
"$S/guard.sh" clean >/dev/null || exit 1
trap 'kill $MPV $A1 $A2 2>/dev/null; XDG_RUNTIME_DIR=$R/rt "$BENCH/bin/revry" quit >/dev/null 2>&1; "$S/guard.sh" restore >/dev/null' EXIT
pactl list short sinks | grep -q revry_bench_sink || pactl load-module module-null-sink sink_name=revry_bench_sink >/dev/null
mpv --fs --loop=inf --no-audio --really-quiet "$BENCH/testsrc2-1080p60.mkv" & MPV=$!
mpv --no-video --really-quiet --loop=inf --audio-client-name=Music --audio-device=pulse/revry_bench_sink 'av://lavfi:anoisesrc=c=pink:a=0.3' & A1=$!
mpv --no-video --really-quiet --loop=inf --audio-client-name=Voice --audio-device=pulse/revry_bench_sink 'av://lavfi:sine=f=220,tremolo=f=4:d=0.9' & A2=$!
sleep 3
XDG_CONFIG_HOME=$BENCH/revry-cfg XDG_STATE_HOME=$R/state XDG_RUNTIME_DIR=$R/rt "$BENCH/bin/revry-daemon" >"$R/app.log" 2>&1 & D=$!
sleep 15
echo "time,pss_mb,rss_mb,fds,threads,clip" > "$R/samples.csv"
end=$((SECONDS + MIN * 60))
while [ $SECONDS -lt $end ] && kill -0 $D 2>/dev/null; do
  sleep $((EVERY * 60))
  c=$(XDG_RUNTIME_DIR=$R/rt timeout 120 "$BENCH/bin/revry" clip 2>&1 | tail -1)
  pss=$(sudo -n awk '/^Pss:/{s+=$2} END{print int(s/1024)}' /proc/$D/smaps_rollup)
  rss=$(awk '/^VmRSS/{print int($2/1024)}' /proc/$D/status)
  echo "$(date +%T),$pss,$rss,$(ls /proc/$D/fd | wc -l),$(ls /proc/$D/task | wc -l),$(basename "$c")" | tee -a "$R/samples.csv"
done
kill -0 $D 2>/dev/null || echo "DAEMON DIED" | tee -a "$R/samples.csv"
grep -E "frames dropped|WARN|ERROR|panic" "$R/app.log" | sort | uniq -c | sort -rn | head -20 > "$R/log-summary.txt"
python3 -I "$S/integrity.py" "$OUT"/*.mkv > "$R/integrity.txt" 2>&1
echo "done: $R"; tail -3 "$R/integrity.txt"
