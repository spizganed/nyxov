# How Nyxov works

For advanced users and contributors. The user guide is the [README](../README.md). Deeper internals: [ARCHITECTURE.md](ARCHITECTURE.md).

## Goals

1. Fastest: lowest FPS cost, CPU and memory while recording. Every number comes from [BENCHMARKS.md](BENCHMARKS.md); what we tuned and dropped is in [OPTIMIZATIONS.md](OPTIMIZATIONS.md).
2. Native paths: use what each OS already does best (portal and PipeWire on Linux, Windows.Graphics.Capture on Windows).
3. Best compatibility: Linux and Windows from one codebase, NVIDIA, AMD and Intel profiles (AMD and Intel not tested yet), no hooks in the game.
4. Newest versions: FFmpeg 9.1, Rust 1.100 (pinned in `rust-toolchain.toml`), gpui-fast.

## Data path

capture, then encode on the GPU, then a ring buffer of encoded packets in RAM, then on save a copy of the buffer is written to a clip file. The buffer is encoded video and Opus audio, never raw frames. Default length: 60 s (`profiles/gpus/*.toml`, config key `buffer_seconds`).

The daemon (`nyxov-daemon`) is headless and does all of this. The UI (`nyxov-ui`) is a separate process that starts on demand and exits when its window closes, so it costs nothing when closed.

## Capture

- **Linux, Wayland:** the ScreenCast portal (`ashpd`) and a PipeWire stream. DMA-BUF frames with modifiers the encoder GPU can import, so no CPU copy; shared memory is the fallback. Import code is in `nyxov-encode::gpu` (CUDA and EGL for NVIDIA, VA-API for AMD and Intel), loaded with `dlopen`.
- **Linux, X11:** MIT-SHM capture with RandR monitor selection (`x11rb`).
- **Windows:** Windows.Graphics.Capture by default, DXGI Desktop Duplication as a fallback, with Direct3D 11 frames (`windows` crate).
- **Hotkeys:** GlobalShortcuts portal on Wayland, XGrabKey on X11, evdev as an option, `RegisterHotKey` on Windows.

## Encoders

Through FFmpeg, one code path for all backends (`nyxov-encode`):

| Backend | Where | Codecs |
|---|---|---|
| NVENC | NVIDIA, Linux and Windows | H.264, HEVC, AV1 |
| VA-API | AMD and Intel, Linux | H.264, HEVC, AV1 |
| AMF | AMD, Windows | H.264, HEVC, AV1 |
| Quick Sync (libvpl) | Intel, Windows | H.264, HEVC, AV1 |
| libx264 (CPU) | any, fallback or chosen in Settings > Encoder | H.264 |

Only NVENC is tested. VA-API, AMF and Quick Sync are not tested yet. A GPU profile (`profiles/gpus/*.toml`) sets codec, rate control, B-frames, resolution, fps and buffer length. A live probe opens a small encoder per codec to confirm what the card does. The FFmpeg build also contains libsvtav1 (AV1 on the CPU).

## FFmpeg build

`tools/ffmpeg/build.sh`, sources and SHA-256 pinned in `tools/ffmpeg/versions.env`:

- FFmpeg 9.1, GPL, `--disable-everything` then only what Nyxov uses: no network, matroska/webm/mp4/mov mux, `file` protocol only.
- Encoders: libx264, libsvtav1, libopus, NVENC; VA-API (Linux); AMF, QSV and Media Foundation H.264 (Windows).
- Decoders: h264, hevc, av1 (dav1d), vp9, aac, opus. Hardware decode: NVDEC, VA-API (Linux), D3D11VA (Windows).
- Libraries: x264, dav1d 1.5.5, SVT-AV1 4.3.0, Opus 1.5.2, nv-codec-headers n12.1.14.0; AMF headers 1.5.2 and libvpl 2.15.0 on Windows.
- Why our own build: no dependence on the distro FFmpeg or RPM Fusion and the same codecs on every system. On Linux the libraries carry a `-nyxov` suffix (`libavcodec-nyxov.so.63`) so they never clash with the system FFmpeg.

Packages bundle it. The Rust side uses `ffmpeg-next` 9.1.

## Audio

Per-app capture: PipeWire nodes on Linux, WASAPI process loopback on Windows 11, plus the mic. `nyxov-audio` gives each app its own track, plus the mic and an `All` mix, encodes each as Opus in 20 ms blocks, and the clip keeps them as separate streams. Trim and track mute use stream copy.

## Player and editor

The player decodes with NVDEC or VA-API when it can (NVDEC frames are scaled on the GPU with `scale_cuda`) and falls back to the CPU. Preview audio is mixed from the clip tracks and played through PipeWire on Linux. Exact cuts re-encode only the part that needs it. Details: [ARCHITECTURE.md](ARCHITECTURE.md#ui).

## UI

`gpui-kit` 1.0.0 on the GPUI Fast engine (`gpui-fast-*` 0.1.23, with two upstream fixes and our own Windows player path patched in from our fork, see `Cargo.toml`). Retained mode: only changed views redraw, so the window costs no CPU while idle.

## Workspace

| Crate | Job |
|---|---|
| `nyxov-core` | config, GPU profiles, prober, IPC protocol |
| `nyxov-capture` | capture sources per OS, frame pacing |
| `nyxov-audio` | per-app capture, track routing, mixer |
| `nyxov-encode` | encoders, GPU frame import, ring buffer, remux, edit, shrink |
| `nyxov-cloud` | link upload (Litterbox, Catbox, Gofile) |
| `nyxov-daemon` | headless recorder: pipeline, hotkeys, tray, IPC server |
| `nyxov-cli` | the `nyxov` command |
| `nyxov-ui` | desktop app |

## Key dependencies

Versions from `Cargo.toml` (edition 2024, Rust 1.100):

| Crate | Version | Use |
|---|---|---|
| `ffmpeg-next` | 9.1 | encode, mux, decode |
| `gpui-kit` | =1.0.0 | UI |
| `gpui-fast-wgpu`, `gpui-fast-platform` | =0.1.23 | UI engine |
| `pipewire` | 0.10 | Linux audio and screen streams |
| `ashpd` | 0.14 | desktop portals |
| `zbus` | 5 | D-Bus |
| `x11rb` | 0.13 | X11 capture and hotkeys |
| `windows` | 0.62 | Windows APIs |
| `tray-icon` | 0.28 | tray |
| `rodio` | 0.23 | save chime |
| `ureq` / `rustls` | 3 / 0.23 | uploads and update checks |
| `serde`, `toml`, `postcard` | 1, 0.8, 1 | config and IPC |
| `clap` | 4 | CLI |

## More

[ARCHITECTURE.md](ARCHITECTURE.md), [BENCHMARKS.md](BENCHMARKS.md), [OPTIMIZATIONS.md](OPTIMIZATIONS.md), [BUILD.md](BUILD.md), [INSTALL.md](INSTALL.md).
