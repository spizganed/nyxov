# Revry benchmark scripts

Scripts behind [docs/BENCHMARKS.md](../../docs/BENCHMARKS.md). That file explains the method and the fairness rules. This folder lets you rerun the passes on your own PC.

## Prerequisites

- Steam, Counter-Strike 2, and the workshop map 3240880604 (subscribed).
- FFmpeg in `PATH` (Windows: or `C:\ffmpeg\bin`).
- Python 3 for `common/integrity.py`.
- Windows window mode: PresentMon at `revry-bench\tools\PresentMon.exe`.
- Windows audio tests: the AudioDeviceCmdlets PowerShell module.
- OBS passes: OBS 33. On Windows, run `obs-setup.ps1` to match OBS to Revry's settings (it edits the default "Untitled" profile and scene collection). On Linux, create a profile and a scene collection both named "Bench".
- Linux: KDE Wayland session, `nvidia-smi`, `mpv`, `jq`, `ydotool`, `xdotool`, `pactl`, `kscreen-doctor`.

CS2 settings: `linux/cs2_video.txt` is the video config used for every pass. Copy it to `userdata/<your steam id>/730/local/cfg/cs2_video.txt` inside your Steam folder. Find the folder with a glob, for example `Get-ChildItem "${env:ProgramFiles(x86)}\Steam\userdata\*\730\local\cfg"` on Windows or `ls ~/.local/share/Steam/userdata/*/730/local/cfg` on Linux.

## Windows

1. Create `%USERPROFILE%\revry-bench`. Copy everything from `windows\` and `common\integrity.py` into it.
2. Put the Revry binaries (`revry.exe`, `revry-daemon.exe`, `revry-ui.exe`) in `revry-bench\bin`.
3. Edit `bench-config.toml` if you want other Revry settings. The scripts set `save_dir` themselves.
4. If Steam is not in the default folder, change `$G` at the top of `cs2win.ps1`. The default is `C:\Program Files (x86)\Steam\steamapps\common\Counter-Strike Global Offensive`.
5. Run `setup-tasks.ps1` once from a normal PowerShell. It registers the scheduled tasks.

Run a round:

1. Write the pass order into `revry-bench\cs2order`, for example `none revry obs obs revry none`.
2. Start the task: `Start-ScheduledTask cs2bench`.
3. Watch `revry-bench\results\cs2status.txt`.

Optional window mode: write `<start seconds> <length seconds>` (and `full` to keep the run to the end) into `revry-bench\cs2window`. PresentMon records frame times for that piece of the flythrough.

A running task ignores `Start-ScheduledTask`. Stop it first. `Stop-ScheduledTask` does not kill child processes: kill the script's `powershell`, `cs2`, `revry-daemon` and `obs64` before a restart.

## Linux

1. Create `~/revry-bench/scripts`. Copy everything from `linux/` and `common/integrity.py` into it.
2. Put `revry` and `revry-daemon` (and `revry-ui` for `features.sh`) in `~/revry-bench/bin`.
3. Put a Revry config in `~/revry-bench/revry-cfg/revry/config.toml`. The scripts set `save_dir` themselves.
4. Start Steam. The scripts expect it in `~/.local/share/Steam`, so CS2 is in `~/.local/share/Steam/steamapps/common/Counter-Strike Global Offensive`.
5. Run a round: `~/revry-bench/scripts/cs2bench.sh none revry obs obs revry none`. Without arguments it runs that order.

`cs2bench.sh` needs passwordless `sudo` for `cpupower`, `nvidia-smi -pm` and `ydotoold`. It runs without them, with less stable clocks.

## What each script does

Windows (`windows/`):

- `cs2win.ps1`: CS2 map pass per item in `cs2order` (`none`, `revry`, `obs`, or a Revry variant); records CPU, memory, GPU and FPS to a CSV.
- `edge.ps1`: edge cases `res`, `audio` and `state` (resolution change, audio device swap) with a clip check.
- `features.ps1`: every CLI command and hotkey; writes PASS/FAIL lines.
- `soakwin.ps1`: 2 hour soak with periodic saves and an integrity check.
- `memwin.ps1`: memory breakdown per config (VMMap snapshots).
- `uistart.ps1`: UI start time and RAM, installed build against the new build.
- `pm.ps1`: elevated PresentMon capture for window mode.
- `shot.ps1`: screenshot of the primary screen.
- `hdrapi.ps1`: reads HDR state, or turns HDR off (`off`).
- `obs-setup.ps1`: configures OBS to match Revry (30 s replay buffer, HEVC NVENC, Opus).
- `setup-tasks.ps1`: registers the scheduled tasks.
- `bench-config.toml`: Revry config used by all passes.

Linux (`linux/`):

- `cs2bench.sh`: runs a list of passes, cleans up before and after.
- `cs2run.py`: one CS2 pass (`none`, `revry` or `obs`).
- `cs2-launch.sh`: starts CS2 without the Steam launch flow.
- `edge.sh`, `features.sh`, `soak.sh`, `memlinux.sh`: same tests as the Windows scripts.
- `env.sh`, `guard.sh`: session environment, and a check that no other recorder runs.

Common (`common/`):

- `integrity.py`: checks clips for gaps, freezes and A/V sync.
- `mmpsum.py`: summarizes a VMMap snapshot.

## Results

Windows: `%USERPROFILE%\revry-bench\results\` (`cs2-<date>.csv`, one folder per pass, `cs2status.txt`, `edge-*.txt`, `features.txt`, `uistart.txt`).
Linux: `~/revry-bench/results/` (same names).
