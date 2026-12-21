#!/bin/bash
# runlib.sh BIN N MODE: one --bench-library run. MODE cold = fresh thumbnail cache, warm = reuse it.
# Prints the UI's bench-library lines plus vram_peak_mib (per-process, nvidia-smi, 0.5 s samples).
bin=~/revry-bench/libstress/bin/$1; n=$2; mode=$3
cache=~/revry-bench/libstress/cache-$1-$n
[ "$mode" = cold ] && rm -rf "$cache"; mkdir -p "$cache"
env_of() { tr '\0' '\n' < /proc/"$(pgrep -u "$USER" -x plasmashell | head -1)"/environ | grep -E "^($1)="; }
export $(env_of 'WAYLAND_DISPLAY|DISPLAY|XDG_RUNTIME_DIR|DBUS_SESSION_BUS_ADDRESS')
export XDG_CACHE_HOME=$cache
out=$(mktemp)
timeout 1500 "$bin" --bench-library ~/revry-bench/libstress/"$n" > "$out" 2>&1 &
pid=$!; peak=0
while kill -0 $pid 2>/dev/null; do
  ui=$(pgrep -P $pid | head -1)
  v=$(nvidia-smi -q -d PIDS | awk -v p="$ui" '$1=="Process"&&$4==p{f=1} f&&/Used GPU Memory/{print $5; exit}')
  [ -n "$v" ] && [ "$v" != N/A ] && [ "$v" -gt "$peak" ] && peak=$v
  sleep 0.5
done
wait $pid; rc=$?
echo "== $1 n=$n $mode rc=$rc"
grep 'bench-library' "$out" | sed 's/.*bench-library: //'
echo "vram_peak_mib $peak"
rm -f "$out"
