#!/bin/bash
# cs2bench.sh [ORDER...]: hands-off CS2 bench on Linux. Default order: warmup, then none nyxov obs obs nyxov none.
# Items: none, obs, nyxov, or a variant from VAR below: "<app> <cs2run.py args>".
# Closes Discord/Spotify and every recorder first, restores the owner's Nyxov unit at the end.
S=$(cd "$(dirname "$0")" && pwd)
. "$S/env.sh"
ORDER=${*:-"none nyxov obs obs nyxov none"}
CSV=$BENCH/results/cs2-$(date +%m%d-%H%M).csv
trap '"$S/guard.sh" restore >/dev/null; pkill -TERM -x cs2; systemctl --user stop cs2-bench 2>/dev/null' EXIT
trap 'exit 1' INT TERM HUP
exec 9>/tmp/nyxov-live.lock; flock 9
pkill -x Discord; pkill -x spotify; pkill -f '/opt/spotify|spotify-launcher'
sudo -n cpupower frequency-set -g performance >/dev/null 2>&1
sudo -n nvidia-smi -pm 1 >/dev/null 2>&1
"$S/guard.sh" clean || exit 1
pgrep -x steam >/dev/null || { echo "FAIL Steam is not running: CS2 aborts without it"; exit 1; }
[ -S /tmp/.ydotool_socket ] || { sudo -n sh -c "nohup ydotoold --socket-path=/tmp/.ydotool_socket --socket-own=$(id -u):$(id -g) >/tmp/ydotoold.log 2>&1 &"; sleep 2; }
declare -A n VAR=(
  [base]="nyxov"
  [cpu]="nyxov --software"
  [boost0]="nyxov --env CUDA_DISABLE_PERF_BOOST=1"
  [midsave]="nyxov --midsave 40"
  [delay0]="nyxov --env NYXOV_NVENC=delay=0"
  [nv12]="nyxov --env NYXOV_NV12=1"
  [bf0]="nyxov --env NYXOV_NVENC=bf=0"
  [taq0]="nyxov --env NYXOV_NVENC=temporal-aq=0"
  [nvenc]="nyxov --env NYXOV_NVENC=preset=p4,temporal-aq=0,bf=0"
  [prio]="nyxov --env NYXOV_PRIO=capture=10,encode=10"
  [none3]="none --audio-apps 3"
  [split]="nyxov --audio-apps 3 --split 1"
  [mixed]="nyxov --audio-apps 3 --split 0"
  [opus5]="nyxov --audio-apps 3 --split 1 --env NYXOV_OPUS=compression_level=5"
  [opus0]="nyxov --audio-apps 3 --split 1 --env NYXOV_OPUS=compression_level=0"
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
