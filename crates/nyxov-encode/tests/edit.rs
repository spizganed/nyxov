//! Export tests with libx264, libopus and ffmpeg.

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use common::*;
use ffmpeg_next as ff;
use nyxov_encode::BackendPreference;
use nyxov_encode::{
    AUDIO_CHANNELS, AUDIO_FRAME, AUDIO_RATE, AudioEncoder, Container, EncodeError, ExportError,
    ExportOptions, GifOptions, TrackEdit, TrimSegment, VideoPlan, export, export_gif,
    export_replace, save_mkv, video_plan,
};

const SECONDS: u32 = 6;
const AMPLITUDE: f32 = 0.3;

/// 6 s of 720p video with two Opus sine tracks ("Game", "Mic"), as MKV.
fn make_source(path: &Path) {
    make_source_with(path, &["Game", "Mic"]);
}

/// The same with one sine track for each title.
fn make_source_with(path: &Path, titles: &[&str]) {
    let (buf, vparams) = record(SECONDS, 10);
    let mut streams = vec![vparams];
    for (i, title) in titles.iter().enumerate() {
        let mut enc = AudioEncoder::open(128_000, i + 1, title).expect("libopus");
        let block_ns = 1_000_000_000 * AUDIO_FRAME as i64 / i64::from(AUDIO_RATE);
        for n in 0..(i64::from(SECONDS) * 1_000_000_000 / block_ns) {
            let mut s = Vec::with_capacity(AUDIO_FRAME * AUDIO_CHANNELS);
            for k in 0..AUDIO_FRAME {
                let t = (n as usize * AUDIO_FRAME + k) as f32 / AUDIO_RATE as f32;
                let v = (t * 440.0 * (i as f32 + 1.0) * std::f32::consts::TAU).sin() * AMPLITUDE;
                s.extend([v, v]);
            }
            for p in enc.encode(n * block_ns, &s).expect("encode") {
                buf.push(p);
            }
        }
        for p in enc.finish().expect("flush") {
            buf.push(p);
        }
        streams.push(enc.stream_params().clone());
    }
    save_mkv(&buf.snapshot(), &streams, path).expect("save source");
}

fn run(src: &Path, out: &Path, opts: &ExportOptions) -> Result<Vec<f64>, ExportError> {
    let mut seen = Vec::new();
    export(
        src,
        out,
        opts,
        &mut |p| seen.push(p),
        &AtomicBool::new(false),
    )?;
    Ok(seen)
}

/// `(codec name, title)` of each stream.
fn streams(path: &Path) -> Vec<(String, Option<String>)> {
    ff::init().unwrap();
    let ictx = ff::format::input(path).unwrap();
    ictx.streams()
        .map(|s| {
            let par = s.parameters();
            (
                format!("{:?}", par.id()),
                nyxov_encode::stream_title(&s.metadata()),
            )
        })
        .collect()
}

/// Peak of the decoded samples of stream `index`, without the first and
/// the last 0.2 s (the codec rings there).
fn peak(path: &Path, index: usize) -> f32 {
    let all = decoded(path, index);
    let skip = AUDIO_RATE as usize / 5 * 2;
    assert!(all.len() > skip * 3, "too few samples: {}", all.len());
    all[skip..all.len() - skip]
        .iter()
        .fold(0.0f32, |m, v| m.max(v.abs()))
}

/// Peak of the interleaved stereo samples in `[from, to)` seconds.
fn peak_between(all: &[f32], from: f64, to: f64) -> f32 {
    let at = |t: f64| (t * f64::from(AUDIO_RATE)) as usize * 2;
    all[at(from)..at(to).min(all.len())]
        .iter()
        .fold(0.0f32, |m, v| m.max(v.abs()))
}

/// The decoded samples of stream `index` as 48 kHz stereo F32.
fn decoded(path: &Path, index: usize) -> Vec<f32> {
    use ff::format::Sample;
    use ff::format::sample::Type as T;
    let mut ictx = ff::format::input(path).unwrap();
    let par = ictx.stream(index).unwrap().parameters();
    let mut dec = ff::codec::context::Context::from_parameters(par)
        .unwrap()
        .decoder()
        .audio()
        .unwrap();
    let mut rs: Option<ff::software::resampling::Context> = None;
    let mut all: Vec<f32> = Vec::new();
    let mut take = |dec: &mut ff::decoder::Audio| {
        let mut f = ff::frame::Audio::empty();
        while dec.receive_frame(&mut f).is_ok() {
            if f.channel_layout().bits() == 0 {
                f.set_channel_layout(ff::ChannelLayout::default(i32::from(f.channels())));
            }
            let rs = rs.get_or_insert_with(|| {
                ff::software::resampling::Context::get(
                    f.format(),
                    f.channel_layout(),
                    f.rate(),
                    Sample::F32(T::Packed),
                    ff::ChannelLayout::STEREO,
                    AUDIO_RATE as u32,
                )
                .unwrap()
            });
            let mut out = ff::frame::Audio::new(
                Sample::F32(T::Packed),
                f.samples() + 1024,
                ff::ChannelLayout::STEREO,
            );
            out.set_rate(AUDIO_RATE as u32);
            rs.run(&f, &mut out).unwrap();
            all.extend_from_slice(&out.plane::<f32>(0)[..out.samples() * 2]);
        }
    };
    for (s, pkt) in ictx.packets() {
        if s.index() == index {
            dec.send_packet(&pkt).unwrap();
            take(&mut dec);
        }
    }
    dec.send_eof().unwrap();
    take(&mut dec);
    all
}

fn no_part_files(dir: &Path) {
    for e in std::fs::read_dir(dir).unwrap() {
        let n = e.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!n.ends_with(".part"), "left over {n}");
    }
}

#[test]
fn trim_and_drop_one_track() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mkv");
    let opts = ExportOptions {
        range_ns: Some((2_000_000_000, 5_000_000_000)),
        audio: vec![TrackEdit {
            stream: 2,
            gain: 0.0,
        }],
        ..Default::default()
    };
    let seen = run(&src, &out, &opts).expect("export");
    let (dur, _) = probe(&out);
    // 2 s is a keyframe (1 s GOP): the video is a stream copy.
    assert!((3.0..=3.2).contains(&dur), "duration {dur}");
    let s = streams(&out);
    assert_eq!(s.len(), 2, "{s:?}");
    assert_eq!(s[0].0, "H264");
    assert_eq!(s[1], ("OPUS".into(), Some("All".into())));
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "not monotonic");
    assert_eq!(seen.last(), Some(&1.0));
    assert!(seen.len() <= 101);
    no_part_files(dir.path());
}

#[test]
fn save_mixes_all_tracks_into_one() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    for name in ["out.mkv", "out.mp4"] {
        let out = dir.path().join(name);
        run(&src, &out, &ExportOptions::default()).expect("export");
        let s = streams(&out);
        assert_eq!(s.len(), 2, "{s:?}");
        assert_eq!(s[0].0, "H264");
        let want_audio = if name.ends_with(".mp4") {
            "AAC"
        } else {
            "OPUS"
        };
        assert_eq!(s[1], (want_audio.into(), Some("All".into())));
        // Both 0.3 sines are in the mix: the peak is above one track.
        let p = peak(&out, 1);
        assert!((0.45..=0.7).contains(&p), "{name} peak {p}");
        let (dur, _) = probe(&out);
        assert!((dur - f64::from(SECONDS)).abs() <= 0.2, "duration {dur}");
    }
}

#[test]
fn muted_track_is_not_in_the_mix() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mkv");
    let opts = ExportOptions {
        range_ns: None,
        audio: vec![TrackEdit {
            stream: 1,
            gain: 0.0,
        }],
        ..Default::default()
    };
    run(&src, &out, &opts).expect("export");
    let s = streams(&out);
    assert_eq!(s.len(), 2, "{s:?}");
    // Only the 0.3 sine of "Mic" is left.
    let p = peak(&out, 1);
    assert!((0.25..=0.36).contains(&p), "peak {p}");
}

#[test]
fn gain_scales_one_track_in_the_mix() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mkv");
    let opts = ExportOptions {
        range_ns: None,
        audio: vec![
            TrackEdit {
                stream: 1,
                gain: 0.0,
            },
            TrackEdit {
                stream: 2,
                gain: 0.5,
            },
        ],
        ..Default::default()
    };
    run(&src, &out, &opts).expect("export");
    let p = peak(&out, 1);
    assert!((0.12..=0.2).contains(&p), "peak {p}");
}

#[test]
fn all_tracks_muted_leaves_no_audio() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mkv");
    let opts = ExportOptions {
        range_ns: None,
        audio: vec![
            TrackEdit {
                stream: 1,
                gain: 0.0,
            },
            TrackEdit {
                stream: 2,
                gain: 0.0,
            },
        ],
        ..Default::default()
    };
    run(&src, &out, &opts).expect("export");
    let s = streams(&out);
    assert_eq!(s.len(), 1, "{s:?}");
    assert_eq!(s[0].0, "H264");
}

#[test]
fn gain_above_one_is_limited() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mp4");
    let opts = ExportOptions {
        range_ns: Some((1_000_000_000, 4_000_000_000)),
        audio: vec![TrackEdit {
            stream: 1,
            gain: 8.0,
        }],
        ..Default::default()
    };
    run(&src, &out, &opts).expect("export");
    let after = peak(&out, 1);
    assert!((0.9..=1.3).contains(&after), "peak {after}");
}

#[test]
fn cancel_before_start() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mkv");
    let cancel = AtomicBool::new(true);
    let r = export(&src, &out, &ExportOptions::default(), &mut |_| {}, &cancel);
    assert!(matches!(r, Err(ExportError::Cancelled)), "{r:?}");
    assert!(!out.exists());
    no_part_files(dir.path());
}

#[test]
fn cancel_during_export_removes_part() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mkv");
    let cancel = AtomicBool::new(false);
    let r = export(
        &src,
        &out,
        &ExportOptions::default(),
        &mut |p| {
            if p >= 0.2 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    );
    assert!(matches!(r, Err(ExportError::Cancelled)), "{r:?}");
    assert!(!out.exists());
    no_part_files(dir.path());
}

#[test]
fn existing_output_and_same_file_fail() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mkv");
    std::fs::write(&out, b"keep me").unwrap();
    let opts = ExportOptions::default();
    let e = run(&src, &out, &opts).unwrap_err();
    assert!(matches!(e, ExportError::Io { .. }), "{e:?}");
    assert_eq!(std::fs::read(&out).unwrap(), b"keep me");

    let before = std::fs::metadata(&src).unwrap().len();
    let e = run(&src, &src, &opts).unwrap_err();
    assert!(matches!(e, ExportError::Io { .. }), "{e:?}");
    assert_eq!(std::fs::metadata(&src).unwrap().len(), before);
    // Same file through another spelling.
    let alias = dir.path().join(".").join("src.mkv");
    assert!(run(&src, &alias, &opts).is_err());
    no_part_files(dir.path());
}

#[test]
fn progress_is_monotonic_and_ends_at_one() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mp4");
    let seen = run(&src, &out, &ExportOptions::default()).expect("export");
    assert!(seen.len() > 10, "{} calls", seen.len());
    assert!(seen.len() <= 101);
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "not increasing");
    assert_eq!(seen.last(), Some(&1.0));
}

#[cfg(unix)]
#[test]
fn unwritable_folder_gives_eacces() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root ignores directory modes");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let ro = dir.path().join("ro");
    std::fs::create_dir(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
    let e = run(&src, &ro.join("out.mkv"), &ExportOptions::default()).unwrap_err();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(e, ExportError::Io { .. }), "{e:?}");
    assert_eq!(e.errno(), Some(libc::EACCES));
}

/// An MKV with only audio. Each track is a list of `(start s, end s)`
/// spans with a sine of 0.3. Time outside the spans has no packets.
fn make_audio_source(path: &Path, tracks: &[&[(i64, i64)]]) {
    let buf = nyxov_encode::ReplayBuffer::new(30, 0);
    let mut streams = Vec::new();
    let block_ns = 1_000_000_000 * AUDIO_FRAME as i64 / i64::from(AUDIO_RATE);
    // Encode in time order, so the buffer takes the packets in order.
    let mut packets = Vec::new();
    for (i, spans) in tracks.iter().enumerate() {
        let mut enc = AudioEncoder::open(128_000, i, &format!("T{i}")).expect("libopus");
        for &(a, b) in *spans {
            for n in (a * 1_000_000_000 / block_ns)..(b * 1_000_000_000 / block_ns) {
                let s: Vec<f32> = (0..AUDIO_FRAME)
                    .flat_map(|k| {
                        let t = (n as usize * AUDIO_FRAME + k) as f32 / AUDIO_RATE as f32;
                        let v = (t * 440.0 * (i as f32 + 1.0) * std::f32::consts::TAU).sin() * 0.3;
                        [v, v]
                    })
                    .collect();
                packets.extend(enc.encode(n * block_ns, &s).expect("encode"));
            }
        }
        packets.extend(enc.finish().expect("flush"));
        streams.push(enc.stream_params().clone());
    }
    packets.sort_by_key(|p| p.pts);
    for p in packets {
        buf.push(p);
    }
    save_mkv(&buf.snapshot(), &streams, path).expect("save source");
}

#[test]
fn audio_only_input_exports_the_mix() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_audio_source(&src, &[&[(0, 3)], &[(0, 3)]]);
    let out = dir.path().join("out.mkv");
    run(&src, &out, &ExportOptions::default()).expect("export");
    assert_eq!(streams(&out), vec![("OPUS".into(), Some("All".into()))]);
    let (dur, _) = probe(&out);
    assert!((dur - 3.0).abs() <= 0.2, "duration {dur}");
    let p = peak(&out, 0);
    assert!((0.45..=0.7).contains(&p), "peak {p}");
    // A range cuts an audio-only input too.
    let cut = dir.path().join("cut.mkv");
    let opts = ExportOptions {
        range_ns: Some((1_000_000_000, 2_000_000_000)),
        audio: Vec::new(),
        ..Default::default()
    };
    run(&src, &cut, &opts).expect("export range");
    let (dur, _) = probe(&cut);
    assert!((dur - 1.0).abs() <= 0.2, "duration {dur}");
}

/// A trim of an audio-only file starts at `in`, not at the packet that the
/// container seek finds before it.
#[test]
fn audio_only_trim_starts_at_the_in_point() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    // Silence (no packets) at 3..4 s.
    make_audio_source(&src, &[&[(0, 3), (4, 8)]]);
    let out = dir.path().join("cut.mkv");
    let opts = ExportOptions {
        range_ns: Some((2_500_000_000, 6_000_000_000)),
        ..Default::default()
    };
    run(&src, &out, &opts).expect("export range");
    let (dur, _) = probe(&out);
    assert!((dur - 3.5).abs() <= 0.05, "duration {dur}");
    let all = decoded(&out, 0);
    assert!(peak_between(&all, 0.1, 0.4) > 0.25);
    assert!(peak_between(&all, 0.6, 1.4) < 0.05);
    assert!(peak_between(&all, 1.6, 3.4) > 0.25);
}

#[test]
fn gaps_and_an_early_end_keep_the_timing_of_the_mix() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    // "Game" plays 0..5 s. "Mic" has 0..1 s and 2..3 s, then it ends.
    make_audio_source(&src, &[&[(0, 5)], &[(0, 1), (2, 3)]]);
    let out = dir.path().join("out.mkv");
    run(&src, &out, &ExportOptions::default()).expect("export");
    let (dur, _) = probe(&out);
    assert!((dur - 5.0).abs() <= 0.2, "duration {dur}");
    let all = decoded(&out, 0);
    // Both tracks (0.3 each) where both have data. The 440 Hz sine and the
    // 880 Hz sine add up to about 0.6 at their peaks.
    let both = [(0.3, 0.9), (2.2, 2.8)];
    // One track where the other has a gap or has ended.
    let one = [(1.2, 1.8), (3.3, 4.8)];
    for (a, b) in both {
        let p = peak_between(&all, a, b);
        assert!((0.45..=0.7).contains(&p), "{a}..{b} s: {p}");
    }
    for (a, b) in one {
        let p = peak_between(&all, a, b);
        assert!((0.25..=0.36).contains(&p), "{a}..{b} s: {p}");
    }
}

/// Time in s of the first video packet and the default flag of each stream.
fn first_video_pts_and_defaults(path: &Path) -> (f64, Vec<bool>) {
    ff::init().unwrap();
    let mut ictx = ff::format::input(path).unwrap();
    let defaults = ictx
        .streams()
        .map(|s| {
            s.disposition()
                .contains(ff::format::stream::Disposition::DEFAULT)
        })
        .collect();
    let tb = ictx.stream(0).unwrap().time_base();
    let (_, pkt) = ictx.packets().find(|(s, _)| s.index() == 0).unwrap();
    let pts = pkt.pts().or(pkt.dts()).unwrap();
    (
        pts as f64 * f64::from(tb.numerator()) / f64::from(tb.denominator()),
        defaults,
    )
}

#[test]
fn trim_start_between_frames_keeps_the_frame_on_screen() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mkv");
    // 10 fps: the frames are at 2.4 s and 2.5 s. 2.45 s is between them and
    // between the keyframes. The frame of 2.4 s is on screen at 2.45 s, so
    // the clip starts with it at time 0.
    let mut profile = dev_profile(10);
    profile.recommended.codec = "hevc".into();
    let opts = ExportOptions {
        range_ns: Some((2_450_000_000, 5_000_000_000)),
        profile: Some(profile),
        backend: BackendPreference::Software,
        ..Default::default()
    };
    run(&src, &out, &opts).expect("export");
    let (first, defaults) = first_video_pts_and_defaults(&out);
    assert!(first.abs() < 1e-3, "first video pts {first}");
    // Video and the first audio stream are the defaults.
    assert_eq!(defaults, [true, true]);
}

#[test]
fn trim_start_between_keyframes_is_exact() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mkv");
    // 2.5 s is between the keyframes at 2 s and 3 s: the video is encoded
    // again from the start, so the clip is 2.5 s, not 3.0 s. The profile
    // prefers HEVC, but the source is H.264, so the encode stays H.264.
    let mut profile = dev_profile(10);
    profile.recommended.codec = "hevc".into();
    let opts = ExportOptions {
        range_ns: Some((2_500_000_000, 5_000_000_000)),
        profile: Some(profile),
        backend: BackendPreference::Software,
        ..Default::default()
    };
    let seen = run(&src, &out, &opts).expect("export");
    let (dur, _) = probe(&out);
    assert!((2.3..=2.7).contains(&dur), "duration {dur}");
    let s = streams(&out);
    assert_eq!(s.len(), 2, "{s:?}");
    assert_eq!(s[0].0, "H264");
    assert_eq!(s[1], ("OPUS".into(), Some("All".into())));
    assert_eq!(seen.last(), Some(&1.0));
    no_part_files(dir.path());
}

#[test]
fn all_track_of_the_input_is_replaced_by_a_fresh_mix() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    // "All" is the first track, as the daemon writes it.
    make_source_with(&src, &["All", "Game", "Mic"]);
    let out = dir.path().join("out.mkv");
    run(&src, &out, &ExportOptions::default()).expect("export");
    let s = streams(&out);
    assert_eq!(s.len(), 2, "{s:?}");
    assert_eq!(s[1], ("OPUS".into(), Some("All".into())));
    // Game and Mic only: three 0.3 sines would peak above 0.7.
    let p = peak(&out, 1);
    assert!((0.45..=0.7).contains(&p), "peak {p}");
}

#[test]
fn multi_segment_cut_concatenates_video_and_audio() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let profile = dev_profile(10);
    // Keep [0.5..2.0] (1.5 s) + [4.0..5.5] (1.5 s) = 3.0 s total.
    let opts = ExportOptions {
        segments: vec![
            TrimSegment::from_secs(0.5, 2.0),
            TrimSegment::from_secs(4.0, 5.5),
        ],
        profile: Some(profile),
        backend: BackendPreference::Software,
        ..Default::default()
    };
    for name in ["multi.mkv", "multi.mp4"] {
        let out = dir.path().join(name);
        let seen = run(&src, &out, &opts).expect("multi-segment export");
        let (dur, _) = probe(&out);
        assert!((2.8..=3.2).contains(&dur), "{name} duration {dur}");
        let s = streams(&out);
        assert_eq!(s.len(), 2, "{name} {s:?}");
        assert_eq!(s[0].0, "H264");
        let want_audio = if name.ends_with(".mp4") {
            "AAC"
        } else {
            "OPUS"
        };
        assert_eq!(s[1], (want_audio.into(), Some("All".into())));
        let (first, defaults) = first_video_pts_and_defaults(&out);
        assert!(first.abs() < 0.05, "{name} first video pts {first}");
        assert_eq!(defaults, [true, true]);
        // Both 0.3 sines are mixed across the full 3.0 s output.
        let p = peak(&out, 1);
        assert!((0.45..=0.7).contains(&p), "{name} peak {p}");
        assert!(seen.windows(2).all(|w| w[0] <= w[1]), "not monotonic");
        assert_eq!(seen.last(), Some(&1.0));
        assert!(seen.len() <= 101);
    }
    no_part_files(dir.path());
}

#[test]
fn multi_segment_three_parts_with_audio_edits() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("three.mkv");
    // 3 non-keyframe-aligned segments: 0.75 s + 1.0 s + 0.75 s = 2.5 s.
    let opts = ExportOptions {
        segments: vec![
            TrimSegment::from_secs(0.25, 1.0),
            TrimSegment::from_secs(2.3, 3.3),
            TrimSegment::from_secs(4.75, 5.5),
        ],
        audio: vec![
            TrackEdit {
                stream: 1,
                gain: 0.0,
            },
            TrackEdit {
                stream: 2,
                gain: 0.5,
            },
        ],
        profile: Some(dev_profile(10)),
        backend: BackendPreference::Software,
        ..Default::default()
    };
    run(&src, &out, &opts).expect("3-segment export");
    let (dur, _) = probe(&out);
    assert!((2.3..=2.7).contains(&dur), "duration {dur}");
    let p = peak(&out, 1);
    assert!((0.12..=0.2).contains(&p), "peak {p}");
    no_part_files(dir.path());
}

#[test]
fn single_segment_in_segments_uses_fast_path() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("single.mkv");
    let opts = ExportOptions {
        segments: vec![TrimSegment::from_secs(2.0, 5.0)],
        ..Default::default()
    };
    run(&src, &out, &opts).expect("single-segment export");
    let (dur, _) = probe(&out);
    assert!((2.9..=3.2).contains(&dur), "duration {dur}");
    no_part_files(dir.path());
}

#[test]
fn multi_segment_audio_only_drops_cut_middle() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("audio.mkv");
    // Track 0 plays 0..6 s (0.3 sine). Track 1 plays ONLY 2..4 s (0.3 sine).
    // Keeping [0..2) + [4..6) removes 2..4 s completely -> 4.0 s output with
    // only Track 0 (~0.3 peak) everywhere.
    make_audio_source(&src, &[&[(0, 6)], &[(2, 4)]]);
    let out = dir.path().join("audio_cut.mkv");
    let opts = ExportOptions {
        segments: vec![
            TrimSegment::from_secs(0.0, 2.0),
            TrimSegment::from_secs(4.0, 6.0),
        ],
        ..Default::default()
    };
    run(&src, &out, &opts).expect("audio-only multi-segment");
    assert_eq!(streams(&out), vec![("OPUS".into(), Some("All".into()))]);
    let (dur, _) = probe(&out);
    assert!((3.8..=4.2).contains(&dur), "duration {dur}");
    let all = decoded(&out, 0);
    for (a, b) in [(0.3, 1.7), (2.3, 3.7)] {
        let p = peak_between(&all, a, b);
        assert!((0.25..=0.36).contains(&p), "{a}..{b} s peak {p}");
    }
    no_part_files(dir.path());
}

#[test]
fn multi_segment_rejects_invalid_and_overlapping_segments() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let cases = [
        vec![
            TrimSegment::from_secs(0.0, 3.0),
            TrimSegment::from_secs(2.5, 5.0),
        ],
        vec![
            TrimSegment::from_secs(3.0, 4.0),
            TrimSegment::from_secs(1.0, 2.0),
        ],
        vec![
            TrimSegment::from_secs(2.0, 2.0),
            TrimSegment::from_secs(3.0, 4.0),
        ],
    ];
    for (idx, segs) in cases.into_iter().enumerate() {
        let out = dir.path().join(format!("bad_{idx}.mkv"));
        let opts = ExportOptions {
            segments: segs,
            ..Default::default()
        };
        let err = run(&src, &out, &opts).unwrap_err();
        assert!(
            matches!(err, ExportError::Encode(EncodeError::BadRange(_, _))),
            "case {idx}: {err:?}"
        );
        assert!(!out.exists());
    }
    no_part_files(dir.path());
}

#[test]
fn multi_segment_cancel_removes_part() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("cancelled.mkv");
    let cancel = AtomicBool::new(false);
    let opts = ExportOptions {
        segments: vec![
            TrimSegment::from_secs(0.0, 2.0),
            TrimSegment::from_secs(3.0, 5.0),
        ],
        profile: Some(dev_profile(10)),
        backend: BackendPreference::Software,
        ..Default::default()
    };
    let r = export(
        &src,
        &out,
        &opts,
        &mut |p| {
            if p >= 0.2 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    );
    assert!(matches!(r, Err(ExportError::Cancelled)), "{r:?}");
    assert!(!out.exists());
    no_part_files(dir.path());
}

#[test]
fn video_plan_tells_copy_from_reencode() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let plan = |c, opts: &ExportOptions| video_plan(&src, c, opts).unwrap();
    let whole = ExportOptions::default();
    assert_eq!(plan(Container::Mkv, &whole), VideoPlan::Copy);
    assert_eq!(plan(Container::Mp4, &whole), VideoPlan::Copy);
    assert_eq!(plan(Container::WebM, &whole), VideoPlan::Reencode);
    // 2 s is a keyframe (1 s GOP), 2.5 s is not.
    let on_key = ExportOptions {
        range_ns: Some((2_000_000_000, 5_000_000_000)),
        ..Default::default()
    };
    assert_eq!(plan(Container::Mkv, &on_key), VideoPlan::Copy);
    let off_key = ExportOptions {
        range_ns: Some((2_500_000_000, 5_000_000_000)),
        ..Default::default()
    };
    assert_eq!(plan(Container::Mkv, &off_key), VideoPlan::Reencode);
    let parts = ExportOptions {
        segments: vec![
            TrimSegment::from_secs(0.0, 1.0),
            TrimSegment::from_secs(2.0, 3.0),
        ],
        ..Default::default()
    };
    assert_eq!(plan(Container::Mkv, &parts), VideoPlan::Reencode);
}

#[test]
fn replace_original_swaps_the_file_and_cancel_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let before = std::fs::read(&src).unwrap();
    let opts = ExportOptions {
        range_ns: Some((2_000_000_000, 5_000_000_000)),
        ..Default::default()
    };
    // A cancel leaves the original as it was and no `.part`.
    let r = export_replace(&src, &opts, &mut |_| {}, &AtomicBool::new(true));
    assert!(matches!(r, Err(ExportError::Cancelled)), "{r:?}");
    assert_eq!(std::fs::read(&src).unwrap(), before);
    no_part_files(dir.path());

    export_replace(&src, &opts, &mut |_| {}, &AtomicBool::new(false)).expect("replace");
    let (dur, _) = probe(&src);
    assert!((3.0..=3.2).contains(&dur), "duration {dur}");
    no_part_files(dir.path());
}

/// WebM always encodes the video again, as AV1, and keeps the Opus mix.
#[test]
fn webm_export_writes_av1_and_opus() {
    if ff::encoder::find_by_name("libsvtav1").is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.webm");
    let opts = ExportOptions {
        range_ns: Some((1_000_000_000, 4_000_000_000)),
        profile: Some(dev_profile(10)),
        backend: BackendPreference::Software,
        ..Default::default()
    };
    run(&src, &out, &opts).expect("export");
    let (dur, _) = probe(&out);
    assert!((2.8..=3.2).contains(&dur), "duration {dur}");
    let s = streams(&out);
    assert_eq!(s.len(), 2, "{s:?}");
    assert_eq!(s[0].0, "AV1");
    assert_eq!(s[1].0, "OPUS");
    no_part_files(dir.path());
}

/// A GIF takes two parts at double speed and a crop, loops, and has the
/// exact length.
#[test]
fn gif_export_honours_cuts_speed_and_crop() {
    use nyxov_encode::{CropRect, VideoEffects};
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.gif");
    let opts = ExportOptions {
        segments: vec![
            TrimSegment::from_secs(0.5, 2.0),
            TrimSegment::from_secs(3.0, 4.5),
        ],
        effects: VideoEffects {
            // The left half of 1280x720.
            crop: Some(CropRect {
                x: 0.0,
                y: 0.0,
                w: 0.5,
                h: 1.0,
            }),
            speed: 2.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let gif = GifOptions {
        width: 320,
        fps: 10,
    };
    let go = |out: &Path, cancel: bool| {
        export_gif(&src, out, &opts, gif, &mut |_| {}, &AtomicBool::new(cancel))
    };
    go(&out, false).expect("export");
    let mut d = gif::DecodeOptions::new()
        .read_info(std::fs::File::open(&out).unwrap())
        .unwrap();
    assert_eq!((d.width(), d.height()), (320, 360));
    let (mut frames, mut cs) = (0, 0);
    while let Some(f) = d.read_next_frame().unwrap() {
        frames += 1;
        cs += u32::from(f.delay);
    }
    // 3 s at double speed and 10 fps.
    assert_eq!(cs, 150);
    assert!((2..=15).contains(&frames), "{frames} frames");
    // It never writes over a file, and a cancel leaves nothing.
    assert!(matches!(go(&out, false), Err(ExportError::Io { .. })));
    let cancelled = dir.path().join("cancelled.gif");
    assert!(matches!(go(&cancelled, true), Err(ExportError::Cancelled)));
    assert!(!cancelled.exists());
    no_part_files(dir.path());
}

/// MP4 export defaults to AAC-LC for the mixed "All" track alongside H.264.
#[test]
fn mp4_export_writes_h264_and_aac() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let out = dir.path().join("out.mp4");
    let opts = ExportOptions {
        range_ns: Some((1_000_000_000, 4_000_000_000)),
        profile: Some(dev_profile(10)),
        backend: BackendPreference::Software,
        ..Default::default()
    };
    run(&src, &out, &opts).expect("export");
    let (dur, codecs) = probe(&out);
    assert!((2.8..=3.2).contains(&dur), "duration {dur}");
    assert_eq!(codecs, ["h264", "aac"]);
    no_part_files(dir.path());
}

#[test]
fn video_effects_export_censor_crop_and_slowmo() {
    use nyxov_encode::{CensorRegion, CensorStyle, CropRect, VideoEffects};

    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);

    // Source video dimensions.
    let (src_w, src_h) = {
        let ictx = nyxov_encode::open_local(&src).unwrap();
        let vs = ictx.streams().best(ff::media::Type::Video).unwrap();
        let dec = ff::codec::context::Context::from_parameters(vs.parameters())
            .unwrap()
            .decoder()
            .video()
            .unwrap();
        (dec.width(), dec.height())
    };
    assert_eq!(
        video_plan(&src, Container::Mp4, &ExportOptions::default()).unwrap(),
        VideoPlan::Copy
    );

    let out = dir.path().join("fx.mp4");
    let opts = ExportOptions {
        range_ns: Some((0, 2_000_000_000)),
        profile: Some(dev_profile(10)),
        backend: BackendPreference::Software,
        effects: VideoEffects {
            censors: vec![CensorRegion {
                x: 0.25,
                y: 0.25,
                w: 0.5,
                h: 0.5,
                start_ns: 0,
                end_ns: 2_000_000_000,
                style: CensorStyle::Solid { rgb: 0xDC2626 },
            }],
            crop: Some(CropRect {
                x: 0.25,
                y: 0.25,
                w: 0.5,
                h: 0.5,
            }),
            speed: 0.5,
        },
        ..Default::default()
    };
    assert_eq!(
        video_plan(&src, Container::Mp4, &opts).unwrap(),
        VideoPlan::Reencode
    );
    run(&src, &out, &opts).expect("export with effects");

    let (dur, codecs) = probe(&out);
    assert!(
        (3.6..=4.5).contains(&dur),
        "expected ~4s at 0.5x speed, got {dur}"
    );
    assert_eq!(codecs, ["h264", "aac"]);

    let (out_w, out_h) = {
        let ictx = nyxov_encode::open_local(&out).unwrap();
        let vs = ictx.streams().best(ff::media::Type::Video).unwrap();
        let dec = ff::codec::context::Context::from_parameters(vs.parameters())
            .unwrap()
            .decoder()
            .video()
            .unwrap();
        (dec.width(), dec.height())
    };
    let (_, _, exp_w, exp_h) = CropRect {
        x: 0.25,
        y: 0.25,
        w: 0.5,
        h: 0.5,
    }
    .to_even_pixels(src_w, src_h)
    .unwrap();
    assert_eq!((out_w, out_h), (exp_w, exp_h));

    // The crop holds only the box. 0xDC2626 has Y 82, Cb 110, Cr 208 in
    // BT.709 (the source has no tag, players take HD as BT.709); Y is 95 in
    // BT.601.
    let f = first_frame(&out);
    let mid = |plane: usize, div: usize| {
        let (x, y) = (out_w as usize / 2 / div, out_h as usize / 2 / div);
        i32::from(f.data(plane)[y * f.stride(plane) + x])
    };
    let got = [mid(0, 1), mid(1, 2), mid(2, 2)];
    for (got, want) in got.iter().zip([82, 110, 208]) {
        assert!((got - want).abs() <= 3, "{got} is not {want}");
    }
    no_part_files(dir.path());
}

fn first_frame(path: &Path) -> ff::frame::Video {
    let mut ictx = nyxov_encode::open_local(path).unwrap();
    let st = ictx.streams().best(ff::media::Type::Video).unwrap();
    let index = st.index();
    let mut dec = ff::codec::context::Context::from_parameters(st.parameters())
        .unwrap()
        .decoder()
        .video()
        .unwrap();
    let mut f = ff::frame::Video::empty();
    for (s, pkt) in ictx.packets() {
        if s.index() == index {
            dec.send_packet(&pkt).unwrap();
            if dec.receive_frame(&mut f).is_ok() {
                return f;
            }
        }
    }
    dec.send_eof().unwrap();
    dec.receive_frame(&mut f).unwrap();
    f
}

/// Encoders with B-frames start at a negative DTS. Each frame keeps its
/// time, the clip starts at 0, and MP4 keeps the even steps of the DTS.
#[test]
fn reencode_with_b_frames_keeps_the_times() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    for name in ["out.mp4", "out.mkv"] {
        let out = dir.path().join(name);
        let opts = ExportOptions {
            range_ns: Some((2_500_000_000, 5_000_000_000)),
            profile: Some(dev_profile(10)),
            backend: BackendPreference::Software,
            ..Default::default()
        };
        run(&src, &out, &opts).expect("export");
        let mut ictx = nyxov_encode::open_local(&out).unwrap();
        let tb = f64::from(ictx.stream(0).unwrap().time_base());
        let (mut pts, mut dts) = (Vec::new(), Vec::new());
        for (s, p) in ictx.packets() {
            if s.index() == 0 {
                pts.push(p.pts().unwrap() as f64 * tb);
                dts.extend(p.dts().map(|d| d as f64 * tb));
            }
        }
        assert!(
            !pts.is_sorted(),
            "{name}: no B-frames, the test shows nothing"
        );
        pts.sort_by(f64::total_cmp);
        assert!(pts[0].abs() < 2e-3, "{name}: starts at {}", pts[0]);
        let even = |t: &[f64]| {
            t.windows(2)
                .all(|w| (w[1] - w[0] - 1.0 / 30.0).abs() < 2e-3)
        };
        assert!(even(&pts), "{name}: {pts:?}");
        assert!(name == "out.mkv" || even(&dts), "{name}: {dts:?}");
    }
}
