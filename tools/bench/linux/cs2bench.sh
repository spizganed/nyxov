#!/bin/bash
# cs2bench.sh [ORDER...]: hands-off CS2 bench on Linux. Default order: warmup, then none revry obs obs revry none.
# Items: none, obs, revry, or a variant from VAR below: "<app> <cs2run.py args>".
# Closes Discord/Spotify and every recorder first, restores the owner's Revry unit at the end.
S=$(cd "$(dirname "$0")" && pwd)
. "$S/env.sh"
ORDER=${*:-"none revry obs obs revry none"}
CSV=$BENCH/results/cs2-$(date +%m%d-%H%M).csv
trap '"$S/guard.sh" restore >/dev/null; pkill -TERM -x cs2; systemctl --user stop cs2-bench 2>/dev/null' EXIT
trap 'exit 1' INT TERM HUP
exec 9>/tmp/revry-live.lock; flock 9
pkill -x Discord; pkill -x spotify; pkill -f '/opt/spotify|spotify-launcher'
sudo -n cpupower frequency-set -g performance >/dev/null 2>&1
sudo -n nvidia-smi -pm 1 >/dev/null 2>&1
"$S/guard.sh" clean || exit 1
pgrep -x steam >/dev/null || { echo "FAIL Steam is not running: CS2 aborts without it"; exit 1; }
[ -S /tmp/.ydotool_socket ] || { sudo -n sh -c "nohup ydotoold --socket-path=/tmp/.ydotool_socket --socket-own=$(id -u):$(id -g) >/tmp/ydotoold.log 2>&1 &"; sleep 2; }
declare -A n VAR=(
  [base]="revry"
  [midsave]="revry --midsave 40"
  [delay0]="revry --env REVRY_NVENC=delay=0"
  [nv12]="revry --env REVRY_NV12=1"
  [nvenc]="revry --env REVRY_NVENC=preset=p4,temporal-aq=0,bf=0"
  [prio]="revry --env REVRY_PRIO=capture=10,encode=10"
  [none3]="none --audio-apps 3"
  [split]="revry --audio-apps 3 --split 1"
  [mixed]="revry --audio-apps 3 --split 0"
  [opus5]="revry --audio-apps 3 --split 1 --env REVRY_OPUS=compression_level=5"
  [opus0]="revry --audio-apps 3 --split 1 --env REVRY_OPUS=compression_level=0"
)
for app in $ORDER; do
  n[$app]=$(( ${n[$app]:-0} + 1 ))
  sleep 5
  "$S/guard.sh" clean >/dev/null || { echo "SKIP $app: not clean"; continue; }
  echo "$(date +%T) $app ${n[$app]}"
  if [ -n "${VAR[$app]+x}" ]; then
    set -- ${VAR[$app]}; kind=$1; shift
    python3 "$S/cs2run.py" "$kind" "cs2-$app-${n[$app]}" --csv "$CSV" "$@" || echo "FAIL $app"
  else
    python3 "$S/cs2run.py" "$app" "cs2-$app-${n[$app]}" --csv "$CSV" || echo "FAIL $app"
  fi
done
echo "$(date +%T) done: $CSV"
