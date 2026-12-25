# Optimizations

What I did to make Nyxov light, what each step gained, and what I tried and dropped. The aim: the fastest game recorder with the best compatibility, through each OS's native paths, without cutting features or UI polish.

The full tables and the method are in [BENCHMARKS.md](BENCHMARKS.md). How the parts fit together: [TECH.md](TECH.md). Want to join in? See [Help wanted](#help-wanted).

How to read this page:

- Every number comes from [BENCHMARKS.md](BENCHMARKS.md#other-measurements) or from the commit that made the change.
- All of them come from [one PC](BENCHMARKS.md#test-pc) with a Ryzen 5 5600X and an RTX 2060. There are no AMD or Intel numbers yet.
- "(not measured yet)" means no number. "(not tested yet)" means no test.

## The big wins

| Change | Before | After |
| :--- | ---: | ---: |
| Player on Linux, 1080p60 in a window, CPU | 30 % | 4.5 % |
| X11 capture, 1080p60, CPU | 21 % | about 7 % |
| Frame pacer on a 165 Hz monitor, daemon CPU | 6.7 to 8.6 % | 2.4 % |
| Windows capture with WGC instead of DXGI, FPS cost in CS2 | -15.7 % | -8.6 % |
| Linux capture on the copy engine of the NVIDIA card, FPS cost in CS2 (2 passes each; -3.8 % in the [newest comparison](BENCHMARKS.md#linux-cs2), with a faster preset) | -7.3 % | -3.5 % |
| Lost frames on a 165 Hz screen, 20 s test | 372 | 0 |

## Capture

### Linux

- **Frames stay on the GPU** (`nyxov-capture`, `nyxov-encode::gpu`). The portal hands over DMA-BUF frames. On NVIDIA they go through Vulkan and CUDA straight to NVENC. On AMD and Intel the path is DRM PRIME and VA-API (not tested yet on hardware). Why: a CPU copy of every frame costs time, and some compositors offer no shared memory. Effect: (not measured yet as a separate A/B).
- **The copy engine copies the frames, not the graphics engine** (`nyxov-encode::gpu::vkcopy`, NVIDIA). The GL pass and the CUDA copy took the graphics engine from the game 60 times a second. Now a transfer-only Vulkan queue copies the frame, and NVENC converts the colours. CS2 on KDE, 30 s flights, 2 passes each (2026-12-22, `cs2-1222-1946`): -3.5 % FPS, before -7.3 %. CPU 3.6 instead of 4.4 % of a core, 0 dropped frames. It took more memory: video memory 126 instead of 120 MiB, RAM 378 instead of 358 MB. Since that run the NVIDIA driver loads without the Vulkan loader, and EGL and GL only when a frame needs them. A test program that opens the importer now takes 4 to 17 MB less than with the GL path (PSS: it depends on what else on the desktop uses the same libraries). The recorder: (not measured yet).
- **The copy engine also takes 10-bit pictures** (NVIDIA). KDE shows the desktop in 10 bits. A recorder that started there drew every frame with GL, also the 8-bit picture of a game. Now both go through the copy engine into one encoder, which writes 8 bits. CS2, direct capture, 3 passes each (2026-12-25, `desk-round3`): 246.8 against 241.5 FPS (+2.2 %). It takes 26 to 48 MiB more video memory. The mouse pointer is drawn by the CPU, so such a frame stays on the copy engine too, and video memory went back from 149 to 125 MiB on the desktop.
- **Only the visible part of the mouse pointer** (`nyxov-capture::kms`). The desktop puts a pointer of some 30 pixels into a buffer of up to 256 x 256, and the recorder read back and blended all of it 60 times a second. Now it cuts the image once, when it changes. Direct capture on the KDE desktop with a moving wallpaper, two runs each (2026-12-25): the encoder thread takes 0.6 % of a core instead of 2.7, the whole recorder 2.3 instead of 4.4 (builds without link-time optimization).
- **Fewer looks at a still screen** (`nyxov-capture::kms`). After half a second without a new picture, direct capture looks every 2 ms and not every 0.5 ms. Effect: (not measured yet).
- **6 NVENC surfaces in place of 12.** FFmpeg doubles them for cards with two encoders and does not take a lower number with B-frames. A patch in our FFmpeg (`tools/ffmpeg/nvenc-surfaces.patch`) lets it. Each surface costs 6 MB of RAM in the driver. Linux: driver memory 157 to 121 MB. Windows: private memory of the recorder 223 to 185 MB (H.264), 209 to 176 MB (HEVC). The same pictures, 0 dropped frames, also with the encoder at 100 %.
- **No Mesa EGL on a PC with NVIDIA cards only** (`egl_vendor.rs`): private memory 281 to 276 MB, PSS 306 to 295 MB, RSS 381 to 350 MB (3 runs each, driver 620.85). A test on 19 December with an older build gained nothing, so it was out until now.
- **NVENC gets the frame before I wait for the GPU** (`nyxov-daemon`, NVIDIA through GL). The wait for the CUDA copy came between the copy and the encoder. Now it comes after. Same round: -5.9 % FPS, before -7.3 %. This is the path for frames that need scaling.
- **The CUDA copy has its own stream** (`nyxov-encode::gpu::cuda`). `cuMemcpy2DAsync` on a non-blocking stream waits for that stream only, not for the encode work in flight. Effect: (not measured yet).
- **Wait for the GPU before dropping a frame** (`nyxov-capture`). KWin on NVIDIA hands over buffers before the GPU finished them. A 20 s test on a 165 Hz screen went from 372 drops and 830 of 1200 unique frames to 0 drops and 1196 of 1200 (commit 3fcaeab). The test waited 3 ms at most. Now it is 20 ms.
- **X11: BGRA straight to NVENC, XDamage, shared frame buffers** (`nyxov-capture::x11`). About 7 % CPU instead of 21 % at 1080p60 with a moving window (commit cb66de6).

### Windows

- **Windows.Graphics.Capture (WGC) by default, DXGI as the fallback.** CS2, 2 mirrored passes (2026-12-19): -8.6 % FPS with WGC, -15.7 % with DXGI. For comparison: OBS's automatic display capture starts with DXGI. It switches to WGC only when DXGI cannot see the monitor, or on a laptop on battery with two GPUs.
- **D3D11 frames go to NVENC without a copy.** Before, the encode thread copied each 8 MB BGRA frame through the CPU, and every drop was `channel_full`. Now NVENC reads the picture of Windows itself, with no copy on the GPU either. If the encoder falls behind, or after a change of the display mode, capture copies into its own textures. With it, CS2 loses 5.6 % at 60 fps and 7.3 % at 120 fps ([table](BENCHMARKS.md#windows-11-cs2)). AMF copies the same picture once (not tested yet). QSV, software encoding or a failed import use CPU frames.
- **Sleep until Windows has a picture** (`FrameArrived`, `nyxov-capture::win_wgc`). The capture looked for a new picture every 2 ms, and the tray icon for a click every 10 ms. Now both sleep until there is one. Still desktop, 12 s, two runs each against 0.3.8 (2026-12-25): 1.6 and 1.9 % of a core, before 3.8 and 4.1, and 360 thread switches a second, before 820. With a moving picture 570, before 790. The clips have as many different pictures as before (532 to 540 of 540).

### Both

- **One frame slot per 1/fps** (`nyxov-capture::pacer`, `FramePacer`). The clip has a constant frame rate, and an extra frame is dropped before any copy. So a 144 or 240 Hz monitor does not flood the encoder. A 30 min soak on a 165 Hz monitor: daemon CPU 2.4 %, before 6.7 to 8.6 %, with 0 drops (commit c05f06a).

## Encode

- **Hardware encoders through FFmpeg** (`nyxov-encode::backend`). NVENC on NVIDIA. For AMD and Intel, VA-API on Linux and AMF or Quick Sync on Windows (not tested yet). Only NVENC is measured.
- **NVENC `delay=0`** (`nyxov-encode::backend`). Packets leave the encoder as soon as they are ready, so the end of the video lags 17 ms instead of 50 ms. Windows: same FPS, 55 to 84 MB less private memory. Linux: same FPS and CPU, memory within noise (commit 187e55e).
- **Encoder probe cache** (`nyxov-encode::probe`). The probe opens a test encoder for each codec. The result is cached per Nyxov, FFmpeg, GPU and driver version. It was about 450 ms of an 870 ms daemon start on Windows (commit 3ae62cb).
- **CPU fallback** (`nyxov-daemon`). A GPU with no profile (a VM, another vendor, no GPU) records with libx264 at 1080p30 instead of not at all, and the status says so. This is for compatibility, not speed. Tested on Ubuntu 24.04 GNOME 46 in a VM (commit 9fb213d).

## Audio

- **Opus compression level 5 for live tracks** (`nyxov-encode::audio`). 31 % less audio CPU on the CS2 bench (commit f9de0d9).
- **Silent app tracks stay out of clips, and idle encoders close** (`nyxov-audio`). Effect: (not measured yet).

## Memory and buffer

- **The buffer holds encoded packets in RAM**, not raw frames (`nyxov-encode`, ring buffer). Memory for both systems: [results](BENCHMARKS.md#results).
- **Shared-memory frames share their bytes** (`Arc`). The encoder wraps the capture buffer without a copy (commit cb66de6).

## Player

Linux, 1080p60 H.264 in a window, CPU as a share of one core ([all numbers](BENCHMARKS.md#player-cost-linux)):

| Step | CPU |
| :--- | ---: |
| Start (whole window redrawn at 165 Hz) | 30 % |
| Redraw when the next frame is due (1e1bc9c) | 21 % |
| Scale and convert to BGRA on the GPU, `scale_cuda` / `scale_vaapi` (a3cc0cf) | 12.7 % |
| Copy straight into the image buffer | 11.4 % |
| Rebuild only the picture, timecode and bars per frame (5912ea9) | 7.7 % |
| One GPU texture written in place, gpui-fast dynamic textures (ab25122) | 6.5 % |
| Copy CUDA frames on the GPU into a Vulkan buffer shared with GPUI (A/B in a headless session: 7.4 to 5.0 %) | 5.0 % |
| One draw per video frame, 30 MiB less VRAM, decoder released after 30 s of pause (2026-12-22, on KDE) | 4.5 % |

- **Against mpv, 2026-12-22:** 4.5 % in a window (mpv 3.3 %) and 3.7 % in full screen (mpv 3.1 %).
- **The one-texture step elsewhere:** full screen 13.4 to 11.5 %, 1440p HEVC window 7.8 to 6.7 %. mpv takes 3 % in all three cases of that round.
- **Redraw on demand** (`nyxov-ui`). A 165 Hz screen used to rebuild the whole window 165 times a second for 60 fps video. The change also saved 3 W.
- **GPU scaling** (`nyxov-ui::media`). Where a copy to memory is still needed, only the picture size on screen is copied. Colours match swscale: PSNR 50 dB for the `scale_cuda` step (commit a3cc0cf), 69.5 dB for the later GPU copy. swscale with area scaling is the fallback for CPU decode, D3D11VA and a failing filter.
- **VA-API** (AMD, Intel) is (not tested yet on hardware).
- **Windows** (D3D11). The decoded picture stays on the graphics card (`VideoProcessorBlt` into the UI texture, commit 60daeb9). About 10.1 % of a core at 58.5 of 60 fps on real 1080p60 clips, the same as NVDEC with a copy through memory. CPU decode takes 62 to 97 %. Playback once showed only 52 of 60 fps. The clock that followed the audio in steps was one cause (commit f7b972a).

## UI

- **Idle window: nothing measurable.** On KDE Wayland a focused, covered or minimized window: GPU 38.4 to 38.6 %, power 42.7 to 42.9 W, UI CPU under 1 % ([table](BENCHMARKS.md#ui-window-cost-linux)). Windows is (not measured yet).
- **Retained views** (`nyxov-ui`, gpui-fast). The editor around the video is drawn from the last frame. This is the 7.7 % step above.
- **Library grid.** It borrows clips instead of cloning them per render, and the UI keeps one status connection. Effect: (not measured yet). With 200 clips: list after 0.84 s, thumbnails visible after 1.0 s, memory 362 MB ([more](BENCHMARKS.md#library-and-window)).
- **Thumbnails** come from a PNG cache and up to four background workers (`nyxov-ui::thumbs`). The cards in view go first.
- **Resizing the window is expensive.** 85 resizes a second cost 33 % of a core while it resizes. I have not changed this.

## Packaging and build

- **Fat LTO and one codegen unit** (`Cargo.toml`, commit 56c8b67). Smaller binaries at the same speed. Linux CS2 bench, 3 passes each, mirrored: 205.8 vs 205.2 fps, CPU 5.1 vs 5.3 % (a tie). Windows: (not measured yet).

  | Binary | Before | After |
  | :--- | ---: | ---: |
  | UI | 79.6 MB | 54.6 MB |
  | Daemon | 19.7 MB | 12.0 MB |
  | CLI | 2.9 MB | 2.2 MB |

- **My own trimmed FFmpeg 9.1** (`tools/ffmpeg`). Only the codecs, muxers and filters Nyxov uses, the same on every distro, with the hardware paths I tested. What is in it: [TECH.md](TECH.md#my-ffmpeg-build). The Windows bundle is 24 MB (commit 035f034). Startup effect: (not measured yet).
- **Built on Debian 12**, so glibc 2.36 and PipeWire 0.3.65 are the floor.

## Tried and dropped

- **`scale_d3d11` for the Windows player** (commit 74d3815). On NVIDIA, FFmpeg could not create the filter's output textures, even as plain render targets (`E_INVALIDARG`). The player calls the D3D11 video processor itself, with swscale as the fallback.
- **gpui-fast PRs #269 and #270.** A tie in an A B B A test: 1080p full screen 13.6 vs 13.6 %, window 7.0 vs 7.0 % ([numbers](BENCHMARKS.md#gpui-fast-prs-269-and-270)).
- **A low priority GL context for the import** (`EGL_IMG_context_priority`). The NVIDIA driver accepts it, but CS2 lost as many FPS as before (`cs2-1222-1946`).

## Open ideas

- **Player GPU path for VA-API on Linux** (DMA-BUF into Vulkan). It still copies through memory. On NVIDIA the same idea took full screen from 13.5 to 4.9 % (mpv about 3 %). (Not tested yet.)
- **Replay buffer on an idle KDE desktop.** KWin CPU was 15 % with the daemon on ([table](BENCHMARKS.md#ui-window-cost-linux)). One run showed 3 % with it off and 7 W more power with it on, but the raw data was not kept. Treat both as (not tested yet) until a repeat. Next: measure at 30 and 60 fps and compare OBS. Capture at 30 fps is capped by `maxFramerate`.
- **Windows WGC wait.** The capture polls for a new frame every 2 ms. I plan to wait for `FrameArrived` instead. Gain: (not measured yet).
- **AMD and Intel GPUs.** The encode and capture paths exist. They are (not tested yet) on hardware.
- **UI cost on Windows** and **fat LTO on Windows:** (not measured yet).

## Help wanted

I want more eyes on this. Three ways to help:

- **Review** the optimizations above and the open ideas. Tell me what is wrong, missing or already solved better elsewhere.
- **Propose** new ones. A number from your own test is the best argument.
- **Report** performance or compatibility problems on Windows, Linux distros, desktops or GPU drivers, especially AMD and Intel.

A good report has:

- OS and version (distro and version on Linux).
- Desktop environment and session type (Wayland or X11).
- GPU and driver version.
- The output of `nyxov doctor report` (it hides your home path and user name).
- The numbers: FPS with and without Nyxov, CPU, memory, and how you measured.

Nyxov targets the newest versions: the latest Rust, gpui, FFmpeg, drivers and desktops, and the native path of each OS. Older setups are best effort.

Open an [issue](https://github.com/spizganed/nyxov/issues) or a pull request at [spizganed/nyxov](https://github.com/spizganed/nyxov).
