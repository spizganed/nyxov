# How Nyxov works

A short tour for curious people: what happens between the game and the clip, and what Nyxov is built from.

Want to use it? See the [README](../README.md). Want every detail? See [ARCHITECTURE.md](ARCHITECTURE.md).

## Goals

1. **Fast.** The lowest FPS cost, CPU and memory while recording. The numbers are in [BENCHMARKS.md](BENCHMARKS.md). What I tuned and dropped is in [OPTIMIZATIONS.md](OPTIMIZATIONS.md).
2. **Native.** Use what each OS already does best: the portal and PipeWire on Linux, Windows.Graphics.Capture on Windows.
3. **Compatible.** Linux and Windows from one codebase, with NVIDIA, AMD and Intel profiles (AMD and Intel not tested yet). No hooks in the game.
4. **New.** FFmpeg 9.1, Rust 1.100, gpui-fast.

## From game to clip

1. Capture the screen.
2. Encode it on the GPU.
3. Keep the encoded packets in a ring buffer in RAM. It holds video and Opus audio, never raw frames.
4. When you save, write a copy of the buffer to a clip file.

The buffer is 60 s long by default (`buffer_seconds`).

Two processes share the work. The daemon (`nyxov-daemon`) has no window and does all of the above. The UI (`nyxov-ui`) starts on demand and exits when its window closes, so it costs nothing when closed.

## Capture

| Where | How |
| :--- | :--- |
| Linux, Wayland | ScreenCast portal and a PipeWire stream. Frames stay on the GPU (DMA-BUF), with shared memory as the fallback. |
| Linux, X11 | MIT-SHM, with RandR to pick the monitor |
| Windows | Windows.Graphics.Capture, with DXGI Desktop Duplication as the fallback. Frames are Direct3D 11. |

On Linux, `nyxov-encode::gpu` hands the DMA-BUF frames to the encoder: Vulkan and CUDA for NVIDIA (EGL when a frame needs scaling), VA-API for AMD and Intel. The libraries load with `dlopen`.

Hotkeys use the GlobalShortcuts portal on Wayland, `XGrabKey` on X11 and `RegisterHotKey` on Windows. evdev is an option on Linux.

## Encoders

All of them go through FFmpeg, with one code path (`nyxov-encode`). Only NVENC is tested. VA-API, AMF and Quick Sync are not tested yet.

| Backend | Where | Codecs |
| :--- | :--- | :--- |
| NVENC | NVIDIA, Linux and Windows | H.264, HEVC, AV1 |
| VA-API | AMD and Intel, Linux | H.264, HEVC, AV1 |
| AMF | AMD, Windows | H.264, HEVC, AV1 |
| Quick Sync (libvpl) | Intel, Windows | H.264, HEVC, AV1 |
| libx264 (CPU) | any, fallback or chosen in Settings > Capture & Video | H.264 |

A GPU profile (`profiles/gpus/*.toml`) sets codec, rate control, B-frames, resolution, fps and buffer length. A live probe opens a small encoder per codec to see what the card really does.

## Audio

Each app gets its own track, plus the microphone and an `All` mix. The sound comes from PipeWire nodes on Linux and WASAPI process loopback on Windows 11.

Each track is encoded as Opus in 20 ms blocks and stays a separate stream in the clip.

## Player and editor

- The player decodes with NVDEC, VA-API or D3D11VA when it can, else on the CPU. `scale_cuda` scales NVDEC frames on the GPU.
- On Linux the preview sound plays through PipeWire, mixed from the tracks of the clip.
- Save keeps the video as a stream copy when the cut starts on a keyframe, else it encodes the kept video again. The audio becomes one `All` track.

Details: [ARCHITECTURE.md](ARCHITECTURE.md#ui).

## UI

`gpui-kit` 1.0.0 on the GPUI Fast engine (`gpui-fast-*` 0.1.23). Only changed views redraw, so an idle window costs no CPU.

I patch in two upstream fixes and my own Windows player path from my fork, see `Cargo.toml`.

## My FFmpeg build

The deb, rpm, tarball, AppImage and Windows packages bundle a trimmed FFmpeg 9.1 (GPL). You get the same codecs on every system, with no need for the distro's FFmpeg or RPM Fusion.

- **Only what Nyxov uses:** `--disable-everything`, no network, only the `file` protocol, only matroska, webm, mp4 and mov output.
- **Encoders:** libx264, libsvtav1 (AV1 on the CPU), libopus, AAC, NVENC. Plus VA-API on Linux, and AMF, QSV and Media Foundation H.264 on Windows.
- **Decoders:** h264, hevc, av1 (dav1d), vp9, aac, opus. In hardware: NVDEC, VA-API (Linux), D3D11VA (Windows).
- **Libraries:** x264, dav1d 1.5.5, SVT-AV1 4.3.0, Opus 1.5.2, nv-codec-headers n12.1.14.0. On Windows also AMF headers 1.5.2 and libvpl 2.15.0.
- **No clash on Linux:** the libraries carry a `-nyxov` suffix (`libavcodec-nyxov.so.63`).

The script is `tools/ffmpeg/build.sh`. Sources and SHA-256 sums are pinned in `tools/ffmpeg/versions.env`.

## Crates in this repo

| Crate | Job |
| :--- | :--- |
| `nyxov-core` | config, GPU profiles, prober, IPC protocol |
| `nyxov-capture` | capture sources per OS, frame pacing |
| `nyxov-audio` | per-app capture, track routing, mixer |
| `nyxov-encode` | encoders, GPU frame import, ring buffer, remux, edit, shrink |
| `nyxov-cloud` | link upload (Litterbox, Catbox, Gofile, Pomf, qu.ax, tmpfiles.org, Streamable with an account) |
| `nyxov-daemon` | headless recorder: pipeline, hotkeys, tray, IPC server |
| `nyxov-kms` | helper of direct capture on Linux, `libc` only |
| `nyxov-cli` | the `nyxov` command |
| `nyxov-ui` | desktop app |

## Key dependencies

Rust 1.100 (pinned in `rust-toolchain.toml`), edition 2024.

| Crate | Version | Use |
| :--- | :--- | :--- |
| `ffmpeg-next` | 9.1 | encode, mux, decode |
| `gpui-kit` | =1.0.0 | UI |
| `gpui-fast-wgpu`, `gpui-fast-platform` | =0.1.23 | UI engine |
| `pipewire` | 0.10 | Linux audio and screen streams |
| `ashpd` | 0.14 | desktop portals |
| `zbus` | 5 | D-Bus |
| `x11rb` | 0.13 | X11 capture and hotkeys |
| `windows` | 0.62 | Windows APIs |
| `tray-icon` | 0.28 | tray |
| `rodio` | 0.23 | save chime, preview sound on Windows |
| `ureq` / `rustls` | 3 / 0.23 | uploads and update checks |
| `serde`, `toml`, `postcard` | 1, 0.8, 1 | config and IPC |
| `clap` | 4 | command line |
