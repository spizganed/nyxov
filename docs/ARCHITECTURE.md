# Architecture

How Nyxov works inside, for contributors. The short version is [TECH.md](TECH.md). Building it: [BUILD.md](BUILD.md). Sending a change: [CONTRIBUTING.md](../CONTRIBUTING.md). Change the structure and you update this page in the same pull request.

## Contents

- [Parts](#parts): the crates
- [Flows](#flows): startup, saving a clip, picking a GPU profile
- [Capture](#capture): Wayland, X11, Windows
- [Encode](#encode): encoders, GPU import, replay buffer, export, Shrink
- [Audio](#audio): tracks and the mixer
- [IPC](#ipc): the socket between the daemon and its clients
- [Daemon](#daemon): pipeline, modes, restarts, Shrink jobs, hotkeys, tray
- [UI](#ui): the window, the player, the editor
- [Why this design](#why-this-design)
- [Upload](#upload) and [packaging](#packaging)

## Parts

- `nyxov-core`: user config, GPU profile types, the built-in profiles, the GPU prober, the profile resolver and the IPC protocol.
- `nyxov-capture`: capture traits and the sources per OS. Linux uses the Wayland portal with PipeWire, and an X11 path. Windows uses Windows.Graphics.Capture or DXGI.
- `nyxov-audio`: per-app audio capture, track routing and the track mixer.
- `nyxov-encode`: hardware encoders (NVENC, VA-API, AMF, Quick Sync), the ring buffer, and the MKV and MP4 remuxer.
- `nyxov-cloud`: opt-in link upload to a free host (Litterbox, Catbox, Gofile, Pomf, qu.ax, tmpfiles.org, or Streamable with an account).
- `nyxov-daemon`: headless process. It owns capture, the buffer, hotkeys, the tray and the IPC server.
- `nyxov-cli`: the `nyxov` command. It sends commands to the daemon over IPC. `nyxov tui` (`src/tui.rs`) is a small terminal screen on `ratatui`.
- `nyxov-ui`: GUI on `gpui-kit` 1.0.0 (GPUI Fast). It starts on demand and exits when the window closes.

## Flows

### Startup

1. The daemon reads `$XDG_CONFIG_HOME/nyxov/config.toml`. A missing file or key gives the default.
2. The prober reads the PCI IDs in `/sys/class/drm/card*/device/{vendor,device}` (on Windows, from the DXGI adapters).
3. `nyxov-core` resolves a profile from the built-in copy of `profiles/gpus/*.toml`.
4. The capture mode controller starts the pipeline. Capture and encode fill the ring buffer.

A bad config stops the start:

- `Config::load` rejects a file that does not parse and a value out of range (`Config::validate`: `buffer_seconds`, `hotkey.save_last_seconds`, `encode.fps`, `encode.keyframe_interval_sec`, `encode.codec`, `encode.rate_control`, `debug.capture`, `debug.log_level`).
- The daemon then shows a warning and exits with code 78, or with 0 when systemd started this very process (`SYSTEMD_EXEC_PID` is its pid). No unit file then restarts it.
- The UI shows the error too.

### Who starts the daemon

- **The systemd user unit** of the deb, rpm and AUR packages.
- **An XDG autostart entry**, see below.
- **The UI.** Its first status poll that finds no daemon starts one (not during the first-launch wizard, which starts it at the end). The Start button in the top bar does it later. In an AppImage the UI runs `$APPIMAGE daemon`, so the daemon has its own mount and outlives the UI.

`nyxov daemon` replaces the CLI process with the `nyxov-daemon` next to it, else from `PATH`. Two starters are harmless: a daemon that finds a live socket logs one line and exits with code 0.

The autostart entry is `$XDG_CONFIG_HOME/autostart/io.github.spizganed.Nyxov.Daemon.desktop` (`autostart.rs`):

- The UI writes it at each start (after the first-launch wizard, which asks) and when the "Start with system" switch changes (`ui.toml` key `start_with_system`, default on). It removes it when the switch is off.
- `Exec` is `"$APPIMAGE" daemon` in an AppImage, else the `nyxov` CLI next to `nyxov-ui` with `daemon`. A moved AppImage gets a new entry at the next UI start.
- Flatpak writes no entry (it needs the Background portal).

An AppImage also writes its launcher `$XDG_DATA_HOME/applications/io.github.spizganed.Nyxov.desktop` and the 256 px icon at each UI start. The portal accepts the app ID only when that file exists.

### Save a clip

1. The user presses the hotkey, selects "Save clip" in the tray, or runs `nyxov clip`.
2. The daemon copies the ring buffer (a snapshot). A worker thread writes it to `Nyxov_YYYY-MM-DD_HH-MM-SS.<ext>`: MP4 by default, MKV when the container is set to `mkv`.
3. The daemon plays a short chime and sends the file path to the client.

**Where the clip ends.** The snapshot ends every stream at the shorter of the audio and video ends (`trim_end`), so the tracks finish together: audio lags the clock by the mixer latency, video by the encoder queue. An audio track whose newest packet is over 1 s older than the rest (an app that went quiet) does not set the cut.

**Saving only the last seconds.** With `ClipLast(seconds)` (`nyxov clip --last`, the `save-last` key) the clip starts at the newest video keyframe that is at least `seconds` before that end (`Snapshot::keep_from`). So it is never shorter while the buffer holds enough. Saves of the same length that overlap share one file; another length saves beside them.

### Pick a GPU profile

The first match wins:

1. The config key `profile` (a generation name).
2. A PCI ID override match of the selected GPU.
3. The generation that the live encoder probe shows.

#### Which GPU

The Settings control "Encoder" writes the config keys `gpu` and `encode.software`. A change needs a daemon restart.

| Choice | Config |
| :--- | :--- |
| Auto | both unset |
| One entry per detected GPU | `gpu = "vendor:device"` |
| CPU | `encode.software = true` (libx264; the status hint and the tray say it records on the CPU) |

Auto (`gpu::auto_gpu`) takes the only GPU. With several GPUs:

1. It takes the GPU that drives the display when that one has an encoder, so the frames need no copy between GPUs. It finds it before the capture starts, as the one GPU with a connected DRM connector (`gpu::display_gpu_in`, Linux only).
2. If no GPU or several have a connected output, or the display GPU has no encoder, `pick_gpu` decides: a GPU with an encoder first, then a discrete GPU, then NVIDIA, then the most VRAM (`mem_info_vram_total`), then the lowest card number. That selects the discrete GPU on a hybrid system.

The VA-API importer and encoder use the selected GPU. Only when none is set do they use the GPU whose DMA-BUFs the capture delivers, and the importer opens again when it changes (not tested yet on two GPUs).

#### The encoder probe

`nyxov_encode::probe` (`probe.rs`) opens a 256x256 encoder for H.264, HEVC and AV1 (`*_nvenc` on NVIDIA, `*_vaapi` on AMD and Intel). It closes each at once, so no NVENC session stays open when the recording encoder opens. On NVIDIA it also opens HEVC with 2, then 1 B-frames to find the B-frame limit. FFmpeg does not show `NV_ENC_CAPS_*`, so a failed open is the signal.

`EncoderCaps::generation` maps the result:

| Vendor | Caps | Generation |
| :--- | :--- | :--- |
| NVIDIA | AV1 | `ada` (Ada, Blackwell) |
| NVIDIA | HEVC with B-frames | `turing` (Turing, Ampere) |
| NVIDIA | HEVC without B-frames | `volta_tu117` (Maxwell 2, Pascal, Volta, TU117) |
| NVIDIA | H.264 only | `kepler` |
| AMD | AV1 | `rdna3` (VCN4; the RX 9000 PCI IDs override to `rdna4`) |
| AMD | H.264 only | `gcn` |
| Intel | AV1 | `qsv` (Arc cards, Meteor Lake and newer iGPUs) |

Caps that decide nothing give the vendor baseline: NVIDIA `turing`, AMD `apu` or `rdna2`, Intel `igpu` or `qsv`.

- `select_gpu` probes the configured GPU first. A GPU where no encoder opens (Navi 24, MX parts with NVENC fused off) hands over to the next GPU. When none opens, the daemon encodes with libx264 and the status hint warns the user.
- The daemon asks for the probe once at start (`pipeline_spec`). The result is cached in the state folder for the same GPU, driver, libavcodec and Nyxov version (`probe_cached`).
- The probe lowers `recommended.b_frames` of the profile to the probed limit, so the recording encoder and Shrink never ask for more.

## Capture

`nyxov-capture` gives one `CaptureSource` with `start(sender, cancel)` and `stop`. It sends `CapturedFrame` values over a bounded `crossbeam-channel`.

### Wayland: formats

Capture opens a ScreenCast portal session and a PipeWire stream. Frames are SHM bytes or DMA-BUF fds.

- The consumer calls `set_dmabuf_formats` before `start` with the formats and modifiers that its importer can import (`DmaBufFormats`).
- The stream offers, best first, one DMA-BUF object for each format that has modifiers, then one SHM object without modifier. The modifier is a mandatory choice with `DONT_FIXATE`, so the producer picks the modifier that it can allocate. With no importer, the stream offers SHM only.
- The stream asks for `SPA_DATA_DmaBuf` only when the fixed format has a modifier.
- When an import fails, the consumer calls `report_dmabuf_failure(Some(modifier))` (or `None` for all modifiers). The loop removes the modifier from the offer and sends the formats again with `update_params`. With no modifier left, the stream is SHM only.
- A pure function, `select_path`, picks the path for each buffer (DMA-BUF with a modifier, SHM copy, or skip), so capture never goes black.

### Wayland: frame rate

- Each format object has `framerate` 0/1 (variable rate) and `maxFramerate` up to the target `fps`, so the compositor sends at most `fps` frames per second. KWin and xdg-desktop-portal-wlr honor it; the log shows the negotiated value.
- For a producer that ignores the cap, the `FramePacer` of the video loop drops the frames above `fps`.
- The video loop commits its pacer to a `PaceGate` once a frame keeps its slot (after the acquire wait). `on_process` gives back, before any copy or hold, the buffers that this pacer drops, so a 144 or 240 Hz monitor does not fill the channel.
- The consumer's pacer only moves forward from a committed state, so the gate drops only frames that the video loop would drop.

### Wayland: DMA-BUF and explicit sync

A DMA-BUF buffer becomes a `FrameData::DmaBuf` with the duplicated fds, the offset and stride of each plane, and the modifier. The frame holds the PipeWire buffer (`BufferHold`) until the consumer has imported it. The buffer then goes back to the stream through a command to the PipeWire loop.

With a DMA-BUF format, the stream also asks for explicit sync when a DRM render node has timeline syncobjs (`syncobj.rs`):

- A Buffers param with the mandatory meta `SPA_META_SyncTimeline` comes first, then the plain DMA-BUF param.
- Mutter on NVIDIA gives DMA-BUF buffers only with this meta (the NVIDIA driver puts no implicit fences on DMA-BUFs), and else falls back to SHM. KWin (Plasma 6) offers it too. xdg-desktop-portal-wlr and xdg-desktop-portal-hyprland do not offer the meta and take the plain param.
- A buffer with the meta has two `SPA_DATA_SyncObj` blocks after its planes: the acquire and the release timeline.
- **Acquire:** `on_process` does not wait. It puts the acquire point (a duplicated timeline fd, `AcquirePoint`) into the frame. The video loop waits for it before the import, 20 ms at most, else the frame is an `acquire_timeout` drop and gives its slot back. So the PipeWire thread never blocks.
- **Release:** the buffer holds a `ReleasePoint`, which signals the release point on drop: at once for a buffer that Nyxov does not use, else when the `BufferHold` drops after the GPU import. The producer reuses a buffer only after its release point signals.

### Wayland: portal session

- **App ID.** Before the first portal call, `portal_runtime` registers the process as host app `io.github.spizganed.Nyxov` (portal Registry), so the dialog names Nyxov. The installed desktop file is `io.github.spizganed.Nyxov.desktop` (also in the AppImage). If the register fails, the portal takes the app ID from the systemd unit in `/proc/self/cgroup` (`app-<ID>@x.service`, `app-<ID>-x.scope`), else an empty ID; `portal_runtime` computes the same ID.
- **Restore token.** The token file (`token.rs`) stores this app ID beside the token. A token of another app ID is not sent, because the portal refuses it and shows the dialog. An old file with only the token is sent once.
- **Cancel.** The start awaits each portal call through `Cancel::run`: a cancel closes the session (and its dialog) and `start` returns `Aborted` after it joins its thread. The new token is saved with no await after the `Start` answer, so a cancel never loses it.
- **End of the share.** While the stream runs, a task watches the session `Closed` signal ("Stop sharing" in the compositor). That signal, or a stream that goes `Unconnected` after `Streaming`, ends the capture with `ShareEnded`. `Paused` is not an end, because a format change passes through it.

### Direct capture

`direct_capture` (Linux, Wayland, off by default; tested on KDE with NVIDIA) reads the scanout buffer of the monitor through KMS (`nyxov-capture/src/kms.rs`). The daemon finds the planes and polls the framebuffer id without any right. The helper `nyxov-kms` hands over the buffers.

**Helper.** The daemon starts `/usr/local/libexec/nyxov-kms` with one end of a socket pair as fd 0.

- It takes no arguments and reads no environment. Each request has a version, a card index and a plane id.
- It checks each request: the version, at most 250 per second, a primary or cursor plane, and that the terminal in front is still the one of the start and belongs to the real uid.
- It turns `cap_sys_admin` on only for `GETFB2`. After the first request a seccomp filter kills it on any other system call than the few it needs.
- It cannot tell the daemon from another program of the same user. The group `nyxov` is the only gate.

**Portal.** `PortalReason` (`ipc.rs`) lists when the portal takes over, in the same pipeline. The capture goes back after 10 s at the earliest, then 20 s, up to 10 min. The lock state (`kms/desktop.rs`) fails closed: without an answer from logind or the screen saver the portal records. A missing helper, or one of another version, means the portal until the daemon restarts, with one log line.

**Setup.** `nyxov setup-direct-capture` (`nyxov-cli/src/direct.rs`) copies the helper. The switch in the app runs it through `pkexec` when the helper is missing or old (`nyxov-ui/src/ui/setup/direct.rs`), and goes off again when that fails. It refuses a folder that somebody else than root can change. Packages ship the helper without any right.

### X11

Without a portal, capture uses X11 MIT-SHM. The X server writes the root window into a memfd segment, and the capture thread copies it once into a shared frame buffer.

- With the Damage extension the thread grabs only after the server reports a change of the root window (`NON_EMPTY` report, re-armed before each grab). It sends no frame for an unchanged screen; the video loop repeats the last frame, as for a static Wayland screen.
- Without Damage it grabs every tick.
- The X11 grab has no cursor.

### Windows

- Windows.Graphics.Capture (`win_wgc.rs`) is the default, DXGI Desktop Duplication (`win_dxgi.rs`) the fallback.
- Frames are CPU copies, or D3D11 textures with `set_gpu_frames`.

### Which monitor

- **X11:** `capture.monitor` crops capture to an XRandR monitor (`monitor.rs`, `x11.rs`). A number from 1 selects that RandR monitor. `"active"` follows the monitor with the focused window (`_NET_ACTIVE_WINDOW`).
- **Wayland:** the ScreenCast portal requests `SourceType::MONITOR` with `multiple=false`. The choice in the portal dialog always wins, and the daemon logs a warning if a monitor number is set.

## Encode

`nyxov-encode` uses the FFmpeg libraries through `ffmpeg-next`.

### Encoder choice

- `backend::candidates` turns a GPU profile into an ordered list of encoders with option sets: NVENC for NVIDIA, VA-API (Linux) or AMF and Quick Sync (Windows) for AMD and Intel. The profile codec goes first, then HEVC, then H.264.
- A VA-API candidate has a full option set and a minimal set. `Encoder::open` tries each set in order and takes the first that opens.
- Software encoders (`libx264`, `libx265`) appear when the caller asks for them, and on Windows also as the last fallback.

### Frames into the encoder

`Encoder` returns packets with times in microseconds. It takes:

- **CPU frames** (NV12 or BGRA). It converts and downscales them with `libswscale` when the encoder needs a different format or profile `max_resolution` caps the size, keeping aspect ratio and even dimensions (`Encoder::open_scaled`, which takes the format of the source frames).
- **Shared CPU frames.** `Encoder::encode_shared` wraps the BGRA plane of a shared capture buffer (`Arc<Vec<u8>>`) in the FFmpeg frame with no copy. The frame holds a reference until FFmpeg drops it.
- **GPU frames.** `Encoder::open_gpu` and `encode_gpu` take `GpuFrame` values from the DMA-BUF importer, with the frames context of the first frame as `hw_frames_ctx`.

NVENC takes a BGRA frame as it is and converts it on the GPU, so a BGRA source has no `libswscale` step. A CPU frame for a VA-API encoder goes up through a VA-API NV12 frames context (`gpu::upload`) first.

### GPU import

`nyxov-encode::gpu` imports DMA-BUF frames with no CPU copy.

- `Importer::open(vendor)` loads its libraries with `dlopen` (`libloading`), so the binary also runs without them.
- `Importer::modifiers(fourcc)` lists the modifiers that it imports.
- `Importer::import` returns a `GpuFrame`, and only after the GPU has read the DMA-BUF.
- `Importer::import_deferred` can return earlier, with a `PendingRead`. Its drop waits for the GPU. The pipeline gives the frame to the encoder, then drops the `PendingRead`, then the captured buffer.

**NVIDIA, the copy engine** (`gpu/vkcopy.rs`, the default):

1. A Vulkan device on the CUDA GPU gets one queue of a family that can only transfer. That is the copy engine of the card, so the game keeps the graphics engine. The Vulkan functions come straight from the NVIDIA driver (`libEGL_nvidia.so.0`), not from the Vulkan loader: no other driver loads, and no implicit layer (Steam, MangoHud) can hook the instance.
2. The DMA-BUF becomes a `VkImage` with its modifier, once per buffer. The cache has the same rules as `Gl` below.
3. The queue copies the image into a linear buffer in video memory, and the CPU waits for the fence. The capture buffer can then go back.
4. CUDA maps the memory of that buffer (an opaque fd), and the frame for NVENC (`BGR0`, `RGB0`, or the 10-bit `X2RGB10` and `X2BGR10`) points to it. The buffers belong to the frames context, which lives as long as the encoder.
5. NVENC converts the RGB itself, with the matrix of the VUI. FFmpeg writes BT.601 there for RGB frames, so the encoder opens with an NV12 frames context and BT.709 tags (`gpu::nvenc_open_frames`). The clips are BT.709 limited, as on the GL path.
6. The mouse pointer: the capture cuts the image to its visible part, the queue also copies the few pixels under it into RAM, the CPU blends the pointer (`gpu/pointer.rs`), and the queue writes them back. No GL is needed.
7. A 10-bit desktop (KWin) and the 8-bit picture of a full screen game go into the same encoder. It writes 8 bits. When the encoder refuses a 10-bit picture, and for AV1 (not tested yet), GL makes 8-bit frames of them.

The copy cannot scale. While the encoder is open for such frames, a frame of another size goes through a GL blit into a frame of the same context, so the encoder and the replay go on. The next frame that fits takes the copy engine again. A Vulkan error turns the copy engine off, and GL makes the RGB frames from then on. EGL and GL load for the first frame that needs them, so Mesa's EGL (glvnd loads it next to NVIDIA's) stays out of the process until then.

The capture offers the modifiers that Vulkan can copy from. These are the uncompressed block-linear ones; GL reads them too. A compositor without them gives shared memory.

GL makes all frames, as NV12, when the first frame of the encoder needs scaling (a resolution cap), without the Vulkan driver, and with `NYXOV_VK_COPY=0`.

**NVIDIA, GL** (`gpu/cuda.rs`, `gpu/egl.rs`):

1. The EGL device of the CUDA GPU (`EGL_PLATFORM_DEVICE_EXT`) gets a surfaceless desktop GL context.
2. The DMA-BUF becomes an `EGLImage` (`EGL_EXT_image_dma_buf_import_modifiers`). `Gl` keeps up to 8 images with their texture and framebuffer, keyed by the device and inode of each plane buffer. So a PipeWire buffer is imported once and not for each frame (the import is the main driver cost). An image that 300 blits do not use is freed.
3. One shader pass converts it to NV12 (BT.709, limited range) in one R8 texture, the CbCr rows below the Y rows. It also scales with `GL_LINEAR` when `Importer::set_max_resolution` caps the size or the source size changed.
4. `cuGraphicsGLRegisterImage` maps that texture, and one `cuMemcpy2DAsync` copies it into a CUDA frame (`AV_PIX_FMT_CUDA`, software format `NV12`) from the CUDA device that FFmpeg creates.
5. NVENC gets the frame before the CPU waits for the GPU (`import_deferred`), but not when the encoder must open or repeats are due.

If the shader pass is not available, or with `NYXOV_NV12=0`, a GL blit into an RGBA8 texture gives an `RGB0` frame, and NVENC converts it. Without the copy engine, the modifier list comes from `eglQueryDmaBufModifiersEXT`, only entries with `external_only` false (a plain 2D texture target).

**AMD and Intel** (`gpu/vaapi.rs`): the DMA-BUF becomes an `AV_PIX_FMT_DRM_PRIME` frame. A filter graph `hwmap,scale_vaapi=format=nv12` (with `w=...:h=...` when scaling) gives a VA-API NV12 frame. A new source size makes a new graph on the same VA-API device, so the encoder takes its frames. This path is built and unit-tested for its pure parts. It is not tested on hardware.

### Audio encoder

`AudioEncoder` encodes one audio track with `libopus` (48 kHz stereo, 20 ms frames, 128 kbit/s by default), or with FFmpeg's `aac` for MP4 exports. Its packets also have times in microseconds.

### Replay buffer

`ReplayBuffer` keeps the packets behind a `Mutex`: up to 2 GiB in RAM, the older rest on disk.

- **Streams:** each packet has a stream index. Video is 0, audio tracks follow.
- **Eviction** drops whole video GOPs and keeps at least `buffer_seconds`, so the buffer always starts at a video keyframe. Without room for that it evicts earlier (one log line, `StatusInfo.capped`). Packets of other streams at or after the new keyframe stay, because a video encoder with delay pushes them before the keyframe.
- **`snapshot()`** copies the packet list. The data is shared through `Arc`, so a save does not block the encoder.
- **`save`** writes MKV or MP4 by stream copy with timestamps from 0. It drops audio packets that start before the first video keyframe, and writes the track title (`StreamParams.title`) and the language `und` for audio.
- **Above 2 GiB** (`with_overflow_dir`): when a GOP ends and the RAM part is over 2 GiB, the spill thread moves the oldest finished GOPs to `nyxov-buffer` in the cache folder, each once, one file per GOP. A replay that fits into 2 GiB writes nothing: the thread sleeps and the folder is not made. `push` never waits for the disk.
- **Limit on disk** (`total_limit`): before each write the thread reads the free space. It leaves 5 GiB free; at that point the disk part stops to grow. With less free space and under 2 GiB of files, nothing goes to disk (`may_spill`): the buffer stays in RAM, 2 GiB at most. After a write error the oldest GOPs go instead. A slow disk can leave 256 MiB more in RAM; above that the oldest GOPs go, those on disk first, because a clip has no gap.
- **All on disk:** with `buffer_storage = "disk"` in `config.toml` or the profile, the thread writes every finished GOP at once. The same disk limit counts, but the total never goes below 2 GiB.
- **A save** reads the packets back from disk one by one. A snapshot keeps the files it uses until it drops, also after an eviction.

`trim` and `mute_tracks` remux a file by stream copy and keep the title and the language. A trim starts at the keyframe at or before the in point.

### Export (the editor's Save)

`edit::export` does a trim and a gain for each audio track in one pass. It reuses the packet selection of `remux` (`mux::Selector`).

**Video.** The trim start is exact.

- If the video has a keyframe at the in point (1 ms tolerance) or there is no range, the video keeps its stream copy. A WebM output, two or more kept parts and video effects always encode it again.
- Else `export` decodes the video from the keyframe before the in point, drops the frames outside the range, and encodes it again with the Shrink encoder path (`backend::candidates`, `open_single_pass`, `VideoPipe`).
- That encode uses the codec of the source video (H.264, HEVC or AV1) and VBR at its bitrate. The candidates of that codec go first; the next candidate of the profile is the fallback when it cannot open.
- `ExportOptions::profile` and `backend` pick the encoder. Without a profile `export` detects the GPU.
- `export_gif` (`edit/gif_export.rs`) sends the same decoded and filtered frames to a GIF writer in place of the encoder (`Sink::Gif`): no audio, one palette for each frame, and only the pixels that changed are painted. The library does not list `.gif` files.

**Audio.** The tracks do not stay separate. The output has one track titled "All". When the video is copied, the container and gains stay as they are and at most one non-derived track is left, that track is copied and retitled. Else `mix::Mixer` makes it:

- It decodes each track that is not muted (gain 0.0), resamples it to 48 kHz stereo F32, multiplies it by its gain and adds the tracks. `AudioEncoder` encodes the sum: AAC in MP4, Opus in MKV and WebM (`DEFAULT_AUDIO_BITRATE`).
- The sum has no fixed divisor, so a quiet or silent track never lowers the others. A soft limiter bends only the peaks above 0.8 towards 1.0.
- The mixer waits until every open track has a block, so the tracks stay in sync.
- A track titled "All" in the input is derived (`mix::derived_all`): the mix leaves it out when other tracks exist, and the output gets a fresh "All" track.
- If all tracks are muted, the output has no audio track.
- The All track starts at the same output start as the video.

**Files, errors, progress.**

- `export` writes to a hidden `.<name>.<pid>.<seq>.part` file next to the output and renames it on success. On an error or a cancel it removes that file.
- It fails with `ExportError::Io` if the output exists or is the input. `ExportError::errno()` gives the OS error number of a file system failure.
- The progress callback gets the output time over the output length of the video, at most 100 times, and 1.0 at the end.
- The cancel `AtomicBool` is read for each packet.

### Shrink

`shrink` re-encodes a clip to a target size. The UI presets are 20 MB (Discord without Nitro), 25, 50 and 500 MB, and custom MB. 1 MB is 1 000 000 bytes.

**Budget.**

- `plan_bitrate` gives the video bitrate: 97 % of the target, minus the audio, with a floor of 150 kbit/s. A target below the floor is an error (`TargetTooSmall`).
- A low budget also lowers the resolution (`plan_resolution`).
- The audio is one track titled "All", from the same `mix::Mixer` as Save: all tracks except a derived "All", at the gains of the editor (1.0 by default).

| Output | Video | Audio | Audio when that is more than a quarter of the budget |
| :--- | :--- | :--- | :--- |
| MP4 | H.264, so it plays in Discord, browsers and phones | AAC, 128 kbit/s | 64 kbit/s |
| MKV | H.264 | Opus, 96 kbit/s | 48 kbit/s |
| WebM | AV1 (hardware first, then `libsvtav1`) | Opus, 96 kbit/s | 48 kbit/s |

The real audio size differs from the nominal rate, so `shrink` first encodes the mix alone to measure it, then sets the video bitrate.

**Encoders.** The candidates come from the GPU profile. Each one tries its option sets with the Shrink rate control on top.

- NVENC runs one pass with `rc=vbr` and `multipass=qres`. The slower high-efficiency pass uses `fullres` and preset p7.
- VA-API runs one pass in VBR mode, because VA-API has no 2-pass mode. It uploads the decoded frames in NV12 (`gpu::vaapi_upload_frames`).
- `libx264` and `libx265` run a real 2-pass with a stats file in a temporary directory.
- Fast `Auto` has no software fallback, except on Windows and `libsvtav1` for WebM. High-efficiency `Auto` prefers the software 2-pass.
- `shrink::has_encoder(profile, preference)` tells up front whether any candidate can run. `shrink` fails with `NoEncoder` before it makes a file when none can.

**The size target is a hard limit.** When the output is still over it, `shrink` encodes the video again. It scales the video bitrate to fit the target minus the measured audio, with a 95 % margin, at most 2 times (`ShrinkReport::retries` counts the tries). After that, or when the new bitrate is below the floor, it steps the resolution down. The progress of a retry maps into the rest of the 0..1 range. If the output is still over at the lowest step, the result is `TargetMissed` and no output file stays.

**Files.**

- `shrink` decodes with `libavcodec`, writes MP4 (with `faststart`), MKV or WebM, and reports progress from 0.0 to 1.0 through a callback.
- It writes to a hidden `.<name>.<pid>.<seq>.part` file next to the output and renames it on success. On an error or a cancel (`AtomicBool`) it removes only that file, so an existing output stays.
- It reads the container frame crop of the input video (for example the AV1 padding rows) and cuts it before scaling, so the output has the displayed size.

The daemon runs Shrink for `Request::Shrink` (`nyxov shrink <file> --target <MB>`) and writes `<stem>_<N>mb.<ext>` (`mp4`, `mkv` or `webm`) next to the input. See [Shrink jobs](#shrink-jobs).

## Audio

`nyxov-audio` gives each app that plays sound its own track, named after the app, and the microphone the track `Mic`.

| `audio_split` | Tracks |
| :--- | :--- |
| on | `All` first, then the microphone and one per app |
| off | `Desktop` (all apps) and `Mic`, no `All` |

`All` is the full mix: the `Mixer` adds each routed source to its own track and to `All`. Players play track 1, so a clip is never silent when one app track is.

On Linux:

1. A PipeWire thread watches the registry for app output streams (`Stream/Output/Audio`) and sources, and the `default` metadata for the default source.
2. The pure function `classify` maps each node to a track with `RoutingRules` (serde, with defaults).
3. The thread opens one capture stream for each routed node (`target.object` = the node serial, F32 48 kHz stereo) and sends `AudioChunk` values over a bounded channel.
4. The pure `Mixer` sums the chunks of each track into 20 ms blocks with pts on `CLOCK_MONOTONIC`, the clock of the video frames. A track without sources gives silence, so each track stays continuous.
5. `AudioEncoder` in `nyxov-encode` turns each block into Opus packets for the replay buffer.

**Save by voice** (`voice_save`, off by default; `nyxov_audio::voice`): the audio thread also gives the microphone chunks to the thread `nyxov-voice`. A gate makes 16 kHz mono and drops silence. Vosk 0.3.45 with a grammar of only `voice_phrase` hears the rest, and each word needs a confidence of 0.9. The UI downloads the library and the English model with pinned hashes into `voice` in the state folder (`nyxov-ui::voice`). Measured on Linux: 145 MB more private memory, no CPU time in silence, 35 or 36 of 36 phrases at each noise level (none, 10 dB, 3 dB), no false save in 268 s of clip sound. "Travis, clip that" does save.

## IPC

The daemon listens on a Unix domain socket. Clients are `nyxov` and `nyxov-ui`. The code is in `crates/nyxov-core/src/ipc.rs`.

### Socket and frames

- **Path:** `$XDG_RUNTIME_DIR/nyxov/daemon.sock`. If the variable is unset, the path is `/tmp/nyxov-$UID/daemon.sock`. The daemon creates the directory with mode 0700. On Windows it is `%LOCALAPPDATA%\nyxov\daemon.sock`.
- **Frame:** a `u32` little-endian header, then a `postcard` payload. The top 8 bits of the header are `PROTOCOL_VERSION`, the low 24 bits the payload length. The maximum payload is 1 MiB. Both sides reject a larger frame and a frame of another version.
- **Version:** a change to `Request` or `Response` bumps `PROTOCOL_VERSION`, so a mismatched peer gets a clear error.

### Requests and responses

Requests: `Clip`, `ClipLast(seconds)` (0 is an error), `Marker`, `Status`, `Pause`, `Resume`, `Toggle`, `Record`, `Shutdown`, `Shrink`, `Info`, `Restart`, `SetLive`, `ConfigureShortcuts`, `PreviewCue`, `PreviewCueAt`.

Responses: `Ok`, `Status(StatusInfo)`, `Info(DaemonInfo)`, `Clip(path)`, `Shrunk(path)`, `Progress(permille)`, `Error(String)`.

- **`Status`** has, among others, `buffering`, `paused`, `halted`, `buffer_seconds`, `capped`, `retained_seconds`, `drops` and `hotkey_hint`. `buffer_seconds` is the content in the live buffer now, `capped` says that a byte limit keeps it shorter than the replay length, and `retained_seconds` is the kept buffer of the last pipeline.
- **`Info`** reports the GPU (PCI id and vendor), the two profiles, the profile error if any, and the hotkey (`HotkeyInfo`: backend, bound trigger and `hint`). `recommended` is the probe pick, with no config key and no `[encode]` overrides. `active` has both applied and the B-frames clamped.
- **`Restart`** answers `Ok`, then the daemon stops like `Shutdown` and `main` runs `exec` on `/proc/self/exe` (valid after a package upgrade replaced the file) with the same `argv`. So the process keeps its PID and reads `config.toml` again.
- **`SetLive`** carries `LiveSettings` and applies them without a restart: save folder, `organize_by_game`, container, save sound, volume, key sounds, notifications, `pause_when_locked` and the limits of `auto_delete`. The UI sends it when `Config::restart_needed` is false and `Restart` otherwise.
- **`Clip`** waits for the save and then answers. **`Resume`** answers before the capture starts.

### Connections

- The daemon runs one thread for each client. State is behind a `Mutex`. One connection can carry many requests, and each gets its answer.
- The daemon closes a connection that sends no request for 30 s or does not read an answer for 10 s.
- `ipc::reply_timeout` gives the client wait: 10 s, 120 s for `Clip` and `ClipLast`, no limit for `Shrink` (the job ends when the client leaves).
- If the daemon is not running, `nyxov` prints an error and exits with code 1.

### Start and stop

- At start, the daemon removes an old socket file only if no daemon answers on it.
- **Update** (`nyxov-ui/src/update.rs`, `InstallKind`): AppImage, tarball, Windows installer and Windows zip update themselves. The zip is known by `nyxov-portable.txt`. Windows cannot delete a running program, so the old files move to `.nyxov-update-*` and go at the next start. The daemon stops first (`ipc::stop_and_wait`, also behind `nyxov quit`), so a save ends before its program goes.
- After an update the UI, or a starting daemon, stops a daemon of an older protocol (`ipc::stop_outdated`) and waits until it is gone, at most `STOP_WAIT` (90 s). A stopping daemon ends its saves (30 s) and track merges (30 s) first.
- On SIGINT or SIGTERM, the daemon removes the socket and exits.

## Daemon

`nyxov-daemon` owns one `Daemon` value (`crates/nyxov-daemon/src/lib.rs`), shared by the IPC threads, the controller, the hotkeys and the tray.

### Pipeline

`pipeline.rs` and `pipeline/` run one set of threads for each start:

1. **Video source.** `CaptureSource` (or, with `--synthetic`, a moving test pattern) sends `CapturedFrame` values over a bounded channel of 3 frames. When the channel is full, the source drops the frame and counts it. Capture never blocks on the encoder.
2. **Video encode.** Takes the frames, keeps a constant frame rate and pushes packets to the `ReplayBuffer` as stream 0. See below.
3. **Audio source.** `AudioCapture` (PipeWire), or sine tones with `--synthetic`. The `nyxov-audio-run` thread starts `AudioCapture` again after a failed start (PipeWire is not up yet at login) or a lost connection (an error on the PipeWire core), with the `Backoff` delay. Until then the tracks stay silent.
4. **Audio encode.** The `Mixer` makes 20 ms blocks for each track. An `AudioEncoder` for each track pushes Opus packets as the streams after the video, in the order of the [track table](#audio). `mux::save` marks the first audio stream as the default one.

The audio encode thread sleeps until the next block is ready, then takes all chunks that came. After 5 silent blocks in a row, a track reuses the last silent packet with a new time and does not encode, so a track with no sound costs almost no CPU.

Each pipeline thread holds an `ExitGuard`. A thread that ends before the stop, also by a panic, sets `failed`, and `reconcile` starts a new pipeline.

Drops count the frames lost before the encoder, by cause, and in the capture backend (`Diagnostics::dropped`). The log reports them at most once in 30 s.

#### Constant frame rate

The output has the profile `fps`.

- `FramePacer` (`nyxov-capture`) gives each frame a slot of `1/fps` s from its pts. A frame for a slot that has a frame is dropped before the import, so a fast producer gives at most `fps` frames per second.
- A slot with no new frame (a static screen: the compositor sends no frames) encodes the last frame again, 4 periods after the slot starts, once no frame waits in the channel. For a GPU frame this is `GpuFrame::new_ref`, so a repeat has no copy.
- Thus the packet count, the clip duration and the frame rate in the file agree, and the muxer writes the encoder rate (Matroska `DefaultDuration`).

#### Frame kinds and reopening

- `convert::to_video_frame` turns an SHM frame (BGRA order or NV12) into a `VideoFrame` with no copy. Other 4-byte orders are reordered into BGRA.
- A DMA-BUF frame goes to the GPU `Importer` (`convert::to_dmabuf` describes it), the capture buffer goes back to the stream, and the encoder takes the `GpuFrame`.
- The pipeline opens the importer for the profile vendor before the capture starts and gives the capture its modifiers. A rejected buffer makes the capture drop that modifier. 30 failed imports in a row or a failed GPU encoder open drop all of them.
- The encoder opens on the first frame, from the profile candidates (hardware, or libx264 when it records on the CPU or with `--synthetic`).
- A switch between DMA-BUF and SHM frames clears the buffer and opens the encoder again.

#### A new picture size

A game that changes the display mode, or `capture.monitor = "active"` on a monitor of another size, gives frames of a new size.

- The encoder stays open, and the frames are scaled to its size. So the buffer and a running recording go on. The picture is stretched to the full size, without bars: a 4:3 mode that fills the screen looks as the player saw it. A change between landscape and portrait always opens the encoder again and starts the buffer again.
- Who scales: `libswscale` (CPU frames), the shader pass (NVIDIA on Linux), `scale_vaapi` (not tested yet), or the D3D11 video processor (Windows, not tested yet). Frames of the encoder size take the same path as before.
- The encoder opens again at the new size, and the buffer starts again, only when all of this is true (`VideoSink::take_size`): the picture is larger than the encoder size (after `max_resolution`), no recording runs, and the buffer holds less than 2 s of video that is in no clip of the whole buffer. That is the case right after the start and right after a save. So a recorder that starts in a small mode does not stay small.
- A new start of the pipeline, or a capture on another GPU, always takes the current size.

#### AV1 crop

An AV1 encoder can code a larger picture than requested (`av1_vaapi` codes 1080 rows as 1088). `Encoder` reads the coded size from the AV1 sequence header (extradata, or the first packet) and calls `StreamParams::set_crop(right, bottom)` with the difference. That adds frame-cropping side data and sets the sample aspect ratio to 1:1. The muxer writes the crop as the MKV `PixelCrop*` or the MP4 crop, so players show the requested size. An export writes its header before the first packet, so `export_parameters` codes one frame with a second encoder when the extradata does not tell the size (`av1_vaapi`; not tested yet on a GPU that pads).

### Profiles at start

`pipeline_spec` resolves the profiles once at start (the GPU probe opens real encoders, so it runs once).

- The `active` profile takes the config `profile` key, then the `[encode]` overrides (`EncodeOverrides::apply`), then the B-frame clamp to the probed limit.
- The `recommended` profile uses the same probe result with no key and no overrides.

`Daemon` keeps both for `Info`. The hotkey backends write their backend and trigger to a shared `HotkeyInfo` when they bind.

### Capture modes

Config `[capture] mode`:

- `desktop`: the pipeline runs from start.
- `allowlist`: the controller reads `/proc/*/comm` and `argv[0]` every 2 s. The pipeline runs while a listed app runs (`allowlist::any_running`; the compare ignores case and `.exe`).
- `manual`: the daemon starts paused.

The UI picks apps for the allowlist from `running.rs`. While the picker is open, a background task scans `/proc` every 2 s and stores the name that `allowlist` compares (base name of `argv[0]`, else `comm`; no `.exe`).

- Steam games are the helper-free process with the most CPU under a `reaper ... SteamLaunch AppId=<id>` process. The title comes from `appmanifest_<id>.acf`.
- A `*.exe` process outside Steam is a Wine game.
- Other apps need a `.desktop` file (`Exec`, `StartupWMClass` or file name) or must play sound (`pwapps`).
- Lutris, Heroic and GPU load are not read.

### Controller: start, stop, retry

The controller thread calls `reconcile` every 500 ms. It starts the pipeline when it is not paused, not halted and the mode wants it, and stops it otherwise.

**Start.** `Pipeline::start` runs on a helper thread that `run_start` polls every 100 ms, with the `control` lock held. When the stop flag is set or the state no longer wants a pipeline (pause, halt, allowlist app gone), `run_start` cancels the start (`Cancel`: the portal session and its dialog close) and joins the helper. So SIGTERM, Quit and `nyxov pause` do not wait for the user, only one start runs at a time, and the token file is complete before a `Restart` exec.

**Retry.** A pipeline that failed or stopped by itself restarts with exponential backoff (`backoff.rs`: 2 s, doubled, at most 300 s). The backoff resets only when the new buffer holds min(`buffer_seconds`, 10) s, when the user resumes, after a suspend, or when a locked or idle session comes back. A pipeline that fails sooner keeps the backoff growing.

**Halt.** A portal cancel, or a stop of the share in the compositor (`Pipeline::share_ended`), sets `halted`: no start until the user resumes. `StatusInfo.halted` shows it, `nyxov status` prints it and the tray shows Start recording.

**GNOME lock.** GNOME ends the share when it locks. When the session is locked at that moment or within 2 s (`Inner::check_lock_halt`), the unlock takes the halt back and no warning shows. The lock watchers of `session.rs` start at the first ended share for this, also with `pause_when_locked` off.

**Pause and resume.** Pause calls `reconcile` at once. Resume wakes the controller and answers, so the client does not wait for the portal dialog.

### Pause while locked

With `pause_when_locked` (on by default) `session.rs` reports a locked session to `Daemon::set_away`. The watchers start when the setting is first on and block on signals:

- Linux: `LockedHint` of the logind session, and `ActiveChanged` of any `*.ScreenSaver` on the session bus.
- Windows: `WM_WTSSESSION_CHANGE` (lock and unlock only).

Idle does not count, because a desktop can call a game with a controller idle. Tested on KDE with `LockedHint`. The screen saver signal and Windows are (not tested yet).

- `Inner.away` is separate from `paused` and `halted`, so the unlock never resumes what the user paused.
- While a recording runs, the lock has no effect. When it ends in a locked session, the buffer pauses.
- Each source reports only a change of its own value, so a resume by hand wins until the next lock.

### The kept buffer

The daemon keeps the buffer of the last pipeline as `retained`, with the time it was kept. A clip uses it when the live buffer is empty, so a clip while paused or during a restart still works.

- It sets `retained` before the old pipeline stops. A new `retained` never replaces a fresh longer one.
- `retained` is cleared when the new pipeline is proven (the same min(`buffer_seconds`, 10) s).
- When `retained` is older than `buffer_seconds`, a clip ignores it and returns the empty-buffer error, and the next `reconcile` drops it.
- `StatusInfo.buffer_seconds` counts the live buffer only. `retained_seconds` counts a fresh `retained` buffer.

`reserve_clip_path` creates the clip file with `create_new`, so two saves at the same time get different names.

### Game of a clip

The game names the folder (`organize_by_game`) and goes into the file as the `game` tag (MKV natively, MP4 with `use_metadata_tags`).

1. `focus.rs` samples the focused app once per second into a `FocusRing` (about 3.6k samples at most).
2. `Daemon::game` counts the samples in the clip's time range, and `focus::clip_winner` picks the app with most samples (Nyxov itself ignored).
3. With no samples or a tie, the tied apps compete on the encoded audio bytes per app track in the saved snapshot (`audio_share`).
4. A tie there gives no winner and the old fallbacks apply: focused app now, running allowlist app, loudest app track.

The UI reads the tag with ffmpeg once per clip (cached next to the thumbnail) and falls back to the folder name. Recordings are tagged at the start (the file header is written then) from the samples of the last buffer length.

Where the focused app comes from (none opens a process handle):

- **Windows:** the foreground window plus a Toolhelp snapshot.
- **X11 and XWayland:** `_NET_ACTIVE_WINDOW` plus `/proc`.
- **Hyprland** (`.socket.sock`, `j/activewindow`) and **sway** (`SWAYSOCK`, `get_tree`): their IPC sockets (not tested yet on real desktops).
- **KWin and GNOME** give no native Wayland focus.

### Delete old clips

`auto_delete` is off by default and Linux only. After a save the daemon starts one background thread (nice 10, no timer) that moves old clips to the Trash. It does nothing while the limits are off.

**Which clips.** `cleanup::plan` (`nyxov-core`) lists the clips and the pure `cleanup::to_delete` decides. Settings shows the list of the same `plan` before the switch turns on. A clip counts when all of this is true:

- Its name comes from `reserve_clip_path`.
- It has the `nyxov_version` tag (recordings and edits do not). The tag needs the file opened, so the daemon keeps the answers in memory and opens each file once.
- It lies in the clip folder or, with `organize_by_game`, in the folder of its `game` tag.
- It is at least 24 hours past the later of its mtime and ctime, and 24 hours of the monotonic clock past its save by this daemon.

**Checks before each delete.** The Trash, a write lease (refused when a program has the file open), the size and time, and the stars. A file that cannot be checked is skipped; any other error ends the run with one log line.

**Stars.** They come from the `ui.toml` that the UI names in `SetLive` (at start, the one of the daemon). No file, a broken one, a `ui.toml.bak` or a second `ui.toml` in the config folder of the daemon: nothing is deleted.

**Trash.** `trash_ready` picks the same Trash folder as the `trash` crate and asks for the same mount and device as the clip, because the crate copies a file to the home drive when a rename fails.

**Limits.** A run deletes at most 50 clips and gives way to a save, a Shrink job and the exit. Windows is left out: a drive without a Recycle Bin can delete for good (not tested yet).

### Shrink jobs

A Shrink job runs in a child process: the daemon starts its own binary with the hidden `--shrink-job` argument (`shrink_job.rs`; `Options::job_exe` replaces the binary in tests).

Why: a use-after-free in libnvcuvid (NVIDIA driver 620). Freeing a young NVENC session while another NVENC session is open in the same process crashes, and the daemon records with NVENC.

1. The parent writes one JSON job spec to the child stdin.
2. The child writes JSON lines (`progress`, then `done` or `error`) to stdout. The client thread polls the child every 100 ms.
3. The parent sends SIGTERM when the daemon stops or the client closes the socket (`recv` with `MSG_PEEK` returns 0). The child then sets the shrink cancel flag, so `shrink()` removes its temporary file.
4. After 10 s the parent sends SIGKILL and removes the `.part` file of the child.

On an error, the daemon also removes the output file that `reserve_shrunk_path` made. `shutdown` waits up to 30 s for the active jobs, and a new job after stop is refused.

### Self test

`nyxov doctor full` first tests the running daemon over the socket (`nyxov-cli/src/selfcheck.rs`): the buffer grows, the save folder is writable, `ClipLast`, a 3 s recording, a Shrink to 2 MB, and the bound keys. It never starts the daemon, and it leaves a recording of the user alone. For each file it starts `nyxov-daemon --check-file` (hidden, `nyxov_encode::filecheck`), which decodes the whole file on the CPU and checks the tracks, their names, the length and that sound and picture end together. The `nyxov_version` tag of the clip shows if an older daemon still runs. The test deletes only the files that the daemon named in its answers, and the `.track<N>.mka` files of its recording. With `auto_delete` on (Linux) it saves no clip, because each save starts the cleanup. Each line has a mark (`OK`, `NOTE`, `SKIP`, `FAIL`), and the exit code is 1 after a `FAIL`.

Then it starts `nyxov-daemon --self-test` (hidden) with a limit of 120 s and prints its lines. A driver crash ends only the child, and the CLI says so. The child reads the config, picks the GPU and the profile like the recorder (`pipeline_spec`) and runs `nyxov_encode::selftest::run`. It opens no socket and no capture.

For H.264, HEVC and AV1 it encodes 3 s of a generated 1080p60 picture on the GPU, saves it as MKV and MP4 in a temporary folder and decodes both files on the CPU. It checks the codec, size, frame count, first keyframe, colours, PSNR and MP4 tag. It also reads back what the options asked for: colour tags, profile, level, keyframe distance, B-frames in a row (not for AV1), the bit rate of VBR and CBR, and the QP of the H.264 P-frames. It warns when HEVC or AV1 has more than 1.5 times the bit rate of H.264, or a PSNR more than 4 dB away. The capture and its import into the encoder are not part of the test.

### Hotkeys

The hotkeys, the tray, the sounds and the notifications are the desktop parts. Each one fails soft with one log line. The hotkeys and the tray do not run with `--headless`.

`hotkey.rs` has these actions: `save-clip`, `toggle-buffer`, `toggle-recording`, `save-last` and `marker` (the last two have no default key). They share one backend.

- **Wayland:** the `GlobalShortcuts` portal binds each action with the config key as the preferred trigger.
- **X11:** `XGrabKey` grabs the key on the root window. XKB detectable auto-repeat is on, and `PressFilter` triggers once for each physical press.
- **evdev** (`hotkey.evdev = true`) reads `/dev/input/event*`. It starts only when the portal and X11 backends fail or the session has neither, so one press never saves two clips. On Wayland with a mouse button as the save key it takes all keys instead of the portal, which cannot bind a mouse button, if it may open the devices.
- **Windows:** `RegisterHotKey`.

The default save key is `Alt+F10`, and `Alt+F9` on GNOME, where `Alt+F10` is "Toggle maximization" (`nyxov_core::gnome::default_save_key`).

**The hint.** `HotkeyInfo.hint` tells the user what to fix. `Status.hotkey_hint` copies it (after a warning when it records on the CPU), and the UI top bar shows it. It is `None` while a backend still binds and when a key is bound with no clash.

- If no backend works, or the portal binds `save-clip` with an empty trigger (Hyprland), the hint is a bind line for `XDG_CURRENT_DESKTOP` (`bind_hint`: sway `bindsym`, Hyprland `bind = ..., global, <app_id>:save-clip`, or the `hl.bind` line when it reads `hyprland.lua`, GNOME, else generic).
- When a backend binds on GNOME, the daemon runs `gsettings` (`gnome::installed_conflicts`). If a GNOME shortcut uses the same key, the hint is a warning.

**Portal support.** sway has no `GlobalShortcuts` backend, so its portal bind fails. GNOME needs `org.gnome.Settings.GlobalShortcutsProvider` from `gnome-control-center`. `nyxov doctor` reports `GlobalShortcuts` from the portals config of the session (`<desktop>-portals.conf`, then `portals.conf`, and the `.portal` files) and, on GNOME, from the bus names.

### Tray

`tray.rs` uses `tray-icon` with the `ksni` backend (D-Bus StatusNotifierItem, no GTK). A left click opens Nyxov. The right click opens the menu: Open Nyxov, status line, Save clip, Stop recording or Start recording (the IPC `Pause` and `Resume`), Start or Stop full recording, Open clips folder, Quit.

### Sounds and notifications

- **Save cue** (`cue.rs`): a sound that the code synthesizes (`cue_sound`; the default chime is two sine tones, 0.2 s), played with `rodio`. `nyxov-daemon --play-cue` (hidden) plays it once and exits.
- **Clip notification** (`notify = true`): `notify-rust` on Linux, a balloon of the tray icon on Windows (`tray::balloon`, not tested yet).
- **Key cues** (`Daemon::pause_key`, `Daemon::record_key`, `Daemon::marker_key`): a quiet synthesized sound on pause, resume, recording start, recording stop and a marker, after the action, at `cue_level` (50 is the normal loudness, 100 is twice that; `cue_volume` of 0.3.2 and older is read as half). Only the global keys give it, not the tray, the UI or the CLI. `key_cue = false` turns it off.
- **Warnings** (`Daemon::warn`): a desktop notification (on Windows not tested yet). A sound plays before its notification. While the notification server hangs (5 s), further ones are only log lines. `notify_warnings = false` leaves the log line and the sound; `notify` is for saved clips only. KDE keeps a warning on the screen whatever its timeout says, so `cue::close_warning` takes it away when the microphone or the sound works again, or the share dialog is answered (Linux).
- **On-screen note** (`overlay.rs`, `[overlay]`, off by default): a small text in a screen corner, drawn once on the CPU into a window of the daemon. No focus, no mouse input. The window and its thread exist only while a note shows; a new note replaces the text. A failure is one log line.
  - Windows: a topmost layered window with `WDA_EXCLUDEFROMCAPTURE`, so no capture has it. CS2 keeps independent flip while a note shows.
  - Wayland: a layer-shell surface on the overlay layer, in the clip too. A compositor without layer-shell (GNOME) shows nothing. X11: an override-redirect window with an empty input shape (not tested yet).

When a warning shows:

- **The buffer stopped,** one for each incident: 5 s after a halt (a pause, a resume or an exit in that time keeps it silent), after the 5th failure in a row (`Backoff::lasting`, about 30 s after the first), or at once when the config gives no pipeline. Only the failures have the error sound, and only after a buffer ran: not at login, not when the user ended the share.
- **A recording** ends by an error, or does not start from its key or the tray. The warning has the reason.
- **The microphone** should be recorded but gives nothing for 10 s (`mic.rs`), with the reason and the error sound. One for each incident: the next only after it worked for 10 s. A PC that has no microphone gives none.
- **The disk is almost full.** After a clip save the save thread reads the free space of the clip folder (`config::free_space`). Under 2 GB gives one, and the next only after a save with more free space.

## UI

`nyxov-ui` is a separate process. Its code is in `crates/nyxov-ui/src`.

### Files

| File | Job |
| :--- | :--- |
| `tokens.rs` | the only colours, sizes, type sizes and durations |
| `ui/app.rs`, `ui/app/` | `NyxovApp`, the window content: grid, filters, clip files, scan, capture, settings page, updates, dialogs |
| `ui/stage.rs`, `ui/stage/` | `Stage`, the Clip page: `inspector.rs` draws the right column, `jobs.rs` runs the jobs and draws the job card and the message, `dialogs.rs` draws Save & Share |
| `ui/widgets.rs` | shared widgets, `ClipAction` and `clip_menu` |
| `library.rs` | folder scan, the text of cards and the grid math (pure) |
| `thumbs.rs` | cached PNG thumbnails and durations, on the GPUI background executor |
| `media.rs` | FFmpeg probe, thumbnail, audio facts, the strip frames and the decoder thread |
| `video_gpu.rs`, `video_gpu_win.rs` | the player's GPU path on Linux (CUDA to Vulkan) and Windows (D3D11) |
| `playback.rs` | the preview audio |
| `edit.rs` | the editor rules (pure): trim, estimate, Save rules, output names, error text |
| `review.rs` | which clips are new for the review mode (pure) |
| `files.rs` | clip file actions: Trash, restore, show in the file manager |
| `daemon.rs` | IPC poll, Resume, Shrink, start of `nyxov-daemon`, and the footer text (pure) |
| `autostart.rs` | the autostart entry |
| `prefs.rs` | `ui.toml` (theme, sort, updates, player volume and mute) |

### Look and motion

- `Look` (theme, accent, icon tint and interface size) is a GPUI global. `Look::apply` also writes the gpui-kit `Theme`.
- The UI is flat: solid surfaces, 1 px borders, no gradients or shadows. A card is `palette.panel`, one step above the page (`canvas`).
- The accent (`ui.toml` `accent`, the brand red by default) fills `palette.signal`. The logo, a full recording, errors and delete are red with every accent, warnings and stars amber. `ui.toml` `look_version` moves an old default blue to red once. `signal_text` and `on_signal` keep it readable.
- Rubik (`fonts.rs`) is the one UI font. Numbers use `fonts::tnum()`.
- `Motion` has one role for each kind of change: `Press` (hover spring), `Panel` (a deleted card collapses), `Enter` (page, toast and new card: fade and 8 px rise), `Reveal`, `Slide`, `Pulse`, `Pop` (a new star). With reduced motion `Enter` keeps its fade and loses its rise, and the other movement roles take no time. "Reduce animations" (`reduce_motion` in `ui.toml`, off by default) turns that on; the system setting is not read.
- Shared motion lives in `ui/widgets.rs`: `marked` (one mark that glides to the picked item of a row), `Glide` (values on their way), `Grow` (a block whose height follows its content), `enter_from` (a page or list from the side of its tab). `ui/button.rs` wraps the button of the kit and fades its colours: use it, not the one of the kit.

### The window

`NyxovApp` owns the clip list, the selection, the daemon state and the page.

- **Screens.** `Screen::Main` has two pages (`Page`): the Library grid and the Clip page (the stage). Settings and the first-launch wizard are other screens; the wizard shows the minimal top bar (`TopBar::Minimal`).
- **Top bar** (`render_top_bar`, 38 px): the owl mark, Clips and Settings, the capture pills (replay buffer with pause, full recording; `Daemon stopped · Start` when the daemon is down), `?` (Shortcuts & Help) and, on Windows and on Linux with client-side decorations (`ui.toml` `custom_titlebar`), the window buttons. The close button follows `close_action`. Below it are the page and the update note.
- **Dialogs** use `widgets::modal`, messages use `widgets::Toast`.
- **Actions** (`ui/mod.rs`) carry every command, so each one has a key.
- **Page change:** it builds the final layout and runs one `Enter` animation (key `("page", n)`).

### The library grid

`render_grid` is one scroll area.

- Its lines are rows of cards in a virtual list (`grid_list`, a `ListState`), so only the lines in view render.
- The column count comes from the window width and `size::CARD_MIN_W`; the cards fill the row. The pure grid math is in `library.rs` (`fit_grid`, `grid_rows`, `grid_step`).
- A card eases its colour and rise with `Eased` (a `Press` spring on the hover state that the app keeps).
- A new clip fades in (`entering`), and a deleted card collapses (`leaving`, `Panel`) before its clip leaves the list.

### Clip actions

`ClipAction` has ToggleStar, CopyFile, Rename, ShowInFileManager and Delete. `clip_menu` is the right-click menu. `NyxovApp::clip_action` runs an action for a path; a card, the stage buttons and the keys (F2, Delete) all call it. The file work is blocking and runs on the background executor (`files.rs`):

- `trash_clip`: freedesktop Trash with the `trash` crate, then the thumbnail cache files.
- `restore_clip`: the newest Trash entry of the path.
- `show_in_file_manager`: D-Bus `org.freedesktop.FileManager1.ShowItems` with `zbus`; `xdg-open` of the folder when the call fails.

Delete moves the clip and selects the next one, or the one before it. The Clip page opens it, or goes back to the library when none is left. A toast "Clip moved to Trash" has Undo (`restore_clip`, then rescan and open). Deleting one clip in the library has no confirm dialog; the Clip page and a delete of several clips ask first.

**Review mode** (off by default) runs on the Clip page with a bar on top (`ui/app/review.rs`). `review.rs` says which clips are new: `ui.toml` `reviewed` keeps, per clip folder, a start time and the names decided since. Only names that Nyxov gives count, so edits, shrunk and renamed files do not.

### The Clip page

`Stage` is its own entity, so only the stage redraws at the video frame rate. It draws nothing while no clip is open.

- It owns the decoder, the play clock, the transport, the editor (trim, audio mix, format), the running Save or Shrink job and the message.
- It sends `StageEvent::Created` when a job made a clip and `StageEvent::Clip(ClipAction)` for the clip buttons of the inspector (star, copy, rename, show, delete).
- It lists only the separate tracks of a clip: it drops a track titled "All" when separate app tracks exist (`playback::derived_all_tracks`).
- The Audio Tracks list is a mixer: one line per track (name, mute, Always mute, 0 to 200 % slider). Censor and Crop follow below it, each in its own card. Playback speed is in the player bar. The panel scrolls in a low window; Save & Share stays in view.
- The layout follows the shape of the clip (`share_room` in `stage.rs`). A window that is too wide for it widens the right panel (22 to 34 rem), one that is too high gives the waveform more height (up to 4 rem). What still stays free has the page colour. The shape comes from the library thumbnail first, then from the decoder.
- The timeline is the seek bar: a click or a drag seeks, its ruler shows the time at the pointer, and it is a slider for the keyboard and screen readers. Only full screen has a thin seek bar.
- Shift+F switches the output format.

**Full screen** is a flag of `Stage`. F, the button at the right end of the transport or a double click on the picture turn it on. Escape leaves it before any other role, except an open dialog.

- `set_fullscreen` toggles the window. `NyxovApp` then draws only the stage, without the top bar, and the stage draws the picture with the transport over it (`render_overlay`). The decoder and the clock do not change.
- The controls fade out after `CONTROLS_HIDE` without pointer movement and back in on movement (`Reveal` role). GPUI has no hidden pointer, so the pointer stays.
- `NyxovApp::render` calls `sync_fullscreen`, so a window that the window manager took out of full screen, or a page change, clears the flag.
- The window leaves full screen to its earlier state, so a maximized window stays maximized.

### Start, scan, status

1. **Start:** read `config.toml` (save folder, hotkey) and `ui.toml`, register the bundled fonts, apply the look, open the window.
2. **Library:** scan the folder, newest first, and send each clip to the thumbnail workers. Their results come back over an async channel and update the cards. The poll task checks the folder time each second and scans again on a change.
3. **Status:** each second a background task sends `Status` and the top bar shows the result. A missing socket means "Daemon stopped" with Start. The first poll starts the daemon on its own (see [Who starts the daemon](#who-starts-the-daemon)).

### Play a clip

Enter or a click on a card shows the Clip page and opens a `Decoder` (one thread). The arrow keys move the selection in the grid; they do not open a clip. Escape first closes a dialog, leaves full screen, cancels a running job or hides the message. Then it, or the Library tab, returns to the grid with the same selection and scroll position.

**Picture.**

- The decoder uses NVDEC, VA-API or D3D11VA when it can, else the CPU. It scales each frame to the picture size on screen and decodes ahead into a queue of 3.
- NVDEC frames on Linux (`video_gpu.rs`) and D3D11VA frames on Windows (`video_gpu_win.rs`) reach the texture on screen without a copy through memory. If a step fails, the path turns off for the process and the player copies frames through memory as BGRA. VA-API takes that copy too. With `NYXOV_VAAPI_GPU=1` its frames go through a DMA-BUF into the Vulkan device (`video_gpu_drm.rs`, not tested yet on AMD and Intel).
- While a clip plays, the stage shows the newest frame that is due.
- A seek raises a generation number. Frames of an older generation are dropped.

**Sound** (`playback.rs`). On Linux `Player` has a mixer thread and a PipeWire thread.

- The mixer opens each audio stream of the clip, resamples to 48 kHz F32 stereo, adds the tracks at the gains of the editor (`TrackMix::output_gain`, so a muted track is silent) with the soft limiter of Save, and keeps 100 ms in a ring.
- The PipeWire stream takes frames from the ring and counts them. That count is the audio clock: while the audio plays, `Stage::media_now` is `base + played / 48000`, so the picture follows the sound. Without PipeWire or without a playable track, the wall clock runs.
- A track titled "All" is not played when separate app tracks exist; a clip with only that track, or that track and `Mic`, plays it.
- A seek empties the ring and starts a new epoch; the mixer then seeks its inputs. A gap in the timestamps of a track plays silence (`place`).
- The master volume and mute act in the PipeWire callback. The transport bar has a speaker button (M) and a slider, and `ui.toml` keeps them (`volume` in percent, `muted`).

**Trim range.** Play starts at In when the playhead is outside the range, and stops at Out; the next Play starts at In (`play_from`, `range_finished`). A seek outside the range stays possible.

### Edit a clip

- A marker is a Matroska chapter. `Recording::mark` keeps the press time, and `StreamWriter::add_chapters` adds the chapters before the trailer of the file. The editor reads them in `clip_facts` and shows a tick for each. Save and Shrink write no chapters.
- Opening a clip also starts a loader task: audio tracks, strip frames, then the waveform (`timeline::waveform`). The waveform is the loudness of the "All" track, or of all tracks when there is none, in 1200 bytes. The cache keeps it next to the strip frames.
- I, O and the handles set the range at any frame time (no keyframe snap). A press on a handle keeps the grab offset, so the handle does not jump. The drag follows the pointer by its delta, also outside the strip (the strip canvas registers window mouse events while a handle is held).
- Save runs `nyxov_encode::export` on the background executor and writes a new file next to the clip. Replace Original runs `export_replace` over the clip. Shrink sends `Request::Shrink` to the daemon.
- A new file makes the app scan the folder and open it on the Clip page.

## Why this design

- **Two processes.** The UI costs nothing when closed.
- **New cards** in a known generation work without a code change.
- **MP4 for clips, MKV for recordings.** Clips get shared, MP4 plays almost everywhere, and a file still plays when the save is cut off: FFmpeg writes fragments and makes a normal MP4 of them at the end (`hybrid_fragmented`). A partial MKV recording stays playable after a crash or a power loss. It is flushed every second, so about one second is lost. Both hold many audio tracks, and a cut at a keyframe keeps the video as a stream copy.
- **FFmpeg, not direct NVENC and VA-API code** (`ffmpeg-next`). One code path covers all backends, FFmpeg handles driver quirks, and tests run on any machine with `libx264`. Nyxov is not an OBS fork. The cost is a dependency on FFmpeg (8 or 9 development files) and on `libclang` at build time.
- **DMA-BUF import.** Some compositors (sway with the GLES renderer and `xdg-desktop-portal-wlr`) offer no shared memory buffers, and a CPU copy of each frame costs time. `libEGL` and `libcuda` load with `dlopen`, so the binary runs without NVIDIA.
- **`gpui-kit` with the GPUI Fast engine.** Its retained mode redraws only the views that changed. The player redraws the stage at the video frame rate, and the rest of the window must cost no CPU then. `gpui-fast` needs Rust 1.100, so `rust-toolchain.toml` pins it.
- **GPU profiles are TOML data** in `profiles/gpus/`, so the community can fix a default in a pull request. The match uses vendor and generation. PCI IDs are for overrides only.
- **My own FFmpeg in the packages.** See [Packaging](#packaging).

## Upload

The `share` module of `nyxov-cloud` sends a clip with one blocking HTTPS POST (`ureq` 3, rustls with the ring provider, no async runtime).

| Host | Keeps the file | Limit | Answer |
| :--- | :--- | :--- | :--- |
| Litterbox | temporary | 1 GB | link as plain text |
| Catbox | permanent | 200 MB | link as plain text |
| Gofile | | any size | JSON |
| Pomf | permanent | 1 GB | JSON |
| qu.ax | 30 days, no MKV | 256 MB | JSON |
| tmpfiles.org | 48 h | 100 MB | JSON |
| Streamable | 90 days (free plan) | 250 MB, 10 minutes | JSON with a short code |

- The body is multipart, built by a pure function and streamed from the file. A reader wrapper counts the bytes for progress and stops on cancel.
- The parser accepts only one `https://` link. A file over the host limit is refused before the request.
- The Upload popover runs it as the upload job and copies the link to the clipboard.
- `ui.toml` `link_hosts` holds the hosts that the share button and the Upload popover offer (Litterbox, Catbox and Gofile by default). With one host the share button uploads at once.
- Streamable needs the account of the user (HTTP basic). Without one, its button leads to the account form in Settings. `nyxov-ui::secret` keeps it in the Secret Service or the Credential Manager. No other host gets the header, and the account never gets into a log. Streamable documents no upload for other apps, so this can break. A real upload is not tested yet.
- `AppOptions.share_hosts` holds the API addresses, so tests use a local server.

## Packaging

Linux releases come from `.github/workflows/release.yml` on tags `v*`. `tools/build-linux.sh --inside` builds all four packages in a `debian:12` container, so glibc 2.36 is the floor. On a developer machine `tools/build-linux.sh` does the same release build in a podman container.

Files are in `packaging/linux`: cargo-packager (AppImage, deb), rpm metadata, AUR, Flatpak, systemd user unit.

**FFmpeg.** The deb, rpm, tarball and AppImage bundle Nyxov's own GPL FFmpeg 9.1 build (`tools/ffmpeg/build.sh`, sources pinned in `tools/ffmpeg/versions.env`; x264, dav1d, SVT-AV1, Opus, nv-codec-headers). Its libraries carry a `-nyxov` suffix (`libavcodec-nyxov.so.63`) so they never clash with the system FFmpeg. Licences and `BUILDINFO` ship in the package doc and licence dirs.

| Package | Where its FFmpeg is |
| :--- | :--- |
| deb, rpm | `/usr/lib/nyxov` |
| tarball | `lib/` next to the binaries |
| AppImage | inside itself |
| PKGBUILD | links the system FFmpeg |
| Flatpak | the `org.freedesktop.Platform.ffmpeg-full` extension |
| Windows installer | the Windows build of the same FFmpeg (also with AMF and libvpl), with its licences and a note on where the source is (`FFmpeg-SOURCE.txt`) |

**System libraries.** PipeWire and libva stay system libraries. The AppImage bundles FFmpeg and the other libraries, but not `libpipewire-0.3`, `libva*` and `libvulkan` (`excluded-libraries` in `Packager.toml`): these load plugins or drivers from a path set at build time, so the AppImage uses the copies of the host.
