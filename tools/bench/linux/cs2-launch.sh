#!/bin/sh
# Start CS2 like Steam does, minus Steam launch flow (no shader pre-cache dialog). Steam must be running.
S=$HOME/.local/share/Steam
export SteamAppId=730 SteamGameId=730
exec "$S/steamapps/common/SteamLinuxRuntime_sniper/_v2-entry-point" --verb=waitforexitandrun -- \
  "$S/steamapps/common/Counter-Strike Global Offensive/game/cs2.sh" -steam -console -condebug -novid +volume 0.05 "$@"
