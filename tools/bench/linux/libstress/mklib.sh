#!/bin/bash
# mklib.sh N...: build ~/revry-bench/libstress/<N> with N reflinked clips (btrfs: no extra space).
# Distinct inodes and mtimes spread over a year; a third sit in game subfolders.
set -e
src=(~/revry-bench/shotlib/clips/*.mp4)
games=(cs2 "Counter-Strike 2" dota2 minecraft)
now=$(date +%s)
for n in "$@"; do
  d=~/revry-bench/libstress/$n; rm -rf "$d"; mkdir -p "$d"
  for g in "${games[@]}"; do mkdir -p "$d/$g"; done
  for ((i=0; i<n; i++)); do
    t=$((now - i * 31536000 / n))
    name=Nyxov_$(date -d @$t +%F_%H-%M-%S)_$i.mp4
    sub=.; ((i % 3 == 0)) && sub=${games[i % 4]}
    cp --reflink=always "${src[i % ${#src[@]}]}" "$d/$sub/$name"
    touch -d @$t "$d/$sub/$name"
  done
  echo "$n: $(find "$d" -name '*.mp4' | wc -l) clips"
done
