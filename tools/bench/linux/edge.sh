#!/bin/bash
# edge.sh <res|audio|hdr>: real-metal edge checks on the Linux PC (KDE Wayland), same as windows/edge.ps1.
#   res:   buffer 15 s, switch the output to 1280x960 (else 1280x1024/1024x768) for 15 s, back, 10 s, save.
#   audio: tone app, every sink at 5 %, 10 s, swap the default sink for 10 s, back, 10 s, save. Volumes restored.
#   hdr:   12 s SDR, HDR on 15 s (only if it was off), off, save; frames + YAVG from both halves.
# Report: $BENCH/results/edge-<test>.txt
S=$(cd "$(dirname "$0")" && pwd); . "$S/env.sh"
T=$1; R=$BENCH/results/edge-$T; OUT=$R/clips; REP=$BENCH/results/edge-$T.txt
rm -rf "$R" "$REP"; mkdir -p "$OUT" "$R/rt" "$R/state" "$R/cfg/revry"; chmod 700 "$R/rt"
say() { echo "$(date +%T.%3N) $*" | tee -a "$REP"; }
sed "s|^save_dir = .*|save_dir = \"$OUT\"|" "$BENCH/revry-cfg/revry/config.toml" > "$R/cfg/revry/config.toml"
tok=$BENCH/revry-cfg/revry/screencast-restore-token; [ -f "$tok" ] && cp -p "$tok" "$R/cfg/revry/"   # portal restore token: no share dialog
exec 9>/tmp/revry-live.lock; flock 9
"$S/guard.sh" clean >/dev/null || { say "FAIL guard not clean"; exit 1; }
restore=()
cleanup() {
  # Portal tokens are single-use: hand the new one back to the bench config.
  t="$R/cfg/revry/screencast-restore-token"; [ -f "$t" ] && cp -p "$t" "$BENCH/revry-cfg/revry/screencast-restore-token"
  for c in "${restore[@]}"; do eval "$c"; done; XDG_RUNTIME_DIR=$R/rt "$BENCH/bin/revry" quit >/dev/null 2>&1; "$S/guard.sh" restore >/dev/null; }
trap cleanup EXIT
XDG_CONFIG_HOME=$R/cfg XDG_STATE_HOME=$R/state XDG_RUNTIME_DIR=$R/rt "$BENCH/bin/revry-daemon" >"$R/app.log" 2>&1 & D=$!
sleep 6; kill -0 $D 2>/dev/null || { say "FAIL daemon exited"; exit 1; }
say "daemon up (pid $D), test $T"
out_json() { kscreen-doctor -j | jq -c '[.outputs[] | select(.enabled)][0]'; }
case $T in
res)
  o=$(out_json); name=$(jq -r .name <<<"$o"); cur=$(jq -r '.currentModeId as $c | .modes[] | select(.id==$c) | "\(.size.width)x\(.size.height)@\(.refreshRate|round)"' <<<"$o")
  pick=$(jq -r '[.modes[] | "\(.size.width)x\(.size.height)"] | unique | .[]' <<<"$o" | grep -m1 -xE '1280x960|1280x1024|1024x768')
  say "output $name mode $cur; 4:3 pick $pick"
  [ -z "$pick" ] && { say "FAIL no 4:3 mode"; exit 1; }
  restore+=("kscreen-doctor output.$name.mode.$cur >/dev/null 2>&1")
  sleep 15; kscreen-doctor "output.$name.mode.$pick@60" >/dev/null 2>&1; say "switch to $pick: rc $?"
  sleep 15; kscreen-doctor "output.$name.mode.$cur" >/dev/null 2>&1; say "switch back: rc $?"
  sleep 10 ;;
audio)
  def=$(pactl get-default-sink)
  mapfile -t sinks < <(pactl list short sinks | awk '{print $2}' | grep -v revry_bench_sink)
  for s in "${sinks[@]}"; do v=$(pactl get-sink-volume "$s" | grep -oP '\d+(?=%)' | head -1); restore+=("pactl set-sink-volume $s $v%"); pactl set-sink-volume "$s" 5%; done
  restore+=("pactl set-default-sink $def")
  other=$(printf '%s\n' "${sinks[@]}" | grep -vx "$def" | head -1)
  say "default $def; other $other; sinks ${#sinks[@]}; all at 5%"
  mpv --no-video --really-quiet --loop=inf --audio-client-name=EdgeTone 'av://lavfi:sine=f=440' & A=$!; restore+=("kill $A")
  sleep 10; pactl set-default-sink "$other"; say "swapped -> $(pactl get-default-sink)"
  sleep 10; pactl set-default-sink "$def"; say "swapped back -> $(pactl get-default-sink)"
  sleep 10 ;;
hdr)
  o=$(out_json); name=$(jq -r .name <<<"$o"); was=$(jq -r '.hdr // false' <<<"$o")
  say "output $name hdr=$was caps=$(jq -c '.capabilities // empty' <<<"$o")"
  [ "$was" = true ] && { say "FAIL HDR already on; not touching it"; exit 1; }
  sleep 12; kscreen-doctor "output.$name.hdr.enable" >/dev/null 2>&1; restore+=("kscreen-doctor output.$name.hdr.disable >/dev/null 2>&1")
  sleep 3; say "HDR on: $(out_json | jq -r '.hdr // false')"
  sleep 15; kscreen-doctor "output.$name.hdr.disable" >/dev/null 2>&1; sleep 3; say "HDR after restore: $(out_json | jq -r '.hdr // false')" ;;
*) say "FAIL unknown test $T"; exit 1 ;;
esac
XDG_RUNTIME_DIR=$R/rt timeout 60 "$BENCH/bin/revry" clip >/dev/null 2>&1; say "clip rc=$?"; sleep 12
clip=$(ls "$OUT"/*.mkv 2>/dev/null | head -1)
if [ -z "$clip" ]; then say "FAIL no clip"; else
  say "clip $(basename "$clip") $(du -m "$clip" | cut -f1) MB"
  ffprobe -v error -show_entries stream=index,codec_type,codec_name,width,height -show_entries format=duration -of compact "$clip" | while read -r l; do say "probe $l"; done
  say "decode errors: $(ffmpeg -v error -i "$clip" -map 0 -f null - 2>&1 | wc -l)"
  na=$(ffprobe -v error -select_streams a -show_entries stream=index -of csv=p=0 "$clip" | wc -l)
  for k in $(seq 0 $((na - 1))); do say "audio $k silence: $(ffmpeg -i "$clip" -map 0:a:$k -af silencedetect=n=-50dB:d=2 -f null - 2>&1 | grep -oE 'silence_(start|end): [0-9.]+' | tr '\n' ' ')"; done
  ffprobe -v error -select_streams v -show_entries frame=width,height -of csv=p=0 "$clip" | sort | uniq -c | while read -r l; do say "frames $l"; done
  if [ "$T" = hdr ]; then for t in 5 24; do
    ffmpeg -v error -y -ss $t -i "$clip" -frames:v 1 "$R/frame-$t.png"
    say "t=$t s $(ffmpeg -ss $t -i "$clip" -t 1 -vf signalstats,metadata=print:key=lavfi.signalstats.YAVG -f null - 2>&1 | grep -m1 -o 'YAVG=[0-9.]*')"; done; fi
fi
grep -E 'WARN|ERROR|size|restart|default|sink' "$R/app.log" | tail -20 | while read -r l; do say "log $l"; done
say "end"
