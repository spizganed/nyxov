//! UI integration tests: the real `NyxovApp` in a headless window.

use std::path::Path;
use std::time::Duration;

use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, TestAppContext, WindowBounds, WindowOptions,
    px, size,
};
use nyxov_ui::daemon::DaemonState;
use nyxov_ui::edit::SaveBlock;
use nyxov_ui::library::SortKey;
use nyxov_ui::prefs::Prefs;
use nyxov_ui::tokens::{Look, ThemeName};
use nyxov_ui::ui::{self, ThemeLight};
use nyxov_ui::update::{InstallKind, UpdateMode, UpdateState};
use nyxov_ui::{AppOptions, NyxovApp};

fn options(save_dir: &Path, cache: &Path) -> AppOptions {
    AppOptions {
        config_path: cache.join("config/nyxov/config.toml"),
        config: nyxov_core::Config {
            save_dir: save_dir.to_path_buf(),
            ..Default::default()
        },
        first_launch: false,
        share_hosts: Default::default(),
        session: nyxov_ui::setup::Session::X11,
        save_dir: save_dir.to_path_buf(),
        config_error: None,
        hotkey: "Alt+F10".into(),
        socket: save_dir.join("no-daemon.sock"),
        daemon_program: "/nonexistent/nyxov-daemon".into(),
        thumbs_dir: cache.to_path_buf(),
        prefs_path: None,
        prefs: Prefs::default(),
        background: false,
        start_daemon: false,
        open: None,
        #[cfg(target_os = "linux")]
        handover: None,
        bench: None,
        bench_library: false,
        install: InstallKind::Other,
        update_api: None,
        update_key: test_key_public(),
    }
}

async fn open(opts: AppOptions, cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<NyxovApp>) {
    open_at(opts, size(px(1280.), px(1000.)), cx).await
}

async fn open_at(
    opts: AppOptions,
    window_size: gpui_kit::Size<gpui_kit::Pixels>,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<NyxovApp>) {
    // Keep the app off the real state dir: a real `last-crash.toml` would
    // show the crash banner in every test.
    static STATE: std::sync::Once = std::sync::Once::new();
    // SAFETY: every test runs this before the app starts; `Once` makes the
    // other tests wait, and std guards its own env reads with a lock.
    STATE.call_once(|| unsafe {
        std::env::set_var(
            "NYXOV_STATE_DIR",
            Path::new(env!("CARGO_TARGET_TMPDIR")).join("ui-state"),
        );
        // The Trash of the tests, not the real one. The clips are on the
        // same file system.
        std::env::set_var("XDG_DATA_HOME", std::env::temp_dir().join("nyxov-ui-test"));
    });
    cx.update(|cx| ui::init(&opts, cx));
    let out = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        window_size,
                    ))),
                    ..Default::default()
                },
                cx,
                move |window, cx| cx.new(|cx| NyxovApp::new(opts, window, cx)),
            )
        })
        .await
        .expect("open test window");
    cx.run_until_parked();
    out
}

/// A clip file. The bytes are not video, so its thumbnail fails, which the
/// row must survive.
fn clip(dir: &Path, name: &str, age_secs: u64) {
    let path = dir.join(name);
    std::fs::write(&path, b"not a video").unwrap();
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

#[gpui_kit::test]
async fn empty_library_says_how_to_save_a_clip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("library-empty").visible());
        assert!(window.try_find("clip-grid").is_none());
        assert!(window.find("open-clip-folder").visible());
        assert!(window.try_find("library-header").is_none());
        // No daemon: the top bar offers Start.
        assert!(window.find("status-text").visible());
        assert!(window.find("daemon-start").visible());
    })
    .unwrap();
    cx.update(|cx| assert!(app.read(cx).clips().is_empty()));
}

/// A lost or locked clip folder must not look like an empty library.
#[gpui_kit::test]
async fn a_lost_clip_folder_says_so_and_names_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let gone = dir.path().join("unplugged");
    let (handle, app) = open(options(&gone, cache.path()), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("library-empty").is_none());
        assert!(window.find("library-missing").visible());
        window.click("missing-settings", cx);
        window.render_frame(cx);
        assert!(window.find("folder-input").visible());
        window.press("escape", cx);
    })
    .unwrap();
    // The folder is back: the library shows it again.
    std::fs::create_dir(&gone).unwrap();
    cx.update(|cx| app.update(cx, |app, cx| app.rescan(cx)));
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("library-empty").visible());
    })
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |m| std::fs::set_permissions(&gone, std::fs::Permissions::from_mode(m));
        mode(0o000).unwrap();
        // Root (the CI container) reads it anyway.
        if std::fs::read_dir(&gone).is_err() {
            cx.update(|cx| app.update(cx, |app, cx| app.rescan(cx)));
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.find("library-error").visible());
            })
            .unwrap();
        }
        mode(0o755).unwrap();
    }
    // A new install has no clip folder yet: that is not an error.
    let mut opts = options(dir.path(), cache.path());
    opts.save_dir = nyxov_core::Config::default().resolved_save_dir();
    if !opts.save_dir.exists() {
        let (handle, _app) = open(opts, cx).await;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("library-empty").visible());
        })
        .unwrap();
    }
}

#[gpui_kit::test]
async fn arrow_keys_select_enter_opens_and_escape_goes_back(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    clip(dir.path(), "Nyxov_2026-12-09_14-03-22.mkv", 30);
    clip(dir.path(), "Nyxov_2026-12-09_14-05-00.mkv", 10);
    clip(
        dir.path(),
        &format!("{}.mkv", "very long name ".repeat(12)),
        60,
    );
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("library-empty").is_none());
        assert!(window.find("clip-grid").visible());
        window.press("right", cx);
        window.press("right", cx);
    })
    .unwrap();
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.clips().len(), 3);
        // 1280 px minus the padding (60 px) hold 4 cards of 16 rem with
        // 16 px gaps (16 px rem).
        assert_eq!(app.columns(), 4);
        let second = &app.clips()[1];
        assert_eq!(second.title, "14:03:22");
        assert_eq!(app.selected(), Some(second.path.as_path()));
        // The arrows select. Only Enter opens.
        assert_eq!(app.page(), ui::Page::Library);
        assert!(app.stage().read(cx).clip().is_none());
    });
    cx.update_window(handle, |_, window, cx| {
        window.press("left", cx);
        // Left at the first card stays there.
        window.press("left", cx);
    })
    .unwrap();
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.selected(), Some(app.clips()[0].path.as_path()));
    });
    // Down in a single row of cards stays.
    cx.update_window(handle, |_, window, cx| window.press("down", cx))
        .unwrap();
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.selected(), Some(app.clips()[0].path.as_path()));
    });
    cx.update_window(handle, |_, window, cx| {
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.find("nav-clips").visible());
        assert!(window.try_find("clip-grid").is_none());
    })
    .unwrap();
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.page(), ui::Page::Clip);
        assert_eq!(
            app.stage().read(cx).clip().map(|c| c.title.as_ref()),
            Some("14:05:00")
        );
    });
    // Escape leaves the clip. The selection stays.
    cx.update_window(handle, |_, window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.find("clip-grid").visible());
    })
    .unwrap();
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.page(), ui::Page::Library);
        assert_eq!(app.selected(), Some(app.clips()[0].path.as_path()));
        assert!(app.stage().read(cx).clip().is_none());
    });
    // The back button does the same.
    cx.update_window(handle, |_, window, cx| {
        window.press("enter", cx);
        window.render_frame(cx);
        window.click("nav-clips", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("clip-grid").visible());
    })
    .unwrap();
    cx.update(|cx| assert_eq!(app.read(cx).page(), ui::Page::Library));
}

#[gpui_kit::test]
async fn the_top_bar_reaches_the_library_and_settings(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("title-bar").visible());
        window.click("nav-settings", cx);
        window.render_frame(cx);
        // The top bar stays on the settings page.
        assert!(window.find("nav-clips").visible());
    })
    .unwrap();
    cx.update(|cx| assert_eq!(app.read(cx).screen(), ui::Screen::Settings));
    cx.update_window(handle, |_, window, cx| {
        window.click("nav-clips", cx);
        window.render_frame(cx);
        assert!(window.find("library-empty").visible());
    })
    .unwrap();
    cx.update(|cx| assert_eq!(app.read(cx).screen(), ui::Screen::Main));
}

#[gpui_kit::test]
async fn cards_are_one_flat_grid_with_a_toolbar(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    sized_clip(dir.path(), "today.mkv", 10, 10);
    sized_clip(dir.path(), "old.mkv", 20, 40 * 86_400);
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("library-header").visible());
        assert!(window.find("sort").visible());
        assert!(window.find("clip-count").visible());
        assert!(window.find(("filter", 0usize)).visible());
        // No day headers: both clips share one row.
        assert!(window.try_find(("day", 0usize)).is_none());
        assert!(window.try_find(("row", 0usize)).is_some());
        assert!(window.try_find(("row", 1usize)).is_none());
        app.update(cx, |a, cx| a.set_sort(SortKey::Oldest, cx));
        window.render_frame(cx);
        assert!(window.try_find(("row", 0usize)).is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_filter_menus_narrow_the_grid_and_clear_undoes_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let cs2 = dir.path().join("CS2");
    let er = dir.path().join("Elden Ring");
    std::fs::create_dir_all(&cs2).unwrap();
    std::fs::create_dir_all(&er).unwrap();
    clip(&cs2, "ace.mkv", 10);
    clip(&cs2, "clutch.mkv", 20);
    clip(&er, "boss.mp4", 30);
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(app.read(cx).shown().len(), 3);
        assert!(window.try_find("filter-chips").is_none());
        // The panel stays open, so more than one value can be picked. CS2 has
        // 2 clips and comes first.
        let press = |window: &mut gpui_kit::Window, id: (&'static str, usize), cx: &mut App| {
            window.click(id, cx);
            window.render_frame(cx);
        };
        window.click("filters", cx);
        window.render_frame(cx);
        press(window, ("facet-game", 0), cx);
        assert_eq!(app.read(cx).shown().len(), 2);
        press(window, ("facet-game", 1), cx);
        assert_eq!(app.read(cx).shown().len(), 3);
        press(window, ("facet-game", 0), cx);
        assert_eq!(app.read(cx).shown().len(), 1);
        // A second press takes the value back.
        press(window, ("facet-game", 1), cx);
        assert_eq!(app.read(cx).shown().len(), 3);
        // Two groups work together, and each has a chip.
        press(window, ("facet-format", 0), cx);
        assert_eq!(app.read(cx).shown().len(), 1, "one MP4");
        press(window, ("facet-game", 0), cx);
        assert_eq!(app.read(cx).shown().len(), 0, "no MP4 in CS2");
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("filter-panel").is_none());
        // The × of the format chip leaves the game.
        press(window, ("facet-format", 1000), cx);
        assert_eq!(app.read(cx).shown().len(), 2);
        // Clear all undoes the rest.
        window.click("filters-clear-bar", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).shown().len(), 3);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn daemon_states_change_the_footer(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    let info = nyxov_core::ipc::StatusInfo {
        buffering: true,
        paused: false,
        halted: false,
        buffer_seconds: 60,
        capped: false,
        retained_seconds: 0,
        drops: 0,
        hotkey_hint: None,
        recording: false,
        recording_seconds: 0,
        recording_path: None,
        direct_capture: Default::default(),
    };
    cx.update(|cx| {
        app.update(cx, |app, cx| app.on_daemon(DaemonState::Running(info), cx));
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // Recording: Pause action is offered in the top bar.
        assert!(window.find("daemon-action").visible());
    })
    .unwrap();
    cx.update(|cx| {
        app.update(cx, |app, cx| app.on_daemon(DaemonState::NotRunning, cx));
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // Stopped: one status pill with Start, no capture buttons.
        assert!(window.try_find("daemon-action").is_none());
        assert!(window.try_find("record-toggle").is_none());
        // Start with a missing binary reports the error, not a crash.
        window.click("daemon-start", cx);
    })
    .unwrap();
    // The next poll does not hide the reason. A daemon that runs does.
    let failed = |cx: &mut TestAppContext| {
        cx.update(|cx| matches!(app.read(cx).daemon(), DaemonState::Failed(_)))
    };
    let poll = |state: DaemonState, cx: &mut TestAppContext| {
        cx.update(|cx| app.update(cx, |app, cx| app.on_daemon(state, cx)));
    };
    assert!(failed(cx));
    poll(DaemonState::NotRunning, cx);
    assert!(failed(cx));
    poll(DaemonState::Running(running()), cx);
    poll(DaemonState::NotRunning, cx);
    assert!(!failed(cx));
}

#[gpui_kit::test]
async fn record_button_follows_the_recording(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    clip(dir.path(), "old.mkv", 60);
    clip(dir.path(), "rec.mkv", 5);
    let rec = dir.path().join("rec.mkv");
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    let status = |recording: bool| nyxov_core::ipc::StatusInfo {
        buffering: true,
        paused: false,
        halted: false,
        buffer_seconds: 60,
        capped: false,
        retained_seconds: 0,
        drops: 0,
        hotkey_hint: None,
        recording,
        recording_seconds: if recording { 75 } else { 0 },
        recording_path: Some(rec.clone()),
        direct_capture: Default::default(),
    };
    // Offline: no button; the top bar shows the daemon status.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("record-toggle").is_none());
        assert!(window.try_find("recording-time").is_none());
    })
    .unwrap();
    let set = |state: DaemonState, cx: &mut TestAppContext| {
        cx.update(|cx| app.update(cx, |app, cx| app.on_daemon(state, cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    set(DaemonState::Running(status(false)), cx);
    cx.update_window(handle, |_, window, _| {
        assert_ne!(window.find("record-toggle").disabled(), Some(true));
        assert!(window.try_find("recording-time").is_none());
    })
    .unwrap();
    assert_eq!(shown_titles(&app, cx), ["rec", "old"]);
    // Recording: the time shows, the tooltip names the file, and the file
    // that grows stays out of the list.
    set(DaemonState::Running(status(true)), cx);
    cx.update_window(handle, |_, window, _| {
        assert!(window.find("recording-time").visible());
        let label = window.find("record-toggle").label().unwrap().to_string();
        assert!(label.contains("rec.mkv"), "{label}");
    })
    .unwrap();
    assert_eq!(shown_titles(&app, cx), ["old"]);
    // Stopped: the file is back.
    set(DaemonState::Running(status(false)), cx);
    assert_eq!(shown_titles(&app, cx), ["rec", "old"]);
    // A click with no daemon behind the socket reports the error.
    cx.update_window(handle, |_, window, cx| window.click("record-toggle", cx))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("record-toggle").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn theme_action_changes_the_look(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, _app) = open(options(dir.path(), cache.path()), cx).await;
    cx.update(|cx| assert_eq!(Look::global(cx).theme, ThemeName::Oled));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.dispatch_action(Box::new(ThemeLight), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(Look::global(cx).theme, ThemeName::Light));
}

/// A real clip: `secs` of 320x180 H.264 (libx264, no B-frames) at 30 fps
/// with a keyframe each 0.5 s, in MKV. No audio.
fn video_clip(path: &Path, secs: u32) {
    test_clip(path, secs, None);
}

/// `video_clip`, with a silent AAC track if `sound`.
/// With `sound`, the second half has a noise of that level. No test plays one.
fn test_clip(path: &Path, secs: u32, sound: Option<f32>) {
    use ff::format::Pixel;
    use ffmpeg_next as ff;
    const FPS: i32 = 30;
    let (w, h) = (320, 180);
    ff::init().unwrap();
    let mut octx = ff::format::output(path).unwrap();
    // libx264: the bundled FFmpeg has no MPEG-4 encoder.
    let codec = ff::encoder::find_by_name("libx264").expect("libx264 encoder");
    let global = octx
        .format()
        .flags()
        .contains(ff::format::Flags::GLOBAL_HEADER);
    let mut enc = ff::codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()
        .unwrap();
    enc.set_width(w);
    enc.set_height(h);
    enc.set_format(Pixel::YUV420P);
    enc.set_time_base(ff::Rational(1, FPS));
    enc.set_frame_rate(Some(ff::Rational(FPS, 1)));
    enc.set_gop(15);
    if global {
        enc.set_flags(ff::codec::Flags::GLOBAL_HEADER);
    }
    let mut opts = ff::Dictionary::new();
    opts.set("preset", "ultrafast");
    opts.set("tune", "zerolatency");
    let mut enc = enc.open_as_with(codec, opts).unwrap();
    let index = {
        let mut ost = octx.add_stream(codec).unwrap();
        ost.set_parameters(&enc);
        ost.set_time_base(ff::Rational(1, FPS));
        ost.index()
    };
    let mut audio = sound.map(|_| {
        let codec = ff::encoder::find_by_name("aac").expect("AAC encoder");
        let mut enc = ff::codec::context::Context::new_with_codec(codec)
            .encoder()
            .audio()
            .unwrap();
        enc.set_rate(48_000);
        enc.set_channel_layout(ff::ChannelLayout::STEREO);
        enc.set_format(ff::format::Sample::F32(ff::format::sample::Type::Planar));
        enc.set_time_base(ff::Rational(1, 48_000));
        enc.set_flags(ff::codec::Flags::GLOBAL_HEADER);
        let enc = enc.open_as(codec).unwrap();
        let mut ost = octx.add_stream(codec).unwrap();
        ost.set_parameters(&enc);
        (enc, ost.index())
    });
    // The mark of a saved clip (an MKV keeps it).
    let mut meta = ff::Dictionary::new();
    meta.set("nyxov_version", "test");
    octx.set_metadata(meta);
    octx.write_header().unwrap();
    let ost_tb = octx.stream(index).unwrap().time_base();
    let drain = |enc: &mut ff::encoder::Video, octx: &mut ff::format::context::Output| {
        let mut pkt = ff::Packet::empty();
        while enc.receive_packet(&mut pkt).is_ok() {
            pkt.set_stream(index);
            pkt.rescale_ts(ff::Rational(1, FPS), ost_tb);
            pkt.write_interleaved(octx).unwrap();
        }
    };
    let mut frame = ff::frame::Video::new(Pixel::YUV420P, w, h);
    for n in 0..secs * FPS as u32 {
        // A moving gradient: P-frames code it well, so only the GOP
        // start is a keyframe.
        let stride = frame.stride(0);
        for (i, px) in frame.data_mut(0).iter_mut().enumerate() {
            *px = ((i % stride + i / stride) as u32 + n * 2) as u8;
        }
        frame.data_mut(1).fill(128);
        frame.data_mut(2).fill(128);
        frame.set_pts(Some(i64::from(n)));
        enc.send_frame(&frame).unwrap();
        drain(&mut enc, &mut octx);
    }
    enc.send_eof().unwrap();
    drain(&mut enc, &mut octx);
    if let Some((enc, index)) = audio.as_mut() {
        let tb = octx.stream(*index).unwrap().time_base();
        let mut frame = ff::frame::Audio::new(enc.format(), 1024, ff::ChannelLayout::STEREO);
        frame.set_rate(48_000);
        for ch in 0..2 {
            frame.data_mut(ch).fill(0);
        }
        let blocks = i64::from(secs) * 48_000 / 1024;
        for n in 0..=blocks {
            if n < blocks {
                if n == blocks / 2 {
                    for ch in 0..2 {
                        for (i, v) in frame.plane_mut::<f32>(ch).iter_mut().enumerate() {
                            *v = sound.unwrap_or(0.0) * if i % 100 < 50 { 1.0 } else { -1.0 };
                        }
                    }
                }
                frame.set_pts(Some(n * 1024));
                enc.send_frame(&frame).unwrap();
            } else {
                enc.send_eof().unwrap();
            }
            let mut pkt = ff::Packet::empty();
            while enc.receive_packet(&mut pkt).is_ok() {
                pkt.set_stream(*index);
                pkt.rescale_ts(ff::Rational(1, 48_000), tb);
                pkt.write_interleaved(&mut octx).unwrap();
            }
        }
    }
    octx.write_trailer().unwrap();
}

/// The marker keys jump between the chapters of a clip.
#[gpui_kit::test]
async fn marker_keys_jump_between_the_chapters(cx: &mut TestAppContext) {
    use ffmpeg_next as ff;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (plain, clip) = (cache.path().join("plain.mkv"), dir.path().join("clip.mkv"));
    video_clip(&plain, 3);
    // The same clip with two chapters.
    let mut ictx = ff::format::input(&plain).unwrap();
    let mut octx = ff::format::output(&clip).unwrap();
    let ist = ictx.stream(0).unwrap();
    let mut ost = octx
        .add_stream(ff::encoder::find(ff::codec::Id::None))
        .unwrap();
    ost.set_parameters(ist.parameters());
    for (i, ms) in [(1, 1000), (2, 2000)] {
        octx.add_chapter(i, ff::Rational(1, 1000), ms, ms, "Marker")
            .unwrap();
    }
    octx.write_header().unwrap();
    for (_, pkt) in ictx.packets() {
        pkt.write_interleaved(&mut octx).unwrap();
    }
    octx.write_trailer().unwrap();
    drop(octx);

    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    wait_for(cx, handle, &app, "the markers", |app, cx| {
        app.stage().read(cx).markers().len() == 2
    });
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    let near = |cx: &mut TestAppContext, to: f64| {
        let at = cx.update(|cx| stage.read(cx).position());
        assert!(at.abs_diff(secs(to)) < secs(0.04), "{at:?} != {to}");
    };
    cx.update(|cx| stage.update(cx, |s, cx| s.seek(Duration::ZERO, cx)));
    for (key, to) in [("n", 1.0), ("n", 2.0), ("n", 2.0), ("shift-n", 1.0)] {
        press_all(handle, &[key], cx);
        near(cx, to);
    }
}

/// Render until `done` is true. The decoder, the loader and Save run on
/// real threads, so this waits in real time (at most 10 s).
fn wait_for(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    app: &Entity<NyxovApp>,
    what: &str,
    mut done: impl FnMut(&NyxovApp, &App) -> bool,
) {
    for _ in 0..1000 {
        cx.run_until_parked();
        let stage = cx.update(|cx| app.read(cx).stage().clone());
        cx.update(|cx| stage.update(cx, |_, cx| cx.notify()));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        if cx.update(|cx| done(app.read(cx), cx)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

/// Open the only clip of `dir` and wait for its first frame.
async fn open_clip(
    dir: &Path,
    cache: &Path,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<NyxovApp>) {
    open_clip_with(options(dir, cache), cx).await
}

async fn open_clip_with(
    opts: AppOptions,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<NyxovApp>) {
    let (handle, app) = open(opts, cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("right", cx);
        window.press("enter", cx);
    })
    .unwrap();
    wait_for(cx, handle, &app, "the first frame", |app, cx| {
        let stage = app.stage().read(cx);
        stage.is_ready() && stage.trim().is_some()
    });
    (handle, app)
}

#[gpui_kit::test]
async fn the_editor_bar_shows_every_clip_action(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("Nyxov_2026-12-09_14-03-22.mkv"), 3);
    // The dialog fades in; reduced motion shows it at once.
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        for id in [
            "star-clip",
            "copy-clip",
            "rename-clip",
            "show-clip",
            "delete-clip",
            "copy-discord",
            "save",
            "save-replace",
            "share",
            "share-replace",
        ] {
            assert!(window.find(id).visible(), "{id}");
        }
        // The 3-step stepper is gone: one editor screen.
        assert!(window.try_find(("step", 0usize)).is_none());
        // Delete asks first; Cancel keeps the clip.
        window.click("delete-clip", cx);
        window.render_frame(cx);
        assert!(window.find("delete-clip-dialog").visible());
        window.click("clip-delete-cancel", cx);
        window.render_frame(cx);
        assert!(window.try_find("delete-clip-dialog").is_none());
    })
    .unwrap();
    cx.update(|cx| assert!(app.read(cx).stage().read(cx).clip().is_some()));
}

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

#[gpui_kit::test]
async fn trim_keys_set_in_and_out_and_save_writes_a_new_clip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let source = dir.path().join("Nyxov_2026-12-09_14-03-22.mkv");
    video_clip(&source, 3);
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;

    // Nothing changed: Save is disabled and says why.
    cx.update(|cx| {
        assert_eq!(
            app.read(cx).stage().read(cx).save_block(),
            Some(SaveBlock::NoChange)
        );
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("strip").visible());
        let save = window.find("save");
        assert_eq!(save.disabled(), Some(true));
        assert!(save.description().unwrap().contains("Nothing to save yet"));
    })
    .unwrap();

    // I at 1.2 s and O at 2.5 s stay where the playhead is (no keyframe snap).
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update(|cx| stage.update(cx, |s, cx| s.seek(secs(1.2), cx)));
    cx.update_window(handle, |_, window, cx| window.press("i", cx))
        .unwrap();
    wait_for(cx, handle, &app, "In to follow the playhead", |app, cx| {
        app.stage()
            .read(cx)
            .trim()
            .is_some_and(|t| t.start().abs_diff(secs(1.2)) < secs(0.05))
    });
    cx.update(|cx| stage.update(cx, |s, cx| s.seek(secs(2.5), cx)));
    cx.update_window(handle, |_, window, cx| window.press("o", cx))
        .unwrap();
    cx.update(|cx| {
        let trim = stage.read(cx).trim().unwrap();
        assert!(trim.end().abs_diff(secs(2.5)) < secs(0.02));
        assert_eq!(stage.read(cx).save_block(), None);
    });
    // J and L keep seeking; the range stays.
    cx.update_window(handle, |_, window, cx| {
        window.press("j", cx);
        window.render_frame(cx);
        assert_ne!(window.find("save").disabled(), Some(true));
        assert_ne!(window.find("reset-trim").disabled(), Some(true));
    })
    .unwrap();
    cx.update(|cx| assert!(stage.read(cx).trim().unwrap().end() > secs(2.4)));

    // Ctrl+S writes `Edit of <stem>.mkv`; the editor stays on the source,
    // and Open in the toast shows the new clip.
    cx.update_window(handle, |_, window, cx| window.press("ctrl-s", cx))
        .unwrap();
    let edited = dir.path().join("Edit of Nyxov_2026-12-09_14-03-22.mkv");
    wait_for(cx, handle, &app, "the saved clip", |app, cx| {
        app.stage().read(cx).job_source().is_none() && edited.exists()
    });
    // The original always survives a save.
    assert!(source.exists());
    let len = nyxov_ui::media::probe_duration(&edited).unwrap();
    assert!(len < secs(2.0), "saved length {len:?}");
    cx.update(|cx| assert_eq!(stage.read(cx).clip().unwrap().path, source));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("snack-text").visible());
        window.click("snack-open", cx);
    })
    .unwrap();
    wait_for(cx, handle, &app, "the new clip", |app, _| {
        app.selected() == Some(edited.as_path())
    });
}

#[gpui_kit::test]
async fn no_audio_note_and_format_cycle(cx: &mut TestAppContext) {
    use nyxov_ui::edit::Format;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 1);
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    // The audio facts load on a background thread.
    let mut found = false;
    for _ in 0..1000 {
        cx.run_until_parked();
        found = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.try_find("audio-empty").is_some()
            })
            .unwrap();
        if found {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(found, "the no audio note");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("audio-empty").visible());
        // Shift+F cycles the Save & Share format; Save keeps the container.
        window.press("shift-f", cx);
    })
    .unwrap();
    cx.update(|cx| {
        assert_eq!(stage.read(cx).share_format(), Format::WebM);
        assert_eq!(stage.read(cx).save_block(), Some(SaveBlock::NoChange));
    });
    cx.update_window(handle, |_, window, cx| {
        window.press("shift-f", cx);
    })
    .unwrap();
    cx.update(|cx| assert_eq!(stage.read(cx).share_format(), Format::Gif));
    // The dialog shows the GIF choices; a 1 s clip may run.
    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-u", cx);
        window.render_frame(cx);
        assert!(window.find("gif-options").visible());
        assert!(window.try_find("gif-block").is_none());
        assert_ne!(window.find("share-run").disabled(), Some(true));
    })
    .unwrap();
    cx.update(|cx| {
        stage.update(cx, |s, cx| {
            s.toggle_format(cx);
            s.toggle_format(cx);
        });
        assert_eq!(stage.read(cx).share_format(), Format::Mp4);
    });
}

#[gpui_kit::test]
async fn shrink_needs_the_daemon_and_runs_from_save_and_share(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 1);
    // The dialog fades in; reduced motion shows it at once.
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-shift-s", cx);
        window.render_frame(cx);
        assert!(window.find("share-dialog").visible());
        assert!(window.find("shrink-options").visible());
        // The daemon is stopped: the dialog says so, Export waits.
        assert!(window.find("shrink-block").visible());
        let run = window.find("share-run");
        assert_eq!(run.disabled(), Some(true));
        assert!(run.description().unwrap().contains("Start the recorder"));
    })
    .unwrap();

    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.on_daemon(DaemonState::Running(running()), cx)
        });
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // The 1 s clip fits under every preset: they are dimmed, the
        // custom size runs.
        assert_eq!(
            window.find(("shrink-preset", 20usize)).disabled(),
            Some(true)
        );
        assert!(window.try_find(("shrink-preset", 500usize)).is_some());
        assert_ne!(window.find("share-run").disabled(), Some(true));
        // The socket has no daemon behind it: the job fails and says so.
        window.click("share-run", cx);
    })
    .unwrap();
    wait_for(cx, handle, &app, "the shrink error", |app, cx| {
        let stage = app.stage().read(cx);
        stage.job_source().is_none() && stage.snack_error() == Some(true)
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("snack-text").visible());
    })
    .unwrap();
}

fn running() -> nyxov_core::ipc::StatusInfo {
    nyxov_core::ipc::StatusInfo {
        buffering: true,
        paused: false,
        halted: false,
        buffer_seconds: 60,
        capped: false,
        retained_seconds: 0,
        drops: 0,
        hotkey_hint: None,
        recording: false,
        recording_seconds: 0,
        recording_path: None,
        direct_capture: Default::default(),
    }
}

#[gpui_kit::test]
async fn save_and_share_dialog_switches_modes_and_escape_closes_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 1);
    // The dialog fades in; reduced motion shows it at once.
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("share", cx);
        window.render_frame(cx);
        assert!(window.find("share-dialog").visible());
        assert!(window.find("plan-badge").visible());
        window.click("mode-shrink", cx);
        window.render_frame(cx);
        assert!(window.find("shrink-options").visible());
        // A link host goes back to Original Quality.
        window.click(("share-host", 1usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("shrink-options").is_none());
        assert!(window.find(("share-time", 2usize)).visible());
    })
    .unwrap();
    cx.update(|cx| assert!(stage.read(cx).share_open()));
    cx.update_window(handle, |_, window, cx| window.press("escape", cx))
        .unwrap();
    cx.update(|cx| assert!(!stage.read(cx).share_open()));
    // With nothing left to close, Esc leaves the clip.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("clip-grid").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn split_key_slide_delete_and_undo_parts(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 3);
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    // S splits at the playhead; then In of the right part moves to 2 s.
    cx.update(|cx| stage.update(cx, |s, cx| s.seek(secs(1.5), cx)));
    cx.update_window(handle, |_, window, cx| window.press("s", cx))
        .unwrap();
    cx.update(|cx| {
        let trim = stage.read(cx).trim().unwrap();
        assert_eq!(trim.segments().len(), 2);
        assert!(trim.segments()[1].start.abs_diff(secs(1.5)) < secs(0.05));
    });
    cx.update(|cx| stage.update(cx, |s, cx| s.seek(secs(2.0), cx)));
    cx.update_window(handle, |_, window, cx| window.press("i", cx))
        .unwrap();
    // Drag the right part to the left: it slides as a whole and stops at
    // the Out of the left part.
    let len = cx.update(|cx| stage.read(cx).trim().unwrap().segments()[1].length());
    assert!(len < secs(1.4), "{len:?}");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let part = window.find(("segment", 1usize)).bounds();
        let from = part.center();
        let to = gpui_kit::point(from.x - px(400.), from.y);
        window.drag(from, to, cx);
    })
    .unwrap();
    cx.update(|cx| {
        let trim = stage.read(cx).trim().unwrap();
        let right = trim.segments()[1];
        assert!(right.start.abs_diff(secs(1.5)) < secs(0.02), "{right:?}");
        assert_eq!(right.length(), len);
    });
    // The inline x on hover deletes a part.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.hover(("segment", 0usize), cx);
        window.render_frame(cx);
        window.click(("remove-segment", 0usize), cx);
    })
    .unwrap();
    cx.update(|cx| {
        let trim = stage.read(cx).trim().unwrap();
        assert_eq!(trim.segments().len(), 1);
        assert!(trim.start().abs_diff(secs(1.5)) < secs(0.02));
    });
    // Undo brings the part back, Redo removes it again.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("undo", cx);
    })
    .unwrap();
    cx.update(|cx| assert_eq!(stage.read(cx).trim().unwrap().segments().len(), 2));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("redo", cx);
    })
    .unwrap();
    cx.update(|cx| assert_eq!(stage.read(cx).trim().unwrap().segments().len(), 1));
}

/// The waveform shows where the sound is; a clip without sound has none and
/// no gap for it.
#[gpui_kit::test]
async fn the_timeline_shows_a_waveform_only_with_sound(cx: &mut TestAppContext) {
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut heights = Vec::new();
    for sound in [Some(0.1), None] {
        let dir = tempfile::tempdir().unwrap();
        test_clip(&dir.path().join("clip.mkv"), 3, sound);
        let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
        if sound.is_some() {
            wait_for(cx, handle, &app, "the waveform", |app, cx| {
                !app.stage().read(cx).waveform().is_empty()
            });
            cx.update(|cx| {
                let wave = app.read(cx).stage().read(cx).waveform();
                let (quiet, loud) = wave.split_at(wave.len() / 2);
                assert!(quiet[..quiet.len() - 50].iter().all(|v| *v < 40));
                assert!(loud[50..loud.len() - 50].iter().all(|v| *v > 130));
            });
            // The next open reads it from the cache.
            let files = std::fs::read_dir(cache.path().join("strip")).unwrap();
            let waves = files.flatten().map(|f| f.path());
            assert_eq!(
                waves
                    .filter(|p| p.extension().is_some_and(|e| e == "wave"))
                    .count(),
                1
            );
        }
        // The lane is there until the clip turns out to have no sound.
        for _ in 0..500 {
            cx.run_until_parked();
            let gone = cx
                .update_window(handle, |_, window, cx| {
                    window.render_frame(cx);
                    window.try_find("waveform").is_none()
                })
                .unwrap();
            if gone || sound.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        cx.update_window(handle, |_, window, _| {
            assert_eq!(window.try_find("waveform").is_some(), sound.is_some());
            heights.push(window.find("strip").bounds().size.height);
        })
        .unwrap();
    }
    // This window has height to spare: it goes to the waveform, if any.
    let base = f32::from(nyxov_ui::tokens::size::STRIP.to_pixels(px(nyxov_ui::tokens::REM_PX)));
    assert!((f32::from(heights[1]) - base).abs() < 1.0, "{heights:?}");
    assert!(heights[0] > heights[1], "{heights:?}");
}

/// A 16:9 clip fills the room beside the panel in a normal window: no bars.
#[gpui_kit::test]
async fn the_picture_room_has_the_shape_of_the_clip(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    test_clip(&dir.path().join("clip.mkv"), 1, Some(0.1));
    for (w, h) in [(1920., 1040.), (1600., 900.), (1366., 768.)] {
        let (handle, app) =
            open_at(options(dir.path(), cache.path()), size(px(w), px(h)), cx).await;
        press_all(handle, &["right", "enter"], cx);
        let mut shapes = Vec::new();
        wait_for(cx, handle, &app, "the first frame", |app, cx| {
            app.stage().read(cx).is_ready()
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                shapes.push(window.find("stage-picture").bounds().size);
            })
            .unwrap();
        }
        // The layout rests.
        assert!(shapes.windows(2).all(|s| s[0] == s[1]), "{shapes:?}");
        let free = shapes[0].width - shapes[0].height * (16. / 9.);
        assert!(free < px(2.5), "{w}x{h}: {free:?} free at the sides");
        assert!(free > px(-60.), "{w}x{h}: {free:?} free above and below");
    }
}

/// A clip with `count` audio tracks.
fn many_tracks(dir: &Path, count: usize) {
    use ffmpeg_next as ff;
    let plain = dir.join("plain.mkv.tmp");
    let source = dir.join("one.mkv");
    test_clip(&source, 1, Some(0.1));
    std::fs::rename(&source, &plain).unwrap();
    let mut ictx = ff::format::input(&plain).unwrap();
    let mut octx = ff::format::output(&dir.join("clip.mkv")).unwrap();
    for n in 0..=count {
        let ist = ictx.stream(n.min(1)).unwrap();
        let mut ost = octx
            .add_stream(ff::encoder::find(ff::codec::Id::None))
            .unwrap();
        ost.set_parameters(ist.parameters());
        let mut meta = ff::Dictionary::new();
        meta.set("title", &format!("App {n}"));
        ost.set_metadata(meta);
    }
    octx.write_header().unwrap();
    for (stream, pkt) in ictx.packets() {
        let to = if stream.index() == 0 {
            0..=0
        } else {
            1..=count
        };
        for n in to {
            let mut pkt = pkt.clone();
            pkt.set_stream(n);
            pkt.rescale_ts(stream.time_base(), octx.stream(n).unwrap().time_base());
            pkt.write_interleaved(&mut octx).unwrap();
        }
    }
    octx.write_trailer().unwrap();
}

/// Twelve tracks scroll, also with the wheel over a volume slider, which
/// keeps its value.
#[gpui_kit::test]
async fn twelve_tracks_scroll_and_the_wheel_leaves_the_volume(cx: &mut TestAppContext) {
    use nyxov_ui::tokens::UiScale;
    cx.update(|cx| cx.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    many_tracks(dir.path(), 12);
    for (w, h) in [(1920., 1040.), (1040., 680.)] {
        let mut opts = options(dir.path(), cache.path());
        opts.prefs.ui_scale = UiScale::Larger;
        let (handle, app) = open_at(opts, size(px(w), px(h)), cx).await;
        press_all(handle, &["right", "enter"], cx);
        wait_for(cx, handle, &app, "the tracks", |app, cx| {
            let stage = app.stage().read(cx);
            stage.is_ready() && stage.mix().len() == 12
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let before = window.find(("track", 0usize)).bounds().top();
            let wheel = |y: f32| gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(y)));
            window.scroll(("gain", 1usize), wheel(-40.), cx);
            window.render_frame(cx);
            let after = window.find(("track", 0usize)).bounds().top();
            assert_eq!(before - after, px(40.), "{w}x{h}");
            // Down to the last control, above Save & Share.
            window.scroll("inspector-scroll", wheel(-5000.), cx);
            window.render_frame(cx);
            let last = window.find(("crop-shape", 4usize)).bounds();
            assert!(last.bottom() <= window.find("save").bounds().top());
        })
        .unwrap();
        cx.update(|cx| {
            let stage = app.read(cx).stage().read(cx);
            assert!(stage.mix().iter().all(|m| m.gain == 1.0 && !m.muted));
        });
    }
}

/// The timeline is the seek bar of the editor: press, drag, keys and the
/// time under the pointer. Full screen has a bar of its own.
#[gpui_kit::test]
async fn the_timeline_seeks_and_full_screen_keeps_a_bar(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 12);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    let near = |cx: &mut TestAppContext, to: f64| {
        let at = cx.update(|cx| stage.read(cx).position());
        assert!(at.abs_diff(secs(to)) < secs(0.15), "{at:?} != {to}");
    };
    // The pictures lie between the handles.
    let at = |window: &gpui_kit::Window, id: &'static str, fraction: f32| {
        let b = window.find(id).bounds();
        let handle = nyxov_ui::tokens::size::HANDLE_W.to_pixels(window.rem_size());
        let (left, width) = match id {
            "strip" => (b.left() + handle, b.size.width - handle * 2.),
            _ => (b.left(), b.size.width),
        };
        gpui_kit::point(left + width * fraction, b.center().y)
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("scrubber").is_none());
        let to = at(window, "strip", 0.5);
        let strip = window.find("strip").bounds().origin;
        window.click_at("strip", to - strip, cx);
        window.render_frame(cx);
    })
    .unwrap();
    near(cx, 6.0);
    cx.update_window(handle, |_, window, cx| {
        let (from, to) = (at(window, "strip", 0.5), at(window, "strip", 0.25));
        window.drag(from, to, cx);
        window.render_frame(cx);
        let strip = window.find("strip");
        assert_eq!(strip.role(), Some(gpui_kit::Role::Slider));
        assert_eq!(strip.label(), Some("Timeline"));
        assert!((strip.numeric_value().unwrap() - 3.0).abs() < 0.15);
        window.hover("strip", cx);
        window.render_frame(cx);
        assert!(window.find("scrub-tip").visible());
        // The next stop after the last button of the row.
        tab_to(window, "fullscreen", cx);
        window.press("tab", cx);
    })
    .unwrap();
    near(cx, 3.0);
    // The keys of the focused timeline.
    press_all(handle, &["right"], cx);
    near(cx, 8.0);
    press_all(handle, &["left"], cx);
    near(cx, 3.0);
    press_all(handle, &["home"], cx);
    near(cx, 0.0);
    press_all(handle, &["f"], cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("strip").is_none());
        let bar = window.find("scrubber").bounds();
        window.click_at("scrubber", at(window, "scrubber", 0.75) - bar.origin, cx);
    })
    .unwrap();
    near(cx, 9.0);
}

#[gpui_kit::test]
async fn comma_and_period_step_frames_home_and_end_jump(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 3);
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    // The clip has 30 frames a second.
    let frame = secs(1.0 / 30.0);
    let near = |cx: &mut TestAppContext, to: Duration| {
        let at = cx.update(|cx| stage.read(cx).position());
        assert!(at.abs_diff(to) < secs(0.005), "{at:?} != {to:?}");
    };
    cx.update(|cx| stage.update(cx, |s, cx| s.seek(secs(1.0), cx)));
    press_all(handle, &["."], cx);
    near(cx, secs(1.0) + frame);
    press_all(handle, &[".", ","], cx);
    near(cx, secs(1.0) + frame);
    // A step pauses first.
    press_all(handle, &["space"], cx);
    cx.update(|cx| assert!(stage.read(cx).is_playing()));
    press_all(handle, &[","], cx);
    cx.update(|cx| assert!(!stage.read(cx).is_playing()));
    press_all(handle, &["home"], cx);
    near(cx, Duration::ZERO);
    press_all(handle, &[","], cx);
    near(cx, Duration::ZERO);
    press_all(handle, &["end"], cx);
    // The container and the decoder round the length a little differently, and
    // until its picture comes the seek is half a frame before the last one.
    let at = cx.update(|cx| stage.read(cx).position());
    assert!(
        at.abs_diff(secs(3.0)) <= frame * 3 / 2 + secs(0.005),
        "{at:?}"
    );
}

#[gpui_kit::test]
async fn x_removes_the_active_part_and_keys_rest_behind_a_dialog(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 3);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    let parts =
        |cx: &mut TestAppContext| cx.update(|cx| stage.read(cx).trim().unwrap().segments().len());
    // One part: it stays.
    press_all(handle, &["x"], cx);
    assert_eq!(parts(cx), 1);
    cx.update(|cx| stage.update(cx, |s, cx| s.seek(secs(1.5), cx)));
    press_all(handle, &["s"], cx);
    assert_eq!(parts(cx), 2);
    // Delete asks about the clip; the editor keys rest behind the question.
    press_all(handle, &["delete", "x", ",", ".", "home", "end"], cx);
    cx.update_window(handle, |_, window, _| {
        assert!(window.find("delete-clip-dialog").visible());
    })
    .unwrap();
    assert_eq!(parts(cx), 2);
    cx.update(|cx| assert!(stage.read(cx).position().abs_diff(secs(1.5)) < secs(0.05)));
    press_all(handle, &["escape", "x"], cx);
    assert_eq!(parts(cx), 1);
    press_all(handle, &["ctrl-z"], cx);
    assert_eq!(parts(cx), 2);
}

/// With a tall crop a new box is inside it, a drag keeps it there, and a box
/// that a later crop hides can be brought back.
#[gpui_kit::test]
async fn a_censor_box_stays_in_the_crop(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 3);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    let look = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let e = stage.read(cx).effects().unwrap().clone();
            (e.crop.unwrap(), e.censors[0].clone())
        })
    };
    let inside = |cx: &mut TestAppContext| {
        let (crop, c) = look(cx);
        let ok = c.x >= crop.x - 1e-4
            && c.x + c.w <= crop.x + crop.w + 1e-4
            && c.y >= crop.y - 1e-4
            && c.y + c.h <= crop.y + crop.h + 1e-4;
        assert!(ok, "{crop:?} {c:?}");
    };
    let drag = |id: gpui_kit::ElementId, dx: f32, cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let from = window.find(id).bounds().center();
            window.drag(from, gpui_kit::point(from.x + px(dx), from.y), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    let click = |id: gpui_kit::ElementId, cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            window.click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    // 9:16 at the right side of the picture.
    click(("crop-shape", 2usize).into(), cx);
    drag("crop-rect".into(), 2000., cx);
    click("crop-toggle-btn".into(), cx);
    click("censor-add".into(), cx);
    inside(cx);
    for dx in [-900., 900.] {
        drag(("censor-box", 0usize).into(), dx, cx);
        inside(cx);
    }
    // The crop goes to the other side: the box is not in it.
    click("crop-toggle-btn".into(), cx);
    drag("crop-rect".into(), -2000., cx);
    click("crop-toggle-btn".into(), cx);
    let (crop, c) = look(cx);
    assert!(c.x > crop.x + crop.w);
    click("censor-fetch".into(), cx);
    inside(cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("censor-fetch").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn ctrl_z_takes_back_speed_censor_and_crop_edits(cx: &mut TestAppContext) {
    use nyxov_core::effects::{CensorStyle, VideoEffects};
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 3);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    let effects = |cx: &mut TestAppContext| -> VideoEffects {
        cx.update(|cx| stage.read(cx).effects().unwrap().clone())
    };
    let click = |id: &'static str, cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    let drag = |id: gpui_kit::ElementId, cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let from = window.find(id).bounds().center();
            let to = gpui_kit::point(from.x + px(60.), from.y + px(20.));
            window.drag(from, to, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };

    // Speed: the menu in the player bar.
    click("speed", cx);
    cx.update_window(handle, |_, window, cx| {
        window.click(("speed-preset", 50usize), cx);
    })
    .unwrap();
    assert_eq!(effects(cx).speed, 0.5);
    press_all(handle, &["ctrl-z"], cx);
    assert_eq!(effects(cx).speed, 1.0);
    press_all(handle, &["ctrl-shift-z"], cx);
    assert_eq!(effects(cx).speed, 0.5);
    press_all(handle, &["ctrl-z"], cx);

    // A censor box: add, style, time, move, remove.
    click("censor-add", cx);
    let added = effects(cx).censors[0].clone();
    click("censor-style-solid", cx);
    assert!(matches!(
        effects(cx).censors[0].style,
        CensorStyle::Solid { .. }
    ));
    press_all(handle, &["ctrl-z"], cx);
    assert_eq!(effects(cx).censors[0].style, CensorStyle::Blur);
    cx.update(|cx| stage.update(cx, |s, cx| s.seek(secs(1.0), cx)));
    click("censor-snap-start", cx);
    assert!(effects(cx).censors[0].start_ns > added.start_ns);
    press_all(handle, &["ctrl-z"], cx);
    assert_eq!(effects(cx).censors[0].start_ns, added.start_ns);
    cx.update(|cx| stage.update(cx, |s, cx| s.seek(Duration::ZERO, cx)));
    drag(("censor-box", 0usize).into(), cx);
    let moved = effects(cx).censors[0].clone();
    assert!(moved.x > added.x && moved.y > added.y, "{moved:?}");
    // The whole drag is one step.
    press_all(handle, &["ctrl-z"], cx);
    let back = effects(cx).censors[0].clone();
    assert_eq!((back.x, back.y), (added.x, added.y));
    press_all(handle, &["ctrl-shift-z"], cx);
    assert_eq!(effects(cx).censors[0].x, moved.x);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("censor-remove", 0usize), cx);
    })
    .unwrap();
    assert!(effects(cx).censors.is_empty());
    press_all(handle, &["ctrl-z"], cx);
    assert_eq!(effects(cx).censors.len(), 1);
    press_all(handle, &["ctrl-z", "ctrl-z"], cx);
    assert!(effects(cx).censors.is_empty());

    // A copy of a box, then the middle of the picture for a crop.
    click("censor-add", cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("censor-copy", 0usize), cx);
    })
    .unwrap();
    let both = effects(cx).censors;
    assert!(both.len() == 2 && both[1].x > both[0].x && both[1].end_ns == both[0].end_ns);
    press_all(handle, &["ctrl-z", "ctrl-z"], cx);
    click("crop-toggle-btn", cx);
    drag("crop-rect".into(), cx);
    click("crop-center", cx);
    let crop = effects(cx).crop.unwrap();
    assert!((crop.x * 2.0 + crop.w - 1.0).abs() < 1e-4, "{crop:?}");
    click("crop-reset", cx);

    // The bar over the timeline: an end changes the time, the bar moves it.
    click("censor-add", cx);
    cx.update(|cx| stage.update(cx, |s, cx| s.seek(secs(1.0), cx)));
    click("censor-snap-end", cx);
    let added = effects(cx).censors[0].clone();
    drag(("censor-bar-out", 0usize).into(), cx);
    let longer = effects(cx).censors[0].clone();
    assert!(longer.end_ns > added.end_ns && longer.start_ns == added.start_ns);
    press_all(handle, &["ctrl-z"], cx);
    drag(("censor-bar", 0usize).into(), cx);
    let moved = effects(cx).censors[0].clone();
    assert!(moved.start_ns > added.start_ns, "{moved:?}");
    assert_eq!(
        moved.end_ns - moved.start_ns,
        added.end_ns - added.start_ns,
        "{moved:?}"
    );
    press_all(handle, &["ctrl-z", "ctrl-z", "ctrl-z"], cx);
    assert!(effects(cx).censors.is_empty());

    // A crop shape: it opens the frame, a side grip keeps it, Escape ends it.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("crop-shape", 3usize), cx);
        window.render_frame(cx);
    })
    .unwrap();
    let square = effects(cx).crop.unwrap();
    drag(("crop-handle", 0usize).into(), cx);
    let smaller = effects(cx).crop.unwrap();
    assert!(smaller.w < square.w, "{smaller:?}");
    assert!((smaller.w / smaller.h - square.w / square.h).abs() < 0.01);
    press_all(handle, &["escape"], cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("crop-rect").is_none());
        assert!(window.find("crop-size").visible());
    })
    .unwrap();
    click("crop-reset", cx);
    assert!(effects(cx).crop.is_none());

    // Crop: turn on, drag, then undo both.
    click("crop-toggle-btn", cx);
    let first = effects(cx).crop.unwrap();
    drag("crop-rect".into(), cx);
    assert!(effects(cx).crop.unwrap().x > first.x);
    press_all(handle, &["ctrl-z"], cx);
    assert_eq!(effects(cx).crop.unwrap().x, first.x);
    press_all(handle, &["ctrl-z"], cx);
    assert!(effects(cx).crop.is_none());
    press_all(handle, &["ctrl-shift-z"], cx);
    assert!(effects(cx).crop.is_some());

    // A box in the cropped picture stays under the pointer.
    click("crop-toggle-btn", cx);
    click("crop-toggle-btn", cx);
    let crop = effects(cx).crop.unwrap();
    assert!(crop.w < 0.95, "{crop:?}");
    click("censor-add", cx);
    let place = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.find(("censor-box", 0usize)).bounds()
        })
        .unwrap()
    };
    let before = place(cx);
    drag(("censor-box", 0usize).into(), cx);
    let by = place(cx).origin - before.origin;
    assert!((by.x - px(60.)).abs() < px(1.), "{by:?}");
    assert!((by.y - px(20.)).abs() < px(1.), "{by:?}");
    press_all(handle, &["ctrl-z", "ctrl-z"], cx);
    assert!(effects(cx).censors.is_empty());

    // Behind a dialog Undo rests.
    press_all(handle, &["delete", "ctrl-z"], cx);
    assert!(effects(cx).crop.is_some());
}

#[gpui_kit::test]
async fn ctrl_z_takes_back_mute_and_a_volume_drag(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    test_clip(&dir.path().join("clip.mkv"), 3, Some(0.0));
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    wait_for(cx, handle, &app, "the audio track", |app, cx| {
        !app.stage().read(cx).mix().is_empty()
    });
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    let track = |cx: &mut TestAppContext| cx.update(|cx| stage.read(cx).mix()[0]);
    press_all(handle, &["alt-1"], cx);
    assert!(track(cx).muted);
    press_all(handle, &["ctrl-z"], cx);
    assert!(!track(cx).muted);
    press_all(handle, &["ctrl-shift-z", "ctrl-z"], cx);
    assert!(!track(cx).muted);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let slider = window.find(("gain", 0usize)).bounds();
        let from = slider.center();
        let to = gpui_kit::point(from.x + slider.size.width * 0.3, from.y);
        window.drag(from, to, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let louder = track(cx).gain;
    assert!(louder > 1.2, "{louder}");
    cx.update(|cx| assert!(!app.read(cx).prefs().track_gains.is_empty()));
    // One step, also for the level that the next clips start with.
    press_all(handle, &["ctrl-z"], cx);
    assert_eq!(track(cx).gain, 1.0);
    press_all(handle, &["ctrl-shift-z"], cx);
    assert_eq!(track(cx).gain, louder);
}

#[gpui_kit::test]
async fn save_and_share_shrinks_the_kept_parts_and_the_mix(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 3);
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.on_daemon(DaemonState::Running(running()), cx)
        })
    });
    cx.update(|cx| {
        stage.update(cx, |s, cx| {
            s.seek(secs(1.0), cx);
            s.split_at_playhead(cx);
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-shift-s", cx);
        window.render_frame(cx);
        window.click("preset-hq", cx);
        window.render_frame(cx);
        window.click("share-run", cx);
    })
    .unwrap();
    // The job result only lands once the executor runs.
    cx.update(|cx| {
        let s = stage.read(cx);
        assert!(!s.share_open());
        let (mb, edit) = s.running_shrink().expect("a shrink job");
        // The small clip fits every preset: the custom size (8 MB) runs.
        assert_eq!(mb, 8);
        assert_eq!(edit.segments_ns.len(), 2);
        assert_eq!(edit.segments_ns[0].0, 0);
        assert!((edit.segments_ns[0].1 - 1_000_000_000).abs() < 50_000_000);
        assert!(edit.tracks.is_empty());
        assert!(edit.high_efficiency);
        assert_eq!(edit.format, nyxov_core::ipc::ShrinkFormat::Mp4);
        assert_eq!(edit, &s.shrink_edit());
    });
}

#[gpui_kit::test]
async fn cancel_and_escape_cancel_the_running_job(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    video_clip(&dir.path().join("clip.mkv"), 1);
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.on_daemon(DaemonState::Running(running()), cx)
        })
    });
    for esc in [false, true] {
        // The job result only lands once the executor runs, so Cancel
        // comes first.
        cx.update(|cx| stage.update(cx, |s, cx| s.start_shrink(20, cx)));
        cx.update(|cx| assert!(stage.read(cx).job_source().is_some()));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("job-status").visible());
            if esc {
                window.press("escape", cx);
            } else {
                window.click("cancel-job", cx);
            }
        })
        .unwrap();
        wait_for(cx, handle, &app, "the cancel message", |app, cx| {
            let s = app.stage().read(cx);
            s.job_source().is_none() && s.snack_error().is_some()
        });
        // A cancel is no error; the unreachable daemon alone would be one.
        cx.update(|cx| assert_eq!(stage.read(cx).snack_error(), Some(false)));
        // The editor stays open.
        cx.update(|cx| assert!(stage.read(cx).clip().is_some()));
    }
}

fn setup_of(app: &Entity<NyxovApp>, cx: &mut TestAppContext) -> Entity<nyxov_ui::ui::Setup> {
    cx.update(|cx| app.read(cx).setup().cloned().expect("a setup page"))
}

#[gpui_kit::test]
async fn wizard_first_card_detects_language_and_theme(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut opts = options(dir.path(), cache.path());
    opts.first_launch = true;
    let (handle, _app) = open(opts, cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // The system gives the language and the theme: no card asks.
        assert!(window.try_find("language-picker").is_none());
        assert!(window.try_find(("theme", 0usize)).is_none());
        // The first card asks what to record and shows the GPU.
        assert!(window.find(("capture-mode", 0usize)).visible());
        assert!(window.find("gpu-panel").visible());
        assert!(window.find("wizard-count").visible());
        assert!(window.find(("wizard-theme", 2usize)).visible());
    })
    .unwrap();
}

/// Animations are on until the user turns them off in the app; the choice
/// works at once and stays in `ui.toml`.
#[gpui_kit::test]
async fn reduce_animations_is_a_setting_of_the_app(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    cx.update(|cx| assert!(!cx.reduce_motion()));
    for on in [true, false] {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            if on {
                window.press("ctrl-,", cx);
                window.render_frame(cx);
                click_category(window, nyxov_ui::setup::Category::App, cx);
            }
            scroll_settings_to(window, "reduce-motion", cx);
            window.click("reduce-motion", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.reduce_motion(), on);
            assert_eq!(app.read(cx).prefs().reduce_motion, on);
        });
    }
}

#[gpui_kit::test]
async fn wizard_opens_on_first_launch_and_walks_the_steps(cx: &mut TestAppContext) {
    use nyxov_ui::setup::Step;
    use nyxov_ui::ui::Mode;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut opts = options(dir.path(), cache.path());
    opts.first_launch = true;
    let config_path = opts.config_path.clone();
    let (handle, app) = open(opts, cx).await;
    cx.update(|cx| assert_eq!(app.read(cx).screen(), ui::Screen::Wizard));
    let setup = setup_of(&app, cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("wizard").visible());
        assert!(
            window.try_find("nav-clips").is_none(),
            "no library behind it"
        );
        // No Back on the first card, and no Cancel on the first launch.
        assert!(window.try_find("wizard-back").is_none());
        assert!(window.try_find("wizard-cancel").is_none());
        // Card 1 asks what to record. Specific apps without an app blocks Next and says why.
        window.click(("capture-mode", 1usize), cx);
        window.render_frame(cx);
        let next = window.find("wizard-next");
        assert_eq!(next.disabled(), Some(true));
        assert!(next.description().unwrap().contains("Add at least one app"));
        // Add an app by name in the Pick Running App dialog: Next works again.
        window.click("pick-app", cx);
        window.render_frame(cx);
        window.click("app-input", cx);
        window.input("cs2", cx);
        window.press("enter", cx);
    })
    .unwrap();
    // The input sends Enter as an event: it arrives when the update ends.
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("pick-done", cx);
        window.render_frame(cx);
        assert!(window.try_find("pick-app-dialog").is_none());
        assert_ne!(window.find("wizard-next").disabled(), Some(true));
        assert!(window.find(("app-chip", 0usize)).visible());
    })
    .unwrap();
    // Four cards: Welcome, Audio, Keys, Updates.
    assert_eq!(Step::ALL.len(), 4);
    for step in [Step::Audio, Step::Keys] {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("wizard-next", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(setup.read(cx).mode(), Mode::Wizard(step)));
    }
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("wizard-back", cx);
    })
    .unwrap();
    cx.update(|cx| assert_eq!(setup.read(cx).mode(), Mode::Wizard(Step::Audio)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("wizard-next", cx);
    })
    .unwrap();
    cx.update(|cx| assert_eq!(setup.read(cx).mode(), Mode::Wizard(Step::Keys)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.find("change-key").visible(),
            "X11 has the key recorder"
        );
        assert!(window.find("folder-input").visible());
        window.click("wizard-next", cx);
        window.render_frame(cx);
        assert!(window.find("update-mode").visible());
        assert!(window.try_find("reduce-motion").is_some());
        // This install cannot update itself: Install automatically is off.
        assert_eq!(window.find(("update-mode", 0usize)).disabled(), Some(true));
        assert_ne!(window.find(("update-mode", 1usize)).disabled(), Some(true));
        window.click(("update-mode", 2usize), cx);
        window.render_frame(cx);
        assert!(
            window
                .find("wizard-next")
                .description()
                .unwrap()
                .contains("start")
        );
        window.click("wizard-next", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(app.read(cx).prefs().updates, UpdateMode::Off));
    cx.update(|cx| {
        assert_eq!(app.read(cx).screen(), ui::Screen::Main);
        assert!(app.read(cx).setup().is_none());
    });
    let saved = nyxov_core::Config::load(&config_path).unwrap();
    assert_eq!(
        saved.capture,
        nyxov_core::CaptureMode::Allowlist {
            apps: vec!["cs2".into()]
        }
    );
    assert!(!nyxov_ui::setup::is_first_launch(&config_path));
}

#[gpui_kit::test]
async fn a_debug_switch_writes_its_key(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let opts = options(dir.path(), cache.path());
    let config_path = opts.config_path.clone();
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    let (handle, app) = open(opts, cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-,", cx);
        window.render_frame(cx);
        click_category(window, nyxov_ui::setup::Category::Troubleshooting, cx);
        assert!(window.find("run-selfcheck").visible());
        assert!(window.find("copy-diagnostics").visible());
        scroll_settings_to(window, "debug-gpu-frames", cx);
        window.click("debug-gpu-frames", cx);
        window.render_frame(cx);
        window.click("settings-save", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(app.read(cx).config().debug.gpu_frames, Some(false)));
    assert_eq!(
        nyxov_core::Config::load(&config_path)
            .unwrap()
            .debug
            .gpu_frames,
        Some(false)
    );
}

#[gpui_kit::test]
async fn settings_change_saves_config_and_reset_category_resets(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let opts = options(dir.path(), cache.path());
    let config_path = opts.config_path.clone();
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    std::fs::write(
        &config_path,
        "# my clips\nsave_dir = \"/tmp/x\"\nfuture_key = 1\n",
    )
    .unwrap();
    let (handle, app) = open(opts, cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-,", cx);
        window.render_frame(cx);
        assert!(window.find("settings").visible());
        // No changes: no save bar, no ↺.
        assert!(window.try_find("settings-save").is_none());
        assert!(!window.find("revert-buffer").visible());
        // Reset category is disabled: the values are the defaults.
        assert_eq!(window.find("reset-category").disabled(), Some(true));
        // 30 s replay length.
        window.click(("buffer", 1usize), cx);
        window.render_frame(cx);
        assert!(window.find("settings-save").visible());
        assert!(window.find("revert-buffer").visible());
        assert_ne!(window.find("reset-category").disabled(), Some(true));
        window.click("settings-save", cx);
        window.render_frame(cx);
        // Saved: the bar goes.
        assert!(window.try_find("settings-footer").is_none());
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(app.read(cx).config().buffer_seconds, Some(30)));
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        text.contains("# my clips") && text.contains("future_key = 1"),
        "{text}"
    );
    assert_eq!(
        nyxov_core::Config::load(&config_path)
            .unwrap()
            .buffer_seconds,
        Some(30)
    );
    let setup = setup_of(&app, cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("reset-category", cx);
        window.render_frame(cx);
        // The advanced card is below the fold in a small window.
        window.scroll(
            "settings-content",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-2000.))),
            cx,
        );
        window.render_frame(cx);
        window.find(("num-input", 0usize));
        window.scroll(
            "settings-content",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(2000.))),
            cx,
        );
        window.render_frame(cx);
        window.click(("settings-category", 2usize), cx);
        window.render_frame(cx);
        assert!(window.find("folder-input").visible());
        // Hotkeys: the input devices switch and the in-app shortcuts.
        window.click(("settings-category", 3usize), cx);
        window.render_frame(cx);
        window.find("hotkeys-card");
        window.find("app-shortcuts");
        if !cfg!(windows) {
            window.find("evdev");
        }
        window.press("escape", cx);
    })
    .unwrap();
    cx.update(|cx| {
        assert_eq!(setup.read(cx).draft().buffer_seconds, None);
        assert!(setup.read(cx).is_dirty(), "the reset waits for Save");
        assert_eq!(app.read(cx).screen(), ui::Screen::Main);
    });
}

/// Focus the input `id`, replace its text and let the events arrive.
/// An input sends its events when the update ends, so the caller ends the
/// update closure first.
fn retype(
    window: &mut gpui_kit::Window,
    id: impl Into<gpui_kit::ElementId>,
    text: &str,
    cx: &mut App,
) {
    window.click(id, cx);
    window.press("ctrl-a", cx);
    window.input(text, cx);
}

/// Open Settings on Recording with the config file in `cache`.
async fn recording_settings(
    dir: &Path,
    cache: &Path,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<NyxovApp>) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open(options(dir, cache), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-,", cx);
        window.render_frame(cx);
    })
    .unwrap();
    (handle, app)
}

#[gpui_kit::test]
async fn wayland_portal_owns_the_keys_it_bound(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut opts = options(dir.path(), cache.path());
    opts.session = nyxov_ui::setup::Session::Wayland;
    opts.config.hotkey.toggle_recording = String::new();
    let (handle, app) = open(opts, cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-,", cx);
        window.render_frame(cx);
        window.click(("settings-category", 3usize), cx);
        window.render_frame(cx);
        // No daemon facts yet: the save key waits for the desktop, the
        // other keys record a preferred key.
        window.find(("hotkey-wayland", 0usize));
        window.find("change-key-buffer");
        window.find("change-key-record");
    })
    .unwrap();
    let info = nyxov_core::ipc::DaemonInfo {
        gpu: None,
        vendor: None,
        recommended: None,
        active: None,
        profile_error: None,
        hotkey: nyxov_core::ipc::HotkeyInfo {
            backend: nyxov_core::ipc::HotkeyBackend::Portal,
            trigger: Some("Alt+F10".into()),
            hint: None,
            busy: false,
            buffer_trigger: Some("Ctrl+F8".into()),
            recording_trigger: None,
            save_last_trigger: None,
            marker_trigger: None,
        },
    };
    cx.update(|cx| app.update(cx, |app, cx| app.set_info(Some(info), cx)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // The portal bound the pause key: its block offers the desktop
        // dialog, not the recorder.
        window.find(("hotkey-wayland", 1usize));
        window.find(("hotkey-configure", 1usize));
        assert!(window.try_find("change-key-buffer").is_none());
        // An empty key is not in the portal yet: it still records.
        window.find("change-key-record");
        assert!(window.try_find(("hotkey-wayland", 2usize)).is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn only_pipeline_settings_restart_the_daemon(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    let info = nyxov_core::ipc::StatusInfo {
        buffering: true,
        paused: false,
        halted: false,
        buffer_seconds: 60,
        capped: false,
        retained_seconds: 0,
        drops: 0,
        hotkey_hint: None,
        recording: false,
        recording_seconds: 0,
        recording_path: None,
        direct_capture: Default::default(),
    };
    cx.update(|cx| {
        app.update(cx, |app, cx| app.on_daemon(DaemonState::Running(info), cx));
    });
    let setup = setup_of(&app, cx);
    cx.update(|cx| assert!(!setup.read(cx).restarts_daemon(), "no change"));
    // The save sound applies live.
    cx.update_window(handle, |_, window, cx| {
        window.click(("settings-category", 4usize), cx);
        window.render_frame(cx);
        window.scroll(
            "settings-content",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-2000.))),
            cx,
        );
        window.render_frame(cx);
        window.click(("cue-sound", 1usize), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.update(|cx| {
        assert!(setup.read(cx).is_dirty());
        assert!(!setup.read(cx).restarts_daemon());
    });
    // So does the pause while locked.
    cx.update_window(handle, |_, window, cx| {
        window.click(("settings-category", 0usize), cx);
        window.render_frame(cx);
        window.click("pause-when-locked", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.update(|cx| {
        assert!(
            !setup.read(cx).draft().pause_when_locked,
            "it is on by default"
        );
        assert!(!setup.read(cx).restarts_daemon());
    });
    // Direct capture is off until the user turns it on, and needs a restart.
    #[cfg(target_os = "linux")]
    {
        for on in [true, false] {
            cx.update_window(handle, |_, window, cx| {
                window.click("direct-capture", cx);
                window.render_frame(cx);
            })
            .unwrap();
            cx.update(|cx| {
                assert_eq!(setup.read(cx).draft().direct_capture, on);
                assert_eq!(setup.read(cx).restarts_daemon(), on);
            });
        }
    }
    // The replay length needs a restart.
    cx.update_window(handle, |_, window, cx| {
        window.click(("buffer", 1usize), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.update(|cx| assert!(setup.read(cx).restarts_daemon()));
}

#[gpui_kit::test]
async fn saving_card_phase_3_3_keys_round_trip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    let config_path = cache.path().join("config/nyxov/config.toml");
    cx.update_window(handle, |_, window, cx| {
        window.click(("settings-category", 3usize), cx);
        window.render_frame(cx);
        window.find("change-key-buffer");
        window.find("change-key-record");
        window.find("change-key-last");
        window.find("change-key-marker");
        window.click(("settings-category", 4usize), cx);
        window.render_frame(cx);
        // No daemon behind the socket: Preview is off.
        assert_eq!(window.find("play-cue").disabled(), Some(true));
        assert!(window.try_find("settings-footer").is_none());
        // Game folders stays hidden while it is off.
        assert!(window.try_find("organize-by-game").is_none());
        // The Sounds card sits below the fold. The Soft pop segment.
        window.scroll(
            "settings-content",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-2000.))),
            cx,
        );
        window.render_frame(cx);
        window.click(("cue-sound", 1usize), cx);
        window.render_frame(cx);
        window.scroll(
            "settings-content",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(200.))),
            cx,
        );
        window.render_frame(cx);
        window.click(("settings-category", 3usize), cx);
        window.render_frame(cx);
        // Esc cancels the recorder and keeps Settings open.
        window.click("change-key-record", cx);
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
        window.find("change-key-record");
        // A key without a modifier is a hotkey too.
        window.click("change-key-buffer", cx);
        window.render_frame(cx);
        window.press("home", cx);
        window.render_frame(cx);
        window.click("change-key-last", cx);
        window.render_frame(cx);
        window.press("end", cx);
        window.render_frame(cx);
        assert!(window.find("settings-footer").visible());
        window.click("settings-save", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let saved = nyxov_core::Config::load(&config_path).unwrap();
    assert_eq!(saved.hotkey.save_last, "End");
    assert_eq!(saved.hotkey.save_last_seconds, 30);
    assert!(!saved.organize_by_game && saved.save_cue);
    assert_eq!(saved.cue_sound, nyxov_core::CueSound::SoftPop);
    assert_eq!(saved.hotkey.toggle_buffer, "Home");
    assert_eq!(
        saved.hotkey.toggle_recording,
        nyxov_core::HotkeyConfig::default().toggle_recording
    );
    cx.update(|cx| assert!(app.read(cx).config().save_cue));
}

/// "Delete old clips" turns on only from the list of what goes, and a new
/// limit turns it off again.
#[cfg(target_os = "linux")]
#[gpui_kit::test]
async fn delete_old_clips_shows_the_list_before_it_turns_on(cx: &mut TestAppContext) {
    // Num::DeleteDays is the field with index 7.
    let field = ("num-input", 7usize);
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(90 * 24 * 3600);
    for name in [
        "Nyxov_2026-03-07_09-05-01.mkv",
        "Nyxov_2026-03-07_09-05-02.mkv",
    ] {
        let path = dir.path().join(name);
        video_clip(&path, 1);
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(old).unwrap();
    }
    let ui_toml = cache.path().join("ui.toml");
    let mut opts = options(dir.path(), cache.path());
    opts.prefs_path = Some(ui_toml.clone());
    opts.prefs.starred = ["Nyxov_2026-03-07_09-05-02.mkv".to_string()].into();
    opts.config.save_dir = dir.path().to_path_buf();
    let (handle, app) = open(opts, cx).await;
    let draft = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let setup = app.read(cx).setup().expect("Settings").read(cx);
            (setup.draft().auto_delete, setup.draft().auto_delete_days)
        })
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-,", cx);
        window.render_frame(cx);
        window.click(("settings-category", 2usize), cx);
        window.render_frame(cx);
        // No limit yet: the switch starts with 30 days.
        window.click("auto-delete", cx);
        window.render_frame(cx);
        assert_eq!(window.find("confirm-yes").disabled(), Some(true));
    })
    .unwrap();
    assert_eq!(draft(cx), (false, Some(30)));
    cx.run_until_parked();
    // The stars are in the file before the switch turns on.
    assert_eq!(Prefs::load(&ui_toml).starred.len(), 1);
    // The files are new on this disk, so nothing goes yet: their ctime
    // cannot be set. The list comes from the test.
    cx.update(|cx| {
        let setup = app.read(cx).setup().cloned().expect("Settings");
        assert_eq!(setup.read(cx).cleanup_preview(), Some(&Ok(Vec::new())));
        let clip = nyxov_core::cleanup::Clip {
            path: dir.path().join("Nyxov_2026-03-07_09-05-01.mkv"),
            bytes: 1_000_000,
            modified: old,
            changed: old,
            starred: false,
        };
        setup.update(cx, |s, cx| s.set_cleanup_preview(vec![clip], cx));
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("auto-delete-list").visible());
        window.click("confirm-yes", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(draft(cx), (true, Some(30)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        retype(window, field, "3", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(draft(cx), (false, Some(3)));
}

#[gpui_kit::test]
async fn a_bare_key_warns_and_the_notice_can_be_dismissed_or_hidden(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let prefs_path = cache.path().join("ui.toml");
    let mut opts = options(dir.path(), cache.path());
    opts.prefs_path = Some(prefs_path.clone());
    let (handle, _app) = open(opts, cx).await;
    let record = |key: &'static str, cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            scroll_settings_to(window, "change-key-buffer", cx);
            window.click("change-key-buffer", cx);
            window.render_frame(cx);
            window.press(key, cx);
            window.render_frame(cx);
        })
        .unwrap();
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-,", cx);
        window.render_frame(cx);
        window.click(("settings-category", 3usize), cx);
        window.render_frame(cx);
        // A combo has no warning.
        assert!(window.try_find("notice-bare-key").is_none());
    })
    .unwrap();
    record("home", cx);
    cx.update_window(handle, |_, window, cx| {
        window.find("notice-bare-key");
        scroll_settings_to(window, "notice-bare-key", cx);
        window.click("notice-bare-key", cx);
        window.render_frame(cx);
        window.click("notice-bare-key-dismiss", cx);
        window.render_frame(cx);
        assert!(window.try_find("notice-bare-key").is_none());
    })
    .unwrap();
    // Dismiss lasts until the next change.
    assert!(Prefs::load(&prefs_path).hidden_notices.is_empty());
    record("k", cx);
    cx.update_window(handle, |_, window, cx| {
        window.find("notice-bare-key");
        scroll_settings_to(window, "notice-bare-key", cx);
        window.click("notice-bare-key", cx);
        window.render_frame(cx);
        window.click("notice-bare-key-hide", cx);
        window.render_frame(cx);
        assert!(window.try_find("notice-bare-key").is_none());
    })
    .unwrap();
    record("end", cx);
    cx.update_window(handle, |_, window, _cx| {
        assert!(window.try_find("notice-bare-key").is_none());
    })
    .unwrap();
    assert_eq!(Prefs::load(&prefs_path).hidden_notices, ["bare-key"]);
    // A new window loads the file and keeps the notice hidden.
    let mut opts = options(dir.path(), cache.path());
    opts.prefs = Prefs::load(&prefs_path);
    opts.prefs_path = Some(prefs_path);
    let (handle, _app) = open(opts, cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-,", cx);
        window.render_frame(cx);
        window.click(("settings-category", 3usize), cx);
        window.render_frame(cx);
        window.click("change-key-buffer", cx);
        window.render_frame(cx);
        window.press("home", cx);
        window.render_frame(cx);
        assert!(window.try_find("notice-bare-key").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn audio_card_record_mic_switch_round_trips(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    let config_path = cache.path().join("config/nyxov/config.toml");
    cx.update_window(handle, |_, window, cx| {
        window.click(("settings-category", 1usize), cx);
        window.render_frame(cx);
        window.click("record-mic", cx);
        window.render_frame(cx);
        window.click("settings-save", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!nyxov_core::Config::load(&config_path).unwrap().record_mic);
    cx.update(|cx| assert!(!app.read(cx).config().record_mic));
}

#[gpui_kit::test]
async fn wizard_audio_presets_update_config(cx: &mut TestAppContext) {
    use nyxov_core::AudioPreset;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut opts = options(dir.path(), cache.path());
    opts.first_launch = true;
    let (handle, app) = open(opts, cx).await;
    let setup = setup_of(&app, cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("wizard-next", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        // GameOnly sets split=true, record_mic=false.
        window.click(("audio-preset", 3usize), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.update(|cx| {
        let d = setup.read(cx).draft();
        assert_eq!(d.audio_preset, AudioPreset::GameOnly);
        assert!(d.audio_split);
        assert!(!d.record_mic);
    });
    cx.update_window(handle, |_, window, cx| {
        // SingleTrack sets split=false, record_mic=true.
        window.click(("audio-preset", 4usize), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.update(|cx| {
        let d = setup.read(cx).draft();
        assert_eq!(d.audio_preset, AudioPreset::SingleTrack);
        assert!(!d.audio_split);
        assert!(d.record_mic);
    });
}

#[gpui_kit::test]
async fn the_save_bar_shows_only_with_unsaved_changes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        assert!(window.try_find("settings-footer").is_none());
        window.click(("fps", 0usize), cx);
        window.render_frame(cx);
        assert!(window.find("settings-footer").visible());
        assert!(window.find("settings-discard").visible());
        // Discard drops the change and the bar.
        window.click("settings-discard", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-footer").is_none());
    })
    .unwrap();
    let setup = setup_of(&app, cx);
    cx.update(|cx| assert!(!setup.read(cx).is_dirty()));
}

/// The Encoder setting explains Auto and the CPU cost in a tooltip, in plain
/// words and in one short line.
#[gpui_kit::test]
async fn the_encoder_setting_has_a_plain_description(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, _app) = recording_settings(dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let hint =
            nyxov_ui::i18n::t("Auto picks the GPU that shows your game. CPU can lower game FPS.");
        assert!(hint.chars().count() <= 70);
        let picker = window.find("encoder-picker");
        assert!(picker.visible());
        assert_eq!(picker.description(), Some(hint));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_encoder_dropdown_writes_the_gpu_and_software_keys(cx: &mut TestAppContext) {
    use nyxov_core::gpu::PciGpu;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let config_path = cache.path().join("config/nyxov/config.toml");
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    let setup = setup_of(&app, cx);
    let uhd = PciGpu {
        vendor_id: 0x8086,
        device_id: 0x9bc5,
        vram_bytes: None,
    };
    let rtx = PciGpu {
        vendor_id: 0x10de,
        device_id: 0x2684,
        vram_bytes: None,
    };
    cx.update(|cx| setup.update(cx, |s, cx| s.set_gpus(vec![uhd, rtx], cx)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // The dropdown lists Auto, each GPU and the CPU.
        window.click("encoder-picker", cx);
        window.render_frame(cx);
        for ix in 0..4usize {
            assert!(window.find(("encoder-option", ix)).visible());
        }
        assert!(window.try_find(("encoder-option", 4usize)).is_none());
        // Auto, Intel, NVIDIA, CPU.
        window.click(("encoder-option", 2usize), cx);
        window.render_frame(cx);
        window.click("settings-save", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let saved = nyxov_core::Config::load(&config_path).unwrap();
    assert_eq!(saved.gpu.as_deref(), Some("10de:2684"));
    assert!(!saved.encode.software);
    // The CPU entry sets software encoding.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("encoder-picker", cx);
        window.render_frame(cx);
        window.click(("encoder-option", 3usize), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.update(|cx| assert!(setup.read(cx).draft().encode.software));
    // The ↺ of the row goes back to Auto; Reset category clears the rest.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("revert-encoder", cx);
        window.render_frame(cx);
        window.click("reset-category", cx);
    })
    .unwrap();
    cx.update(|cx| {
        assert_eq!(setup.read(cx).draft().gpu, None);
        assert!(!setup.read(cx).draft().encode.software);
    });
}

#[gpui_kit::test]
async fn cpu_encoder_notice_hides_and_persists(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let prefs_path = cache.path().join("ui.toml");
    let mut opts = options(dir.path(), cache.path());
    opts.prefs_path = Some(prefs_path.clone());
    let (handle, _app) = open(opts, cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-,", cx);
        window.render_frame(cx);
        // No CPU notice before CPU encoding is picked.
        assert!(window.try_find("notice-cpu-encoder").is_none());
        window.click("encoder-picker", cx);
        window.render_frame(cx);
        // Auto (0), CPU (1) when no GPUs are listed.
        window.click(("encoder-option", 1usize), cx);
        window.render_frame(cx);
        window.click("notice-cpu-encoder", cx);
        window.render_frame(cx);
        window.click("notice-cpu-encoder-hide", cx);
        window.render_frame(cx);
        assert!(window.try_find("notice-cpu-encoder").is_none());
    })
    .unwrap();
    assert_eq!(Prefs::load(&prefs_path).hidden_notices, ["cpu-encoder"]);
    // A new window loads ui.toml and keeps the notice hidden.
    let mut opts = options(dir.path(), cache.path());
    opts.prefs = Prefs::load(&prefs_path);
    opts.prefs_path = Some(prefs_path);
    let (handle, _app) = open(opts, cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-,", cx);
        window.render_frame(cx);
        window.click("encoder-picker", cx);
        window.render_frame(cx);
        window.click(("encoder-option", 1usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("notice-cpu-encoder").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn custom_replay_length_saves_and_rejects_out_of_range(cx: &mut TestAppContext) {
    // Num::Buffer is the field with index 4.
    let field = ("num-input", 4usize);
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let config_path = cache.path().join("config/nyxov/config.toml");
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        assert!(window.try_find(field).is_none());
        // Custom is the sixth segment. It opens the field with the value.
        window.click(("buffer", 5usize), cx);
        window.render_frame(cx);
        assert!(window.find(field).visible());
        window.input("1:30", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-save", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(app.read(cx).config().buffer_seconds, Some(90)));
    // 2 s and 31 min are out of range: Save shows the error, writes nothing.
    for bad in ["2", "61:00"] {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            retype(window, field, bad, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("settings-save", cx);
            window.render_frame(cx);
            assert!(window.find(("num-error", 4usize)).visible(), "{bad}");
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(app.read(cx).config().buffer_seconds, Some(90), "{bad}"));
    }
    assert_eq!(
        nyxov_core::Config::load(&config_path)
            .unwrap()
            .buffer_seconds,
        Some(90)
    );
}

#[gpui_kit::test]
async fn custom_frame_rate_saves(cx: &mut TestAppContext) {
    // Num::Fps is the field with index 5.
    let field = ("num-input", 5usize);
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.click(("fps", 3usize), cx);
        window.render_frame(cx);
        window.input("144", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-save", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(app.read(cx).config().encode.fps, Some(144)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        retype(window, field, "241", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-save", cx);
        window.render_frame(cx);
        assert!(window.find(("num-error", 5usize)).visible());
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(app.read(cx).config().encode.fps, Some(144)));
}

/// A clip of `bytes` bytes, `age_secs` old.
fn sized_clip(dir: &Path, name: &str, bytes: usize, age_secs: u64) {
    std::fs::write(dir.join(name), vec![b'x'; bytes]).unwrap();
    clip_age(dir, name, age_secs);
}

fn clip_age(dir: &Path, name: &str, age_secs: u64) {
    let t = std::time::SystemTime::now() - Duration::from_secs(age_secs);
    std::fs::File::options()
        .write(true)
        .open(dir.join(name))
        .unwrap()
        .set_modified(t)
        .unwrap();
}

fn shown_titles(app: &Entity<NyxovApp>, cx: &mut TestAppContext) -> Vec<String> {
    cx.update(|cx| {
        app.read(cx)
            .shown()
            .iter()
            .map(|c| c.title.clone())
            .collect()
    })
}

#[gpui_kit::test]
async fn sort_and_search_change_the_list(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    sized_clip(dir.path(), "bravo.mkv", 30, 10);
    sized_clip(dir.path(), "alpha.mkv", 10, 20);
    sized_clip(dir.path(), "Charlie.mkv", 20, 30);
    let prefs_path = cache.path().join("ui.toml");
    let mut opts = options(dir.path(), cache.path());
    opts.prefs_path = Some(prefs_path.clone());
    let (handle, app) = open(opts, cx).await;
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(shown_titles(&app, cx), ["bravo", "alpha", "Charlie"]);
    // Oldest first, then Size (largest first).
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |a, cx| a.set_sort(SortKey::Oldest, cx));
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(shown_titles(&app, cx), ["Charlie", "alpha", "bravo"]);
    cx.update_window(handle, |_, window, cx| {
        window.click("sort", cx);
        window.render_frame(cx);
        window.click(("sort-by", 1usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("sort-list").is_none(), "a pick closes it");
        // The arrow turns the order around, and back.
        window.click("sort-flip", cx);
        assert_eq!(Prefs::load(&prefs_path).sort, SortKey::Smallest);
        window.click("sort-flip", cx);
    })
    .unwrap();
    assert_eq!(shown_titles(&app, cx), ["bravo", "Charlie", "alpha"]);
    assert_eq!(Prefs::load(&prefs_path).sort, SortKey::Size);
    // Search keeps the sort and ignores the case.
    cx.update_window(handle, |_, window, cx| {
        window.click("search-input", cx);
        window.input("AR", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(shown_titles(&app, cx), ["Charlie"]);
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-a", cx);
        window.input("zzz", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("library-no-match").visible());
        assert!(window.try_find("clip-grid").is_none());
        // Escape clears the search.
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("library-no-match").is_none());
    })
    .unwrap();
    assert_eq!(shown_titles(&app, cx), ["bravo", "Charlie", "alpha"]);
    // Starred with no starred clip: a way back.
    cx.update_window(handle, |_, window, cx| window.click(("filter", 1usize), cx))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("library-no-match").visible());
        window.click("clear-filters", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(shown_titles(&app, cx), ["bravo", "Charlie", "alpha"]);
    // Right walks the sorted list.
    cx.update_window(handle, |_, window, cx| {
        window.press("right", cx);
        window.press("right", cx);
    })
    .unwrap();
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.selected(), Some(app.shown()[1].path.as_path()));
    });
}

#[gpui_kit::test]
async fn the_edits_filter_lists_saved_edits(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    clip(dir.path(), "a.mkv", 30);
    clip(dir.path(), "Edit of a.mkv", 20);
    clip(dir.path(), "b.mkv", 10);
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    let pick = |ix: usize, cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("filter", ix), cx);
            window.render_frame(cx);
        })
        .unwrap();
    };
    assert_eq!(shown_titles(&app, cx), ["b", "Edit of a", "a"]);
    pick(3, cx);
    assert_eq!(shown_titles(&app, cx), ["Edit of a"]);
    pick(2, cx);
    assert_eq!(shown_titles(&app, cx), ["b", "a"]);
    pick(1, cx);
    assert!(shown_titles(&app, cx).is_empty());
    pick(0, cx);
    assert_eq!(shown_titles(&app, cx), ["b", "Edit of a", "a"]);
}

#[gpui_kit::test]
async fn a_new_clip_keeps_the_scroll_position(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    for i in 0..40 {
        clip(dir.path(), &format!("c{i:02}.mkv"), 100 + i);
    }
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    let id = |name: &str| nyxov_ui::library::path_hash(&dir.path().join(name));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(("clip", id("c00.mkv"))).visible());
        let delta = gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-900.)));
        window.scroll("clip-grid", delta, cx);
        window.render_frame(cx);
        assert!(window.try_find(("clip", id("c00.mkv"))).is_none());
        assert!(window.find(("clip", id("c12.mkv"))).visible());
    })
    .unwrap();
    // A new clip comes in at the top: the view stays where it was.
    clip(dir.path(), "new.mkv", 1);
    cx.update(|cx| app.update(cx, |app, cx| app.rescan(cx)));
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(cx.update_entity(&app, |a, _| a.clips().len()), 41);
        assert!(window.try_find(("clip", id("new.mkv"))).is_none());
        assert!(window.find(("clip", id("c12.mkv"))).visible());
    })
    .unwrap();
    // A sort starts at the top again.
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |a, cx| a.set_sort(SortKey::Oldest, cx));
        window.render_frame(cx);
        assert!(window.find(("clip", id("c39.mkv"))).visible());
    })
    .unwrap();
}

/// A library of `n` clips, newest first: c00 is the newest.
async fn library_of(
    n: u64,
    dir: &Path,
    cache: &Path,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<NyxovApp>) {
    for i in 0..n {
        clip(dir, &format!("c{i:02}.mkv"), 100 + i * 10);
    }
    let (handle, app) = open(options(dir, cache), cx).await;
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    (handle, app)
}

fn picked_names(app: &Entity<NyxovApp>, cx: &mut TestAppContext) -> Vec<String> {
    cx.update(|cx| {
        let mut names: Vec<String> = app
            .read(cx)
            .picked()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    })
}

fn card(dir: &Path, name: &str) -> (&'static str, u64) {
    ("clip", nyxov_ui::library::path_hash(&dir.join(name)))
}

#[gpui_kit::test]
async fn ctrl_and_shift_click_pick_clips_ctrl_a_picks_all_escape_clears(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = library_of(6, dir.path(), cache.path(), cx).await;
    let ctrl = gpui_kit::Modifiers::control();
    let shift = gpui_kit::Modifiers::shift();
    cx.update_window(handle, |_, window, cx| {
        window.click_with_modifiers(card(dir.path(), "c01.mkv"), ctrl, cx);
        window.click_with_modifiers(card(dir.path(), "c03.mkv"), ctrl, cx);
        window.click_with_modifiers(card(dir.path(), "c05.mkv"), ctrl, cx);
        window.render_frame(cx);
        assert!(window.find("pick-bar").visible());
    })
    .unwrap();
    assert_eq!(picked_names(&app, cx), ["c01.mkv", "c03.mkv", "c05.mkv"]);
    // Ctrl+click on a picked card drops it.
    cx.update_window(handle, |_, window, cx| {
        window.click_with_modifiers(card(dir.path(), "c03.mkv"), ctrl, cx);
    })
    .unwrap();
    assert_eq!(picked_names(&app, cx), ["c01.mkv", "c05.mkv"]);
    // Shift+click selects from the last clicked card to this one.
    cx.update_window(handle, |_, window, cx| {
        window.click_with_modifiers(card(dir.path(), "c02.mkv"), ctrl, cx);
        window.click_with_modifiers(card(dir.path(), "c04.mkv"), shift, cx);
    })
    .unwrap();
    assert_eq!(picked_names(&app, cx), ["c02.mkv", "c03.mkv", "c04.mkv"]);
    // Ctrl+A picks every shown clip, Escape clears them.
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-a", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(picked_names(&app, cx).len(), 6);
    cx.update_window(handle, |_, window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("pick-bar").is_none());
    })
    .unwrap();
    assert!(picked_names(&app, cx).is_empty());
    cx.update_window(handle, |_, window, cx| window.press("ctrl-a", cx))
        .unwrap();
    // A plain click opens the clip and drops the multi-selection.
    cx.update_window(handle, |_, window, cx| {
        window.click(card(dir.path(), "c02.mkv"), cx);
    })
    .unwrap();
    assert!(picked_names(&app, cx).is_empty());
    cx.update(|cx| assert_eq!(app.read(cx).page(), ui::Page::Clip));
}

#[gpui_kit::test]
async fn batch_delete_asks_once_then_trashes_the_picked_clips(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = library_of(5, dir.path(), cache.path(), cx).await;
    let ctrl = gpui_kit::Modifiers::control();
    let exists = |n: &str| dir.path().join(n).exists();
    cx.update_window(handle, |_, window, cx| {
        window.click_with_modifiers(card(dir.path(), "c00.mkv"), ctrl, cx);
        window.click_with_modifiers(card(dir.path(), "c02.mkv"), ctrl, cx);
        window.click_with_modifiers(card(dir.path(), "c03.mkv"), ctrl, cx);
        window.render_frame(cx);
        window.click("pick-delete", cx);
        window.render_frame(cx);
        assert!(window.find("delete-dialog").visible());
        window.click("delete-cancel", cx);
        window.render_frame(cx);
        assert!(window.try_find("delete-dialog").is_none());
    })
    .unwrap();
    cx.run_until_parked();
    assert!(exists("c00.mkv") && exists("c02.mkv") && exists("c03.mkv"));
    assert_eq!(picked_names(&app, cx).len(), 3);
    // The Delete key asks too; confirming deletes them all.
    cx.update_window(handle, |_, window, cx| {
        window.press("delete", cx);
        window.render_frame(cx);
        assert!(window.find("delete-dialog").visible());
        window.click("delete-confirm", cx);
        window.render_frame(cx);
    })
    .unwrap();
    for _ in 0..50 {
        cx.run_until_parked();
        if !exists("c00.mkv") && !exists("c02.mkv") && !exists("c03.mkv") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    cx.run_until_parked();
    assert!(!exists("c00.mkv") && !exists("c02.mkv") && !exists("c03.mkv"));
    assert!(exists("c01.mkv") && exists("c04.mkv"));
    assert!(picked_names(&app, cx).is_empty());
    assert_eq!(shown_titles(&app, cx).len(), 2);
    // The toast offers Undo and is still there after 7 s, not after 9 s.
    let toast = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("toast-undo").is_some()
        })
        .unwrap()
    };
    cx.executor().advance_clock(Duration::from_secs(7));
    assert!(toast(cx));
    cx.executor().advance_clock(Duration::from_secs(2));
    assert!(!toast(cx));
    // Ctrl+Z brings all of them back, once.
    for _ in 0..2 {
        cx.update_window(handle, |_, window, cx| window.press("ctrl-z", cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(shown_titles(&app, cx).len(), 5);
        assert!(!toast(cx), "no error");
    }
    assert!(exists("c00.mkv") && exists("c02.mkv") && exists("c03.mkv"));
    // One clip: the Delete key, then Ctrl+Z.
    cx.update_window(handle, |_, window, cx| {
        window.press("right", cx);
        window.press("delete", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(shown_titles(&app, cx).len(), 4);
    cx.update_window(handle, |_, window, cx| window.press("ctrl-z", cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(shown_titles(&app, cx).len(), 5);
}

fn hold(handle: AnyWindowHandle, key: &'static str, is_held: bool, cx: &mut TestAppContext) {
    let event = gpui_kit::PlatformInput::KeyDown(gpui_kit::KeyDownEvent {
        keystroke: gpui_kit::Keystroke::parse(key).unwrap(),
        is_held,
        prefer_character_input: false,
    });
    cx.update_window(handle, |_, window, cx| {
        window.dispatch_event(event, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// A held Delete key takes one clip. Two presses take two, and Undo brings
/// back one delete after the other, the toast the one it names.
#[gpui_kit::test]
async fn undo_steps_back_through_the_deletes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = library_of(5, dir.path(), cache.path(), cx).await;
    let left = |cx: &mut TestAppContext| shown_titles(&app, cx).len();
    press_all(handle, &["right"], cx);
    let first = selected_name(&app, cx);
    hold(handle, "delete", false, cx);
    assert_eq!(left(cx), 4);
    // A repeat, marked (Wayland, Windows) or not (X11).
    hold(handle, "delete", true, cx);
    hold(handle, "delete", false, cx);
    assert_eq!(left(cx), 4);
    // The first press only ends the hold of the test: it brings the key up.
    press_all(handle, &["delete"], cx);
    assert_eq!(left(cx), 4);
    let second = selected_name(&app, cx);
    press_all(handle, &["delete"], cx);
    let third = selected_name(&app, cx);
    press_all(handle, &["delete"], cx);
    assert_eq!(left(cx), 2);
    let exists = |n: &str| dir.path().join(n).exists();
    // The toast names the third one.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("toast-undo", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(exists(&third) && !exists(&second) && !exists(&first));
    press_all(handle, &["ctrl-z"], cx);
    assert!(exists(&second) && !exists(&first));
    press_all(handle, &["ctrl-z", "ctrl-z"], cx);
    assert!(exists(&first));
    assert_eq!(left(cx), 5);
}

/// The review goes through the new clips, oldest first: keep, delete with
/// Undo, star. A clip saved meanwhile joins, and what is undecided stays new.
#[gpui_kit::test]
async fn review_goes_through_the_new_clips(cx: &mut TestAppContext) {
    use nyxov_ui::review::Reviewed;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let name = |n: u64| format!("Nyxov_2026-12-01_10-00-0{n}.mkv");
    clip(dir.path(), &name(0), 5000);
    for n in 1..=4 {
        clip(dir.path(), &name(n), 100 - n * 10);
    }
    clip(dir.path(), "ace.mkv", 10);
    let mut opts = options(dir.path(), cache.path());
    let ui_toml = cache.path().join("ui.toml");
    opts.prefs_path = Some(ui_toml.clone());
    let key = dir.path().to_string_lossy().into_owned();
    let since = nyxov_ui::update::unix_now() - 1000;
    opts.prefs.reviewed = Some([(key, Reviewed::new(since))].into());
    let (handle, app) = open(opts, cx).await;
    let place = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let bar = window.try_find("review-bar")?;
            bar.label().map(str::to_string)
        })
        .unwrap()
    };
    let at = |cx: &mut TestAppContext, n: u64, text: &str| {
        assert_eq!(selected_name(&app, cx), name(n));
        assert_eq!(place(cx).as_deref(), Some(text));
    };
    let start = |cx: &mut TestAppContext, label: &str| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("review").label(), Some(label));
            window.click("review", cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    start(cx, "Review (4)");
    at(cx, 1, "1 of 4");
    press_all(handle, &["enter"], cx);
    at(cx, 2, "2 of 4");
    press_all(handle, &["delete"], cx);
    assert!(!dir.path().join(name(2)).exists());
    at(cx, 3, "3 of 4");
    press_all(handle, &["ctrl-z"], cx);
    assert!(dir.path().join(name(2)).exists());
    at(cx, 2, "2 of 4");
    press_all(handle, &["b"], cx);
    at(cx, 3, "3 of 4");
    clip(dir.path(), &name(5), 1);
    cx.update(|cx| app.update(cx, |app, cx| app.rescan(cx)));
    cx.run_until_parked();
    at(cx, 3, "3 of 5");
    press_all(handle, &["escape"], cx);
    assert_eq!(place(cx), None);
    // The choices are in the file.
    let saved = Prefs::load(&ui_toml);
    assert!(saved.is_starred(Path::new(&name(2))));
    assert_eq!(
        saved.reviewed,
        cx.update(|cx| app.read(cx).prefs().reviewed.clone())
    );
    start(cx, "Review (3)");
    press_all(handle, &["enter", "enter", "enter"], cx);
    assert_eq!(place(cx), None);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("review").is_none());
    })
    .unwrap();
}

/// The switch starts from now: the clips of today are not new. Off leaves
/// nothing in the file.
#[gpui_kit::test]
async fn the_review_switch_starts_from_now(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    clip(dir.path(), "Nyxov_2026-12-01_10-00-00.mkv", 10);
    let mut opts = options(dir.path(), cache.path());
    let ui_toml = cache.path().join("ui.toml");
    opts.prefs_path = Some(ui_toml.clone());
    let (handle, _app) = open(opts, cx).await;
    let click = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            click_category(window, nyxov_ui::setup::Category::Clips, cx);
            scroll_settings_to(window, "review-clips", cx);
            window.click("review-clips", cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-,", cx);
    })
    .unwrap();
    click(cx);
    assert_eq!(Prefs::load(&ui_toml).reviewed.map(|f| f.len()), Some(1));
    cx.update_window(handle, |_, window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("review").is_none());
        window.press("ctrl-,", cx);
    })
    .unwrap();
    click(cx);
    let text = std::fs::read_to_string(&ui_toml).unwrap();
    assert!(!text.contains("reviewed"), "{text}");
}

/// Undo waits for the delete before it, and what it could not restore stays
/// on its list.
#[gpui_kit::test]
async fn undo_never_takes_an_older_delete_and_can_try_again(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = library_of(4, dir.path(), cache.path(), cx).await;
    let exists = |n: &str| dir.path().join(n).exists();
    press_all(handle, &["right"], cx);
    let first = selected_name(&app, cx);
    press_all(handle, &["delete"], cx);
    let second = selected_name(&app, cx);
    // Both keys before the Trash has the second clip.
    cx.update_window(handle, |_, window, cx| {
        window.press("delete", cx);
        window.press("ctrl-z", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!exists(&first) && !exists(&second));

    // Another file has the name: the restore fails and leaves it alone.
    let taken = dir.path().join(&second);
    std::fs::write(&taken, "other").unwrap();
    press_all(handle, &["ctrl-z"], cx);
    assert_eq!(std::fs::read(&taken).unwrap(), b"other");
    assert!(!exists(&first));
    std::fs::remove_file(&taken).unwrap();
    press_all(handle, &["ctrl-z"], cx);
    assert!(exists(&second) && !exists(&first));
    press_all(handle, &["ctrl-z"], cx);
    assert!(exists(&first));
}

/// The hover Delete button of c01 asks about c01 while c00 is selected.
#[gpui_kit::test]
async fn keys_do_not_reach_the_library_behind_the_delete_dialog(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = library_of(4, dir.path(), cache.path(), cx).await;
    let c01 = card(dir.path(), "c01.mkv");
    cx.update_window(handle, |_, window, cx| {
        window.press("right", cx);
        window.hover(c01, cx);
        window.render_frame(cx);
        window.click(("card-delete", c01.1), cx);
        window.render_frame(cx);
        assert!(window.find("delete-dialog").visible());
    })
    .unwrap();
    for key in [
        "delete",
        "f2",
        "down",
        "right",
        "ctrl-a",
        "ctrl-,",
        "?",
        "ctrl-c",
        "b",
        "shift-right",
        "shift-down",
        "end",
        "pagedown",
    ] {
        cx.update_window(handle, |_, window, cx| window.press(key, cx))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("delete-dialog").visible(), "{key}");
            assert!(window.try_find("rename-input").is_none(), "{key}");
            assert!(window.try_find("help-dialog").is_none(), "{key}");
            assert!(window.try_find("toast-text").is_none(), "{key}");
        })
        .unwrap();
        cx.update(|cx| {
            let app = app.read(cx);
            assert_eq!(app.selected(), Some(dir.path().join("c00.mkv").as_path()));
            assert!(app.picked().is_empty(), "{key}");
            assert_eq!(app.page(), ui::Page::Library, "{key}");
            assert_eq!(app.screen(), ui::Screen::Main, "{key}");
        });
        assert_eq!(shown_titles(&app, cx).len(), 4, "{key}");
    }
    assert!(dir.path().join("c00.mkv").exists());
    // Escape closes the question. The selection and all files stay.
    cx.update_window(handle, |_, window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("delete-dialog").is_none());
    })
    .unwrap();
    // With several clips picked, an arrow key keeps the pick.
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-a", cx);
        window.press("delete", cx);
        window.render_frame(cx);
        assert!(window.find("delete-dialog").visible());
        window.press("right", cx);
        window.press("delete", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(picked_names(&app, cx).len(), 4);
    assert_eq!(shown_titles(&app, cx).len(), 4);
}

fn selected_name(app: &Entity<NyxovApp>, cx: &mut TestAppContext) -> String {
    cx.update(|cx| {
        let path = app.read(cx).selected().expect("a selected clip");
        path.file_name().unwrap().to_string_lossy().into_owned()
    })
}

fn press_all(handle: AnyWindowHandle, keys: &[&str], cx: &mut TestAppContext) {
    for key in keys {
        cx.update_window(handle, |_, window, cx| {
            window.press(key, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
async fn shift_arrows_extend_and_home_end_page_keys_move(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = library_of(40, dir.path(), cache.path(), cx).await;
    press_all(
        handle,
        &["right", "right", "shift-right", "shift-right"],
        cx,
    );
    assert_eq!(picked_names(&app, cx), ["c01.mkv", "c02.mkv", "c03.mkv"]);
    assert_eq!(selected_name(&app, cx), "c03.mkv");
    // Back over the anchor.
    press_all(handle, &["shift-left"; 3], cx);
    assert_eq!(picked_names(&app, cx), ["c00.mkv", "c01.mkv"]);
    // One clip left: no multi-selection.
    press_all(handle, &["shift-right"], cx);
    assert!(picked_names(&app, cx).is_empty());
    // Down a row and up again.
    press_all(handle, &["shift-down"], cx);
    assert!(picked_names(&app, cx).len() > 2);
    press_all(handle, &["shift-up"], cx);
    assert!(picked_names(&app, cx).is_empty());

    press_all(handle, &["end"], cx);
    assert_eq!(selected_name(&app, cx), "c39.mkv");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(card(dir.path(), "c39.mkv")).visible());
        assert!(window.try_find(card(dir.path(), "c00.mkv")).is_none());
    })
    .unwrap();
    press_all(handle, &["home"], cx);
    assert_eq!(selected_name(&app, cx), "c00.mkv");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(card(dir.path(), "c00.mkv")).visible());
    })
    .unwrap();
    press_all(handle, &["pagedown"], cx);
    let down = selected_name(&app, cx);
    assert_ne!(down, "c00.mkv");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(card(dir.path(), &down)).visible());
    })
    .unwrap();
    press_all(handle, &["pagedown", "pageup", "pageup", "pageup"], cx);
    assert_eq!(selected_name(&app, cx), "c00.mkv");
}

#[gpui_kit::test]
async fn a_star_that_cannot_be_saved_goes_back(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let prefs_path = cache.path().join("ui.toml");
    clip(dir.path(), "a.mkv", 10);
    let mut opts = options(dir.path(), cache.path());
    opts.prefs_path = Some(prefs_path.clone());
    let (handle, app) = open(opts, cx).await;
    let starred = |cx: &mut TestAppContext| {
        cx.update(|cx| app.read(cx).prefs().is_starred(&dir.path().join("a.mkv")))
    };
    press_all(handle, &["right", "b"], cx);
    assert!(starred(cx));
    // A folder in the place of the temporary file: the write fails.
    let tmp = prefs_path.with_extension("toml.tmp");
    std::fs::create_dir(&tmp).unwrap();
    press_all(handle, &["b"], cx);
    assert!(starred(cx), "the file still has the star");
    assert_eq!(Prefs::load(&prefs_path).starred.len(), 1);
    std::fs::remove_dir(&tmp).unwrap();
    press_all(handle, &["b"], cx);
    assert!(!starred(cx));
    // The same way for a new star.
    std::fs::create_dir(&tmp).unwrap();
    press_all(handle, &["b"], cx);
    assert!(!starred(cx));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("toast-text").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn b_stars_the_selection_and_ctrl_c_copies_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = library_of(4, dir.path(), cache.path(), cx).await;
    let starred = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let app = app.read(cx);
            let stars = app.clips().iter();
            stars.filter(|c| app.prefs().is_starred(&c.path)).count()
        })
    };
    // Nothing selected: nothing happens.
    press_all(handle, &["b", "ctrl-c"], cx);
    assert_eq!(starred(cx), 0);
    cx.update_window(handle, |_, window, _| {
        assert!(window.try_find("toast-text").is_none());
    })
    .unwrap();
    press_all(handle, &["right", "b"], cx);
    assert_eq!(starred(cx), 1);
    // A mixed selection gets stars, a second press takes them all.
    press_all(handle, &["shift-right", "shift-right", "b"], cx);
    assert_eq!(starred(cx), 3);
    press_all(handle, &["b"], cx);
    assert_eq!(starred(cx), 0);
    // The copy ran: it ends in a toast, with or without a clipboard tool.
    press_all(handle, &["escape", "ctrl-c"], cx);
    cx.update_window(handle, |_, window, _| {
        assert!(window.find("toast-text").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn b_stars_and_unstars_several_picked_clips(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    for i in 0..5 {
        clip(dir.path(), &format!("c{i:02}.mkv"), 100 + i * 10);
    }
    let prefs_path = cache.path().join("ui.toml");
    let mut opts = options(dir.path(), cache.path());
    opts.prefs_path = Some(prefs_path.clone());
    let (handle, _app) = open(opts, cx).await;
    let ctrl = gpui_kit::Modifiers::control();
    let saved = || {
        let prefs = Prefs::load(&prefs_path);
        let paths = (0..5).map(|i| dir.path().join(format!("c{i:02}.mkv")));
        paths.map(|p| prefs.is_starred(&p)).collect::<Vec<_>>()
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click_with_modifiers(card(dir.path(), "c01.mkv"), ctrl, cx);
        window.click_with_modifiers(card(dir.path(), "c03.mkv"), ctrl, cx);
        window.click_with_modifiers(card(dir.path(), "c04.mkv"), ctrl, cx);
    })
    .unwrap();
    press_all(handle, &["b"], cx);
    assert_eq!(saved(), [false, true, false, true, true]);
    press_all(handle, &["b"], cx);
    assert_eq!(saved(), [false; 5]);
}

#[gpui_kit::test]
async fn ctrl_c_and_b_stay_in_the_search_field(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = library_of(3, dir.path(), cache.path(), cx).await;
    press_all(handle, &["right", "ctrl-f"], cx);
    cx.update_window(handle, |_, window, cx| window.input("c0", cx))
        .unwrap();
    cx.run_until_parked();
    press_all(handle, &["ctrl-a", "ctrl-c", "home", "shift-right"], cx);
    let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(copied.as_deref(), Some("c0"));
    assert!(picked_names(&app, cx).is_empty());
    cx.update_window(handle, |_, window, _| {
        assert!(window.try_find("toast-text").is_none());
    })
    .unwrap();
}

/// Delete in Settings must not ask about the clip that is open behind it.
#[gpui_kit::test]
async fn delete_in_settings_does_not_touch_the_clip_behind_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, _app) = library_of(1, dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.press("right", cx);
        window.press("enter", cx);
        window.press("ctrl-,", cx);
        window.press("delete", cx);
        window.press("f2", cx);
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.find("star-clip").visible());
        assert!(window.try_find("delete-clip-dialog").is_none());
        // On the page itself Delete asks, and then the page keys rest.
        window.press("delete", cx);
        window.render_frame(cx);
        assert!(window.find("delete-clip-dialog").visible());
        window.press("ctrl-,", cx);
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.find("star-clip").visible());
        assert!(window.try_find("delete-clip-dialog").is_none());
    })
    .unwrap();
}

/// Press Tab until the control `id` has the focus.
fn tab_to(
    window: &mut gpui_kit::Window,
    id: impl Into<gpui_kit::ElementId> + Clone + std::fmt::Debug,
    cx: &mut App,
) {
    for _ in 0..100 {
        window.press("tab", cx);
        if focused(window, id.clone()) {
            return;
        }
    }
    panic!("Tab does not reach {id:?}");
}

fn focused(window: &gpui_kit::Window, id: impl Into<gpui_kit::ElementId>) -> bool {
    window.find(id).focused() == Some(true)
}

/// A dialog takes the focus on its safe button, keeps Tab inside and gives
/// the focus back.
#[gpui_kit::test]
async fn a_dialog_holds_the_keyboard_and_gives_the_focus_back(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = library_of(3, dir.path(), cache.path(), cx).await;
    let c01 = card(dir.path(), "c01.mkv");
    // The delete question: Enter runs Cancel, and Tab goes round.
    cx.update_window(handle, |_, window, cx| {
        tab_to(window, ("filter", 0usize), cx);
        window.hover(c01, cx);
        window.render_frame(cx);
        window.click(("card-delete", c01.1), cx);
        window.render_frame(cx);
        assert!(focused(window, "delete-cancel"));
        window.press("tab", cx);
        assert!(focused(window, "delete-confirm"));
        window.press("tab", cx);
        assert!(focused(window, "delete-dialog-close"));
        window.press("tab", cx);
        assert!(focused(window, "delete-cancel"));
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("delete-dialog").is_none());
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(focused(window, ("filter", 0usize)), "the focus is back");
        // Help: Tab stays inside, Escape closes it.
        window.press("?", cx);
        window.render_frame(cx);
        assert!(focused(window, "help-done"));
        for _ in 0..8 {
            window.press("tab", cx);
            assert!(focused(window, "help-dialog"));
        }
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("help-dialog").is_none());
    })
    .unwrap();
    assert_eq!(shown_titles(&app, cx).len(), 3);
    // The question before Quit is on top of any other dialog.
    let info = running();
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.on_daemon(DaemonState::Running(info), cx);
            assert!(!app.on_close_requested(cx));
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(focused(window, "close-choice-cancel"));
        window.press("space", cx);
        window.render_frame(cx);
        assert!(window.try_find("close-dialog").is_none());
    })
    .unwrap();
}

/// The dialogs of the editor and of Settings follow the same rules.
#[gpui_kit::test]
async fn editor_and_settings_dialogs_hold_the_keyboard(cx: &mut TestAppContext) {
    use nyxov_ui::setup::Category;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 1);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-u", cx);
        window.render_frame(cx);
        assert!(focused(window, "share-run"));
        // Shift+F belongs to this dialog. The keys of the player rest.
        let format = stage.read(cx).share_format();
        window.press("shift-f", cx);
        assert_ne!(stage.read(cx).share_format(), format);
        window.press("k", cx);
        assert!(!stage.read(cx).is_playing());
        for _ in 0..20 {
            window.press("tab", cx);
            assert!(focused(window, "share-dialog"));
        }
        window.press("escape", cx);
        // In full screen the question shows too.
        window.press("f", cx);
        window.press("delete", cx);
        window.render_frame(cx);
        assert!(focused(window, "clip-delete-cancel"));
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("delete-clip-dialog").is_none());
        assert!(stage.read(cx).is_fullscreen());
        window.press("f", cx);
        window.press("ctrl-,", cx);
        click_category(window, Category::System, cx);
        window.click("reset-all", cx);
        window.render_frame(cx);
        assert!(focused(window, "confirm-cancel"));
        // Ctrl+S must not save behind the question.
        window.press("ctrl-s", cx);
        assert!(window.find("confirm-dialog").visible());
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("confirm-dialog").is_none());
    })
    .unwrap();
    assert!(dir.path().join("clip.mkv").exists());
}

/// Space and Enter press the control that Tab reached. A click gives the keys
/// back to the page.
#[gpui_kit::test]
async fn space_and_enter_press_the_focused_control(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    for (game, name) in [("CS2", "ace"), ("CS2", "clutch"), ("Elden Ring", "boss")] {
        std::fs::create_dir_all(dir.path().join(game)).unwrap();
        clip(&dir.path().join(game), &format!("{name}.mkv"), 10);
    }
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.press("right", cx);
        tab_to(window, "filters", cx);
        window.press("enter", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).page(), ui::Page::Library, "no clip opens");
        assert!(window.find("filter-panel").visible());
        // CS2.
        window.press("tab", cx);
        window.press("space", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).shown().len(), 2);
        window.press("enter", cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).shown().len(), 3);
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("filter-panel").is_none());
        // After a click the arrows and Enter belong to the grid again.
        let before = app.read(cx).selected().map(Path::to_path_buf);
        window.click(("filter", 1usize), cx);
        window.click(("filter", 0usize), cx);
        window.render_frame(cx);
        window.press("right", cx);
        assert_ne!(app.read(cx).selected(), before.as_deref());
        window.press("enter", cx);
        assert_eq!(app.read(cx).page(), ui::Page::Clip);
        // The tabs of the top bar are the first two stops of the page.
        window.press("escape", cx);
        window.press("tab", cx);
        window.press("tab", cx);
        window.press("enter", cx);
        assert_eq!(app.read(cx).screen(), ui::Screen::Settings);
    })
    .unwrap();
}

/// A screen reader gets the role, the name and the state of a control.
#[track_caller]
fn assert_control(
    window: &gpui_kit::Window,
    id: impl Into<gpui_kit::ElementId>,
    role: gpui_kit::Role,
    name: &str,
    on: bool,
) {
    let found = window.find(id);
    assert_eq!(found.role(), Some(role));
    assert_eq!(found.label(), Some(name));
    let state = if role == gpui_kit::Role::Tab {
        found.selected()
    } else {
        found.checked()
    };
    assert_eq!(state, Some(on), "{name}");
}

/// Segments, filter chips, the top bar tabs, color dots and preset cards are
/// controls: Tab reaches them and Space or Enter picks.
#[gpui_kit::test]
async fn mouse_controls_are_named_controls(cx: &mut TestAppContext) {
    use gpui_kit::Role::{RadioButton, Tab};
    use nyxov_ui::setup::Category;
    use nyxov_ui::tokens::ACCENTS;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    std::fs::create_dir_all(dir.path().join("CS2")).unwrap();
    clip(&dir.path().join("CS2"), "ace.mkv", 10);
    let (handle, _app) = open(options(dir.path(), cache.path()), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_control(window, "nav-clips", Tab, "Library", true);
        assert_control(window, "nav-settings", Tab, "Settings", false);
        assert_control(window, ("filter", 1usize), RadioButton, "Starred", false);
        tab_to(window, ("filter", 1usize), cx);
        window.press("space", cx);
        window.render_frame(cx);
        assert_control(window, ("filter", 1usize), RadioButton, "Starred", true);
        tab_to(window, ("filter", 0usize), cx);
        window.press("enter", cx);
        window.render_frame(cx);
        assert_control(window, ("filter", 0usize), RadioButton, "All", true);
        let row = ("facet-game", 0usize);
        window.click("filters", cx);
        window.render_frame(cx);
        assert_control(window, row, gpui_kit::Role::CheckBox, "CS2", false);
        window.click(row, cx);
        window.render_frame(cx);
        assert_control(window, row, gpui_kit::Role::CheckBox, "CS2", true);
        window.press("escape", cx);
        window.render_frame(cx);

        window.press("ctrl-,", cx);
        click_category(window, Category::App, cx);
        window.render_frame(cx);
        assert_control(window, "nav-settings", Tab, "Settings", true);
        assert_control(window, ("accent", 1usize), RadioButton, ACCENTS[1], false);
        tab_to(window, ("theme", ThemeName::ALL.len() - 1), cx);
        window.press("tab", cx);
        window.press("tab", cx);
        window.press("space", cx);
        window.render_frame(cx);
        assert_control(window, ("accent", 1usize), RadioButton, ACCENTS[1], true);

        click_category(window, Category::Audio, cx);
        window.render_frame(cx);
        let preset = ("audio-preset", 1usize);
        assert_control(window, preset, RadioButton, "Game + Discord + Mic", false);
        // The five cards are right before the "Separate tracks" switch.
        tab_to(window, "audio-split", cx);
        for _ in 0..4 {
            window.press("shift-tab", cx);
        }
        window.press("enter", cx);
        window.render_frame(cx);
        assert_control(window, preset, RadioButton, "Game + Discord + Mic", true);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn censor_swatches_and_share_modes_are_named_controls(cx: &mut TestAppContext) {
    use gpui_kit::Role::RadioButton;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 1);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, _app) = open_clip(dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("censor-add", cx);
        window.click("censor-style-solid", cx);
        window.render_frame(cx);
        let swatch = ("censor-swatch", nyxov_ui::edit::CENSOR_SWATCHES[1] as usize);
        let name = format!("#{:06X}", nyxov_ui::edit::CENSOR_SWATCHES[1] & 0xFFFFFF);
        assert_control(window, swatch, RadioButton, &name, false);
        tab_to(window, "censor-style-tape", cx);
        window.press("tab", cx);
        window.press("tab", cx);
        window.press("space", cx);
        window.render_frame(cx);
        assert_control(window, swatch, RadioButton, &name, true);

        window.press("ctrl-u", cx);
        window.render_frame(cx);
        assert_eq!(window.find("mode-shrink").role(), Some(RadioButton));
        tab_to(window, "mode-shrink", cx);
        window.press("space", cx);
        window.render_frame(cx);
        assert_eq!(window.find("mode-shrink").checked(), Some(true));
    })
    .unwrap();
}

/// A switch takes the title of its row as name, a card says title, length and
/// date, and a toast is read out.
#[gpui_kit::test]
async fn a_screen_reader_gets_names_and_toasts(cx: &mut TestAppContext) {
    use nyxov_ui::setup::Category;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    video_clip(&dir.path().join("ace.mkv"), 3);
    clip(dir.path(), "old.mkv", 100);
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    let id = card(dir.path(), "ace.mkv");
    let date = nyxov_ui::library::format_date(cx.update(|cx| app.read(cx).clips()[0].modified));
    // The last frame starts before 0:03.
    let name = format!("ace, 0:02, {date}");
    // The length comes with the thumbnail.
    let named = (0..1000).any(|_| {
        cx.run_until_parked();
        let found = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window
                    .try_find(id)
                    .is_some_and(|c| c.label() == Some(name.as_str()))
            })
            .unwrap();
        if !found {
            std::thread::sleep(Duration::from_millis(10));
        }
        found
    });
    assert!(named, "{name}");
    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
    visual.simulate_accessibility_activation();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("right", cx);
        window.render_frame(cx);
        assert_eq!(window.find(id).selected(), Some(true));
        // The page keeps the focus and names the card that the arrows reach.
        let tree = window
            .debug_a11y_tree_json()
            .expect("an accessibility tree")
            .replace([' ', '\n'], "");
        assert!(
            tree.contains("\"active_descendant_focus\":")
                && !tree.contains("\"active_descendant_focus\":null"),
            "{tree}"
        );
        // Starring two clips shows a toast.
        window.press("shift-right", cx);
        window.press("b", cx);
        window.render_frame(cx);
        assert!(window.find("toast-text").visible());
        let tree = window
            .debug_a11y_tree_json()
            .expect("an accessibility tree");
        assert!(tree.contains("\"Status\""), "no live region: {tree}");

        window.press("ctrl-,", cx);
        click_category(window, Category::Audio, cx);
        window.render_frame(cx);
        let mic = window.find("record-mic");
        assert_eq!(mic.label(), Some("Record microphone"));
        assert_eq!(mic.checked(), Some(true));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn editor_keys_go_to_a_focused_button_or_slider(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 3);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    // Play / Pause on Enter: a focused button still wins.
    cx.update(|cx| ui::rebind_keys(&[("play".into(), "enter".into())].into(), cx));
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update_window(handle, |_, window, cx| {
        window.click("loop", cx);
        window.press("enter", cx);
        assert!(stage.read(cx).is_playing(), "no control has the focus");
        window.press("enter", cx);
        assert!(!stage.read(cx).is_playing());
        tab_to(window, "mute", cx);
        window.press("enter", cx);
        assert!(!stage.read(cx).is_playing());
        assert_eq!(window.find("mute").label(), Some("Mute"));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert!(app.read(cx).prefs().muted));
    let (volume, position) = cx.update(|cx| {
        let volume = app.read(cx).prefs().volume;
        (volume, stage.read(cx).position())
    });
    cx.update_window(handle, |_, window, cx| {
        window.press("space", cx);
        // The slider is the next stop.
        window.press("tab", cx);
        window.press("left", cx);
        window.press("left", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(!app.read(cx).prefs().muted);
        assert!(app.read(cx).prefs().volume < volume);
        assert_eq!(stage.read(cx).position(), position);
    });
}

/// The arrows walk the choices of an open popover list, Enter picks one.
#[gpui_kit::test]
async fn the_language_list_works_with_the_keyboard(cx: &mut TestAppContext) {
    use nyxov_ui::i18n::Language;
    use nyxov_ui::setup::Category;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    let press = |key: &str, cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| window.press(key, cx))
            .unwrap();
        cx.run_until_parked();
    };
    cx.update_window(handle, |_, window, cx| {
        click_category(window, Category::App, cx);
        tab_to(window, "language-picker", cx);
    })
    .unwrap();
    press("enter", cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("language-list").visible());
    })
    .unwrap();
    // Auto, then English: the same texts, so other tests see no change.
    for key in ["down", "down", "down", "up", "enter"] {
        press(key, cx);
    }
    cx.update(|cx| assert_eq!(app.read(cx).prefs().language, Language::ALL[1]));
}

#[gpui_kit::test]
async fn the_wizard_works_with_the_keyboard_only(cx: &mut TestAppContext) {
    use nyxov_ui::ui::Mode;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut opts = options(dir.path(), cache.path());
    opts.first_launch = true;
    let config_path = opts.config_path.clone();
    let (handle, app) = open(opts, cx).await;
    let setup = setup_of(&app, cx);
    cx.update_window(handle, |_, window, cx| {
        let card = ("capture-mode", 1usize);
        window.render_frame(cx);
        assert_eq!(window.find(card).role(), Some(gpui_kit::Role::RadioButton));
        assert_eq!(window.find(card).label(), Some("Specific apps"));
        assert_eq!(window.find(card).checked(), Some(false));
        // The two cards follow the Skip button of the header.
        tab_to(window, "wizard-skip", cx);
        window.press("tab", cx);
        window.press("tab", cx);
        window.press("space", cx);
        window.render_frame(cx);
        assert_eq!(window.find(card).checked(), Some(true));
        // Back to Desktop: a list without apps holds Next.
        window.press("shift-tab", cx);
        window.press("enter", cx);
        window.render_frame(cx);
        assert_eq!(window.find(card).checked(), Some(false));
    })
    .unwrap();
    for step in nyxov_ui::setup::Step::ALL {
        cx.update(|cx| assert_eq!(setup.read(cx).mode(), Mode::Wizard(step)));
        cx.update_window(handle, |_, window, cx| {
            if !focused(window, "wizard-next") {
                tab_to(window, "wizard-next", cx);
            }
            window.press(if step.is_last() { "space" } else { "enter" }, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    cx.update(|cx| assert_eq!(app.read(cx).screen(), ui::Screen::Main));
    assert!(!nyxov_ui::setup::is_first_launch(&config_path));
}

#[gpui_kit::test]
async fn f2_renames_the_clip_on_disk(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    sized_clip(dir.path(), "alpha.mkv", 10, 10);
    sized_clip(dir.path(), "bravo.mkv", 20, 20);
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("right", cx);
        window.press("f2", cx);
        window.render_frame(cx);
        assert!(window.find("rename-input").visible());
        // The field holds the stem, selected: typing replaces it.
        window.input("boss fight", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let new = dir.path().join("boss fight.mkv");
    assert!(new.exists() && !dir.path().join("alpha.mkv").exists());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("rename-input").is_none());
    })
    .unwrap();
    assert_eq!(shown_titles(&app, cx), ["boss fight", "bravo"]);
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.selected(), Some(new.as_path()));
    });
    // A name that exists stays on screen with the reason.
    cx.update_window(handle, |_, window, cx| {
        window.press("f2", cx);
        window.render_frame(cx);
        window.press("ctrl-a", cx);
        window.input("bravo", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("rename-error").visible());
        assert!(window.find("rename-input").visible());
        // Escape cancels.
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("rename-input").is_none());
    })
    .unwrap();
    assert!(new.exists() && dir.path().join("bravo.mkv").exists());
    assert_eq!(shown_titles(&app, cx), ["boss fight", "bravo"]);
}

/// The end of Replace Original opens the clip with a new editor: a change
/// made while it runs would be lost.
#[gpui_kit::test]
async fn the_edits_are_locked_while_replace_original_runs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    test_clip(&dir.path().join("clip.mkv"), 3, Some(0.0));
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    wait_for(cx, handle, &app, "the audio track", |app, cx| {
        !app.stage().read(cx).mix().is_empty()
    });
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update(|cx| {
        stage.update(cx, |s, cx| {
            s.add_censor(cx);
            s.replace_original(cx);
            assert!(s.job_source().is_some());
            s.add_censor(cx);
            s.remove_censor(0, cx);
            s.snap_censor(false, cx);
            s.set_speed(2.0, cx);
            s.toggle_crop_editing(cx);
            s.toggle_mute(0, cx);
            let effects = s.effects().unwrap();
            assert_eq!(effects.censors.len(), 1);
            assert!(effects.crop.is_none() && s.speed() == 1.0);
            assert!(!s.mix()[0].muted);
        })
    });
}

/// Rename and Delete on Windows close the file under the open editor.
#[gpui_kit::test]
async fn a_released_file_reopens_with_the_same_edits(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let old = dir.path().join("clip.mkv");
    video_clip(&old, 3);
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update(|cx| {
        stage.update(cx, |s, cx| {
            s.seek(secs(1.0), cx);
            s.split_at_playhead(cx);
            s.remove_trim_segment(0, cx);
            s.seek(secs(2.0), cx);
        })
    });
    let trim = cx.update(|cx| stage.read(cx).trim().unwrap());
    assert!(!trim.is_full());

    cx.update(|cx| stage.update(cx, |s, cx| s.release_file(cx)));
    // Nothing reads the file while it moves.
    cx.update(|cx| {
        assert!(!stage.read(cx).is_ready());
        assert_eq!(stage.read(cx).save_block(), Some(SaveBlock::Loading));
    });
    let new = dir.path().join("moved.mkv");
    std::fs::rename(&old, &new).unwrap();
    cx.update(|cx| {
        stage.update(cx, |s, cx| {
            let mut clip = s.clip().unwrap().clone();
            clip.path = new.clone();
            s.set_path(clip, cx);
            s.reopen(cx);
        })
    });
    wait_for(cx, handle, &app, "the reopened clip", |app, cx| {
        app.stage().read(cx).is_ready()
    });
    cx.update(|cx| {
        let s = stage.read(cx);
        assert_eq!(s.trim().as_ref(), Some(&trim));
        assert!(s.position().abs_diff(secs(2.0)) < secs(0.05));
        assert_eq!(s.save_block(), None);
    });
    // The undo history survived too: both steps go back.
    cx.update(|cx| {
        stage.update(cx, |s, cx| {
            s.undo_edit(false, cx);
            assert_eq!(s.trim().unwrap().segments().len(), 2);
            s.undo_edit(false, cx);
            assert!(s.trim().unwrap().is_full());
        })
    });

    // At the very end the last frame comes back.
    cx.update(|cx| {
        stage.update(cx, |s, cx| {
            s.seek(secs(3.0), cx);
            s.release_file(cx);
            s.reopen(cx);
        })
    });
    wait_for(cx, handle, &app, "the last frame", |app, cx| {
        app.stage().read(cx).is_ready()
    });
    cx.update(|cx| assert!(stage.read(cx).position() > secs(2.8)));
}

#[gpui_kit::test]
async fn renaming_the_open_clip_keeps_its_edits(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 2);
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update(|cx| {
        stage.update(cx, |s, cx| {
            s.seek(secs(1.0), cx);
            s.split_at_playhead(cx);
        })
    });
    let trim = cx.update(|cx| stage.read(cx).trim());
    cx.update_window(handle, |_, window, cx| {
        window.press("f2", cx);
        window.render_frame(cx);
        window.input("boss fight", cx);
        // The second Enter comes while the rename runs.
        window.press("enter", cx);
        window.press("enter", cx);
    })
    .unwrap();
    let new = dir.path().join("boss fight.mkv");
    wait_for(cx, handle, &app, "the renamed clip", |app, cx| {
        let s = app.stage().read(cx);
        s.is_ready() && s.clip().is_some_and(|c| c.path == new)
    });
    assert!(new.exists());
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.page(), ui::Page::Clip);
        assert_eq!(app.selected(), Some(new.as_path()));
        assert_eq!(app.stage().read(cx).trim(), trim);
        assert_eq!(
            app.stage().read(cx).clip().map(|c| c.title.as_ref()),
            Some("boss fight")
        );
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("rename-input").is_none());
    })
    .unwrap();
}

/// A one-shot fake link host on 127.0.0.1. It takes one request, answers
/// `reply` and returns the request bytes.
fn fake_host(status: u16, reply: &'static str) -> (String, std::thread::JoinHandle<Vec<u8>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api.php", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut req = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = conn.read(&mut buf).unwrap();
            req.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&req).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let len = text
                    .to_lowercase()
                    .split("content-length: ")
                    .nth(1)
                    .and_then(|r| r.split("\r\n").next()?.parse::<usize>().ok())
                    .unwrap_or(0);
                if req.len() >= end + 4 + len {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        let _ = write!(
            conn,
            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        );
        req
    });
    (url, handle)
}

#[gpui_kit::test]
async fn save_and_share_uploads_to_a_host_and_copies_the_link(cx: &mut TestAppContext) {
    // The dialog grows for the times of the link; reduced motion does it at once.
    cx.update(|cx| cx.set_reduce_motion(true));
    use nyxov_cloud::Expiry;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 1);
    let (url, server) = fake_host(200, "https://litter.catbox.moe/fake1.mp4\n");
    let mut opts = options(dir.path(), cache.path());
    opts.share_hosts.litterbox = url;
    let (handle, app) = open_clip_with(opts, cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-u", cx);
    })
    .unwrap();
    wait_for(cx, handle, &app, "the dialog", |app, cx| {
        app.stage().read(cx).share_open()
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("share-section").visible());
        // Off, Litterbox, Catbox, Gofile.
        assert!(window.find(("share-host", 3usize)).visible());
        // No clipboard tool in the test run: copy off.
        window.click("share-copy", cx);
        window.click(("share-host", 1usize), cx);
        window.render_frame(cx);
        window.render_frame(cx);
        // 24 h is the default; 72 h is the fourth choice.
        assert_eq!(stage.read(cx).share_expiry(), Expiry::Hours24);
        window.click(("share-time", 3usize), cx);
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(stage.read(cx).share_expiry(), Expiry::Hours72);
        window.click("share-run", cx);
    })
    .unwrap();
    // A host picks MP4: the MKV clip is saved as MP4 first, then uploaded.
    let edited = dir.path().join("Edit of clip.mp4");
    wait_for(cx, handle, &app, "the share result", |app, cx| {
        let s = app.stage().read(cx);
        s.job_source().is_none() && s.snack_error().is_some()
    });
    assert!(edited.exists());
    let link = cx.update(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(link.as_deref(), Some("https://litter.catbox.moe/fake1.mp4"));
    let req = String::from_utf8_lossy(&server.join().unwrap()).to_string();
    assert!(req.contains("name=\"time\"\r\n\r\n72h"));
    assert!(req.contains("Edit of clip.mp4"));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("snack-text").visible());
    })
    .unwrap();
}

/// The menu on a card shares without the editor. A track that is always muted
/// stays out of the file.
#[gpui_kit::test]
async fn quick_share_uploads_from_the_library_without_the_muted_track(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    many_tracks(dir.path(), 2);
    let (url, server) = fake_host(
        200,
        r#"{"success":true,"files":[{"url":"https://pomf2.lain.la/f/quick1.mp4"}]}"#,
    );
    let mut opts = options(dir.path(), cache.path());
    opts.share_hosts.pomf = url;
    // The only link host: its button uploads at once.
    opts.prefs.link_hosts = Some(vec!["pomf".into()]);
    opts.prefs.muted_tracks = vec!["App 1".into(), "App 2".into()];
    let (handle, app) = open(opts, cx).await;
    let card = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let id = app.read(cx).clips()[0].id();
            window.hover(("clip", id), cx);
            window.render_frame(cx);
            window.click(("card-share", id), cx);
            id
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("quick-share-menu").visible());
        assert!(window.find("quick-discord").visible());
        // The menu keeps the buttons of its card.
        assert!(window.find(("card-share", card)).visible());
        assert!(window.try_find(("quick-link", 1usize)).is_none());
        window.click(("quick-link", 0usize), cx);
    })
    .unwrap();
    wait_for(cx, handle, &app, "the link", |_, cx| {
        cx.read_from_clipboard()
            .and_then(|c| c.text())
            .is_some_and(|t| t == "https://pomf2.lain.la/f/quick1.mp4")
    });
    let req = String::from_utf8_lossy(&server.join().unwrap()).to_string();
    assert!(req.contains("name=\"files[]\"") && req.contains("Edit of clip.mp4"));
    cx.update(|cx| {
        assert_eq!(app.read(cx).page(), ui::Page::Library);
        assert!(app.read(cx).stage().read(cx).clip().is_none());
    });
    let made = nyxov_ui::media::clip_facts(&dir.path().join("Edit of clip.mp4")).unwrap();
    assert!(made.audio.is_empty(), "{:?}", made.audio.len());
}

/// Replace & Share: the edit goes over the clip, then the new file goes up.
#[gpui_kit::test]
async fn replace_and_share_writes_over_the_clip_first(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let clip = dir.path().join("clip.mkv");
    video_clip(&clip, 3);
    let (url, server) = fake_host(200, "https://files.catbox.moe/fake3.mp4\n");
    let mut opts = options(dir.path(), cache.path());
    opts.share_hosts.catbox = url;
    let (handle, app) = open_clip_with(opts, cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    let click = |id: &'static str, cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // Without an edit there is nothing to replace.
        assert_eq!(window.find("share-replace").disabled(), Some(true));
    })
    .unwrap();
    cx.update(|cx| {
        stage.update(cx, |s, cx| {
            s.seek(secs(1.0), cx);
            s.mark_in(cx);
        })
    });
    click("share-replace", cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("share-replace-note").visible());
        window.click("share-copy", cx);
        window.click(("share-host", 2usize), cx);
        window.render_frame(cx);
        window.click("share-run", cx);
    })
    .unwrap();
    wait_for(cx, handle, &app, "the link", |_, cx| {
        cx.read_from_clipboard()
            .and_then(|c| c.text())
            .is_some_and(|t| t == "https://files.catbox.moe/fake3.mp4")
    });
    server.join().unwrap();
    let length = nyxov_ui::media::clip_facts(&clip).unwrap().duration;
    assert!(length < secs(2.5), "{length:?}");
}

#[gpui_kit::test]
async fn a_chained_upload_runs_after_the_clip_is_closed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    video_clip(&dir.path().join("clip.mkv"), 1);
    let (url, server) = fake_host(200, "https://litter.catbox.moe/fake2.mp4\n");
    let mut opts = options(dir.path(), cache.path());
    opts.share_hosts.litterbox = url;
    let (handle, app) = open_clip_with(opts, cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-u", cx);
        window.render_frame(cx);
        window.click("share-copy", cx);
        window.click(("share-host", 1usize), cx);
        window.render_frame(cx);
        window.click("share-run", cx);
        window.render_frame(cx);
        assert!(app.read(cx).stage().read(cx).job_source().is_some());
        // Back to the library while the save runs.
        window.click("nav-clips", cx);
    })
    .unwrap();
    cx.update(|cx| {
        assert_eq!(app.read(cx).page(), ui::Page::Library);
        assert!(app.read(cx).stage().read(cx).clip().is_none());
    });
    wait_for(cx, handle, &app, "the link", |_, cx| {
        cx.read_from_clipboard()
            .and_then(|c| c.text())
            .is_some_and(|t| t == "https://litter.catbox.moe/fake2.mp4")
    });
    server.join().unwrap();
    // The message shows over the library.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("toast-text").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn closing_the_window_asks_while_a_job_runs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    video_clip(&dir.path().join("clip.mkv"), 1);
    let mut opts = options(dir.path(), cache.path());
    opts.prefs.close_action = Some(nyxov_ui::prefs::CloseAction::Tray);
    let (handle, app) = open_clip_with(opts, cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    // No job: the window closes.
    cx.update(|cx| app.update(cx, |app, cx| assert!(app.on_close_requested(cx))));
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.on_daemon(DaemonState::Running(running()), cx)
        });
        stage.update(cx, |s, cx| s.start_shrink(20, cx));
        app.update(cx, |app, cx| assert!(!app.on_close_requested(cx)));
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("job-close-dialog").visible());
        window.click("job-close-cancel", cx);
        window.render_frame(cx);
        assert!(window.try_find("job-close-dialog").is_none());
        // Ctrl+Q asks too. Escape closes the dialog, not the job.
        window.press("ctrl-q", cx);
        window.render_frame(cx);
        assert!(window.find("job-close-dialog").visible());
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("job-close-dialog").is_none());
        assert!(window.find("job-status").visible());
        assert!(stage.read(cx).job_source().is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_job_card_stays_with_its_clip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("a.mkv"), 1);
    video_clip(&dir.path().join("b.mkv"), 1);
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.on_daemon(DaemonState::Running(running()), cx)
        });
        stage.update(cx, |s, cx| s.start_shrink(20, cx));
    });
    let source = cx.update(|cx| stage.read(cx).job_source().unwrap().to_path_buf());
    // The job result only lands once the executor runs.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("job-status").visible());
        app.update(cx, |app, cx| app.step_clip(true, cx));
        window.render_frame(cx);
        assert_ne!(stage.read(cx).clip().unwrap().path, source);
        assert!(window.try_find("job-status").is_none());
        // One job at a time.
        assert_eq!(window.find("share").disabled(), Some(true));
        app.update(cx, |app, cx| app.step_clip(false, cx));
        window.render_frame(cx);
        assert!(window.find("job-status").visible());
        assert_eq!(stage.read(cx).job_source(), Some(source.as_path()));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn running_app_picker_adds_an_app_to_the_allowlist(cx: &mut TestAppContext) {
    use nyxov_ui::running::RunningApp;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut opts = options(dir.path(), cache.path());
    opts.first_launch = true;
    let (handle, app) = open(opts, cx).await;
    let setup = setup_of(&app, cx);
    let fake = |name: &str, title: &str, game: bool| RunningApp {
        name: name.into(),
        title: title.into(),
        game,
        sound: false,
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("capture-mode", 1usize), cx);
        window.render_frame(cx);
        window.click("pick-app", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("running-loading").visible());
        setup.update(cx, |s, cx| {
            s.set_running(vec![], cx);
        });
        window.render_frame(cx);
        assert!(window.find("running-empty").visible());
        setup.update(cx, |s, cx| {
            s.set_running(
                vec![
                    fake("cs2", "Counter-Strike 2", true),
                    fake("firefox", "Firefox", false),
                ],
                cx,
            );
        });
        window.render_frame(cx);
        assert!(window.find("running-list").visible());
        window.click(("pick-running", 0usize), cx);
        window.render_frame(cx);
        assert_eq!(window.find(("pick-running", 0usize)).disabled(), Some(true));
        assert_ne!(window.find(("pick-running", 1usize)).disabled(), Some(true));
        // The filter keeps the matching rows.
        window.click("running-filter", cx);
        window.input("fire", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("pick-running", 0usize)).is_none());
        assert!(window.find(("pick-running", 1usize)).visible());
        window.click("pick-done", cx);
        window.render_frame(cx);
        assert!(window.try_find("pick-app-dialog").is_none());
    })
    .unwrap();
    cx.update(|cx| {
        assert_eq!(
            setup.read(cx).draft().capture,
            nyxov_core::CaptureMode::Allowlist {
                apps: vec!["cs2".into()]
            }
        );
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(("app-chip", 0usize)).visible());
    })
    .unwrap();
}

/// Open the settings page of `category`.
/// Scroll the settings page from its top until all of `id` shows.
fn scroll_settings_to(
    window: &mut gpui_kit::Window,
    id: impl Into<gpui_kit::ElementId>,
    cx: &mut App,
) {
    let id = id.into();
    let scroll = |window: &mut gpui_kit::Window, y: f32, cx: &mut App| {
        window.scroll(
            "settings-content",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(y))),
            cx,
        );
        window.render_frame(cx);
    };
    window.render_frame(cx);
    scroll(window, 9999., cx);
    for _ in 0..50 {
        let bottom = window.find("settings-content").bounds().bottom();
        let found = window.try_find(id.clone());
        if found.is_some_and(|e| e.visible() && e.bounds().bottom() <= bottom) {
            return;
        }
        scroll(window, -80., cx);
    }
    panic!("{id:?} never shows");
}

fn click_category(
    window: &mut gpui_kit::Window,
    category: nyxov_ui::setup::Category,
    cx: &mut App,
) {
    let ix = nyxov_ui::setup::Category::ALL
        .iter()
        .position(|c| *c == category)
        .unwrap();
    window.click(("settings-category", ix), cx);
    window.render_frame(cx);
}

#[gpui_kit::test]
async fn system_tab_holds_updates_diagnostics_and_about(cx: &mut TestAppContext) {
    use nyxov_ui::setup::Category;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, _app) = recording_settings(dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        click_category(window, Category::System, cx);
        // No Reset category and no save bar on System & About.
        assert!(window.try_find("reset-category").is_none());
        assert!(window.find("check-update").visible());
        assert!(window.find("update-mode").visible());
        // This install cannot update itself: Auto is off.
        assert_eq!(window.find(("update-mode", 0usize)).disabled(), Some(true));
        // No release API in this test: Check does nothing.
        window.click("check-update", cx);
        window.render_frame(cx);
        assert!(window.find("update-status").visible());
        assert!(window.find("about-version").visible());
        assert!(window.find("about-source").visible());
        assert!(window.find("about-releases").visible());
        assert!(window.find("about-kofi").visible());
        click_category(window, Category::Troubleshooting, cx);
        assert!(window.find("diagnostics-output").visible());
        assert!(window.find("open-logs-folder").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn run_setup_wizard_again_opens_the_wizard_at_once(cx: &mut TestAppContext) {
    use nyxov_ui::setup::Category;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        click_category(window, Category::System, cx);
        window.click("run-wizard", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(app.read(cx).screen(), ui::Screen::Wizard));
}

#[gpui_kit::test]
async fn reset_all_settings_asks_then_writes_the_defaults(cx: &mut TestAppContext) {
    use nyxov_ui::setup::Category;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let mut opts = options(dir.path(), cache.path());
    opts.config.buffer_seconds = Some(30);
    opts.config.audio_split = false;
    opts.prefs.theme = ThemeName::Light;
    let config_path = opts.config_path.clone();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = open(opts, cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-,", cx);
        window.render_frame(cx);
        click_category(window, Category::System, cx);
        // Esc closes the confirm and keeps Settings.
        window.click("reset-all", cx);
        window.render_frame(cx);
        assert!(window.find("confirm-dialog").visible());
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("confirm-dialog").is_none());
        window.click("reset-all", cx);
        window.render_frame(cx);
        window.click("confirm-yes", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(app.read(cx).screen(), ui::Screen::Settings);
        assert_eq!(app.read(cx).prefs().theme, ThemeName::default());
    });
    let saved = nyxov_core::Config::load(&config_path).unwrap();
    assert_eq!(saved.buffer_seconds, None);
    assert!(saved.audio_split);
    assert_eq!(saved.save_dir, dir.path());
}

#[gpui_kit::test]
async fn playing_now_excludes_an_app_in_one_click(cx: &mut TestAppContext) {
    use nyxov_ui::setup::Category;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    let setup = setup_of(&app, cx);
    let spotify = nyxov_ui::pwapps::AudioApp {
        name: "Spotify".into(),
        binary: Some("spotify".into()),
        route: nyxov_ui::pwapps::Route::Focus,
    };
    cx.update(|cx| setup.update(cx, |s, cx| s.set_apps(vec![spotify], cx)));
    cx.update_window(handle, |_, window, cx| {
        click_category(window, Category::Audio, cx);
        window.click(("exclude-app", 0usize), cx);
        window.render_frame(cx);
        assert_eq!(window.find(("exclude-app", 0usize)).disabled(), Some(true));
        assert!(window.find(("exclude-chip", 0usize)).visible());
        assert!(window.find("settings-footer").visible());
        // The chip row opens the same dialog for exclusions.
        window.click("pick-exclude-app", cx);
        window.render_frame(cx);
        assert!(window.find("pick-app-dialog").visible());
    })
    .unwrap();
    cx.update(|cx| assert_eq!(setup.read(cx).draft().audio_exclude, ["Spotify"]));
}

#[gpui_kit::test]
async fn in_app_shortcuts_rebind_and_revert(cx: &mut TestAppContext) {
    use nyxov_ui::setup::Category;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        click_category(window, Category::Hotkeys, cx);
        // The second shortcut shows: so does the first one, Play / Pause.
        scroll_settings_to(window, ("shortcut", 1usize), cx);
        window.click(("shortcut", 0usize), cx);
        window.render_frame(cx);
        assert!(window.find("shortcut-recorder").visible());
        window.press("ctrl-p", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let keys = &app.read(cx).prefs().shortcuts;
        assert_eq!(keys.get("play").map(String::as_str), Some("ctrl-p"));
    });
    // ui.toml, not config.toml: no save bar.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("settings-footer").is_none());
        // A key another shortcut uses is refused.
        window.click(("shortcut", 1usize), cx);
        window.render_frame(cx);
        window.press("ctrl-p", cx);
        window.render_frame(cx);
        scroll_settings_to(window, "shortcut-error", cx);
        window.press("escape", cx);
        window.render_frame(cx);
        // So is a key that is not in the list, as M for mute.
        scroll_settings_to(window, ("shortcut", 1usize), cx);
        window.click(("shortcut", 1usize), cx);
        window.render_frame(cx);
        window.press("m", cx);
        window.render_frame(cx);
        scroll_settings_to(window, "shortcut-error", cx);
        window.press("escape", cx);
        window.render_frame(cx);
        scroll_settings_to(window, "revert-play", cx);
        window.click("revert-play", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert!(app.read(cx).prefs().shortcuts.is_empty()));
}

fn sha_hex(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The key that signs the fake releases.
fn test_key() -> ring::signature::Ed25519KeyPair {
    ring::signature::Ed25519KeyPair::from_seed_unchecked(&[9; 32]).unwrap()
}

fn test_key_public() -> Vec<u8> {
    use ring::signature::KeyPair;
    test_key().public_key().as_ref().to_vec()
}

/// A fake GitHub on 127.0.0.1 with release 9.9.9 whose AppImage is `image`.
fn fake_github(image: &[u8]) -> String {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let release = format!(
        r#"{{"tag_name":"v9.9.9","prerelease":false,"draft":false,"body":"New\n- a faster thing","html_url":"{base}/page","assets":[
{{"name":"Nyxov-9.9.9-x86_64.AppImage","browser_download_url":"{base}/app"}},
{{"name":"SHA256SUMS","browser_download_url":"{base}/sums"}},
{{"name":"SHA256SUMS.sig","browser_download_url":"{base}/sig"}}]}}"#
    );
    let sums = format!("{}  Nyxov-9.9.9-x86_64.AppImage\n", sha_hex(image));
    let routes = [
        ("/releases/latest", release.into_bytes()),
        ("/app", image.to_vec()),
        ("/sig", test_key().sign(sums.as_bytes()).as_ref().to_vec()),
        ("/sums", sums.into_bytes()),
    ];
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut header = String::new();
            while reader.read_line(&mut header).is_ok_and(|n| n > 2) {
                header.clear();
            }
            let hit = routes.iter().find(|(p, _)| *p == path);
            let (status, body) = match hit {
                Some((_, b)) => ("200 OK", b.as_slice()),
                None => ("404 Not Found", &b""[..]),
            };
            let _ = write!(
                conn,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = conn.write_all(body);
        }
    });
    base
}

#[gpui_kit::test]
async fn a_crash_report_shows_a_note_that_dismisses(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = open(options(dir.path(), cache.path()), cx).await;
    let report = nyxov_core::crash::CrashReport {
        app: "nyxov-ui".into(),
        time: 0,
        line: None,
        version: "1.0.0".into(),
        os: "test".into(),
        log_tail: String::new(),
    };
    cx.update(|cx| app.update(cx, |app, cx| app.set_crash(Some(report), cx)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.find("crash-banner");
        window.find("crash-copy");
        window.find("crash-logs");
        window.click("crash-copy", cx);
        assert!(
            cx.read_from_clipboard()
                .unwrap()
                .text()
                .unwrap()
                .contains("closed unexpectedly")
        );
        window.click("crash-dismiss", cx);
        window.render_frame(cx);
        assert!(window.try_find("crash-banner").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_new_release_shows_a_note_that_explains_how_to_update(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let mut opts = options(dir.path(), cache.path());
    opts.update_api = Some(fake_github(b"new image"));
    let (handle, app) = open(opts, cx).await;
    wait_for(
        cx,
        handle,
        &app,
        "the release",
        |app, _| matches!(app.update_state(), UpdateState::Available(r) if r.version == "9.9.9"),
    );
    cx.update(|cx| assert!(app.read(cx).prefs().last_update_check > 0));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // The banner rises in: it exists at once and fades to full view.
        window.find("update-banner");
        // A package install cannot install: it shows How to update.
        assert!(window.try_find("update-install").is_none());
        window.click("update-how", cx);
        window.render_frame(cx);
        // The notes open as a drawer: they exist at once and grow in.
        window.find("update-notes");
        window.find("update-how-text");
    })
    .unwrap();
}

#[gpui_kit::test]
async fn an_appimage_installs_the_release_and_offers_a_restart(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let target = cache.path().join("Nyxov.AppImage");
    std::fs::write(&target, "old image").unwrap();
    let mut opts = options(dir.path(), cache.path());
    opts.install = InstallKind::AppImage(target.clone());
    opts.update_api = Some(fake_github(b"new image"));
    let (handle, app) = open(opts, cx).await;
    wait_for(cx, handle, &app, "the release", |app, _| {
        matches!(app.update_state(), UpdateState::Available(_))
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("update-install").visible());
        window.click("update-install", cx);
    })
    .unwrap();
    wait_for(
        cx,
        handle,
        &app,
        "the install",
        |app, _| matches!(app.update_state(), UpdateState::Ready(v) if v == "9.9.9"),
    );
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("update-restart").visible());
    })
    .unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"new image");
}

/// Restart stops the job too: it asks like the close of the window.
#[gpui_kit::test]
async fn a_restart_asks_while_a_job_runs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    video_clip(&dir.path().join("clip.mkv"), 1);
    let target = cache.path().join("Nyxov.AppImage");
    std::fs::write(&target, "old image").unwrap();
    let mut opts = options(dir.path(), cache.path());
    opts.install = InstallKind::AppImage(target);
    opts.prefs.updates = UpdateMode::Auto;
    opts.update_api = Some(fake_github(b"new image"));
    let (handle, app) = open_clip_with(opts, cx).await;
    wait_for(cx, handle, &app, "the install", |app, _| {
        matches!(app.update_state(), UpdateState::Ready(_))
    });
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.on_daemon(DaemonState::Running(running()), cx)
        });
        stage.update(cx, |s, cx| s.start_shrink(20, cx));
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("update-restart", cx);
        window.render_frame(cx);
        assert!(window.find("job-close-dialog").visible());
        window.click("job-close-cancel", cx);
        window.render_frame(cx);
        assert!(window.try_find("job-close-dialog").is_none());
        assert!(stage.read(cx).job_source().is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn auto_mode_installs_without_a_click(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let target = cache.path().join("Nyxov.AppImage");
    std::fs::write(&target, "old image").unwrap();
    let mut opts = options(dir.path(), cache.path());
    opts.install = InstallKind::AppImage(target.clone());
    opts.prefs.updates = UpdateMode::Auto;
    opts.update_api = Some(fake_github(b"new image"));
    let (handle, app) = open(opts, cx).await;
    wait_for(cx, handle, &app, "the install", |app, _| {
        matches!(app.update_state(), UpdateState::Ready(_))
    });
    assert_eq!(std::fs::read(&target).unwrap(), b"new image");
}

#[gpui_kit::test]
async fn off_mode_makes_no_request(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let mut opts = options(dir.path(), cache.path());
    opts.prefs.updates = UpdateMode::Off;
    opts.update_api = Some(fake_github(b"new image"));
    let (_handle, app) = open(opts, cx).await;
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(*app.read(cx).update_state(), UpdateState::Idle);
        assert_eq!(app.read(cx).prefs().last_update_check, 0);
    });
}

#[gpui_kit::test]
async fn window_options_uses_desktop_app_id(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let opts = ui::window_options(true, cx);
        assert_eq!(opts.app_id.as_deref(), Some("io.github.spizganed.Nyxov"));
    });
}

#[gpui_kit::test]
async fn f_and_escape_toggle_full_screen_and_keep_the_clip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 1);
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("fullscreen").visible());
        window.press("f", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.update(|cx| assert!(stage.read(cx).is_fullscreen()));
    cx.update_window(handle, |_, window, cx| {
        // The controls show over the picture.
        assert!(window.find("play").visible());
        // Escape leaves full screen first; the clip stays open.
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.find("nav-clips").visible());
    })
    .unwrap();
    cx.update(|cx| {
        assert!(!stage.read(cx).is_fullscreen());
        assert!(stage.read(cx).is_ready());
    });
    // The button enters it again.
    cx.update_window(handle, |_, window, cx| {
        window.click("fullscreen", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.update(|cx| assert!(stage.read(cx).is_fullscreen()));
}

#[gpui_kit::test]
async fn interface_size_scales_the_window_at_once(cx: &mut TestAppContext) {
    use nyxov_ui::setup::Category;
    use nyxov_ui::tokens::UiScale;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    let appearance = Category::ALL
        .iter()
        .position(|c| *c == Category::App)
        .unwrap();
    cx.update_window(handle, |_, window, cx| {
        assert_eq!(window.rem_size(), UiScale::Default.rem());
        window.click(("settings-category", appearance), cx);
        window.render_frame(cx);
        window.click(("ui-scale", 3usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.rem_size(), UiScale::Larger.rem());
    })
    .unwrap();
    cx.update(|cx| {
        assert_eq!(Look::global(cx).scale, UiScale::Larger);
        assert_eq!(app.read(cx).prefs().ui_scale, UiScale::Larger);
    });
    // An accent preset applies at once; no save bar on App & Appearance.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("accent", 3usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-footer").is_none());
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(app.read(cx).prefs().accent, "#10B981");
        assert_eq!(Look::global(cx).accent(), nyxov_ui::tokens::color(0x10B981));
    });
    // Reset category goes back to the default size and accent.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("reset-category", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.rem_size(), UiScale::Default.rem());
    })
    .unwrap();
    cx.update(|cx| assert_eq!(app.read(cx).prefs().accent, Prefs::default().accent));
}

#[gpui_kit::test]
async fn wizard_keeps_back_and_next_in_view_in_the_smallest_window(cx: &mut TestAppContext) {
    use nyxov_ui::tokens::UiScale;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut opts = options(dir.path(), cache.path());
    opts.first_launch = true;
    opts.prefs.ui_scale = UiScale::Largest;
    // The smallest window at the largest size.
    let min = size(
        nyxov_ui::tokens::size::WINDOW_MIN_W,
        nyxov_ui::tokens::size::WINDOW_MIN_H,
    );
    let (handle, _app) = open_at(opts, min, cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.rem_size(), UiScale::Largest.rem());
        assert!(window.find("wizard-skip").visible());
        assert!(window.find(("wizard-theme", 0usize)).visible());
        assert!(window.find("wizard-next").visible());
        // The step body scrolls; Back and Next stay.
        window.scroll(
            "wizard-scroll",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-2000.))),
            cx,
        );
        window.render_frame(cx);
        assert!(window.find("wizard-next").visible());
        assert!(window.find("wizard-skip").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn wizard_rerun_cancels_without_saving(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let opts = options(dir.path(), cache.path());
    let config_path = opts.config_path.clone();
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    nyxov_core::Config::default().save(&config_path).unwrap();
    let before = std::fs::read(&config_path).unwrap();
    let (handle, app) = open(opts, cx).await;
    // Settings opens the wizard with the current config, no dialog.
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| app.open_wizard(window, cx));
        window.render_frame(cx);
        assert!(window.find("wizard-cancel").visible());
        window.click("wizard-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(app.read(cx).screen(), ui::Screen::Main);
        assert!(app.read(cx).setup().is_none());
    });
    assert_eq!(std::fs::read(&config_path).unwrap(), before);
}

#[gpui_kit::test]
async fn zoom_keys_step_the_interface_size_and_save_it(cx: &mut TestAppContext) {
    use nyxov_ui::tokens::UiScale;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let mut opts = options(dir.path(), cache.path());
    let prefs = cache.path().join("ui.toml");
    opts.prefs_path = Some(prefs.clone());
    let (handle, _app) = open(opts, cx).await;
    for (key, want) in [
        ("ctrl-=", UiScale::Large),
        ("ctrl-+", UiScale::Larger),
        ("ctrl-=", UiScale::Largest),
        // The largest size stays.
        ("ctrl-=", UiScale::Largest),
        ("ctrl--", UiScale::Larger),
        ("ctrl-0", UiScale::Default),
        ("ctrl--", UiScale::Small),
        ("ctrl--", UiScale::Small),
        // It works behind a dialog too.
        ("?", UiScale::Small),
        ("ctrl-0", UiScale::Default),
    ] {
        cx.update_window(handle, |_, window, cx| {
            window.press(key, cx);
            window.render_frame(cx);
            assert_eq!(window.rem_size(), want.rem(), "{key}");
        })
        .unwrap();
        cx.run_until_parked();
        if key != "?" {
            assert_eq!(Prefs::load(&prefs).ui_scale, want, "{key}");
        }
    }
}

/// The smallest window at the default and at the largest size: no control
/// leaves the window or hides under the inspector.
#[gpui_kit::test]
async fn the_smallest_window_keeps_every_control_in_reach(cx: &mut TestAppContext) {
    use nyxov_ui::tokens::{UiScale, size::WINDOW_MIN_H, size::WINDOW_MIN_W};
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("Nyxov_2026-12-09_14-03-22.mkv"), 3);
    cx.update(|cx| cx.set_reduce_motion(true));
    let min = size(WINDOW_MIN_W, WINDOW_MIN_H);
    for scale in [UiScale::Default, UiScale::Largest] {
        let mut opts = options(dir.path(), cache.path());
        opts.prefs.ui_scale = scale;
        let (handle, app) = open_at(opts, min, cx).await;
        let inside = |window: &gpui_kit::Window, ids: &[&'static str], right: gpui_kit::Pixels| {
            for id in ids {
                let b = window.find(*id).bounds();
                assert!(
                    b.left() >= px(0.)
                        && b.top() >= px(0.)
                        && b.right() <= right
                        && b.bottom() <= WINDOW_MIN_H,
                    "{id} at {scale:?}: {b:?}"
                );
            }
        };
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            inside(
                window,
                &["nav-clips", "nav-settings", "daemon-start", "help"],
                WINDOW_MIN_W,
            );
            inside(
                window,
                &["search-input", "filters", "sort", "sort-flip", "clip-count"],
                WINDOW_MIN_W,
            );
            window.press("right", cx);
            window.press("enter", cx);
        })
        .unwrap();
        wait_for(cx, handle, &app, "the first frame", |app, cx| {
            let stage = app.stage().read(cx);
            stage.is_ready() && stage.trim().is_some()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let inspector = window.find("inspector-scroll").bounds().left();
            inside(
                window,
                &[
                    "play",
                    "split-trim",
                    "undo",
                    "redo",
                    "mark-in",
                    "mark-out",
                    "reset-trim",
                    "loop",
                    "save-frame",
                    "mute",
                    "fullscreen",
                    "strip",
                ],
                inspector,
            );
            // Save & Share stays in view; the tools scroll into it.
            inside(
                window,
                &[
                    "copy-discord",
                    "save",
                    "save-replace",
                    "share",
                    "share-replace",
                ],
                WINDOW_MIN_W,
            );
            window.scroll(
                "inspector-scroll",
                gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-2000.))),
                cx,
            );
            window.render_frame(cx);
            let save = window.find("save").bounds().top();
            let last = window.find(("crop-shape", 4usize)).bounds();
            assert!(
                last.bottom() <= save && last.right() <= WINDOW_MIN_W,
                "{last:?}"
            );
            inside(window, &["save", "crop-toggle-btn"], WINDOW_MIN_W);
            window.press("ctrl-u", cx);
            window.render_frame(cx);
            inside(
                window,
                &["share-dialog", "share-dialog-close", "share-run"],
                WINDOW_MIN_W,
            );
            window.press("escape", cx);
            window.press("?", cx);
            window.render_frame(cx);
            inside(
                window,
                &[
                    "help-dialog",
                    "help-dialog-close",
                    "help-rebind",
                    "help-done",
                ],
                WINDOW_MIN_W,
            );
        })
        .unwrap();
    }
}

#[gpui_kit::test]
async fn p_saves_the_frame_on_screen_next_to_the_clip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    video_clip(&dir.path().join("clip.mkv"), 1);
    let (handle, app) = open_clip(dir.path(), cache.path(), cx).await;
    let stage = cx.update(|cx| app.read(cx).stage().clone());
    // Two presses at once save one picture.
    cx.update_window(handle, |_, window, cx| {
        window.press("p", cx);
        window.press("p", cx);
    })
    .unwrap();
    wait_for(cx, handle, &app, "the message", |_, cx| {
        stage.read(cx).snack_error() == Some(false)
    });
    let png = image::open(dir.path().join("clip.png")).unwrap();
    assert_eq!((png.width(), png.height()), (320, 180));
    assert!(!dir.path().join("clip_2.png").exists());
    // The button does the same, with a free name.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("save-frame", cx);
    })
    .unwrap();
    wait_for(cx, handle, &app, "the second picture", |_, _| {
        dir.path().join("clip_2.png").exists()
    });
}

#[gpui_kit::test]
async fn the_shortcuts_help_fits_the_smallest_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let smallest = size(px(1040.), px(680.));
    let (handle, _app) = open_at(options(dir.path(), cache.path()), smallest, cx).await;
    press_all(handle, &["?"], cx);
    cx.update_window(handle, |_, window, _| {
        let close = window.find("help-done").bounds();
        assert!(close.bottom() <= smallest.height, "{close:?}");
        let card = window.find("help-dialog").bounds();
        assert!(card.top() >= px(0.), "{card:?}");
    })
    .unwrap();
}

/// A wide segmented control shrinks or wraps, it never leaves its card.
#[gpui_kit::test]
async fn segments_stay_in_their_card_at_the_largest_size(cx: &mut TestAppContext) {
    use nyxov_ui::setup::Category;
    use nyxov_ui::tokens::{UiScale, size::WINDOW_MIN_H, size::WINDOW_MIN_W};
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut opts = options(dir.path(), cache.path());
    opts.prefs.ui_scale = UiScale::Largest;
    let (handle, _app) = open_at(opts, size(WINDOW_MIN_W, WINDOW_MIN_H), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-,", cx);
        window.render_frame(cx);
        let mut seen = 0;
        for category in Category::ALL {
            click_category(window, category, cx);
            window.render_frame(cx);
            for id in ["capture-mode", "buffer", "quality", "cue-sound", "theme"] {
                for ix in 0..9usize {
                    let Some(segment) = window.try_find((id, ix)) else {
                        break;
                    };
                    let b = segment.bounds();
                    // The inner edges of the card.
                    assert!(
                        b.left() >= px(425.) && b.right() <= px(947.),
                        "{id} {ix}: {b:?}"
                    );
                    seen += 1;
                }
            }
        }
        assert!(seen > 15, "{seen}");
    })
    .unwrap();
}

/// Esc, the cross and a click elsewhere end the recording of an in-app shortcut and
/// keep its key.
#[gpui_kit::test]
async fn escape_cancels_a_new_in_app_shortcut(cx: &mut TestAppContext) {
    use nyxov_ui::setup::Category;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (handle, app) = recording_settings(dir.path(), cache.path(), cx).await;
    cx.update_window(handle, |_, window, cx| {
        click_category(window, Category::Hotkeys, cx);
        window.render_frame(cx);
        for ix in [0usize, 13] {
            window.click(("shortcut", ix), cx);
            window.render_frame(cx);
            assert!(window.find("shortcut-recorder").visible());
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(window.try_find("shortcut-recorder").is_none(), "{ix}");
        }
        window.click(("shortcut", 0usize), cx);
        window.render_frame(cx);
        window.click("cancel-key", cx);
        window.render_frame(cx);
        assert!(window.try_find("shortcut-recorder").is_none());
        // The short clip length has a minus and a plus: 30, 35, 30, 25.
        for (button, want) in [("num-more", 35), ("num-less", 30), ("num-less", 25)] {
            window.click((button, 6usize), cx);
            window.render_frame(cx);
            let setup = app.read(cx).setup().expect("Settings").read(cx);
            assert_eq!(setup.draft().hotkey.save_last_seconds, want);
        }
        assert!(
            window.find("app-keys-card").visible(),
            "Settings stays open"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_dragged_card_takes_its_file_or_every_picked_one(cx: &mut TestAppContext) {
    use gpui_kit::{InputEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, point};
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    for i in 0..4 {
        clip(dir.path(), &format!("c{i:02}.mkv"), 100 + i * 10);
    }
    let path = |name: &str| dir.path().join(name);
    // A press on `name`, a move out of the window and the release there.
    // Gives if a drag was on before the pointer left.
    let drag = |window: &mut gpui_kit::Window, name: &str, cx: &mut App| {
        let at = window.find(card(dir.path(), name)).bounds().center();
        let modifiers = Default::default();
        let down = MouseDownEvent {
            position: at,
            button: MouseButton::Left,
            modifiers,
            click_count: 1,
            first_mouse: false,
        };
        window.dispatch_event(down.to_platform_input(), cx);
        window.render_frame(cx);
        let mut dragging = false;
        for position in [at + point(px(10.), px(10.)), point(px(-5.), px(50.))] {
            let step = MouseMoveEvent {
                position,
                pressed_button: Some(MouseButton::Left),
                modifiers,
            };
            window.dispatch_event(step.to_platform_input(), cx);
            window.render_frame(cx);
            dragging |= cx.has_active_drag();
        }
        let up = MouseUpEvent {
            position: point(px(-5.), px(50.)),
            button: MouseButton::Left,
            modifiers,
            click_count: 1,
        };
        window.dispatch_event(up.to_platform_input(), cx);
        window.render_frame(cx);
        assert!(!cx.has_active_drag());
        dragging
    };
    // X11 has no file drag: a card starts none.
    let (handle, _app) = open(options(dir.path(), cache.path()), cx).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(drag(window, "c01.mkv", cx), cfg!(windows));
    })
    .unwrap();
    let mut opts = options(dir.path(), cache.path());
    opts.session = nyxov_ui::setup::Session::Wayland;
    let (handle, app) = open(opts, cx).await;
    let ctrl = gpui_kit::Modifiers::control();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(drag(window, "c01.mkv", cx));
        assert!(drag(window, "c01.mkv", cx), "a second drag");
        for name in ["c03.mkv", "c00.mkv", "c02.mkv"] {
            window.click_with_modifiers(card(dir.path(), name), ctrl, cx);
        }
        assert!(drag(window, "c02.mkv", cx));
    })
    .unwrap();
    // The drags opened no clip and kept the picks.
    assert_eq!(picked_names(&app, cx), ["c00.mkv", "c02.mkv", "c03.mkv"]);
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.page(), ui::Page::Library);
        assert_eq!(app.dragged_files(&path("c01.mkv")), [path("c01.mkv")]);
        assert_eq!(
            app.dragged_files(&path("c02.mkv")),
            [path("c00.mkv"), path("c02.mkv"), path("c03.mkv")]
        );
    });
    // A plain click still opens the clip.
    cx.update_window(handle, |_, window, cx| {
        window.click(card(dir.path(), "c02.mkv"), cx)
    })
    .unwrap();
    cx.update(|cx| assert_eq!(app.read(cx).page(), ui::Page::Clip));
}
