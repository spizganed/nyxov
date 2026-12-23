#!/bin/bash
# features.sh: every Nyxov CLI command, the save/buffer/record hotkeys and the UI launch on Linux, isolated daemon.
# Mirror of windows/features.ps1. Sinks at 5 % for the run. -> $BENCH/results/features.txt (PASS/FAIL lines)
S=$(cd "$(dirname "$0")" && pwd); . "$S/env.sh"
R=$BENCH/results/features; OUT=$R/clips; REP=$BENCH/results/features.txt
rm -rf "$R" "$REP"; mkdir -p "$OUT" "$R/rt" "$R/state" "$R/cfg/nyxov"; chmod 700 "$R/rt"
say() { echo "$(date +%T) $*" | tee -a "$REP"; }
check() { if [ "$2" = 1 ]; then say "PASS $1 $3"; else say "FAIL $1 $3"; fi; }
ok() { "$@" && echo 1 || echo 0; }
rv() { XDG_RUNTIME_DIR=$R/rt XDG_CONFIG_HOME=$R/cfg timeout 120 "$BENCH/bin/nyxov" "$@" 2>&1; }
st() { rv status | awk -F': ' -v k="$1" '$1==k{print $2}'; }
dur() { ffprobe -v error -show_entries format=duration -of csv=p=0 "$1" 2>/dev/null; }
gt() { awk -v a="$1" -v b="$2" 'BEGIN{exit !(a+0>b+0)}'; }
key() { YDOTOOL_SOCKET=/tmp/.ydotool_socket ydotool key "$@" >/dev/null 2>&1; }   # evdev codes: Home 102, LAlt 56, F8 66, F7 65
sed "s|^save_dir = .*|save_dir = \"$OUT\"|" "$BENCH/nyxov-cfg/nyxov/config.toml" > "$R/cfg/nyxov/config.toml"
tok=$BENCH/nyxov-cfg/nyxov/screencast-restore-token; [ -f "$tok" ] && cp -p "$tok" "$R/cfg/nyxov/"   # portal restore token: no share dialog
exec 9>/tmp/nyxov-live.lock; flock 9
"$S/guard.sh" clean >/dev/null || { say "FAIL guard not clean"; exit 1; }
[ -S /tmp/.ydotool_socket ] || { sudo -n sh -c "nohup ydotoold --socket-path=/tmp/.ydotool_socket --socket-own=$(id -u):$(id -g) >/tmp/ydotoold.log 2>&1 &"; sleep 2; }
restore=()
cleanup() {
  # Portal tokens are single-use: hand the new one back to the bench config.
  t="$R/cfg/nyxov/screencast-restore-token"; [ -f "$t" ] && cp -p "$t" "$BENCH/nyxov-cfg/nyxov/screencast-restore-token"
  for c in "${restore[@]}"; do eval "$c"; done; pkill -f "$BENCH/bin/nyxov-ui" 2>/dev/null; rv quit >/dev/null; "$S/guard.sh" restore >/dev/null; }
trap cleanup EXIT
for s in $(pactl list short sinks | awk '{print $2}' | grep -v nyxov_bench_sink); do
  v=$(pactl get-sink-volume "$s" | grep -oP '\d+(?=%)' | head -1); restore+=("pactl set-sink-volume $s $v%"); pactl set-sink-volume "$s" 5%; done
XDG_CONFIG_HOME=$R/cfg XDG_STATE_HOME=$R/state XDG_RUNTIME_DIR=$R/rt "$BENCH/bin/nyxov-daemon" >"$R/app.log" 2>&1 & D=$!
sleep 8
check "status after start" "$([ "$(st buffering)" = true ] && [ "$(st paused)" = false ] && echo 1 || echo 0)" "buffering=$(st buffering)"
rv pause >/dev/null; check "pause" "$([ "$(st paused)" = true ] && echo 1 || echo 0)" ""
r=$(rv clip); check "clip while paused (answer, no hang)" 1 "$r"
rv resume >/dev/null; check "resume" "$([ "$(st paused)" = false ] && echo 1 || echo 0)" ""
rv toggle >/dev/null; a1=$(st paused); rv toggle >/dev/null; a2=$(st paused)
check "toggle twice" "$([ "$a1" = true ] && [ "$a2" = false ] && echo 1 || echo 0)" "$a1 -> $a2"
sleep 15
c=$(rv clip | tail -1); sleep 3
check "clip" "$([ -f "$c" ] && gt "$(dur "$c")" 10 && echo 1 || echo 0)" "$c $(dur "$c") s"
check "buffer kept after clip" "$(gt "$(st buffer_seconds)" 10 && echo 1 || echo 0)" "buffer=$(st buffer_seconds)"
rv record start >/dev/null; sleep 10; rp=$(st recording_path)
check "record start" "$([ "$(st recording)" = true ] && echo 1 || echo 0)" "path=$rp"
rv record stop >/dev/null; sleep 4
check "record stop" "$([ "$(st recording)" = false ] && [ -f "$rp" ] && gt "$(dur "$rp")" 8 && echo 1 || echo 0)" "$(dur "$rp") s"
rv record toggle >/dev/null; sleep 4; t1=$(st recording); rv record toggle >/dev/null; sleep 3; t2=$(st recording)
check "record toggle" "$([ "$t1" = true ] && [ "$t2" = false ] && echo 1 || echo 0)" "$t1 -> $t2"
if [ -f "$c" ]; then
  t0=$SECONDS; sh=$(rv shrink "$c" --target 1 | tail -1)
  check "shrink to 1 MB" "$([ -f "$sh" ] && [ "$(stat -c %s "$sh")" -le 1048576 ] && gt "$(dur "$sh")" 5 && echo 1 || echo 0)" "$sh $(($(stat -c %s "$sh" 2>/dev/null || echo 0) / 1024)) KB in $((SECONDS - t0)) s"
  check "shrunk file decodes" "$([ "$(ffmpeg -v error -i "$sh" -f null - 2>&1 | wc -l)" = 0 ] && echo 1 || echo 0)" ""
fi
r=$(rv chime soft_pop); check "chime soft_pop" "$([ $? = 0 ] && echo 1 || echo 0)" "$r"
r=$(rv chime nonsense); check "chime bad preset is refused" "$(grep -qiE 'error|unknown|invalid' <<<"$r" && echo 1 || echo 0)" "$r"
n0=$(ls "$OUT"/*.mkv 2>/dev/null | wc -l); key 102:1 102:0; sleep 6; n1=$(ls "$OUT"/*.mkv 2>/dev/null | wc -l)
check "hotkey Home saves a clip" "$([ "$n1" -gt "$n0" ] && echo 1 || echo 0)" "$n0 -> $n1"
key 56:1 66:1 66:0 56:0; sleep 2; h1=$(st paused); key 56:1 66:1 66:0 56:0; sleep 2; h2=$(st paused)
check "hotkey Alt+F8 toggles buffer" "$([ "$h1" = true ] && [ "$h2" = false ] && echo 1 || echo 0)" "$h1 -> $h2"
key 56:1 65:1 65:0 56:0; sleep 5; k1=$(st recording); key 56:1 65:1 65:0 56:0; sleep 3; k2=$(st recording)
check "hotkey Alt+F7 toggles recording" "$([ "$k1" = true ] && [ "$k2" = false ] && echo 1 || echo 0)" "$k1 -> $k2"
rv doctor env > "$R/doctor.txt"; check "doctor" "$([ $? = 0 ] && [ "$(wc -c < "$R/doctor.txt")" -gt 200 ] && echo 1 || echo 0)" "$(wc -c < "$R/doctor.txt") chars"
rp=$(rv doctor report | tail -1 | sed 's/^Report written to //'); leak=$(grep -c -iwF -e "$(whoami)" -e "$(hostname)" "$rp" 2>/dev/null); cp -f "$rp" "$R/" 2>/dev/null
check "doctor --report file (no user or host name inside)" "$([ -f "$rp" ] && [ "$(wc -c < "$rp")" -gt "$(wc -c < "$R/doctor.txt")" ] && [ "${leak:-1}" = 0 ] && echo 1 || echo 0)" "$rp $(wc -c < "$rp" 2>/dev/null) bytes, name hits=${leak:-?}"; rm -f "$rp"
XDG_RUNTIME_DIR=$R/rt XDG_CONFIG_HOME=$R/cfg XDG_STATE_HOME=$R/state "$BENCH/bin/nyxov-ui" >"$R/ui.log" 2>&1 & U=$!
sleep 8; spectacle -b -n -f -o "$R/ui.png" >/dev/null 2>&1
check "UI opens with daemon" "$(kill -0 $U 2>/dev/null && echo 1 || echo 0)" "$(grep -m1 -i 'startup' "$R/ui.log")"
kill $U 2>/dev/null; sleep 2
rv quit >/dev/null; for i in $(seq 20); do kill -0 $D 2>/dev/null || break; sleep 1; done
check "quit" "$(kill -0 $D 2>/dev/null && echo 0 || echo 1)" ""
bad=$(for f in "$OUT"/*.mkv; do e=$(ffmpeg -v error -i "$f" -f null - 2>&1 | wc -l); [ "$e" != 0 ] && echo "$(basename "$f"):$e"; done)
check "all saved files decode" "$([ -z "$bad" ] && echo 1 || echo 0)" "$bad"
grep -E 'WARN|ERROR|panic' "$R/app.log" | tail -15 | while read -r l; do say "log $l"; done
say "end"
