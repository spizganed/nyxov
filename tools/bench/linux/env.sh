# shellcheck shell=bash
# Sourced by the other scripts. Session env of the desktop login, read from its shell process
# (plasmashell, gnome-shell, Hyprland, sway or cinnamon).
_U=$(id -u)
export XDG_RUNTIME_DIR=/run/user/$_U
export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$_U/bus
export PIPEWIRE_RUNTIME_DIR=/run/user/$_U PULSE_SERVER=unix:/run/user/$_U/pulse/native
# The seat0 session names the desktop; KDE user services can outlive a switch to another one.
_D=$(loginctl show-session "$(loginctl list-sessions --no-legend | awk '$4=="seat0"{print $1}' | head -1)" -p Desktop --value 2>/dev/null)
case "$_D" in KDE) _L=plasmashell;; GNOME) _L=gnome-shell;; Hyprland) _L=Hyprland;; sway) _L=sway;; X-Cinnamon|Cinnamon) _L=cinnamon;; *) _L=;; esac
for _n in $_L plasmashell gnome-shell Hyprland sway cinnamon; do _P=$(pgrep -u "$_U" -x "$_n" | head -1); [ -n "$_P" ] && break; done
unset WAYLAND_DISPLAY
while IFS= read -r -d '' kv; do
  case "$kv" in DISPLAY=*|XAUTHORITY=*|WAYLAND_DISPLAY=*|XDG_CURRENT_DESKTOP=*|XDG_SESSION_TYPE=*|XDG_SESSION_DESKTOP=*|XDG_DATA_DIRS=*|KDE_FULL_SESSION=*|KDE_SESSION_VERSION=*|DESKTOP_SESSION=*|HYPRLAND_INSTANCE_SIGNATURE=*|SWAYSOCK=*) export "$kv";; esac
done < <(if [ -r "/proc/${_P:-self}/environ" ]; then cat "/proc/${_P:-self}/environ"
          else systemctl --user show-environment | tr '\n' '\0'; fi)   # sway has file caps: environ unreadable
# An X11 session can inherit a stale WAYLAND_DISPLAY from the user manager.
[ "${XDG_SESSION_TYPE:-}" = x11 ] && unset WAYLAND_DISPLAY
# A compositor sets WAYLAND_DISPLAY after it starts (Hyprland): take the newest socket then.
[ -z "${WAYLAND_DISPLAY:-}" ] && [ "${XDG_SESSION_TYPE:-}" != x11 ] && WAYLAND_DISPLAY=$(cd "/run/user/$_U" && ls -t wayland-[0-9] 2>/dev/null | head -1) && export WAYLAND_DISPLAY
[ "$_D" = Hyprland ] && [ -z "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] && HYPRLAND_INSTANCE_SIGNATURE=$(cd "/run/user/$_U/hypr" && ls -t | head -1) && export HYPRLAND_INSTANCE_SIGNATURE
# Tests give the daemon its own XDG_RUNTIME_DIR, so the socket path must be absolute.
case "${WAYLAND_DISPLAY:-}" in "") ;; /*) ;; *) export WAYLAND_DISPLAY=/run/user/$_U/$WAYLAND_DISPLAY;; esac
BENCH=$HOME/nyxov-bench
UNIT=app-io.github.spizganed.Nyxov.Daemon@autostart.service
# Encoder sessions of other apps (Discord Clips keeps a 1280x704 HEVC session open) do not count.
FOREIGN_ENC_RX='[Dd]iscord'
# Prints the number of NVENC sessions held by processes that do not match FOREIGN_ENC_RX.
own_sessions() {
  timeout 1.2 nvidia-smi encodersessions | awk '!/^#/ && NF>=3 {print $2, $3}' | sort -u |
    while read -r _ pid; do [[ $pid =~ ^[0-9]+$ ]] || continue; tr '\0' ' ' < /proc/$pid/cmdline 2>/dev/null | grep -qE "$FOREIGN_ENC_RX" || echo "$pid"; done | wc -l
}
