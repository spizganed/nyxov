#!/bin/bash
# guard.sh clean   : stop the owner's daemon and every recorder, then verify (exit 1 if not clean).
# guard.sh verify  : verify only.
# guard.sh restore : start the owner's unit again and check it.
. "$(dirname "$0")/env.sh"
RX='nyxov-daemon|gpu-screen-recorder|gsr-kms-server|(^|/)obs( |$)|obs-browser-page'

procs() { ps -eo pid=,args= | grep -E "$RX" | grep -vE 'grep|guard.sh'; }
sessions() { own_sessions; }

verify() {
  local p s; p=$(procs); s=$(sessions)
  if [ -n "$p" ] || [ "$s" != 0 ]; then echo "NOT CLEAN: own encoder sessions=$s"; echo "$p"; return 1; fi
  echo "clean: no recorder process, own encoder sessions=0"
}

case "$1" in
clean)
  systemctl --user stop "$UNIT" 2>/dev/null
  for sig in INT TERM KILL; do
    pids=$(procs | awk '{print $1}')
    [ -z "$pids" ] && break
    kill -$sig $pids 2>/dev/null; sleep 3
  done
  sleep 1; verify ;;
verify) verify ;;
restore)
  systemctl --user reset-failed "$UNIT" 2>/dev/null
  systemctl --user start "$UNIT"; sleep 4
  systemctl --user is-active "$UNIT"
  grep '^Exec' ~/.config/autostart/io.github.spizganed.Nyxov.Daemon.desktop ;;
esac
