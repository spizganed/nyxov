//! Audio against video in Shrink and Export outputs: a tone starts with a
//! white flash and must still start with it after the encode.

mod common;

use std::path::Path;
use std::sync::atomic::AtomicBool;

use common::*;
use ff::format::Sample;
use ff::format::sample::Type;
use ffmpeg_next as ff;
use nyxov_encode::{
    AUDIO_CHANNELS, AUDIO_FRAME, AUDIO_RATE, AudioCodec, AudioEncoder, BackendPreference,
    Container, ExportOptions, PixelFormat, Plane, ShrinkOptions, ShrinkTarget, VideoFrame, export,
    save_mkv, shrink,
};

const SECONDS: u32 = 3;
/// The flash and the tone start here.
const EVENT_S: f64 = 1.5;
/// Less than the Opus priming (6.5 ms) and the AAC priming (21.3 ms).
const TOLERANCE_S: f64 = 0.005;

/// Black, then white from `EVENT_S` on. Silence, then a 1 kHz tone.
fn make_source(path: &Path) {
    let mut enc = open_encoder(10);
    let buf = nyxov_encode::ReplayBuffer::new(10, 0);
    let uv = vec![128u8; (WIDTH * HEIGHT / 2) as usize];
    for i in 0..SECONDS * FPS {
        let white = f64::from(i) / f64::from(FPS) >= EVENT_S;
        let y = vec![if white { 235u8 } else { 16 }; (WIDTH * HEIGHT) as usize];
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
        for p in enc.encode(&f).unwrap() {
            buf.push(p);
        }
    }
    for p in enc.finish().unwrap() {
        buf.push(p);
    }
    let mut audio = AudioEncoder::open(128_000, 1, "Game").unwrap();
    for n in 0..SECONDS as usize * AUDIO_RATE as usize / AUDIO_FRAME {
        let mut s = Vec::with_capacity(AUDIO_FRAME * AUDIO_CHANNELS);
        for k in 0..AUDIO_FRAME {
            let t = (n * AUDIO_FRAME + k) as f64 / f64::from(AUDIO_RATE);
            let v = if t >= EVENT_S {
                ((t - EVENT_S) * 1000.0 * std::f64::consts::TAU).sin() as f32 * 0.5
            } else {
                0.0
            };
            s.extend([v, v]);
        }
        for p in audio.encode(n as i64 * 20_000_000, &s).unwrap() {
            buf.push(p);
        }
    }
    for p in audio.finish().unwrap() {
        buf.push(p);
    }
    let streams = [enc.stream_params().clone(), audio.stream_params().clone()];
    save_mkv(&buf.snapshot(), &streams, path).unwrap();
}

/// Times in s of the first video frame, the flash and the tone. The tone
/// time counts samples from the first audio frame, as a player does that
/// feeds the decoded samples to the sound card.
fn measure(path: &Path) -> (f64, f64, f64) {
    let mut ictx = ff::format::input(path).unwrap();
    let ctx = |i: usize| {
        let st = ictx.stream(i).unwrap();
        let mut d = ff::codec::context::Context::from_parameters(st.parameters())
            .unwrap()
            .decoder();
        d.set_packet_time_base(st.time_base());
        (d, f64::from(st.time_base()))
    };
    let (vdec, vtb) = ctx(0);
    let (adec, atb) = ctx(1);
    let (mut vdec, mut adec) = (vdec.video().unwrap(), adec.audio().unwrap());
    let (mut first, mut flash) = (None, None);
    let (mut audio_start, mut samples, mut tone) = (None, 0usize, None);
    let mut take = |vdec: &mut ff::decoder::Video, adec: &mut ff::decoder::Audio| {
        let mut f = ff::frame::Video::empty();
        while vdec.receive_frame(&mut f).is_ok() {
            let t = f.timestamp().unwrap() as f64 * vtb;
            first.get_or_insert(t);
            if f.data(0)[0] > 128 {
                flash.get_or_insert(t);
            }
        }
        let mut f = ff::frame::Audio::empty();
        while adec.receive_frame(&mut f).is_ok() {
            let start = *audio_start.get_or_insert(f.timestamp().unwrap() as f64 * atb);
            let (step, len) = match f.format() {
                Sample::F32(Type::Planar) => (1, f.samples()),
                Sample::F32(Type::Packed) => (2, f.samples() * 2),
                other => panic!("sample format {other:?}"),
            };
            // The slice of a packed plane has `samples` values per channel.
            let all: &[f32] = unsafe { std::slice::from_raw_parts(f.data(0).as_ptr().cast(), len) };
            if let Some(k) = all.iter().step_by(step).position(|v| v.abs() > 0.1) {
                tone.get_or_insert(start + (samples + k) as f64 / f64::from(AUDIO_RATE));
            }
            samples += f.samples();
        }
    };
    for (s, pkt) in ictx.packets() {
        match s.index() {
            0 => vdec.send_packet(&pkt).unwrap(),
            _ => adec.send_packet(&pkt).unwrap(),
        }
        take(&mut vdec, &mut adec);
    }
    vdec.send_eof().unwrap();
    adec.send_eof().unwrap();
    take(&mut vdec, &mut adec);
    (first.unwrap(), flash.unwrap(), tone.unwrap())
}

#[test]
fn tone_stays_on_the_flash() {
    ff::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let never = AtomicBool::new(false);
    let mut bad = Vec::new();
    let mut check = |name: &str, path: &Path, flash_at: f64| {
        let (first, flash, tone) = measure(path);
        let offset = tone - flash;
        println!("{name}: first frame {first:.4}, flash {flash:.4}, tone {offset:+.4} s");
        if offset.abs() > TOLERANCE_S || (flash - first - flash_at).abs() > 0.002 {
            bad.push(name.to_string());
        }
    };
    check("source", &src, EVENT_S);
    for (container, ext) in [(Container::Mp4, "mp4"), (Container::Mkv, "mkv")] {
        for codec in [AudioCodec::Aac, AudioCodec::Opus] {
            let out = |what: &str| dir.path().join(format!("{what}-{codec:?}.{ext}"));
            let mut o = ShrinkOptions::new(dev_profile(10), ShrinkTarget::SizeMb(1.0));
            o.backend = BackendPreference::Software;
            o.container = container;
            o.audio_codec = Some(codec);
            let small = out("shrink");
            shrink(&src, &small, &o, &mut |_| {}, &never).unwrap();
            check(&format!("shrink {ext} {codec:?}"), &small, EVENT_S);
            // The priming of the input does not move the start of a second job.
            let again = out("again");
            shrink(&small, &again, &o, &mut |_| {}, &never).unwrap();
            check(&format!("shrink twice {ext} {codec:?}"), &again, EVENT_S);
            assert!(
                measure(&again).0.abs() < 0.002,
                "{ext} {codec:?} starts late"
            );

            // 0.5 s is between two keyframes: the video is encoded again.
            for (what, range_ns, at) in [
                ("export", None, EVENT_S),
                ("trim", Some((500_000_000, 3_000_000_000)), EVENT_S - 0.5),
            ] {
                let path = out(what);
                let opts = ExportOptions {
                    range_ns,
                    audio_codec: Some(codec),
                    profile: Some(dev_profile(10)),
                    backend: BackendPreference::Software,
                    ..Default::default()
                };
                export(&src, &path, &opts, &mut |_| {}, &never).unwrap();
                check(&format!("{what} {ext} {codec:?}"), &path, at);
                // One audio track in the same container: a stream copy.
                let copy = out(&format!("{what}-copy"));
                export(&path, &copy, &ExportOptions::default(), &mut |_| {}, &never).unwrap();
                check(&format!("{what} copy {ext} {codec:?}"), &copy, at);
            }
        }
    }
    assert!(bad.is_empty(), "out of sync: {bad:?}");
}

/// Copy the packets of `src` to `path` with muxer options that Nyxov does
/// not use yet. Returns the bytes on the disk before the trailer: what a
/// crash leaves.
fn remux_with(src: &Path, path: &Path, muxer: &str, options: &[(&str, &str)]) -> Vec<u8> {
    let mut ictx = ff::format::input(src).unwrap();
    let mut octx = ff::format::output_as(path, muxer).unwrap();
    for ist in ictx.streams() {
        let mut ost = octx
            .add_stream(ff::encoder::find(ff::codec::Id::None))
            .unwrap();
        ost.set_parameters(ist.parameters());
        // SAFETY: the parameters live as long as the stream.
        unsafe { (*ost.parameters().as_mut_ptr()).codec_tag = 0 };
    }
    let mut dict = ff::Dictionary::new();
    for (k, v) in options {
        dict.set(k, v);
    }
    let unused = octx.write_header_with(dict).unwrap().iter().count();
    assert_eq!(unused, 0, "the muxer has all options");
    let mut last = [i64::MIN; 2];
    for (ist, mut pkt) in ictx.packets() {
        let i = ist.index();
        // Matroska has no dts for the first packets.
        let dts = pkt
            .dts()
            .or(pkt.pts())
            .unwrap()
            .max(last[i].saturating_add(1));
        last[i] = dts;
        pkt.set_dts(Some(dts));
        pkt.set_pts(pkt.pts().map(|p| p.max(dts)));
        pkt.rescale_ts(ist.time_base(), octx.stream(i).unwrap().time_base());
        pkt.write_interleaved(&mut octx).unwrap();
    }
    // SAFETY: `pb` is the open file of this context.
    unsafe { ff::ffi::avio_flush((*octx.as_mut_ptr()).pb) };
    let cut = std::fs::read(path).unwrap();
    octx.write_trailer().unwrap();
    cut
}

/// The names of the top-level boxes of an MP4.
fn boxes(path: &Path) -> Vec<String> {
    let data = std::fs::read(path).unwrap();
    let (mut at, mut names) = (0, Vec::new());
    while at + 8 <= data.len() {
        names.push(String::from_utf8_lossy(&data[at + 4..at + 8]).into_owned());
        let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
        at += match size {
            0 => break,
            1 => u64::from_be_bytes(data[at + 8..at + 16].try_into().unwrap()) as usize,
            n => n as usize,
        };
    }
    names
}

/// `movflags=hybrid_fragmented+delay_moov`: a file that a crash cuts off still plays,
/// and a finished file is a normal MP4 with the sound in sync.
#[test]
fn hybrid_mp4_ends_as_a_normal_file_and_survives_a_crash() {
    ff::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mkv");
    make_source(&src);
    let path = dir.path().join("hybrid.mp4");
    // Without `delay_moov` there is no edit list, and the sound is 13 ms early.
    let flags = "hybrid_fragmented+delay_moov";
    let cut = remux_with(&src, &path, "mp4", &[("movflags", flags)]);
    let names = boxes(&path);
    println!("{names:?}");
    assert!(names.contains(&"moov".into()) && !names.contains(&"moof".into()));
    assert_eq!(decoded_frames(&path), SECONDS * FPS);
    let (first, flash, tone) = measure(&path);
    println!(
        "first frame {first:.4}, flash {flash:.4}, tone {:+.4} s",
        tone - flash
    );
    assert!((tone - flash).abs() <= TOLERANCE_S);
    assert!((flash - first - EVENT_S).abs() <= 0.002);

    let crashed = dir.path().join("crashed.mp4");
    std::fs::write(&crashed, cut).unwrap();
    assert!(boxes(&crashed).contains(&"moof".into()));
    // At most the last GOP (1 s) is lost.
    let frames = decoded_frames(&crashed);
    assert!(frames >= (SECONDS - 1) * FPS, "{frames} frames");
}

/// `cues_to_front=1`: the index of a WebM comes before the first cluster,
/// so a browser can seek while the file loads.
#[test]
fn webm_cues_go_to_the_front() {
    ff::init().unwrap();
    if ff::encoder::find_by_name("libsvtav1").is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (src, webm) = (dir.path().join("src.mkv"), dir.path().join("a.webm"));
    make_source(&src);
    let opts = ExportOptions {
        profile: Some(dev_profile(10)),
        backend: BackendPreference::Software,
        ..Default::default()
    };
    export(&src, &webm, &opts, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    let front = dir.path().join("front.webm");
    remux_with(&webm, &front, "webm", &[("cues_to_front", "1")]);
    let cues_first = |path: &Path| {
        let data = std::fs::read(path).unwrap();
        // The seek head names the ID of the cues too, so skip its entry:
        // `SeekID` (53 AB), length 4.
        let find = |id: [u8; 4]| {
            (3..data.len() - 4)
                .find(|&i| data[i..i + 4] == id && data[i - 3..i] != [0x53, 0xab, 0x84])
        };
        find([0x1c, 0x53, 0xbb, 0x6b]).unwrap() < find([0x1f, 0x43, 0xb6, 0x75]).unwrap()
    };
    assert!(!cues_first(&webm), "the default is the end");
    assert!(cues_first(&front));
    assert_eq!(decoded_frames(&front), decoded_frames(&webm));
    let (_, flash, tone) = measure(&front);
    assert!((tone - flash).abs() <= TOLERANCE_S, "{flash} {tone}");
}
