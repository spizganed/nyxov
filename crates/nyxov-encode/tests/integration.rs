//! End-to-end tests with libx264 and ffprobe.

mod common;

use std::time::Instant;

use common::*;
use nyxov_encode::{
    Container, EncodeError, PixelFormat, Plane, VideoFrame, mute_tracks, save, save_mkv,
    save_tagged, trim,
};

#[test]
fn save_and_trim() {
    let dir = tempfile::tempdir().unwrap();
    let (buf, params) = record(10, 5);
    let snap = buf.snapshot();
    assert!(snap.packets[0].keyframe);

    let mkv = dir.path().join("clip.mkv");
    save_mkv(&snap, std::slice::from_ref(&params), &mkv).unwrap();
    let (dur, codecs) = probe(&mkv);
    assert!((5.0..=7.0).contains(&dur), "duration {dur}");
    assert_eq!(codecs, ["h264"]);

    let mp4 = dir.path().join("clip.mp4");
    save(&snap, std::slice::from_ref(&params), &mp4, Container::Mp4).unwrap();
    let (dur, codecs) = probe(&mp4);
    assert!((5.0..=7.0).contains(&dur), "mp4 duration {dur}");
    assert_eq!(codecs, ["h264"]);

    let cut = dir.path().join("cut.mkv");
    let t = Instant::now();
    trim(&mkv, &cut, 1_000_000_000, 3_000_000_000).unwrap();
    let took = t.elapsed();
    assert!(took.as_secs_f64() < 1.0, "trim took {took:?}");
    let (dur, codecs) = probe(&cut);
    assert!((1.8..=2.3).contains(&dur), "trim duration {dur}");
    assert_eq!(codecs, ["h264"]);

    // Mute nothing: same content. Mute the only track: nothing to write.
    let copy = dir.path().join("copy.mp4");
    mute_tracks(&mkv, &copy, &[]).unwrap();
    let (dur, _) = probe(&copy);
    // The 1 ms Matroska time base rounds each 33.3 ms frame down.
    assert!((4.95..=7.0).contains(&dur), "copy duration {dur}");
    let none = dir.path().join("none.mkv");
    assert!(matches!(
        mute_tracks(&mkv, &none, &[0]),
        Err(EncodeError::Empty)
    ));
}

#[test]
fn bgra_input_converts() {
    let mut enc = open_encoder(5);
    let data = vec![0x80u8; (WIDTH * HEIGHT * 4) as usize];
    let mut n = 0;
    for i in 0..10 {
        let f = VideoFrame {
            width: WIDTH,
            height: HEIGHT,
            format: PixelFormat::Bgra,
            pts_ns: i * 33_333_333,
            planes: vec![Plane {
                data: &data,
                stride: WIDTH as usize * 4,
            }],
        };
        n += enc.encode(&f).unwrap().len();
    }
    n += enc.finish().unwrap().len();
    assert_eq!(n, 10);
}

#[test]
fn wrong_plane_count_is_rejected() {
    let mut enc = open_encoder(5);
    let data = vec![0u8; (WIDTH * HEIGHT) as usize];
    let f = VideoFrame {
        width: WIDTH,
        height: HEIGHT,
        format: PixelFormat::Nv12,
        pts_ns: 0,
        planes: vec![Plane {
            data: &data,
            stride: WIDTH as usize,
        }],
    };
    assert!(enc.encode(&f).is_err());
}

/// VCN4 pads 1080p AV1 to 1088 rows. The muxer must write the crop, so
/// that players show 1080. Software AV1 stands in for `av1_vaapi`.
#[test]
fn av1_padded_1080p_is_cropped_in_container() {
    let (buf, params) = av1_padded_clip(1920, 1088, 8);
    let snap = buf.snapshot();
    let dir = tempfile::tempdir().unwrap();
    for (file, container) in [("c.mkv", Container::Mkv), ("c.mp4", Container::Mp4)] {
        let path = dir.path().join(file);
        save(&snap, std::slice::from_ref(&params), &path, container).unwrap();
        let (cw, ch, crop) = probe_video_size(&path);
        assert_eq!(
            (cw, ch - crop),
            (1920, 1080),
            "{file}: {cw}x{ch} crop {crop}"
        );
        // Square pixels, so the 1920x1080 picture is not stretched.
        let sar = probe_sar(&path);
        assert!(
            matches!(sar.as_deref(), None | Some("1:1")),
            "{file}: SAR {sar:?}"
        );
    }
}

#[test]
fn saved_clip_has_fingerprint_tags() {
    let dir = tempfile::tempdir().unwrap();
    let (buf, mut params) = record(10, 5);
    params.encoder = Some("libx264".into());
    let tags = [
        ("nyxov_version", "9.9.9"),
        ("nyxov_debug", "NYXOV_NV12=1"),
        ("game", "Elden Ring"),
    ];
    for (name, container) in [("clip.mkv", Container::Mkv), ("clip.mp4", Container::Mp4)] {
        let path = dir.path().join(name);
        save_tagged(
            &buf.snapshot(),
            std::slice::from_ref(&params),
            &path,
            container,
            &tags,
        )
        .unwrap();
        // "Delete old clips" goes by this: a clip has the tag, an edit lost it.
        let game = nyxov_encode::saved_clip_game(&path);
        assert_eq!(game.as_deref(), Some("Elden Ring"), "{name}");
        let edited = dir.path().join(format!("edit-{name}"));
        std::fs::copy(&path, &edited).unwrap();
        nyxov_encode::export_replace(
            &edited,
            &nyxov_encode::ExportOptions::default(),
            &mut |_| {},
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(nyxov_encode::saved_clip_game(&edited), None, "{name}");
        let out = std::process::Command::new("ffprobe")
            .args(["-v", "quiet", "-print_format", "json", "-show_format"])
            .arg(&path)
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let t = &v["format"]["tags"];
        // MKV upper-cases tag names in some ffprobe versions.
        let get = |k: &str| {
            t[k].as_str()
                .or_else(|| t[k.to_uppercase()].as_str())
                .map(str::to_string)
        };
        assert_eq!(get("nyxov_version").as_deref(), Some("9.9.9"), "{name}");
        assert_eq!(
            get("nyxov_debug").as_deref(),
            Some("NYXOV_NV12=1"),
            "{name}"
        );
        assert_eq!(get("game").as_deref(), Some("Elden Ring"), "{name}");
        assert_eq!(get("video_encoder").as_deref(), Some("libx264"), "{name}");
    }
}
