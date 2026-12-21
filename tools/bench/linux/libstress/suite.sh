#!/bin/bash
# suite.sh: before/after, interleaved, cold then warm, growing N. Log: ~/revry-bench/libstress/suite.log
S=$(dirname "$0")
for n in 1000 5000 20000; do
  for b in ui-before ui-after; do
    for m in cold warm; do "$S/runlib.sh" "$b" "$n" "$m"; done
  done
done
echo SUITE DONE
