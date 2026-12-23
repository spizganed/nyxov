//! Video plus four Opus tracks through the encoders, the replay buffer and
//! the MKV muxer. No PipeWire: the audio is synthetic.

mod common;

use std::path::Path;
use std::process::Command;

use common::*;
use nyxov_encode::filecheck::check;
use nyxov_encode::{
    AUDIO_CHANNELS, AUDIO_FRAME, AUDIO_RATE, AudioEncoder, Container, DEFAULT_AUDIO_BITRATE,
    PixelFormat, Plane, ReplayBuffer, StreamParams, VideoFrame, mute_tracks, save, save_mkv,
    save_tagged,
};

const TITLES: [&str; 4] = ["Game", "Comms", "Mic", "Background"];
const BLOCK_NS: i64 = 20_000_000;

/// One 20 ms sine block of track `t`, block `k`.
fn sine_block(t: usize, k: i64) -> Vec<f32> {
    let freq = 220.0 * (t + 1) as f64;
    let mut out = Vec::with_capacity(AUDIO_FRAME * AUDIO_CHANNELS);
    for i in 0..AUDIO_FRAME as i64 {
        let n = k * AUDIO_FRAME as i64 + i;
        let v =
            (0.3 * (std::f64::consts::TAU * freq * n as f64 / f64::from(AUDIO_RATE)).sin()) as f32;
        out.extend([v, v]);
    }
    out
}

/// Encode `seconds` of video and 4 audio tracks into a buffer. Audio
/// starts 0.5 s before video. libx264 has a few frames of delay, so audio
/// packets reach the buffer before the video packets of the same time.
fn record_av(seconds: u32, buffer_seconds: u32) -> (ReplayBuffer, Vec<StreamParams>) {
    let mut venc = open_encoder(buffer_seconds);
    let mut aenc: Vec<AudioEncoder> = TITLES
        .iter()
        .enumerate()
        .map(|(i, t)| AudioEncoder::open(DEFAULT_AUDIO_BITRATE, i + 1, t).expect("libopus opens"))
        .collect();
    let buf = ReplayBuffer::new(buffer_seconds, 0);
    let frame_ns = 1_000_000_000 / i64::from(FPS);
    let start_ns: i64 = 10_000_000_000;
    let mut block = -25i64; // 0.5 s before video.
    for i in 0..seconds * FPS {
        let pts_ns = start_ns + i64::from(i) * frame_ns;
        while start_ns + block * BLOCK_NS <= pts_ns {
            for (t, e) in aenc.iter_mut().enumerate() {
                for p in e
                    .encode(start_ns + block * BLOCK_NS, &sine_block(t, block))
                    .expect("audio encode")
                {
                    buf.push(p);
                }
            }
            block += 1;
        }
        let (y, uv) = nv12_frame(i);
        let f = VideoFrame {
            width: WIDTH,
            height: HEIGHT,
            format: PixelFormat::Nv12,
            pts_ns,
            planes: vec![
                Plane {
                    data: &y,
                    stride: WIDTH as usize,
                },
                Plane {
                    data: &uv,
                    stride: WIDTH as usize,
                },
            ],
        };
        for p in venc.encode(&f).expect("encode") {
            buf.push(p);
        }
    }
    for p in venc.finish().expect("flush") {
        buf.push(p);
    }
    for e in &mut aenc {
        for p in e.finish().expect("audio flush") {
            buf.push(p);
        }
    }
    let mut params = vec![venc.stream_params().clone()];
    params.extend(aenc.iter().map(|e| e.stream_params().clone()));
    (buf, params)
}

struct ProbeStream {
    codec: String,
    title: Option<String>,
    language: Option<String>,
    start: f64,
}

fn probe_streams(path: &Path) -> (f64, Vec<ProbeStream>) {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries"])
        .arg("format=duration:stream=codec_name,start_time:stream_tags=title,language")
        .args(["-of", "json"])
        .arg(path)
        .output()
        .expect("ffprobe runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let dur = v["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .expect("duration");
    let streams = v["streams"]
        .as_array()
        .expect("streams")
        .iter()
        .map(|s| ProbeStream {
            codec: s["codec_name"].as_str().unwrap_or_default().to_string(),
            title: s["tags"]["title"].as_str().map(str::to_string),
            language: s["tags"]["language"].as_str().map(str::to_string),
            start: s["start_time"]
                .as_str()
                .and_then(|x| x.parse().ok())
                .expect("start_time"),
        })
        .collect();
    (dur, streams)
}

#[test]
fn multitrack_mkv_save_and_mute() {
    let dir = tempfile::tempdir().unwrap();
    let (buf, params) = record_av(10, 5);
    let snap = buf.snapshot();
    assert_eq!(snap.packets[0].stream_index, 0);
    assert!(snap.packets[0].keyframe);
    let mkv = dir.path().join("clip.mkv");
    save_mkv(&snap, &params, &mkv).unwrap();
    let (dur, streams) = probe_streams(&mkv);
    assert!((5.0..=7.0).contains(&dur), "duration {dur}");
    let codecs: Vec<&str> = streams.iter().map(|s| s.codec.as_str()).collect();
    assert_eq!(codecs, ["h264", "opus", "opus", "opus", "opus"]);
    let titles: Vec<&str> = streams[1..]
        .iter()
        .map(|s| s.title.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(titles, TITLES);
    // The Matroska demuxer hides the language `und`: no tag means `und`.
    assert!(
        streams[1..]
            .iter()
            .all(|s| matches!(s.language.as_deref(), None | Some("und")))
    );
    for s in &streams[1..] {
        let d = (s.start - streams[0].start).abs();
        assert!(d <= 0.05, "{:?} starts {d} s from video", s.title);
    }

    // Drop the Comms track (stream 2) by stream copy.
    let muted = dir.path().join("muted.mkv");
    mute_tracks(&mkv, &muted, &[2]).unwrap();
    let (_, streams) = probe_streams(&muted);
    let codecs: Vec<&str> = streams.iter().map(|s| s.codec.as_str()).collect();
    assert_eq!(codecs, ["h264", "opus", "opus", "opus"]);
    let titles: Vec<&str> = streams[1..]
        .iter()
        .map(|s| s.title.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(titles, ["Game", "Mic", "Background"]);
}

/// The time of the first decoded frame of stream `index`.
fn first_frame(path: &Path, index: usize) -> Option<f64> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", &index.to_string()])
        .args(["-show_entries", "frame=pts_time", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .expect("ffprobe runs");
    let text = String::from_utf8(out.stdout).unwrap();
    let first = text.lines().next()?;
    Some(first.trim_end_matches(',').parse().unwrap())
}

#[test]
fn sound_starts_at_the_same_time_in_mp4_and_mkv() {
    let dir = tempfile::tempdir().unwrap();
    let (buf, params) = record_av(10, 5);
    let mut snap = buf.snapshot();
    let start = snap.packets[0].pts;
    let second = i64::from(params[1].time_base.denominator());
    // Track 1 starts a bit after the picture, 2 seconds later, 3 never.
    snap.packets.retain(|p| match p.stream_index {
        1 => p.pts >= start + second / 10,
        2 => p.pts >= start + 3 * second,
        3 => false,
        _ => true,
    });
    let [mkv, mp4] = [("c.mkv", Container::Mkv), ("c.mp4", Container::Mp4)].map(|(name, c)| {
        let path = dir.path().join(name);
        save(&snap, &params, &path, c).unwrap();
        let video = first_frame(&path, 0).unwrap();
        [1, 2, 3, 4].map(|i| first_frame(&path, i).map(|t| t - video))
    });
    println!("mkv {mkv:?}, mp4 {mp4:?}");
    assert_eq!((mkv[2], mp4[2]), (None, None));
    for i in [0, 1, 3] {
        let (a, b) = (mkv[i].unwrap(), mp4[i].unwrap());
        assert!((a - b).abs() <= 0.003, "track {}: {a} and {b}", i + 1);
    }
}

#[test]
fn audio_block_size_is_checked() {
    let mut e = AudioEncoder::open(96_000, 1, "Mic").unwrap();
    assert!(e.encode(0, &[0.0; 10]).is_err());
    let mut n = 0;
    for k in 0..50 {
        n += e.encode(k * BLOCK_NS, &sine_block(0, k)).unwrap().len();
    }
    n += e.finish().unwrap().len();
    assert!(n >= 50, "{n} packets");
}

/// A clip of video and one sound track, `seconds` long, that is black and
/// silent, or neither.
fn plain_clip(seconds: u32, empty: bool) -> (ReplayBuffer, Vec<StreamParams>) {
    let mut venc = open_encoder(10);
    let mut aenc = AudioEncoder::open(DEFAULT_AUDIO_BITRATE, 1, "All").unwrap();
    let buf = ReplayBuffer::new(10, 0);
    for i in 0..seconds * FPS {
        let (mut y, mut uv) = nv12_frame(i);
        if empty {
            y.fill(16);
            uv.fill(128);
        }
        let plane = |data| Plane {
            data,
            stride: WIDTH as usize,
        };
        let f = VideoFrame {
            width: WIDTH,
            height: HEIGHT,
            format: PixelFormat::Nv12,
            pts_ns: i64::from(i) * 1_000_000_000 / i64::from(FPS),
            planes: vec![plane(&y), plane(&uv)],
        };
        venc.encode(&f)
            .unwrap()
            .into_iter()
            .for_each(|p| buf.push(p));
    }
    venc.finish().unwrap().into_iter().for_each(|p| buf.push(p));
    for k in 0..i64::from(seconds) * 50 {
        let mut block = sine_block(0, k);
        if empty {
            block.fill(0.0);
        }
        let packets = aenc.encode(k * BLOCK_NS, &block).unwrap();
        packets.into_iter().for_each(|p| buf.push(p));
    }
    aenc.finish().unwrap().into_iter().for_each(|p| buf.push(p));
    let params = vec![venc.stream_params().clone(), aenc.stream_params().clone()];
    (buf, params)
}

#[test]
fn the_file_check_passes_good_clips_and_finds_cut_ones() {
    let dir = tempfile::tempdir().unwrap();
    let clips = [
        (record_av(3, 10), "4 sound tracks"),
        (plain_clip(3, false), "1 sound track"),
    ];
    for ((buf, params), sounds) in clips {
        for (name, container) in [("a.mp4", Container::Mp4), ("a.mkv", Container::Mkv)] {
            let path = dir.path().join(name);
            save(&buf.snapshot(), &params, &path, container).unwrap();
            let r = check(&path, 2);
            assert!(r.failed.is_empty() && r.notes.is_empty(), "{name}: {r}");
            assert_eq!(r.summary, format!("3.0 s, 1280x720 30 fps, {sounds}"));

            let bytes = std::fs::read(&path).unwrap();
            std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
            let r = check(&path, 0);
            assert!(!r.failed.is_empty(), "{name}: {r}");
        }
    }
    let r = check(&dir.path().join("missing.mp4"), 0);
    assert!(r.to_string().starts_with("fail it does not open: "), "{r}");
}

#[test]
fn the_file_check_wants_a_picture() {
    let mut enc = AudioEncoder::open(DEFAULT_AUDIO_BITRATE, 0, "Mic").unwrap();
    let buf = ReplayBuffer::new(5, 0);
    for k in 0..50 {
        let packets = enc.encode(k * BLOCK_NS, &sine_block(0, k)).unwrap();
        packets.into_iter().for_each(|p| buf.push(p));
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sound.mkv");
    save_mkv(&buf.snapshot(), &[enc.stream_params().clone()], &path).unwrap();
    assert_eq!(check(&path, 0).to_string(), "fail it has no picture\n");
}

#[test]
fn the_file_check_tells_black_silent_short_and_old() {
    let (buf, mut params) = plain_clip(2, true);
    params[1].title = None;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.mp4");
    let tags = [("nyxov_version", "0.0.1")];
    save_tagged(&buf.snapshot(), &params, &path, Container::Mp4, &tags).unwrap();
    let r = check(&path, 3);
    assert_eq!(r.notes.len(), 2, "{r}");
    assert!(r.notes[0].contains("black") && r.notes[1].contains("no sound"));
    assert_eq!(r.failed.len(), 3, "{r}");
    assert!(r.failed[0].contains("version 0.0.1"), "{r}");
    assert_eq!(r.failed[1], "sound track 1 has no name");
    assert_eq!(r.failed[2], "it is 2.0 s long, not at least 3 s");
}
