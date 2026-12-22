# Optimizations

Nyxov aims to be the fastest game recorder with the best compatibility. It gets there by using each OS's native paths and by not cutting features or UI polish.

This page lists what we chose, why, and what it did. It also lists what we tried and dropped. Every number comes from [BENCHMARKS.md](BENCHMARKS.md) (see "Other measurements" for the commit numbers) or from the commit that made the change. The test PC is a Ryzen 5 5600X with an RTX 2060 (see [BENCHMARKS.md](BENCHMARKS.md#test-pc)). One PC and one NVIDIA GPU is a limit: AMD and Intel numbers do not exist yet. "(not measured yet)" means no number. "(not tested yet)" means no test.

## Capture

- **Zero-copy capture on Linux** (`nyxov-capture`, `nyxov-encode::gpu`). The portal hands over DMA-BUF frames. On NVIDIA they go through EGL into CUDA and straight to NVENC, with no CPU copy. On AMD and Intel the path is DRM PRIME and VA-API (not tested yet on hardware). Why: a CPU copy of every frame costs time, and some compositors offer no shared memory. Effect: (not measured yet as a separate A/B).
- **CUDA copy on its own stream** (`nyxov-encode::gpu::cuda`). The copy uses `cuMemcpy2DAsync` on a non-blocking stream and waits for that stream only, not for the encode work in flight. Effect: (not measured yet).
- **Wait for the GPU before dropping a frame** (`nyxov-capture`). KWin on NVIDIA hands over buffers before the GPU finished them. We wait up to 20 ms (3 ms at the time of this test). A 20 s test on a 165 Hz screen: 372 drops and 830 of 1200 unique frames before, 0 drops and 1196 of 1200 after (commit 3fcaeab).
- **One frame slot per 1/fps** (`nyxov-capture::pacer`, `FramePacer`). The clip has a constant frame rate, and a frame above the target rate is dropped before any copy. A 144 or 240 Hz monitor does not flood the encoder. A 30 min soak on a 165 Hz monitor: daemon CPU 2.4 % against 6.7 to 8.6 % before, 0 drops (commit c05f06a).
- **X11: BGRA straight to NVENC, XDamage, shared frame buffers** (`nyxov-capture::x11`). At 1080p60 with a moving window: about 7 % CPU instead of 21 % (commit cb66de6).
- **Windows: Windows.Graphics.Capture (WGC) by default, DXGI as the fallback.** WGC is the native path. (OBS's automatic display capture starts with DXGI and switches to WGC only when DXGI cannot see the monitor or on a laptop on battery with two GPUs.) CS2, 2 mirrored passes (2026-12-19): -8.6 % FPS with WGC against -15.7 % with DXGI.
- **Windows: zero-copy D3D11 frames to NVENC.** Before, every drop on Windows was `channel_full`: the encode thread copied each 8 MB BGRA frame through the CPU. Now capture sends pooled D3D11 textures and the GPU copies them (commit 9b503a6). AMF, QSV, software encoding or a failed import fall back to CPU frames. Effect: (no drop count in the commit).

## Encode

- **Hardware encoders through FFmpeg** (`nyxov-encode::backend`). NVENC on NVIDIA, VA-API on Linux and AMF or Quick Sync on Windows for AMD and Intel. Only NVENC is measured. AMD and Intel are (not tested yet).
- **NVENC `delay=0`** (`nyxov-encode::backend`). Packets leave the encoder as soon as they are ready. Windows: same FPS, 55 to 84 MB less private memory, video tail lag 50 -> 17 ms. Linux: same FPS and CPU, memory within noise, tail lag 50 -> 17 ms (commit 187e55e).
- **Encoder probe cache** (`nyxov-encode::probe`). The probe opens a test encoder for each codec. Its result is cached per Nyxov, FFmpeg, GPU and driver version. It was about 450 ms of an 870 ms daemon start on Windows (commit 3ae62cb).
- **CPU fallback** (`nyxov-daemon`). A GPU with no profile (a VM, another vendor, no GPU) records with libx264 at 1080p30 instead of not at all. The status says it encodes on the CPU. This is a compatibility choice, not a speed one. Tested on Ubuntu 24.04 GNOME 46 in a VM (commit 9fb213d).

## Audio

- **Opus compression level 5 for live tracks** (`nyxov-encode::audio`). 31 % less audio CPU on the CS2 bench (commit f9de0d9).
- **Silent app tracks stay out of clips and idle encoders close** (`nyxov-audio`). Effect: (not measured yet).

## Memory and buffer

- **The buffer lives in RAM and holds encoded packets**, not raw frames (`nyxov-encode`, ring buffer). Memory numbers for both systems are in the [README](../README.md#benchmarks) and [BENCHMARKS.md](BENCHMARKS.md).
- **SHM frames share their bytes** (`Arc`), so the encoder wraps the capture buffer without a copy (commit cb66de6).
- **Idle UI window costs nothing measurable.** On KDE Wayland a focused, covered or minimized window: GPU 38.4 to 38.6 %, power 42.7 to 42.9 W, UI CPU under 1 % ([BENCHMARKS.md](BENCHMARKS.md#ui-window-cost-linux)). Windows is (not measured yet).
- **Library grid borrows clips instead of cloning them per render, and the UI keeps one status connection.** Effect: (not measured yet). Library with 200 clips: list after 0.84 s, thumbnails visible after 1.0 s, memory 362 MB ([BENCHMARKS.md](BENCHMARKS.md#player-cost-linux)).

## Player

The player is the most measured part. Linux, 1080p60 H.264 in a window, CPU as a share of one core ([BENCHMARKS.md](BENCHMARKS.md#player-cost-linux)):

| Step | CPU |
| :--- | ---: |
| Start (whole window redrawn at 165 Hz) | 30 % |
| Redraw when the next frame is due (1e1bc9c) | 21 % |
| Scale and convert to BGRA on the GPU, `scale_cuda` / `scale_vaapi` (a3cc0cf) | 12.7 % |
| Copy straight into the image buffer | 11.4 % |
| Rebuild only the picture, timecode and bars per frame (5912ea9) | 7.7 % |
| One GPU texture written in place, gpui-fast dynamic textures (ab25122) | 6.5 % |
| CUDA frames copied on the GPU into a Vulkan buffer shared with GPUI, no copy through memory (A/B in a headless session: 7.4 → 5.0 %) | 5.0 % |

Since 2026-12-22 the player also draws once per video frame, keeps 30 MiB less VRAM and lets go of the decoder after 30 s of pause: 4.5 % in a window and 3.7 % in full screen on KDE, mpv 3.3 and 3.1 % ([numbers](BENCHMARKS.md#player-cost-linux)).

Full screen: 13.4 -> 11.5 % in the CPU-copy step. 1440p HEVC window: 7.8 -> 6.7 %. mpv takes 3 % in all three cases. The VA-API path is (not tested yet on hardware).

- **Redraw on demand** (`nyxov-ui`). On a 165 Hz screen the whole window was rebuilt 165 times a second for 60 fps video. Also 3 W less.
- **GPU scaling** (`nyxov-ui::media`). Only the picture size on screen is copied to memory. Colours match swscale (PSNR 50 dB for the `scale_cuda` step, commit a3cc0cf; 69.5 dB for the later GPU copy). swscale with area scaling is the fallback for CPU decode, D3D11VA and a failing filter.
- **Windows** (D3D11): the decoded picture stays on the graphics card (`VideoProcessorBlt` into the UI texture, commit 60daeb9). About 10.1 % of a core at 58.5 of 60 fps on real 1080p60 clips, the same as NVDEC with a copy through memory. CPU decode takes 62 to 97 %. Playback once showed only 52 of 60 fps; the clock that followed the audio in steps was one cause (commit f7b972a).

## UI

- **Retained views** (`nyxov-ui`, gpui-fast). The editor outside the video is drawn from the last frame. This is the 7.7 % step above.
- **Library thumbnails** come from a PNG cache and up to four background workers (`nyxov-ui::thumbs`); the cards in view go first.
- **Resizing the window is expensive.** 85 resizes a second cost 33 % of a core while it resizes. We have not changed this.

## Packaging and build

- **Fat LTO and one codegen unit** (`Cargo.toml`, commit 56c8b67). Linux CS2 bench, 3 passes each, mirrored: 205.8 vs 205.2 fps, CPU 5.1 vs 5.3 % (a tie). UI 79.6 -> 54.6 MB, daemon 19.7 -> 12.0 MB, CLI 2.9 -> 2.2 MB. Windows: (not measured yet).
- **Our own trimmed FFmpeg 9.1** (`tools/ffmpeg`). It holds only the codecs, muxers and filters Nyxov uses, with NVENC, VA-API or AMF, QSV, `scale_cuda` and x264, dav1d, SVT-AV1 and Opus. Why: the same FFmpeg on every distro, no RPM Fusion, and the hardware paths we tested. Libraries carry a `-nyxov` suffix so they never clash with a distro FFmpeg. Size: 24 MB for the Windows bundle (commit 035f034). Startup effect: (not measured yet).
- **Built on Debian 12**, so glibc 2.36 and PipeWire 0.3.65 are the floor.

## Tried and dropped

- **`scale_d3d11` for the Windows player** (commit 74d3815). On NVIDIA, FFmpeg could not create the filter's output textures, even as plain render targets (`E_INVALIDARG`). The player calls the D3D11 video processor itself instead; swscale is the fallback.
- **gpui-fast PRs #269 and #270.** A B B A test: 1080p full screen 13.6 vs 13.6 %, window 7.0 vs 7.0 %. A tie, so we do not carry them ([BENCHMARKS.md](BENCHMARKS.md#player-cost-linux)).
- **NVIDIA-only EGL vendor** (commits e83430f, reverted in 337df9c). Loading only NVIDIA's EGL kept Mesa's libraries (about 7 MB) out of the daemon. NVIDIA's EGL then mapped more of its own. Private memory 295 -> 296 MB (no change), PSS 308 -> 324 MB (worse), RSS 389 -> 360 MB.

## Open ideas

- **Player GPU path on AMD and Intel.** NVIDIA on Linux copies on the GPU only (full screen 13.5 → 4.9 %, mpv about 3 %), and Windows does too (D3D11). VA-API on Linux (DMA-BUF into Vulkan) still copies through memory. (Not tested yet.)
- **Replay buffer idle cost on KDE.** With the daemon on, KWin CPU was 15 % ([BENCHMARKS.md](BENCHMARKS.md#ui-window-cost-linux)). One run showed 3 % with it off and 7 W more power with it on; the raw data was not kept, so treat both as (not tested yet) until a repeat. Next: measure at 30 and 60 fps and compare OBS. Capture at 30 fps is capped by `maxFramerate`.
- **UI cost not measured:** Windows, scrolling, a library with 1000 or more clips.
- **AMD and Intel GPUs.** Encode and capture paths exist. They are (not tested yet) on hardware.
- **Windows WGC wait.** The capture polls for a new frame every 2 ms. Waiting for `FrameArrived` instead is planned; the gain is (not measured yet).
- **Windows fat LTO.** (Not measured yet.)

## Help wanted

We want more eyes on this. You can help in three ways:

- Review the optimizations above and the ideas we have not done. Tell us what is wrong, missing or already solved better elsewhere.
- Propose new optimizations. A number from your own test is the best argument.
- Report performance or compatibility problems on Windows, Linux distros, desktop environments or GPU drivers, especially AMD and Intel.

Policy: Nyxov targets the newest versions: the latest Rust, gpui, FFmpeg, drivers and desktops, and the native path of each OS. Older setups are best effort.

A good report has:

- OS and version (distro and version on Linux).
- Desktop environment and session type (Wayland or X11).
- GPU and driver version.
- The output of `nyxov doctor --report` (it hides your home path and user name).
- The numbers: FPS with and without Nyxov, CPU, memory, and how you measured.

Open an [issue](https://github.com/spizganed/nyxov/issues) or a pull request at [spizganed/nyxov](https://github.com/spizganed/nyxov).
