# shellcheck shell=bash
# Sourced by the other scripts. Session env of the KDE login, read from plasmashell.
_U=$(id -u)
export XDG_RUNTIME_DIR=/run/user/$_U
export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$_U/bus
export PIPEWIRE_RUNTIME_DIR=/run/user/$_U PULSE_SERVER=unix:/run/user/$_U/pulse/native
_P=$(pgrep -x plasmashell | head -1)
while IFS= read -r -d '' kv; do
  case "$kv" in DISPLAY=*|XAUTHORITY=*|XDG_CURRENT_DESKTOP=*|XDG_SESSION_TYPE=*|XDG_SESSION_DESKTOP=*|XDG_DATA_DIRS=*|KDE_FULL_SESSION=*|DESKTOP_SESSION=*) export "$kv";; esac
done < /proc/$_P/environ
export WAYLAND_DISPLAY=/run/user/$_U/wayland-1
BENCH=$HOME/revry-bench
UNIT=app-dev.revry.Revry.Daemon@autostart.service
# Encoder sessions of other apps (Discord Clips keeps a 1280x704 HEVC session open) do not count.
FOREIGN_ENC_RX='[Dd]iscord'
# Prints the number of NVENC sessions held by processes that do not match FOREIGN_ENC_RX.
own_sessions() {
  timeout 1.2 nvidia-smi encodersessions | awk '!/^#/ && NF>=3 {print $2, $3}' | sort -u |
    while read -r _ pid; do tr '\0' ' ' < /proc/$pid/cmdline 2>/dev/null | grep -qE "$FOREIGN_ENC_RX" || echo "$pid"; done | wc -l
}
