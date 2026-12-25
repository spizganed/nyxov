# Benchmarks

What Nyxov costs your game, next to other recorders on the same PC. Results first, then how I measure.

What I did to get here: [OPTIMIZATIONS.md](OPTIMIZATIONS.md). The scripts: [tools/bench](../tools/bench/README.md). Charts: [README](../README.md#benchmarks) and the [site](https://spizganed.github.io/nyxov/#benchmarks). The tables on this page are the source of truth.

**In short**, with Counter-Strike 2 on one PC with an RTX 2060:

- **Windows 11:** Nyxov costs 8.7% FPS, OBS Studio 9.2%. That is a tie. Nyxov uses less than half the CPU and less memory.
- **Linux (KDE Plasma, Wayland):** GPU Screen Recorder costs 3.8% FPS, Nyxov 5.6%, OBS Studio 12.6%. Nyxov uses the least CPU and video memory: 4% of one core, GPU Screen Recorder 8%, OBS 39%.
- **Five recorders on Windows, same bit rate:** in the tray Nyxov, OBS and the NVIDIA App cost about the same FPS (7 to 8%), Medal 13.6%. Nyxov uses the least CPU, memory and video memory of all.
- AMD and Intel GPUs are (not measured yet).

Jump to: [results](#results), [method](#method), [limits](#limits), [other measurements](#other-measurements), [player on Linux](#player-cost-linux), [player on Windows](#player-cost-windows), [open window](#ui-window-cost-linux), [big libraries](#clip-library-at-scale-linux), [clip quality](#clip-quality-and-size-nvenc-hevc-linux).

## Results

Every recorder runs its replay buffer in the tray. CPU is a share of one core. Lower cost is better.

### Windows 11 (CS2)

No recorder: 360.5 FPS, 1% low 163.4.

| Recorder | Runs | FPS cost | 1% low cost | CPU | RAM (private) |
| :--- | ---: | ---: | ---: | ---: | ---: |
| **Nyxov 0.2.0** | 7 | -8.7% | -13.9% | 4-5% | 472 MB |
| OBS Studio 33 | 2 | -9.2% | -13.8% | 12% | 544 MB |

Both capture through Windows.Graphics.Capture and encode on NVENC, so their FPS cost is the same.

### Five recorders (Windows 11, CS2)

2026-12-22, a pre-release build of Nyxov 0.3. Every app records 1080p at 60 FPS with a 30 s buffer, at 25 Mbit/s where it lets you choose. 3 passes each, in mixed order. No recorder: 278.8 FPS, 1% low 160.8 (tray part of the flight).

With the window closed, the app in the tray:

| Recorder | FPS cost | 1% low cost | CPU | RAM (private) | Video memory | Processes | Internet addresses |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Nyxov 0.3 pre-release** | -8.0% | -13.3% | 5% | 364 MB | 144 MB | 1 | 0 |
| OBS Studio 33.0.3 | -8.3% | -14.4% | 11% | 488 MB | 217 MB | 1 | 1 |
| NVIDIA App 11.0.9 | -7.1% | -10.4% | 9% | 679 MB | 602 MB | 12 | 6 |
| SteelSeries GG 125 | -8% to -14% | -14.4% | 11% | 1213 MB | 263 MB | 7 | 7 |
| Medal 2651.753 | -13.6% | -15.4% | 20% | 1165 MB | 264 MB | 8 | 81 |

With the window open:

| Recorder | FPS cost | CPU | RAM (private) | Video memory | Processes |
| :--- | ---: | ---: | ---: | ---: | ---: |
| **Nyxov 0.3 pre-release** | -7.5% | 4% | 434 MB | 172 MB | 2 |
| OBS Studio 33.0.3 | -9.9% | 14% | 488 MB | 217 MB | 1 |
| NVIDIA App 11.0.9 | -7.6% | 13% | 1035 MB | 683 MB | 16 |
| SteelSeries GG 125 | -7% to -12% | 17% | 1790 MB | 368 MB | 15 |
| Medal 2651.753 | -13.8% | 52% | 1163 MB | 278 MB | 8 |

What the clips were:

| Recorder | Codec | Bit rate of the clips | Lost frames |
| :--- | :--- | ---: | ---: |
| **Nyxov** | HEVC, 2 B-frames | 25 Mbit/s | 0 |
| OBS Studio | HEVC, 2 B-frames | 25 Mbit/s | 2 in one of 3 clips |
| NVIDIA App | H.264 (no choice on this card) | 27 Mbit/s | 0 |
| SteelSeries GG | H.264 (no choice) | 21 Mbit/s ("Medium", the nearest step) | 0 |
| Medal | HEVC | 26 Mbit/s | 0 |

- **FPS:** Nyxov and OBS are a tie. The NVIDIA App is about 1% ahead of both, with the older H.264 codec.
- **GG has two speeds.** Some passes cost about 8%, others 14%, with the same settings. I do not know why, so the table has the range. Its numbers come from an extra round on the same day.
- **Power and heat:** no difference that I can measure. The card runs at its power limit in this game, so recording costs frames, not watts. The whole PC (CPU and graphics card) stayed within 3 W of the run without a recorder.
- **Disk:** while it records in the tray, the NVIDIA App writes about 190 MB per minute. The others write next to nothing until you save.
- **Internet addresses** are the different addresses outside the home network that the app had connections to during a pass.

### Linux (CS2)

2026-12-23, CachyOS, KDE Plasma 6 on Wayland, Nyxov 0.3.0. No recorder: 226.9 FPS, 1% low 97.3. 3 passes each, 30 s of the flight, all in the tray: 1080p60, HEVC, constant QP 22, preset p5, 2 B-frames, 30 s replay, 3 audio tracks. Source: `cs2-1223-0230.csv`. Two of the OBS passes come from a second round 10 minutes later and are compared with the runs without a recorder of that round (231.0 FPS, `cs2-1223-0240.csv`).

| Recorder | FPS cost | 1% low | CPU | RAM (PSS) | Video memory | Processes |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| GPU Screen Recorder 6.2.3 | -3.8% | 93.9 | 8% | 329 MB | 169 MB | 2 |
| **Nyxov 0.3.0** | -5.6% | 91.2 | 4% | 365 MB | 120 MB | 1 |
| OBS Studio 33 | -12.6% | 87.5 | 39% | 503 MB | 284 MB | 1 |

- **Memory** comes from a round with 60 s of the flight the same night, when every replay was full (`cs2-1223-0213.csv`). Its FPS are not used: the runs without a recorder went from 206 to 225 FPS.
- KDE's Night Light was paused for all runs.
- **Left out:** the first run without a recorder of each round (214.6 and 216.2 FPS, the game was still warming up), and a fourth Nyxov pass in the second round (-5.8%).
- Lost frames were not counted in this round.
- **GPU Screen Recorder is ahead in FPS.** It reads the picture from the kernel, with a helper that has the right to read the whole screen (`cap_sys_admin`). Nyxov and OBS ask the desktop for it, through the screen-sharing portal. That explains only a part of the gap: taking the frames from KDE alone costs 1.6% ([capture and encode](#capture-and-encode)).
- **The same program through the portal** cost 8.7%, against 4.6% through the kernel and 6.8% for a pre-release of Nyxov 0.3 (2026-12-22, 3 passes each, no recorder: 227.5 FPS, `cs2-1222-1647.csv`).
- With its own default settings GPU Screen Recorder cost the same on 2026-12-22 (-4.8% against -4.7%) and used less video memory (133 MB).
- The 1% low of the runs without a recorder differs by several FPS from run to run, so the 1% low differences in this table are noise.
- **Earlier rounds:** 2026-12-22 (`cs2-1222-1545.csv`): GPU Screen Recorder 4.7%, a pre-release of Nyxov 0.3 6.9%, OBS 14.8%. 2026-12-19: Nyxov 0.2.0 10.0%, OBS 15.0%. The [copy engine and adaptive quantization](#capture-and-encode) made most of the difference for Nyxov.

### Saving and long runs (Windows)

Saving a clip in the middle of a run costs no measurable FPS. A 2-hour run with a save every 10 minutes keeps memory flat. The numbers are under [other measurements](#saving-memory-and-size).

### Older round (Valorant, Windows 11, Nyxov 0.1.0)

Practice Range, with some background apps open and each app at its own settings. No recorder: 463 FPS. The [newer round](#five-recorders-windows-11-cs2) is the better comparison.

| Recorder | FPS cost | 1% low cost | CPU | RAM |
| :--- | ---: | ---: | ---: | ---: |
| Medal.tv (HEVC, 25 Mb/s) | -5.9% | -9.5% | 27% | 1525 MB |
| NVIDIA App (H.264) | -6.7% | -8.9% | 6% | 892 MB |
| OBS Studio 33 (window open) | -10.9% | -15.7% | 20% | 495 MB |
| SteelSeries GG Moments (H.264) | -18.2% | -27.7% | 12% | 1897 MB |

Game Bar was not measured: its background recording never started with Valorant.

## Method

A comparison is only fair when the recorder is the only thing that changes. So every run keeps the rest the same: scene, game settings, recorder settings, PC, and a clean start.

### Test PC

- Ryzen 5 5600X (12 threads), RTX 2060 6 GB, 16 GB RAM.
- One 1920x1080 165 Hz monitor (iiyama G-Master, SDR).
- Windows 11 and CachyOS (KDE Plasma 6, Wayland), dual boot. Both systems run on the same hardware, so you can compare them too.

### The game

Counter-Strike 2 with the workshop map "CS2 FPS BENCHMARK DUST2" (id 3240880604). Medium settings, 1080p, uncapped FPS.

- **Repeatable.** A fixed camera flies through smoke, fire and players. Every run shows the same scenes in the same order.
- **It measures itself.** At the end CS2 prints the average FPS and the 1% low (`FPS: Avg=… P1=…`). No overlay or injected tool runs in the game.
- **Native on both systems.** The Windows and Linux numbers come from the same scene.
- **Easy to repeat.** Anyone with Steam can run the map for free.
- **Heavy on the GPU.** It runs at about 95% busy, as in a real match, so GPU cost shows up as lost frames.

### Recorder settings

Nyxov, OBS Studio and GPU Screen Recorder use the same settings:

- HEVC on NVENC, constant QP 22, preset p5, 2 B-frames, 2 s keyframe interval, 60 FPS, full 1920x1080.
- 30 s replay buffer in memory.
- Opus audio, MKV files.
- Capture through Windows.Graphics.Capture on Windows and the screen-sharing portal (PipeWire) on Linux. GPU Screen Recorder reads the screen from the kernel.
- Windows closed, running in the tray.

One difference: Nyxov records separate audio tracks (all apps, microphone, each app with sound), OBS and GPU Screen Recorder record 3 audio tracks.

The round with [five recorders](#five-recorders-windows-11-cs2) uses a constant 25 Mbit/s instead, because most of these apps have only a bit rate. Constant QP is also not the same in both apps: at "22", OBS gives every frame QP 22, and FFmpeg (Nyxov) gives B-frames about QP 29. In one test flight that was 46 Mbit/s for OBS and 30 for Nyxov.

### What I measure

| Number | Meaning |
| :--- | :--- |
| FPS cost | average FPS with the recorder, against the same game without one |
| 1% low cost | the same for the 1% low (the frame rate of the slowest 1% of frames) |
| CPU | CPU time of the recorder's processes during the run. 100% is one full core. |
| RAM | the recorder's own memory at its peak. Windows: private bytes. Linux: PSS (shared libraries counted once, split between users). |
| GPU and NVENC load | sampled once per second with `nvidia-smi`, reported when it differs between recorders |
| Clip integrity | every saved clip is checked for a keyframe start, frame gaps, audio and video start and length, and frozen frames |

### How a round runs

1. Close Discord, Spotify and every recorder. Steam stays open, because CS2 needs it. On Linux a check confirms that no recorder runs and no encoder session is open.
2. Run the passes in a mirrored order, for example `none, nyxov, obs, obs, nyxov, none`. Slow drift (heat, background tasks) then hits every recorder the same way.
3. Each pass starts the recorder from its own clean config folder, waits for its buffer to run and launches CS2 straight into the map. It samples CPU, memory and GPU until CS2 prints its result.
4. The recorder saves a clip, then everything is closed.

I throw a pass out when:

- **CS2 lost focus.** The game slows down then. The runner logs every focus change. In one round an OBS "Crash Detected" dialog did this; those passes are not in the results.
- **CS2 printed no result.**
- **The recorder ran in the wrong mode.** For debug variants the runner checks the log for the setting I asked for.

### Noise

- Passes of the same recorder repeat within about ±1% average FPS. A difference under 1% is a tie.
- The 1% low is noisier, more so on Linux. Compare it only across several runs.
- The numbers are means of all valid passes in a round.

### Short windows for A/B tests

To compare Nyxov settings with each other I use a faster method. It measures a fixed window of the same flight: from 15 s after the map starts, for 45 s. PresentMon records every frame time in it (average FPS, and the FPS at the 99th percentile frame time). CS2 closes after the window.

The round with [five recorders](#five-recorders-windows-11-cs2) measures two windows of 30 s in one flight: from 5 s with the window of the app open, then from 43 s with it closed. A pass counts only when CS2 kept the focus, the encoder ran and the app saved a clip. One pass at the start warms up the PC and does not count.

The other tables under [Results](#results) use the full map run.

## Limits

- One PC, one NVIDIA GPU, one resolution. AMD and Intel GPUs, 1440p and 4K are not measured.
- One game. The older rounds used Valorant (Windows) and Deadlock (Linux).
- OBS Studio is the main comparison. The NVIDIA App, Medal and SteelSeries GG were measured on Windows only, where they run.

Why not more games? The cost depends mostly on the capture path and the encoder, not on the game. One GPU-heavy game measured carefully on both systems says more than several games measured once. And each game adds a lot of time:

- Most games have no benchmark mode. A fair run needs a scripted route or input playback, and online games change maps and patches often.
- Many games run only on Windows, or on Linux only through Proton. The result then also measures Proton.
- Kernel anti-cheat (for example Vanguard in Valorant) blocks automation and does not run on Linux at all.
- One fair round (no recorder, Nyxov, OBS, 3 times each, both systems) takes about 1.5 hours of an idle PC.

## Scripts

[tools/bench](../tools/bench/README.md) holds the automation for both systems: the CS2 runner, edge tests (resolution change, audio device swap, HDR, alt-tab), the feature test, the soak, the memory breakdown and the clip integrity check.

## Other measurements

The numbers behind the FAQ, KNOWN_ISSUES and OPTIMIZATIONS. All on the test PC. "Mirrored" means the pass order runs forward, then backward. Numbers with a commit come from its message.

### FPS cost of one choice

CS2, 2 passes each, mirrored. FPS cost is against no recorder. CPU is a share of one core.

| Choice | A | B | No recorder | Source |
| :--- | :--- | :--- | :--- | :--- |
| 165 fps (A) against 60 fps (B), Windows, 45 s window | 214.3 FPS (-17.0 %), 1% low 116.0, CPU 12.0 %, 529 MB private | 237.5 FPS (-8.0 %), 1% low 128.0, CPU 4.6 %, 452 MB private | 258.1 FPS, 1% low 140.9 | 2026-12-19, `cs2-1219-1334.csv` |
| CPU encoder `libx264` (A) against NVENC (B), Linux | 221.7 FPS (-5.6 %), 1% low 94.7, CPU 93 % | 213.5 FPS (-9.1 %), 1% low 88.9, CPU 5 % | 234.8 FPS, 1% low 96.6 | 2026-12-21, `cs2-1221-1832.csv` |
| Capture with WGC (A) against DXGI (B), Windows | 328.3 / 328.4 FPS (-8.6 %) | 303.2 / 302.5 FPS (-15.7 %) | 359.4 / 358.9 FPS | 2026-12-19 |

In the `libx264` test the GPU runs at 96 to 97 % in every pass, so NVENC competes with the game for it.

### NVIDIA memory clock (Linux)

Recording uses CUDA, and that makes the driver lower the memory clock. A driver app profile for `nyxov-daemon` (`CudaNoStablePerfLimit`) stops that. CS2, 130 s full run, 2 passes each, mirrored, `5bb82af`.

| State | GPU state | Memory clock | FPS |
| :--- | :--- | ---: | ---: |
| No recorder | P0 | 7000 MHz | 235.0 / 235.3 |
| Nyxov without the profile | P2 | 6801 MHz | 211.7 (-9.9 %) |
| Nyxov with `CUDA_DISABLE_PERF_BOOST=1` | no change | no change | 211.2 |
| Nyxov with the app profile | P0 | 7000 MHz | 215.1 (-8.6 %) |

Source: 2026-12-21, `cs2-1221-1341.csv`, `cs2-1221-1357.csv`.

### Capture and encode

| What | Result | Source |
| :--- | :--- | :--- |
| Wait up to 3 ms for the GPU (Linux, 20 s, 165 Hz screen) | before: 372 drops, 830 of 1200 unique frames. After: 0 drops, 1196 of 1200 | commit 3fcaeab |
| Frame pacer (Linux, 30 min soak, 165 Hz screen) | daemon CPU 2.4 %, before 6.7 to 8.6 % | commit c05f06a |
| X11 BGRA to NVENC, XDamage, shared frames (1080p60, moving window) | about 7 % CPU, before 21 % | commit cb66de6 |
| NVENC `delay=0`, Windows | same FPS, 55 to 84 MB less private memory, video tail lag 50 to 17 ms | commit 187e55e |
| NVENC `delay=0`, Linux | same FPS and CPU, video tail lag 50 to 17 ms | commit 187e55e |
| Zero-copy D3D11 frames to NVENC (Windows) | all earlier drops were `channel_full`; no drop count after the change | commit 9b503a6 |
| NV12 against RGB frames for NVENC (Linux, CS2, 130 s full run, 3 passes each) | recorder VRAM 124 against 148 MiB. FPS 214.6 against 213.7, 1% low 91.3 against 88.7: a tie. CPU 5.1 against 5.2 % of a core | 2026-12-22, `cs2-1222-0028` |
| HEVC without B-frames against 2 B-frames (Windows, CS2, 25 Mbit/s CBR, 3 passes each) | FPS +1.0 % (259.1 against 256.6), VRAM 135 against 144 MiB, private memory 304 against 363 MB. H.264 +0.6 %, H.264 without B-frames +0.5 %, preset p3 -0.3 % (all within about 1 FPS of noise). Picture quality without B-frames not compared yet | 2026-12-22, `comp-1222/notes` |
| On-screen notes shown one after the other for 30 s (Windows, CS2, 3 passes each) | FPS 255.8 against 256.6 without notes, 1% low 138.6 against 145.6 (the other builds of the round without notes: 137.3 to 142.2). The game stays in independent flip for every frame | 2026-12-22, `comp-1222/notes` |
| NVENC adaptive quantization (spatial and temporal) off against on (Linux, CS2, 130 s full run, 3 passes each) | FPS 212.6 against 209.3 (-6.9 against -8.3 % of 228.3 without a recorder), recorder VRAM 120 against 124 MiB. Off is the default for RTX 20 and 30 | 2026-12-22, `cs2-1222-1545` |
| KDE's share of the cost (Linux, CS2, 130 s full run, 2 passes each): frames taken from the desktop and dropped, without conversion and encoder | FPS 225.1 against 228.7 without a recorder (-1.6 %). The full recorder in the same round: 212.1 (-7.3 %). So most of the cost is the conversion in Nyxov and the encoder | 2026-12-22, `cs2-1222-1734` |
| NVIDIA import: copy engine (Vulkan) against GL and CUDA (Linux, CS2, 30 s of the flight, 3 passes each) | FPS 206.3 against 201.8 (+2.2 %), every pass above every GL pass. Recorder CPU 3.8 against 4.3 % of a core, VRAM 125 against 120 MiB. No dropped frames. The passes without a recorder went from 207 to 215 FPS, so this round gives no exact cost | 2026-12-22, `cs2-1222-2328` |
| Direct capture (KMS) against the portal (Linux, CS2, 30 s of the flight, 2 passes each) | FPS 219.8 against 219.2 (-3.9 against -4.1 % of 228.6 without a recorder): a tie. Recorder CPU 4.6 against 3.8 % of a core, VRAM 123 against 125 MiB | 2026-12-23, `cs2-1223-0100` |
| GL import: wait for the GPU after the encoder got the frame, not before (same method, 2 passes each) | FPS 201.6 against 198.7 (+1.4 %) | 2026-12-22, `cs2-1222-1946` |
| The picture changes its size during the replay (1920x1080, 1280x960, back; KDE) | the clip keeps all 21.6 s, 0 decode errors | 2026-12-22, `sizechange.sh` |
| Adaptive quantization off, picture (HEVC p5, 6 clips of 20 s, bit rate for the same VMAF) | off needs less in all: CS2 -9 %, foliage -5 %, confetti -4 %, dark scene -34 %, skiing -13 %, fireworks -6 %. The darkest areas look slightly smoother, without blocks | 2026-12-22, `results-noaq.csv` |
| New NVIDIA defaults (H.264 on RTX 20 and 30, preset p3, quality target 22 with a limit) against 0.3.4 (HEVC, p5, QP 20) (Linux, CS2, 30 s of the flight, 2 passes each) | 120 fps: encoder load 20 against 37 %, FPS 217.3 against 211.2 (224.1 without a recorder), 30 s clip 99 against 143 MB. 60 fps: encoder 10 against 20 %, FPS 221.7 against 219.5 (within the noise), clip 74 against 103 MB | 2026-12-24, `cs2-1224-0418` |
| The same new defaults on Windows, then one copy of the picture less per frame, then fewer updates from Windows (CS2, 120 fps, 30 s of the flight, 2 passes each) | FPS cost against 229.9 without a recorder: 0.3.4 -12.5 %, new defaults -12.4 %, one copy less -11.6 %, fewer updates -10.0 %. Encoder load 38 % before, 20 % after. Repeated pictures 16.7, 14.9, 15.9 and 16.2 %. So on Windows the capture costs the FPS, not the encoder | 2026-12-24, `nv-1224-1042` |
| The same at 60 fps | FPS cost against 230.9: 0.3.4 -7.3 %, new defaults -7.8 %, one copy less -6.9 % (all close to the noise). Encoder load 21 % before, 10 % after | 2026-12-24, `nv-1224-1105` |
| NVENC reads the picture of Windows itself, no copy at all, against 0.3.5 (Windows, CS2, 30 s of the flight, 2 passes each) | **To be measured again:** the graphics card had a hardware fault that afternoon, and I did not log if it affected this round. FPS cost against 231.1 without a recorder: 120 fps -8.0 against -10.7 %, 60 fps -5.5 against -7.6 %. Private memory of the recorder 326 against 372 MB at 120 fps, video memory 183 against 162 MB. Repeated pictures the same (16.2 and 16.9 %), no gaps. Again at 120 fps with other apps closed, 5 passes each: 213.3 against 206.7 FPS, every pass above every old one. 1 frame in 100 is slower than 8.5 against 8.8 ms. 2 to 6 of 3,600 pictures were lost in 3 of 5 passes, and 2 in 1 of 5 with 0.3.5 | 2026-12-24, `nv-1224-1400`, `nv-1224-1423` |
| Where the FPS go on Windows (CS2, 120 fps, same method, one round) | **To be measured again:** the graphics card had a hardware fault that afternoon, and I did not log if it affected this round. Of -9.3 %: the encoder alone -4.5 % (capture closed), the capture of Windows and the encoder without our copy -6.8 %. A video processor that gives NVENC NV12 instead of RGB gains nothing (-11.0 against -11.0 %, `nv-1224-1342`) | 2026-12-24, `nv-1224-1320` |
| Encoder probe cache (Windows) | saves about 450 ms of an 870 ms daemon start | commit 3ae62cb |
| Opus compression level 5 | 31 % less audio CPU on the CS2 bench | commit f9de0d9 |

### Saving, memory and size

| What | Result | Source |
| :--- | :--- | :--- |
| Save in the middle of a run (Windows, window method) | 237.2 FPS with 8 saves, 237.7 with 4: a tie | `cs2-1219-1334.csv` |
| 2-hour soak, a save every 10 min (Windows) | private memory 415 to 416 MB from start to end, clips pass the integrity check | 2026-12-19, `soak-120` |
| Nyxov window open (Windows, 0.2.0, 5 opens) | +118 to 122 MB private, 89 to 93 MB working set; the process exits on close | 2026-12-19, `uistart.txt` |
| Fat LTO (Linux, 3 passes each, mirrored) | 205.8 against 205.2 fps, CPU 5.1 against 5.3 %: a tie. UI 79.6 to 54.6 MB, daemon 19.7 to 12.0 MB | commit 56c8b67 |
| Windows FFmpeg bundle | 24 MB | commit 035f034 |

VRAM per process (Linux, desktop at 1080p60, `nvidia-smi`, one run each, 2026-12-22):

| Process | VRAM |
| :--- | ---: |
| Nyxov recorder (the same after 10 saves) | 124 MiB |
| GPU Screen Recorder | 135 MiB |
| OBS in the tray | 284 MiB |
| Nyxov window, library open | 224 MiB |
| Nyxov window, a clip plays | 269 MiB |

### Not measured

- The zero-copy Linux path as a separate A/B run.
- The startup gain of my FFmpeg.
- Average clip size.
- What the replay buffer costs an idle KDE desktop. KWin uses 15 % CPU with the daemon on (see [UI window cost](#ui-window-cost-linux)). One run showed 3 % with it off and 7 W between the two, but the raw data was not kept.

## Player cost (Linux)

Playing a clip in Nyxov, with mpv 0.41 as the reference. Both decode with NVDEC. CPU is the share of one core.

### Newest run

2026-12-22, KDE Plasma Wayland, driver 620. "Before" is `9f7e6bc`. "After" adds one draw per frame, a small CUDA stack and an audio mixer that sleeps.

| State | CPU before / after / mpv | VRAM (MiB) before / after / mpv | RAM (MiB) after / mpv |
| :--- | :--- | :--- | :--- |
| 1080p60 H.264, window | 4.9 / 4.5 / 3.3 % | 255 / 225 / 375 | 347 / 435 |
| 1080p60 H.264, full screen | 3.8 / 3.7 / 3.1 % | 312 / 282 / 418 | 360 / 436 |
| 1440p60 HEVC, window | 7.3 / 4.6 / 3.6 % | 331 / 301 / 528 | 345 / 467 |
| 1440p60 HEVC, full screen | 5.5 / 3.8 / 3.6 % | 462 / 432 / 584 | 356 / 467 |
| Paused | 0.2 / 0.2 / 0.1 % | 255 / 225 / 380 | 345 / 436 |

- **Power:** GPU load and power are the same as mpv within 0.5 W. The exception is 1440p60 HEVC in full screen: 45.2 against 43.1 W.
- **Long pause:** after 30 s Nyxov lets go of the decoder. That leaves 78 MiB VRAM and 34.5 W instead of 39.3 W (single reading). The first seek after such a pause takes about 0.3 s.
- **Closed clip:** leaves 78 MiB instead of 163 MiB (single reading).

How I measured: order before / after / mpv / mpv / after / before, 8 s per state, sound on and the same picture size for both. CPU is the run time of all threads. VRAM is per process from `nvidia-smi`, RAM is PSS.

### GPU-to-GPU video

NVDEC frames go from CUDA into a Vulkan buffer that GPUI copies into the texture, with no copy through memory. The cost no longer grows with the picture size.

| Case | Copy through memory | On the GPU |
| :--- | ---: | ---: |
| 1080p, window | 7.4 % | 5.0 % |
| 1080p, full screen | 13.5 % | 4.9 % |
| 1440p HEVC, window | 7.6 % | 5.3 % |
| 1440p HEVC, full screen | 13.7 % | 5.1 % |

2026-12-20, order A B B A, 2 passes each, headless sway 1920x1080@60, `--bench` 45 s CPU. Colours match the CPU path (PSNR 69.5 dB). The earlier `scale_cuda` step had PSNR 50 dB against swscale (commits a3cc0cf, bfaff68). VA-API (AMD, Intel) still copies through memory.

### First round, with the copy through memory

2026-12-20, replay buffer off. 60 s clips at 60 fps: H.264 1080p 20 Mbit/s and HEVC 1440p 30 Mbit/s. `--bench` of `nyxov-ui`, 45 s, mpv with `--hwdec=auto`.

| Case | Nyxov CPU | mpv CPU | Nyxov power | mpv power | Drops |
| :--- | ---: | ---: | ---: | ---: | ---: |
| 1080p H.264, window | 6.5 % | 3 % | 42.4 W | 43.4 W | 1 of 2700 |
| 1080p H.264, full screen | 11.5 % | 3 % | 42.7 W | 42.9 W | 1 of 2700 |
| 1440p HEVC, window | 6.7 % | 3 % | 42.9 W | 43.5 W | 2 of 2700 |

The idle desktop takes 35.6 W.

How the 1080p window got there:

| Step | CPU |
| :--- | ---: |
| Whole window redrawn at the display rate, 165 Hz | 30 % |
| Redraw when the next frame is due | 21 % |
| Scale and convert to BGRA on the GPU with `scale_cuda`, copy only the picture on screen | 12.7 % |
| Copy straight into the image buffer | 11.4 % |
| Per frame rebuild only the picture, timecode, played bar and playheads | 7.7 % |
| One GPU texture written in place, not a new image per frame | 6.5 % |

The last step as its own test (2026-12-20, A B B A against the build before): window 7.1 to 6.5 %, full screen 13.4 to 11.5 %, 1440p HEVC 7.8 to 6.7 %. Power and drops did not change, so the power column is from the run before.

### gpui-fast PRs #269 and #270

A tie, so Nyxov does not carry them. 2026-12-20, A B B A, 2 passes each, `--bench` CPU. The replay buffer was on, so these numbers sit above the tables.

| Case | Without | With |
| :--- | ---: | ---: |
| 1080p, window | 7.0 % | 7.0 % |
| 1080p, full screen | 13.6 % | 13.6 % |
| 1440p HEVC | 7.6 % | 7.5 % |

### Library and window

- 200 clips: list after 0.84 s, visible thumbnails after 1.0 s, all after 3.1 s.
- Memory: 362 MB with 200 clips, 198 MB with 3.
- Moving the window costs the UI nothing (the compositor moves it).
- Resizing it 85 times a second costs 33 % of a core while it resizes.

## Player cost (Windows)

2026-12-20, Windows 11, with the daemon of the same build recording in the background. Real 1080p60 game clips (H.264 76 s, HEVC 30 s), picture 942x530 in a window. CPU is % of one core (`--bench` of `nyxov-ui`, 45 s and 25 s, 2 passes each).

| Case | NVDEC | CPU decode |
| :--- | ---: | ---: |
| 1080p H.264, window | 11 to 13 % | 62 to 71 % |
| 1080p HEVC, window | 8 to 15 % | 86 to 97 % |

- **Frame rate:** every mode showed about 52 of 60 fps in this run. On Linux it was 1 lost frame of 2700. One cause was the playback clock, which followed the audio in steps (fixed in f7b972a).
- **Since commit 60daeb9** D3D11VA pictures stay on the graphics card: about 10.1 % of a core at 58.5 fps once warm. That is no CPU gain over NVDEC with a copy.
- **Not used:** the FFmpeg filter `scale_d3d11`. On this NVIDIA driver it cannot create its output textures (E_INVALIDARG).

## UI window cost (Linux)

An idle window costs no measurable GPU or CPU, in focus or not. The replay buffer runs in every row.

| State | GPU | Power | GPU clock | UI CPU | KWin CPU |
| :--- | ---: | ---: | ---: | ---: | ---: |
| No UI | 38.4 % | 42.8 W | 1467 MHz | - | 15 % |
| UI focused | 38.6 % | 42.8 W | 1464 MHz | < 1 % | 16 % |
| UI behind another window | 38.5 % | 42.9 W | 1465 MHz | < 1 % | 16 % |
| UI minimized | 38.6 % | 42.7 W | 1466 MHz | < 1 % | 15 % |

2026-12-19, CachyOS, KDE Plasma Wayland, RTX 2060 (driver 620), FFmpeg 9.1 bundle. The library shows 3 clips and nobody touches it. Each state is 30 s of `nvidia-smi` samples every 0.5 s, plus CPU time from `/proc`. Windows is (not measured yet).

## Clip library at scale (Linux)

Libraries of 1,000, 5,000 and 20,000 clips. "Before" is `f5da755`. "After" is `d09d079`: an O(N^2) check removed, time-based refresh, cached search keys, decoded thumbnails capped at 300.

| Clips | All thumbnails, cached (before / after) | All thumbnails, first run | Filter | UI memory after a full scroll (before / after) | UI VRAM |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1,000 | 115 / 94 ms | 17 s | 7 ms | 586 MB / not run | 147 MiB |
| 5,000 | 922 / 171 ms | 84 s | 8 ms | 1,856 / 385 MB | 147 MiB |
| 20,000 | 11.2 / 0.58 s | 5.8 min | 14 / 8 ms | 6,624 / 428 MB | 147 MiB |

FFmpeg decodes one frame per clip on the first run, and that sets its speed. Later work (commits 3a2c928 and 3b13feb, 2026-12-22, one run each) made it faster:

| Clips | First run before | First run now | UI memory after a full scroll |
| ---: | ---: | ---: | ---: |
| 5,000 | 84-104 s | 50 s | 453 MB |
| 20,000 | 5.8 min | 3.4 min | 357 MB |

- **Jump to the middle** of 5,000 clips while they load: thumbnails after 0.16 s (13 cards in view). Before, those cards lost their place in the queue and waited 24 s.
- **Scrolling:** the worst frame stays at 13 to 24 ms at every size (165 Hz screen, one run each).

How I measured: 2026-12-21, `nyxov-ui --bench-library <dir>` (scripts in `tools/bench/linux/libstress/`). The clips are btrfs reflinks of 3 real clips, with dates spread over a year and a third in game folders. The bench loads the library, waits for every thumbnail, scrolls the whole grid, then filters. One run per cell. VRAM is the UI's own, from `nvidia-smi`.

## Clip quality and size (NVENC HEVC, Linux)

Until 0.3.4 the NVIDIA profiles used QP 20. It passes on all six clips, at 20-30 % more size than QP 22, which misses on fireworks and fast snow. A pass is VMAF ≥ 95 and worst 1 % ≥ 90.

| Clip | QP 22: MB/min · VMAF · worst 1 % | QP 20: MB/min · VMAF · worst 1 % |
| :--- | ---: | ---: |
| Steep (snow, fast) | 101 · 95.7 · 88.5 | 126 · 96.6 · 91.3 |
| Fireworks (simulation) | 133 · 93.3 · 86.6 | 164 · 95.0 · 90.9 |
| Rocket League (boost trails) | 181 · 99.9 · 95.7 | 227 · 99.9 · 97.2 |
| Foliage, moving camera | 137 · 96.7 · 92.1 | 175 · 98.2 · 93.4 |
| Counter-Strike 2 | 112 · 98.7 · 94.3 | 141 · 99.3 · 95.7 |
| Alan Wake 2 (dark) | 17 · 95.7 · 91.4 | 22 · 96.1 · 92.6 |

- **Preset p7** is within 0.2 VMAF and 1-3 % size of p5. Not worth it.
- **H.264** at equal quality is about the same size as HEVC on this encoder.
- **Opus** stays at 128 kbit/s per track. Music and game audio need 96-128, speech is fine at 96. This is from sizes only, with no listening test.

These numbers are with adaptive quantization on, the default until 2026-12-22. Now it is off for RTX 20 and 30 ([why](#capture-and-encode)).

How I measured: 2026-12-20, RTX 2060 (Turing NVENC, driver 620.85.02), ffmpeg 9.1 with the daemon's NVENC options (p5, constant QP, spatial and temporal AQ, 2 B-frames, 2 s keyframes). 20 s of 1080p60 per clip from decoded YouTube sources, so absolute sizes run high. VMAF 3.2.0, default model. "Worst 1 %" is the mean VMAF of the worst 1 % of frames.

### New defaults (2026-12-24)

NVIDIA cards now aim for quality 22 with a limit of 25 Mbit/s at 1080p60, with preset p3 and adaptive quantization off. RTX 20 and 30 record H.264. Mean VMAF and Mbit/s:

| Clip (1080p60) | H.264 p3 (new) | HEVC p3 | HEVC p5 |
| :--- | ---: | ---: | ---: |
| Fireworks (simulation) | 97.0 · 24.8 | 96.0 · 25.2 | 96.4 · 24.8 |
| Foliage, moving camera | 98.8 · 24.7 | 98.5 · 25.1 | 98.8 · 24.8 |
| Rocket League (boost trails) | 99.9 · 25.2 | 99.9 · 25.4 | 99.9 · 25.4 |
| Counter-Strike 2 | 99.6 · 22.2 | 99.5 · 22.4 | 99.5 · 21.3 |
| Steep (snow, fast) | 97.7 · 20.0 | 97.4 · 19.2 | 97.4 · 18.8 |
| Alan Wake 2 (dark) | 96.3 · 3.1 | 96.0 · 3.1 | 96.0 · 2.8 |

- **HEVC p1, p2 and p3** score the same on this card.
- **RTX 40 and 50** record HEVC, because NVIDIA's own table gives HEVC p3 less encoder load than AV1 p3. I have no such card, so this is not measured.

How I measured: RTX 2060 on Linux, 10 s of each clip, one run, VMAF on every 5th frame. Do not compare these numbers with the table above: that one used 20 s and every frame.
