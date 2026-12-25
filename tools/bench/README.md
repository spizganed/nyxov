# Nyxov benchmark scripts

Scripts behind [docs/BENCHMARKS.md](../../docs/BENCHMARKS.md). That file explains the method and the fairness rules. This folder lets you rerun the passes on your own PC.

## Prerequisites

- Steam, Counter-Strike 2, and the workshop map 3240880604 (subscribed).
- FFmpeg in `PATH` (Windows: or `C:\ffmpeg\bin`).
- Python 3 for `common/integrity.py`.
- Windows window mode: PresentMon at `nyxov-bench\tools\PresentMon.exe`.
- Windows audio tests: the AudioDeviceCmdlets PowerShell module.
- OBS passes: OBS 33. On Windows, run `obs-setup.ps1` to match OBS to Nyxov's settings (it edits the default "Untitled" profile and scene collection). On Linux, create a profile and a scene collection both named "Bench".
- Linux: KDE Wayland session, `nvidia-smi`, `mpv`, `jq`, `ydotool`, `xdotool`, `pactl`, `kscreen-doctor`.

CS2 settings: `linux/cs2_video.txt` is the video config used for every pass. Copy it to `userdata/<your steam id>/730/local/cfg/cs2_video.txt` inside your Steam folder. Find the folder with a glob, for example `Get-ChildItem "${env:ProgramFiles(x86)}\Steam\userdata\*\730\local\cfg"` on Windows or `ls ~/.local/share/Steam/userdata/*/730/local/cfg` on Linux.

## Windows

1. Create `%USERPROFILE%\nyxov-bench`. Copy everything from `windows\` and `common\integrity.py` into it.
2. Put the Nyxov binaries (`nyxov.exe`, `nyxov-daemon.exe`, `nyxov-ui.exe`) in `nyxov-bench\bin`.
3. Edit `bench-config.toml` if you want other Nyxov settings. The scripts set `save_dir` themselves.
4. If Steam is not in the default folder, change `$G` at the top of `cs2win.ps1`. The default is `C:\Program Files (x86)\Steam\steamapps\common\Counter-Strike Global Offensive`.
5. Run `setup-tasks.ps1` once from a normal PowerShell. It registers the scheduled tasks.

Run a round:

1. Write the pass order into `nyxov-bench\cs2order`, for example `none nyxov obs obs nyxov none`.
2. Start the task: `Start-ScheduledTask cs2bench`.
3. Watch `nyxov-bench\results\cs2status.txt`.

Optional window mode: write `<start seconds> <length seconds>` (and `full` to keep the run to the end) into `nyxov-bench\cs2window`. PresentMon records frame times for that piece of the flythrough.

A running task ignores `Start-ScheduledTask`. Stop it first. `Stop-ScheduledTask` does not kill child processes: kill the script's `powershell`, `cs2`, `nyxov-daemon` and `obs64` before a restart.

## Linux

1. Create `~/nyxov-bench/scripts`. Copy everything from `linux/` and `common/integrity.py` into it.
2. Put `nyxov` and `nyxov-daemon` (and `nyxov-ui` for `features.sh`) in `~/nyxov-bench/bin`.
3. Put a Nyxov config in `~/nyxov-bench/nyxov-cfg/nyxov/config.toml`. The scripts set `save_dir` themselves.
4. Start Steam. The scripts expect it in `~/.local/share/Steam`, so CS2 is in `~/.local/share/Steam/steamapps/common/Counter-Strike Global Offensive`.
5. Run a round: `~/nyxov-bench/scripts/cs2bench.sh none nyxov obs obs nyxov none`. Without arguments it runs that order.

`cs2bench.sh` needs passwordless `sudo` for `cpupower`, `nvidia-smi -pm` and `ydotoold`. It runs without them, with less stable clocks.

## What each script does

Windows (`windows/`):

- `cs2win.ps1`: CS2 map pass per item in `cs2order` (`none`, `nyxov`, `obs`, or a Nyxov variant); records CPU, memory, GPU and FPS to a CSV.
- `edge.ps1`: edge cases `res`, `audio` and `state` (resolution change, audio device swap) with a clip check.
- `features.ps1`: every CLI command and hotkey; writes PASS/FAIL lines.
- `soakwin.ps1`: 2 hour soak with periodic saves and an integrity check.
- `memwin.ps1`: memory breakdown per config (VMMap snapshots).
- `uistart.ps1`: UI start time and RAM, installed build against the new build.
- `pm.ps1`: elevated PresentMon capture for window mode.
- `shot.ps1`: screenshot of the primary screen.
- `hdrapi.ps1`: reads HDR state, or turns HDR off (`off`).
- `obs-setup.ps1`: configures OBS to match Nyxov (30 s replay buffer, H.264 NVENC at 25 Mbit/s, preset p3, Opus). OBS 33 reads the preset from `preset`, not `preset2` any more: check the settings in its log.
- `setup-tasks.ps1`: registers the scheduled tasks.
- `bench-config.toml`: Nyxov config used by all passes.

Linux (`linux/`):

- `cs2bench.sh`: runs a list of passes, cleans up before and after.
- `cs2run.py`: one CS2 pass (`none`, `nyxov` or `obs`).
- `cs2-launch.sh`: starts CS2 without the Steam launch flow.
- `edge.sh`, `features.sh`, `soak.sh`, `memlinux.sh`: same tests as the Windows scripts.
- `env.sh`, `guard.sh`: session environment, and a check that no other recorder runs.

Common (`common/`):

- `integrity.py`: checks clips for gaps, freezes and A/V sync.
- `mmpsum.py`: summarizes a VMMap snapshot.

## Results

Windows: `%USERPROFILE%\nyxov-bench\results\` (`cs2-<date>.csv`, one folder per pass, `cs2status.txt`, `edge-*.txt`, `features.txt`, `uistart.txt`).
Linux: `~/nyxov-bench/results/` (same names).
