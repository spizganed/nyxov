# Benchmarks: method

How the numbers in the README and on the site are made, and what keeps the comparison fair.

## Why this setup

A recorder comparison is only fair when the recorder is the only thing that changes. So every run keeps the rest the same:

- **Same repeatable scene:** a benchmark map with a fixed camera path. Every run shows the same frames in the same order.
- **Same game, same settings:** Counter-Strike 2 at the same graphics settings and resolution in every run.
- **Same recorder settings:** Nyxov and OBS record with the same codec, quality, buffer length and container.
- **Same PC on both systems:** Windows and Linux run on the same hardware (dual boot), with the same game and map, so the two systems can be compared too.
- **Same clean state:** other apps and recorders closed, every recorder from a clean config, runs interleaved so drift hits all of them the same way.

## What is measured

Each recorder runs its replay buffer while a game runs. We measure what that costs the game and what the recorder uses itself:

- **FPS cost:** average FPS with the recorder, against the same game with no recorder.
- **1% low cost:** the same for the 1% low FPS (the frame rate of the slowest 1% of frames).
- **CPU:** CPU time of the recorder's processes during the measured part of the run, as a share of one core. 100% is one full core; the test CPU has 12 threads.
- **RAM:** the recorder's own memory at its peak during the run. Windows: private bytes. Linux: PSS (shared libraries counted once, split between users).
- **GPU and NVENC load:** sampled once per second with `nvidia-smi`. Reported when it differs between recorders.
- **Clip integrity:** every saved clip is checked for a keyframe start, frame gaps, audio and video start and length, and frozen frames.

## Test PC

- Ryzen 5 5600X, RTX 2060 6 GB, 16 GB RAM, one 1920x1080 165 Hz monitor (iiyama G-Master, SDR).
- Windows 11 and CachyOS (KDE Plasma 6, Wayland) on the same PC, dual boot.
- Discord, Spotify and other recorders are closed before a run. Steam stays open (CS2 needs it).

## The game: CS2 benchmark map

Counter-Strike 2 with the workshop map "CS2 FPS BENCHMARK DUST2" (id 3240880604):

- **Repeatable:** a fixed camera flythrough with smoke, fire and players. Every run shows the same scenes in the same order, with no bots or players that move differently each time.
- **Built-in result:** at the end CS2 prints the average FPS and the 1% low (`FPS: Avg=… P1=…`), so no overlay or injected tool runs inside the game.
- **Same on both systems:** CS2 runs natively on Windows and Linux, so the Windows and Linux numbers come from the same scene. That is the point of the comparison: Nyxov must be light on both.
- **Free and easy to repeat:** anyone with Steam can run the same map.
- **Load:** Medium settings, 1080p, uncapped FPS. The GPU runs at about 95% busy, as in a real match, so recorder GPU cost shows up as lost frames.

## Why not more games

Every game adds a lot of time for little new information:

- **A repeatable scene per game.** Most games have no benchmark mode. A fair run then needs a scripted route or input playback, and online games change maps and patches often.
- **Two systems per game.** Many games run only on Windows, or only through Proton on Linux, where the result also measures Proton.
- **Anti-cheat.** Kernel anti-cheat (for example Vanguard in Valorant) blocks automation and does not run on Linux at all.
- **Run count.** One fair round (no recorder, Nyxov, OBS, 3 times each, both systems) takes about 1.5 hours of an idle PC. Each extra game adds that again.

The recorder cost depends mostly on the capture path and the encoder, not on the game. One GPU-heavy game measured carefully on both systems says more than several games measured once. Earlier rounds used Valorant (Windows) and Deadlock (Linux); those numbers are kept in the README as an older round.

## Recorder settings

Nyxov and OBS Studio use the same video settings:

- HEVC on NVENC, constant QP 22, preset p5, 2 B-frames, 2 s keyframe interval, 60 FPS, full 1920x1080.
- 30 s replay buffer in memory.
- Opus audio, MKV files.
- Nyxov records separate audio tracks (all apps, microphone, each app with sound). OBS records 3 audio tracks.
- Both run in the tray with their windows closed. With the Nyxov window open on Windows, the UI adds about 120 MB of private memory (see "Other measurements").
- Capture: on Windows both use Windows.Graphics.Capture. On Linux both use the desktop's screen-sharing portal (PipeWire).

## How a round runs

1. Close Discord, Spotify and every recorder. On Linux a check confirms that no recorder process runs and no encoder session is open.
2. Run the passes in an interleaved, mirrored order, for example `none, nyxov, obs, obs, nyxov, none`. Slow drift (heat, background tasks) then hits every recorder the same way.
3. Each pass starts the recorder, waits for its buffer to run, launches CS2 straight into the map, and samples CPU, memory and GPU until CS2 prints its result.
4. After the result, the recorder saves a clip, then everything is closed.
5. Each recorder runs in its own clean config folder, so no user setting changes a run.

Checks that throw a pass out:

- **Focus:** if another window takes focus from CS2, the game slows down and the pass is wrong. The runner logs any focus change; such passes are removed. (In one round an OBS "Crash Detected" dialog did this; those passes are not in the results.)
- **No result:** a pass where CS2 prints no result is removed.
- **Wrong mode:** for debug variants the runner checks the recorder's log for the setting that was asked for.

## Numbers and noise

- Passes of the same recorder repeat within about ±1% average FPS. A difference under 1% is a tie.
- The 1% low is noisier than the average, more on Linux. Compare it only across several runs.
- Reported numbers are means of all valid passes in a round. The README lists the run count.

## Short windows for A/B tests

To compare Nyxov settings with each other, a faster method measures a fixed window of the flythrough: from 15 s after the map starts, for 45 s. PresentMon records every frame time in that window (avg FPS and the FPS at the 99th percentile frame time). Every pass measures the same part of the path, and CS2 closes after the window. The published tables use the full map run.

## Limits

- One PC, one NVIDIA GPU, one resolution. AMD and Intel GPUs and 1440p or 4K are not measured.
- One game.
- OBS Studio is the main comparison. Other recorders (Medal.tv, NVIDIA App, SteelSeries GG) were measured only in the older Valorant round.

## Scripts

The automation for both systems is in [tools/bench](../tools/bench/README.md): the CS2 runner, edge tests (resolution change, audio device swap, HDR, alt-tab), the feature test, the soak, the memory breakdown and the clip integrity check.

## Results

The charts are in the [README](../README.md#benchmarks) and on the [site](https://spizganed.github.io/nyxov/#benchmarks). The exact tables below are the source of truth.

### Windows 11 (CS2)

No recorder: 360.5 FPS, 1% low 163.4.

| Recorder | FPS cost | 1% low cost | CPU | RAM (private) |
| :--- | ---: | ---: | ---: | ---: |
| **Nyxov 0.2.0** (in the tray, 7 runs) | **-8.7%** | **-13.9%** | **4-5%** | **472 MB** |
| OBS Studio 33 (in the tray, 2 runs) | -9.2% | -13.8% | 12% | 544 MB |

### Linux (CachyOS, KDE Plasma 6 Wayland, CS2)

No recorder: 232.2 FPS, 1% low 99.6.

| Recorder | FPS cost | 1% low cost | CPU | RAM (PSS) |
| :--- | ---: | ---: | ---: | ---: |
| **Nyxov 0.2.0** (in the tray, 3 runs) | **-10.0%** | **-9.0%** | **5%** | **389 MB** |
| OBS Studio 33 (in the tray, 3 runs) | -15.0% | -13.5% | 46% | 590 MB |

On Windows both recorders capture through Windows.Graphics.Capture and encode on NVENC, so their FPS cost is the same; Nyxov uses less than half the CPU and less memory. On Linux both capture through the desktop's screen-sharing portal, which accounts for most of the cost there. Saving a clip in the middle of a run costs no measurable FPS (Windows, see "Other measurements"). A 2-hour run with a save every 10 minutes keeps memory flat (Windows).

### Other measurements

Numbers quoted in the FAQ, KNOWN_ISSUES and OPTIMIZATIONS, with their source. All on the test PC. Commit numbers come from the commit message.

| Claim | Number | Source |
| :--- | :--- | :--- |
| NVIDIA memory clock state with Nyxov (Linux, CS2, 130 s full run, 2 passes each, mirrored, `5bb82af`) | No recorder: P0, memory 7000 MHz, 235.0 / 235.3 FPS. Nyxov: the CUDA context drops the GPU to P2 (6801 MHz), 211.7 FPS (-9.9 %); `CUDA_DISABLE_PERF_BOOST=1` changes nothing (211.2). With the driver app profile `CudaNoStablePerfLimit` for `nyxov-daemon`: P0 at 7000 MHz, 215.1 FPS (-8.6 %) | 2026-12-21, `cs2-1221-1341.csv`, `cs2-1221-1357.csv` |
| Recording at 165 fps against 60 fps (Windows, CS2, 45 s window, 2 passes each, mirrored) | FPS cost -17.0 % against -8.0 % (214.3 / 237.5 against 258.1 without a recorder); 1% low 116.0 / 128.0 / 140.9; CPU 12.0 % against 4.6 % of one core; private memory 529 against 452 MB | 2026-12-19, `cs2-1219-1334.csv` |
| Window open (Windows, Nyxov 0.2.0, 5 opens) | +118 to 122 MB private, 89 to 93 MB working set; the process exits on close | 2026-12-19, `uistart.txt` |
| Save in the middle of a run (Windows, window method) | 237.2 FPS with 8 saves, 237.7 with 4: a tie | `cs2-1219-1334.csv` |
| 2-hour soak with a save every 10 min (Windows) | private memory 415 to 416 MB from start to end, clips pass the integrity check | 2026-12-19, `soak-120` |
| Wait up to 3 ms for the GPU (Linux, 20 s, 165 Hz screen) | 372 drops and 830 of 1200 unique frames before; 0 drops and 1196 of 1200 after | commit 3fcaeab |
| Frame pacer (Linux, 30 min soak, 165 Hz screen) | daemon CPU 2.4 % against 6.7 to 8.6 % before | commit c05f06a |
| X11 BGRA to NVENC, XDamage, shared frames (1080p60, moving window) | about 7 % CPU instead of 21 % | commit cb66de6 |
| NVENC `delay=0` | Windows: same FPS, 55 to 84 MB less private memory, video tail lag 50 to 17 ms. Linux: same FPS and CPU, tail lag 50 to 17 ms | commit 187e55e |
| Encoder probe cache (Windows) | about 450 ms of an 870 ms daemon start | commit 3ae62cb |
| Opus compression level 5 | 31 % less audio CPU on the CS2 bench | commit f9de0d9 |
| Fat LTO (Linux, 3 passes each, mirrored) | 205.8 against 205.2 fps, CPU 5.1 against 5.3 % (a tie); UI 79.6 to 54.6 MB, daemon 19.7 to 12.0 MB | commit 56c8b67 |
| NV12 frames against RGB frames for NVENC (Linux, CS2, 130 s full run, 3 passes each) | VRAM of the recorder 124 against 148 MiB. FPS 214.6 against 213.7, 1% low 91.3 against 88.7: a tie. CPU 5.1 against 5.2 % of a core | 2026-12-22, `cs2-1222-0028` |
| VRAM per process (Linux, RTX 2060, desktop at 1080p60, `nvidia-smi`, one run each) | Nyxov recorder 124 MiB, the same after 10 saves; GPU Screen Recorder 135 MiB; OBS in the tray 284 MiB. Nyxov window: 224 MiB with the library open, 269 MiB while a clip plays | 2026-12-22 |
| CPU encoder (`libx264`) against NVENC (Linux, CS2, 2 passes each, mirrored) | FPS cost -5.6 % against -9.1 % (221.7 / 213.5 against 234.8 without a recorder); 1% low 94.7 / 88.9 / 96.6; CPU 93 % against 5 % of one core. The GPU runs at 96 to 97 % in every pass, so NVENC competes with the game for it | 2026-12-21, `cs2-1221-1832.csv` |
| Windows FFmpeg bundle size | 24 MB | commit 035f034 |
| GPU scaling in the player: colours against swscale | PSNR 50 dB (the later CUDA to Vulkan path: 69.5 dB) | commits a3cc0cf, bfaff68 |
| Zero-copy D3D11 frames to NVENC (Windows) | all earlier drops were `channel_full`; no drop count after the change | commit 9b503a6 |

WGC against DXGI (Windows, CS2, 2 mirrored passes, 2026-12-19): 328.3 / 328.4 FPS with WGC, 303.2 / 302.5 with DXGI, 359.4 / 358.9 without a recorder, so -8.6 % against -15.7 %.

Not measured: the zero-copy Linux path as a separate A/B run, the startup gain of our FFmpeg, average clip size, and the replay buffer idle cost on KDE (KWin CPU 15 % with the daemon on is in the UI table above; the 3 % with it off and the 7 W were one run and the raw data was not kept).

### Older round (v0.1.0, Windows 11, Valorant)

Valorant Practice Range with some background apps open, no recorder: 463 FPS. These are the only numbers for these apps so far. Game Bar was not measured: its background recording never started with Valorant.

| Recorder | FPS cost | 1% low cost | CPU | RAM |
| :--- | ---: | ---: | ---: | ---: |
| Medal.tv (HEVC, 25 Mb/s) | -5.9% | -9.5% | 27% | 1525 MB |
| NVIDIA App (H.264) | -6.7% | -8.9% | 6% | 892 MB |
| OBS Studio 33 (window open) | -10.9% | -15.7% | 20% | 495 MB |
| SteelSeries GG Moments (H.264) | -18.2% | -27.7% | 12% | 1897 MB |

### Clip library at scale (Linux)

2026-12-21, same PC, `nyxov-ui --bench-library <dir>` (scripts in `tools/bench/linux/libstress/`). Libraries of 1,000, 5,000 and 20,000 clips (btrfs reflinks of 3 real clips, dates spread over a year, a third in game folders). The bench loads the library, waits for every thumbnail, scrolls the whole grid, then filters. One run per cell. VRAM is the UI's own, from `nvidia-smi`.

| Clips | All thumbnails, cached (before -> after) | All thumbnails, first run | Filter | UI memory after a full scroll (before -> after) | UI VRAM |
|---|---|---|---|---|---|
| 1,000 | 115 -> 94 ms | 17 s | 7 ms | 586 MB -> not run | 147 MiB |
| 5,000 | 922 -> 171 ms | 84 s | 8 ms | 1,856 -> 385 MB | 147 MiB |
| 20,000 | 11.2 s -> 0.58 s | 5.8 min | 14 -> 8 ms | 6,624 -> 428 MB | 147 MiB |

"Before" is `f5da755`, "after" is `d09d079` (an O(N^2) check removed, time-based refresh, cached search keys, decoded thumbnails capped at 300). The first run is bound by FFmpeg decoding one frame per clip. Later work (commits 3a2c928 and 3b13feb) brought it from 84-104 s to 50 s with 5,000 clips, and from 5.8 to 3.4 min with 20,000 (2026-12-22, one run each, UI memory after a full scroll 453 and 357 MB). A jump to the middle of 5,000 clips while they load shows its thumbnails after 0.16 s (13 cards in view); before, the cards in view lost their place in the queue and waited 24 s. The worst scroll frame stays at 13 to 24 ms at every size (165 Hz screen, one run each).

### UI window cost (Linux)

2026-12-19, CachyOS, KDE Plasma Wayland, RTX 2060 (driver 620), FFmpeg 9.1 bundle. The library shows 3 clips and nobody touches it. Each state is 30 s of `nvidia-smi` samples every 0.5 s, plus CPU time from `/proc`. The baseline already includes a running replay buffer.

| State | GPU | Power | GPU clock | UI CPU | KWin CPU |
| :--- | ---: | ---: | ---: | ---: | ---: |
| No UI | 38.4 % | 42.8 W | 1467 MHz | - | 15 % |
| UI focused | 38.6 % | 42.8 W | 1464 MHz | < 1 % | 16 % |
| UI behind another window | 38.5 % | 42.9 W | 1465 MHz | < 1 % | 16 % |
| UI minimized | 38.6 % | 42.7 W | 1466 MHz | < 1 % | 15 % |

An idle window costs no measurable GPU or CPU, in focus or not. Playback and scrolling are not measured yet. Windows is not measured yet.

### Player cost (Linux)

2026-12-20, same PC, replay buffer off. 60 s clips at 60 fps: H.264 1080p 20 Mbit/s and HEVC 1440p 30 Mbit/s, decoded with NVDEC. CPU is % of one core of the Ryzen 5 5600X (`--bench` of `nyxov-ui`, 45 s). mpv 0.41 with `--hwdec=auto` is the reference.

| Case | Nyxov CPU | mpv CPU | Nyxov power | mpv power | Drops |
| :--- | ---: | ---: | ---: | ---: | ---: |
| 1080p H.264, window | 6.5 % | 3 % | 42.4 W | 43.4 W | 1 of 2700 |
| 1080p H.264, full screen | 11.5 % | 3 % | 42.7 W | 42.9 W | 1 of 2700 |
| 1440p HEVC, window | 6.7 % | 3 % | 42.9 W | 43.5 W | 2 of 2700 |

Idle desktop: 35.6 W. How it got there, 1080p window: 30 % (whole window redrawn at the display rate, 165 Hz) → 21 % (redraw when the next frame is due) → 12.7 % (scale and convert to BGRA on the GPU with `scale_cuda`, copy only the picture on screen) → 11.4 % (copy straight into the image buffer) → 7.7 % (per frame only the picture, timecode, played bar and playheads are built again; the rest of the editor comes from the last frame) → 6.5 % (the picture is one GPU texture written in place, not a new image per frame; 2026-12-20, A B B A against the build before: window 7.1 → 6.5 %, full screen 13.4 → 11.5 %, 1440p HEVC 7.8 → 6.7 %; power and drops unchanged, so the power column is from the run before). What is left: the copy of each picture to memory and its upload to the GPU.

Newest run (2026-12-22, KDE Plasma Wayland, driver 620, order before / after / mpv / mpv / after / before, 8 s per state, sound on for both, the same picture size, both decode with NVDEC). CPU is the run time of all threads in % of one core. VRAM is per process from `nvidia-smi`, RAM is PSS. "Before" is `9f7e6bc`, "after" adds one draw per frame, a small CUDA stack and an audio mixer that sleeps.

| State | CPU before / after / mpv | VRAM (MiB) before / after / mpv | RAM (MiB) after / mpv |
|---|---|---|---|
| 1080p60 H.264, window | 4.9 / 4.5 / 3.3 % | 255 / 225 / 375 | 347 / 435 |
| 1080p60 H.264, full screen | 3.8 / 3.7 / 3.1 % | 312 / 282 / 418 | 360 / 436 |
| 1440p60 HEVC, window | 7.3 / 4.6 / 3.6 % | 331 / 301 / 528 | 345 / 467 |
| 1440p60 HEVC, full screen | 5.5 / 3.8 / 3.6 % | 462 / 432 / 584 | 356 / 467 |
| Paused | 0.2 / 0.2 / 0.1 % | 255 / 225 / 380 | 345 / 436 |

GPU load and power are the same as mpv within 0.5 W, except 1440p60 HEVC in full screen (45.2 against 43.1 W). Single readings: after 30 s of pause Nyxov lets go of the decoder (78 MiB VRAM, 34.5 W instead of 39.3 W), and a closed clip leaves 78 MiB instead of 163 MiB. The first seek after such a pause takes about 0.3 s.

GPU-to-GPU video (2026-12-20, A B B A, 2 passes each, headless sway 1920x1080@60, `--bench` 45 s CPU): NVDEC frames go from CUDA into a Vulkan buffer that GPUI copies into the texture, with no copy through memory. 1080p window 7.4 → 5.0 %, 1080p full screen 13.5 → 4.9 %, 1440p HEVC window 7.6 → 5.3 %, 1440p HEVC full screen 13.7 → 5.1 %. The cost no longer grows with the picture size. Colours match the CPU path (PSNR 69.5 dB). VA-API (AMD, Intel) still copies through memory.

gpui-fast PRs #269 and #270 on top (2026-12-20, A B B A, 2 passes each, `--bench` CPU): 1080p window 7.0 vs 7.0 %, full screen 13.6 vs 13.6 %, 1440p HEVC 7.6 vs 7.5 %. A tie, so Nyxov does not carry them. This run had the replay buffer on, so its absolute numbers sit above the table.

Library with 200 clips: list after 0.84 s, visible thumbnails after 1.0 s, all after 3.1 s. Memory 362 MB with 200 clips, 198 MB with 3. Moving the window costs the UI nothing (the compositor moves it). A window resized 85 times a second costs 33 % of a core while it resizes.

### Player cost (Windows)

2026-12-20, same PC, Windows 11, the daemon of the same build recording in the background. Real 1080p60 game clips (H.264 76 s, HEVC 30 s), picture 942x530 in a window. CPU is % of one core (`--bench` of `nyxov-ui`, 45 s and 25 s, 2 passes each).

| Case | NVDEC | CPU decode |
| :--- | ---: | ---: |
| 1080p H.264, window | 11 to 13 % | 62 to 71 % |
| 1080p HEVC, window | 8 to 15 % | 86 to 97 % |

In this run every mode showed about 52 of 60 fps; on Linux it was 1 lost frame of 2700. One cause was the playback clock, which followed the audio in steps (fixed in f7b972a). Since commit 60daeb9 D3D11VA pictures stay on the graphics card: about 10.1 % of a core at 58.5 fps once warm, no CPU gain over NVDEC with a copy. The FFmpeg filter `scale_d3d11` is not used: on this NVIDIA driver it cannot create its output textures (E_INVALIDARG).

### Clip quality vs size (NVENC HEVC, Linux)

2026-12-20, RTX 2060 (Turing NVENC, driver 620.85.02), ffmpeg 9.1 with the daemon's NVENC options (p5, constant QP, spatial and temporal AQ, 2 B-frames, 2 s keyframes). 20 s of 1080p60 per clip, decoded YouTube sources (so absolute sizes run high). VMAF 3.2.0 default model; "worst 1 %" is the mean VMAF of the worst 1 % of frames. Pass line: VMAF ≥ 95 and worst 1 % ≥ 90.

| Clip | QP 22: MB/min · VMAF · worst 1 % | QP 20: MB/min · VMAF · worst 1 % |
| :--- | ---: | ---: |
| Steep (snow, fast) | 101 · 95.7 · 88.5 | 126 · 96.6 · 91.3 |
| Fireworks (simulation) | 133 · 93.3 · 86.6 | 164 · 95.0 · 90.9 |
| Rocket League (boost trails) | 181 · 99.9 · 95.7 | 227 · 99.9 · 97.2 |
| Foliage, moving camera | 137 · 96.7 · 92.1 | 175 · 98.2 · 93.4 |
| Counter-Strike 2 | 112 · 98.7 · 94.3 | 141 · 99.3 · 95.7 |
| Alan Wake 2 (dark) | 17 · 95.7 · 91.4 | 22 · 96.1 · 92.6 |

QP 22 misses on fireworks and fast snow; QP 20 passes on all six, at 20-30 % more size, so the NVIDIA profiles default to QP 20. Preset p7 is within 0.2 VMAF and 1-3 % size of p5 (not worth it). H.264 at equal quality is about the same size as HEVC on this encoder. Opus: 128 kbit/s per track kept (music and game audio need 96-128, speech is fine at 96; sizes only, no listening test).
