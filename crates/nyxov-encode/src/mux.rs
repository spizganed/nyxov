//! Save a snapshot to a file, and trim or mute tracks by stream copy.

use std::path::Path;

use ff::{Dictionary, Rational, Rescale, encoder, format, media};
use ffmpeg_next as ff;

use crate::buffer::{GopReader, Snapshot, StoredPacket};
use crate::frame::EncodedPacket;
use crate::{EncodeError, StreamParams, init};

const NS: Rational = Rational(1, 1_000_000_000);

/// Output container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Container {
    #[default]
    Mkv,
    /// Fragmented MP4.
    Mp4,
    /// Matroska subset for the web: VP8, VP9 or AV1 video, Opus or Vorbis
    /// audio. Export and Shrink encode the video as AV1.
    WebM,
}

impl Container {
    /// Pick from the file extension: `.mp4` and `.m4v` give MP4, `.webm`
    /// WebM, else MKV.
    pub fn from_path(path: &Path) -> Self {
        match path.extension().and_then(|e| e.to_str()) {
            Some(e) if e.eq_ignore_ascii_case("mp4") || e.eq_ignore_ascii_case("m4v") => Self::Mp4,
            Some(e) if e.eq_ignore_ascii_case("webm") => Self::WebM,
            _ => Self::Mkv,
        }
    }

    pub(crate) fn muxer(self) -> &'static str {
        match self {
            Self::Mkv => "matroska",
            Self::Mp4 => "mp4",
            Self::WebM => "webm",
        }
    }

    pub(crate) fn header_options(self) -> Dictionary<'static> {
        let mut d = Dictionary::new();
        if self == Self::Mp4 {
            d.set("movflags", "frag_keyframe+empty_moov+default_base_moof");
        }
        d
    }

    /// `header_options` for a file that nobody reads before it is done.
    /// `delay_moov` writes the MP4 index after the first packets, so it can
    /// hold edit lists. Without them the muxer moves the first audio packet
    /// to 0, and audio plays too early or too late.
    pub(crate) fn export_options(self) -> Dictionary<'static> {
        let mut d = self.header_options();
        if self == Self::Mp4 {
            d.set("movflags", "frag_keyframe+delay_moov+default_base_moof");
        }
        d
    }
}

pub(crate) fn open_output(
    path: &Path,
    container: Container,
) -> Result<format::context::Output, EncodeError> {
    Ok(format::output_as(path, container.muxer())?)
}

/// The MP4 name of HEVC that Apple players want. FFmpeg writes `hev1`.
const HVC1: u32 = u32::from_le_bytes(*b"hvc1");

/// The parameters of the stream that `enc` makes, with the MP4 name `hvc1`
/// for HEVC. With that name the muxer keeps only the parameter sets of the
/// file header. For VA-API these can differ from the ones that the driver
/// writes into the stream, so VA-API stays at `hev1`.
pub(crate) fn stream_parameters(enc: &encoder::video::Encoder) -> ff::codec::Parameters {
    let mut par = ff::codec::Parameters::from(enc);
    let vaapi = enc.codec().is_some_and(|c| c.name().ends_with("_vaapi"));
    if par.id() == ff::codec::Id::HEVC && !vaapi {
        // SAFETY: `par` owns valid `AVCodecParameters`.
        unsafe { (*par.as_mut_ptr()).codec_tag = HVC1 };
    }
    par
}

/// Add a stream that copies `parameters` and `metadata` (title, language).
pub(crate) fn add_copy_stream(
    octx: &mut format::context::Output,
    parameters: ff::codec::Parameters,
    metadata: Dictionary<'_>,
) -> Result<(), EncodeError> {
    let mp4 = octx.format().name() == Container::Mp4.muxer();
    let mut ost = octx.add_stream(encoder::find(ff::codec::Id::None))?;
    ost.set_parameters(parameters);
    ost.set_metadata(metadata);
    // The source tag can be wrong for the output container. Let the muxer
    // pick, but keep `hvc1` in an MP4.
    // A constant frame rate of the encoder goes to the stream, so the muxer
    // writes it (Matroska `DefaultDuration`). Without it the muxer guesses
    // the rate from packet durations that its time base rounds.
    // SAFETY: `codecpar` and the stream are valid while the stream exists.
    unsafe {
        let par = ost.parameters().as_mut_ptr();
        if !(mp4 && (*par).codec_tag == HVC1) {
            (*par).codec_tag = 0;
        }
        let rate = (*par).framerate;
        if rate.num > 0 && rate.den > 0 {
            (*ost.as_mut_ptr()).avg_frame_rate = rate;
            (*ost.as_mut_ptr()).r_frame_rate = rate;
        }
    }
    Ok(())
}

/// Make the first video stream and the first audio stream the default ones
/// and clear the flag of the others. A player then starts with track 1, the
/// "All" mix of a clip.
pub(crate) fn mark_default_streams(octx: &mut format::context::Output) {
    let (mut video, mut audio) = (true, true);
    for i in 0..octx.nb_streams() as usize {
        // SAFETY: `i` is below `nb_streams`, so the stream pointer is
        // valid while `octx` lives and no other reference reads it here.
        unsafe {
            let st = *(*octx.as_mut_ptr()).streams.add(i);
            let first = match (*(*st).codecpar).codec_type {
                ff::ffi::AVMediaType::AVMEDIA_TYPE_VIDEO => &mut video,
                ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO => &mut audio,
                _ => continue,
            };
            #[allow(clippy::unnecessary_cast)]
            if *first {
                (*st).disposition |= ff::ffi::AV_DISPOSITION_DEFAULT as i32;
            } else {
                (*st).disposition &= !(ff::ffi::AV_DISPOSITION_DEFAULT as i32);
            }
            *first = false;
        }
    }
}

/// The default MP4 handler names. They are not track titles.
const DEFAULT_HANDLERS: [&str; 2] = ["SoundHandler", "VideoHandler"];

/// The title of a stream. MKV keeps it in `title`. MP4 keeps it only as
/// the handler name, so a handler name other than the default counts too.
pub fn stream_title(meta: &ff::DictionaryRef<'_>) -> Option<String> {
    let title = meta.get("title").or_else(|| meta.get("TITLE"));
    let handler = meta
        .get("handler_name")
        .filter(|h| !DEFAULT_HANDLERS.contains(&h.trim()));
    title
        .or(handler)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// Set the title of a stream for both containers: `title` for MKV and
/// `handler_name` for MP4, which drops `title` on a track.
fn set_title(d: &mut Dictionary<'_>, title: &str) {
    d.set("title", title);
    d.set("handler_name", title);
}

/// Container metadata of one stream: its title, and the language `und`
/// for audio.
pub(crate) fn stream_metadata(s: &StreamParams) -> Dictionary<'static> {
    let mut d = Dictionary::new();
    if let Some(t) = &s.title {
        set_title(&mut d, t);
    }
    if s.parameters.medium() == media::Type::Audio {
        d.set("language", "und");
    }
    d
}

/// The title and language of an input stream. Other tags (for example
/// the Matroska `DURATION`) can be wrong after a remux, so they stay out.
pub(crate) fn copied_metadata(ist: &format::stream::Stream<'_>) -> Dictionary<'static> {
    let meta = ist.metadata();
    let mut d = Dictionary::new();
    if let Some(t) = stream_title(&meta) {
        set_title(&mut d, &t);
    }
    if let Some(lang) = meta.get("language").or_else(|| meta.get("LANGUAGE")) {
        d.set("language", lang);
    }
    d
}

/// Save a snapshot by stream copy. Timestamps start at 0.
///
/// `streams[i]` describes packets with `stream_index == i`. The first
/// packet (a video keyframe) sets the start. Packets of other streams
/// that start before it are dropped, so all tracks start together.
pub fn save(
    snapshot: &Snapshot,
    streams: &[StreamParams],
    path: &Path,
    container: Container,
) -> Result<(), EncodeError> {
    save_tagged(snapshot, streams, path, container, &[])
}

/// [`save`] with container tags: each `(key, value)` goes into the file
/// metadata. The `video_encoder` tag (the encoder of the first stream that
/// names one) is added when `tags` has none. It is not `encoder`: libavformat
/// and the Matroska demuxer use that name for the muxer itself.
///
/// Spilled packets are read one by one. One that fails to read cuts the
/// clip, so it has no hole: the save starts again at the next keyframe, or
/// ends before the packet when no keyframe follows.
pub fn save_tagged(
    snapshot: &Snapshot,
    streams: &[StreamParams],
    path: &Path,
    container: Container,
    tags: &[(&str, &str)],
) -> Result<(), EncodeError> {
    let first = snapshot.packets.first().ok_or(EncodeError::Empty)?;
    if let Some(p) = snapshot
        .packets
        .iter()
        .find(|p| p.stream_index >= streams.len())
    {
        return Err(EncodeError::UnknownStream(p.stream_index));
    }
    let mut packets = &snapshot.packets[..];
    while let Some(lost) = write_clip(packets, streams, path, container, tags)? {
        let key = packets[lost + 1..]
            .iter()
            .position(|p| p.keyframe && p.stream_index == first.stream_index);
        let kept = match key {
            Some(k) => &packets[lost + 1 + k..],
            None => &packets[..lost],
        };
        log::warn!(
            "save: {} of {} packets left out of the clip",
            packets.len() - kept.len(),
            packets.len()
        );
        packets = kept;
    }
    Ok(())
}

/// Write `packets` to a new file. Returns the index of the first packet
/// that cannot be read, if any; the file is then not complete.
fn write_clip(
    packets: &[StoredPacket],
    streams: &[StreamParams],
    path: &Path,
    container: Container,
    tags: &[(&str, &str)],
) -> Result<Option<usize>, EncodeError> {
    let mut reader = GopReader::None;
    let mut writer = None;
    for (i, p) in packets.iter().enumerate() {
        let p = match p.load(&mut reader) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("save: a spilled packet cannot be read: {e}");
                return Ok(Some(i));
            }
        };
        let w = match &mut writer {
            Some(w) => w,
            None => writer.insert(StreamWriter::create_tagged(
                path, streams, container, &p, tags,
            )?),
        };
        w.write(&p)?;
    }
    writer.ok_or(EncodeError::Empty)?.finish()?;
    Ok(None)
}

/// Writes packets to a file by stream copy as they come, for a clip save
/// and for a full recording. Timestamps start at 0 at the first packet.
///
/// All streams must be known when the file opens: a container header
/// lists them. Packets of a stream outside `streams`, and packets of
/// other streams from before the first packet, are left out.
pub struct StreamWriter {
    octx: format::context::Output,
    in_tb: Vec<Rational>,
    out_tb: Vec<Rational>,
    /// The start in the time base of each stream.
    offsets: Vec<i64>,
    /// The stream of the first packet, which keeps its packets from
    /// before the start (B-frame reordering). `None`: no stream does.
    first_index: Option<usize>,
    first_ns: i64,
    /// The end of the written packets.
    end_ns: i64,
    last_dts: Vec<Option<i64>>,
}

impl StreamWriter {
    /// Create `path` and write the header. `first` (normally a video
    /// keyframe) sets the start; write it next.
    pub fn create(
        path: &Path,
        streams: &[StreamParams],
        container: Container,
        first: &EncodedPacket,
    ) -> Result<Self, EncodeError> {
        Self::create_tagged(path, streams, container, first, &[])
    }

    /// [`create`](Self::create) with container tags (see [`save_tagged`]).
    pub fn create_tagged(
        path: &Path,
        streams: &[StreamParams],
        container: Container,
        first: &EncodedPacket,
        tags: &[(&str, &str)],
    ) -> Result<Self, EncodeError> {
        let first_tb = streams
            .get(first.stream_index)
            .ok_or(EncodeError::UnknownStream(first.stream_index))?
            .time_base;
        Self::open(
            path,
            streams,
            container,
            (first.pts, first_tb),
            Some(first.stream_index),
            tags,
        )
    }

    /// Create `path` for `streams` with the start at `start_ns`, for
    /// packets that join a file written by another writer with that start
    /// (see [`merge`]). Packets from before the start are left out.
    pub fn create_at(
        path: &Path,
        streams: &[StreamParams],
        container: Container,
        start_ns: i64,
    ) -> Result<Self, EncodeError> {
        Self::open(path, streams, container, (start_ns, NS), None, &[])
    }

    fn open(
        path: &Path,
        streams: &[StreamParams],
        container: Container,
        (start, start_tb): (i64, Rational),
        first_index: Option<usize>,
        tags: &[(&str, &str)],
    ) -> Result<Self, EncodeError> {
        init()?;
        let in_tb: Vec<Rational> = streams.iter().map(|s| s.time_base).collect();
        let mut octx = open_output(path, container)?;
        for s in streams {
            add_copy_stream(&mut octx, s.parameters.clone(), stream_metadata(s))?;
        }
        mark_default_streams(&mut octx);
        let mut meta = Dictionary::new();
        for (k, v) in tags {
            meta.set(k, v);
        }
        if !tags.iter().any(|(k, _)| *k == "video_encoder")
            && let Some(e) = streams.iter().find_map(|s| s.encoder.as_deref())
        {
            meta.set("video_encoder", e);
        }
        let mut opts = container.header_options();
        if container == Container::Mp4 && meta.iter().next().is_some() {
            // MP4 drops tag names it has no atom for, unless asked.
            opts.set(
                "movflags",
                "frag_keyframe+empty_moov+default_base_moof+use_metadata_tags",
            );
        }
        octx.set_metadata(meta);
        octx.write_header_with(opts)?;
        // The muxer sets the stream time bases in the header step.
        let out_tb = octx.streams().map(|s| s.time_base()).collect();
        let first_ns = start.rescale(start_tb, NS);
        Ok(Self {
            octx,
            offsets: stream_offsets(start, start_tb, &in_tb),
            first_index,
            first_ns,
            end_ns: first_ns,
            last_dts: vec![None; in_tb.len()],
            in_tb,
            out_tb,
        })
    }

    /// Write one packet (interleaved by time with the other streams).
    pub fn write(&mut self, p: &EncodedPacket) -> Result<(), EncodeError> {
        let Some(&tb) = self.in_tb.get(p.stream_index) else {
            return Ok(());
        };
        if p.data.is_empty()
            || (Some(p.stream_index) != self.first_index && p.pts.rescale(tb, NS) < self.first_ns)
        {
            return Ok(());
        }
        self.end_ns = (self.end_ns).max((p.pts + p.duration.max(0)).rescale(tb, NS));
        let offset = self.offsets[p.stream_index];
        let mut pkt = ff::Packet::copy(&p.data);
        pkt.set_pts(Some(p.pts.saturating_sub(offset)));
        pkt.set_dts(Some(p.dts.saturating_sub(offset)));
        pkt.set_duration(p.duration.max(0));
        if p.keyframe {
            pkt.set_flags(ff::packet::Flags::KEY);
        }
        pkt.set_stream(p.stream_index);
        pkt.rescale_ts(tb, self.out_tb[p.stream_index]);
        let (pts, dts) = sanitize_packet_ts(
            pkt.pts().unwrap_or(0),
            pkt.dts().unwrap_or(0),
            &mut self.last_dts[p.stream_index],
        );
        pkt.set_pts(Some(pts));
        pkt.set_dts(Some(dts));
        pkt.write_interleaved(&mut self.octx)?;
        Ok(())
    }

    /// Push the written bytes to the file, so a crash loses little. The
    /// muxer still holds the packets that wait for interleaving.
    pub fn flush(&mut self) {
        // SAFETY: `pb` is the open output of this context, or null.
        unsafe {
            let pb = (*self.octx.as_mut_ptr()).pb;
            if !pb.is_null() {
                ff::ffi::avio_flush(pb);
            }
        }
    }

    /// Add a chapter for each time in `marks_ns` (on the clock of the
    /// packets). Call it before [`finish`](Self::finish): the Matroska muxer
    /// writes chapters that came after the header in the trailer.
    pub fn add_chapters(&mut self, marks_ns: &[i64]) -> Result<(), EncodeError> {
        let end = self.end_ns - self.first_ns;
        let starts = chapter_starts(marks_ns, self.first_ns, end);
        for (i, &start) in starts.iter().enumerate() {
            let next = starts.get(i + 1).copied().unwrap_or(end);
            let title = format!("Marker {}", i + 1);
            self.octx
                .add_chapter(i as i64 + 1, NS, start, next, title)?;
        }
        Ok(())
    }

    /// Write the queued packets and the trailer (MKV: cues and duration).
    pub fn finish(mut self) -> Result<(), EncodeError> {
        self.octx.write_trailer()?;
        Ok(())
    }
}

/// Marks as file times: sorted, inside `0..=len`, and each one once (the
/// demuxer skips a chapter that does not start after the one before).
fn chapter_starts(marks_ns: &[i64], first_ns: i64, len: i64) -> Vec<i64> {
    let mut starts: Vec<i64> = marks_ns
        .iter()
        .map(|m| (m - first_ns).min(len).max(0))
        .collect();
    starts.sort_unstable();
    starts.dedup();
    starts
}

/// Clamp output timestamps so every packet written to the muxer has
/// `prev_dts < dts <= pts`. Prevents `av_interleaved_write_frame` from
/// failing with `EINVAL` when fine-grained input timestamps collide after
/// rescaling to a coarser container time base (e.g. MKV `1/1000`) or when
/// a stream hiccups backwards, while preserving valid negative B-frame DTS.
fn sanitize_packet_ts(pts: i64, dts: i64, last_dts: &mut Option<i64>) -> (i64, i64) {
    let mut dts = dts;
    if let Some(prev) = *last_dts
        && dts <= prev
    {
        dts = prev + 1;
    }
    let pts = pts.max(dts);
    *last_dts = Some(dts);
    (pts, dts)
}

/// The start offset in the time base of each stream.
///
/// `start` is in `start_tb` (the time base of the first packet). Each
/// stream gets the same instant in its own time base (`av_rescale_q`), so
/// a stream with a different time base (audio at 1/48000) stays in sync.
fn stream_offsets(start: i64, start_tb: Rational, tbs: &[Rational]) -> Vec<i64> {
    tbs.iter().map(|&tb| start.rescale(start_tb, tb)).collect()
}

/// Save a snapshot as MKV.
pub fn save_mkv(
    snapshot: &Snapshot,
    streams: &[StreamParams],
    path: &Path,
) -> Result<(), EncodeError> {
    save(snapshot, streams, path, Container::Mkv)
}

/// What `remux` changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemuxOptions {
    /// Keep `[in, out)` in nanoseconds. The video start moves back to the
    /// keyframe at or before `in`. Timestamps then start at that keyframe.
    /// Other streams keep the packets with pts in `[start, out)`. Without
    /// a range, all packets of the kept streams are copied unchanged.
    pub range_ns: Option<(i64, i64)>,
    /// Input stream indices to leave out.
    pub drop_streams: Vec<usize>,
}

pub(crate) fn to_ns(ts: i64, tb: Rational) -> i64 {
    ts.rescale(tb, Rational(1, 1_000_000_000))
}

/// Fills a missing dts and duration, as the `ffmpeg` command line tool does.
///
/// Matroska stores only pts. Its demuxer gives no dts for the first
/// `video_delay` packets, and the muxer rejects packets without timestamps.
/// The first dts is `pts - video_delay * frame duration`. Each later dts
/// is the previous dts plus the packet duration.
pub(crate) struct DtsFill {
    delay: i64,
    /// Frame duration in stream time-base units, from the average frame rate.
    frame: i64,
    prev: Option<i64>,
    next: Option<i64>,
    /// Last written output DTS in `out_tb` units for monotonic clamping.
    out_last_dts: Option<i64>,
}

impl DtsFill {
    pub(crate) fn new(st: &format::stream::Stream<'_>) -> Self {
        // SAFETY: `codecpar` is valid while the input context exists.
        let delay = unsafe { (*st.parameters().as_ptr()).video_delay };
        let fps = st.avg_frame_rate();
        let frame = if fps.numerator() > 0 && fps.denominator() > 0 {
            1.rescale(fps.invert(), st.time_base())
        } else {
            0
        };
        Self {
            delay: i64::from(delay),
            frame,
            prev: None,
            next: None,
            out_last_dts: None,
        }
    }

    pub(crate) fn apply(&mut self, pkt: &mut ff::Packet) {
        let dur = if pkt.duration() > 0 {
            pkt.duration()
        } else {
            // The Matroska demuxer often gives no duration. MP4 needs it for
            // the last packet of each fragment.
            pkt.set_duration(self.frame);
            self.frame
        };
        let dts = match pkt.dts() {
            Some(d) => d,
            None => {
                let mut d = if dur > 0 {
                    self.next
                        .unwrap_or_else(|| pkt.pts().unwrap_or(0) - self.delay * dur)
                } else if let Some(p) = pkt.pts() {
                    p
                } else {
                    self.prev.map_or(0, |p| p + 1)
                };
                if let Some(prev) = self.prev {
                    d = d.max(prev + 1);
                }
                if let Some(p) = pkt.pts() {
                    d = d.min(p);
                }
                pkt.set_dts(Some(d));
                d
            }
        };
        self.prev = Some(dts);
        self.next = Some(dts + dur);
    }

    /// Reset input-timeline tracking before seeking to a new segment while
    /// keeping `out_last_dts` so output DTS remains monotonic.
    pub(crate) fn reset_input(&mut self) {
        self.prev = None;
        self.next = None;
    }
}

/// Rebases one packet to the output start and writes it.
pub(crate) fn write_remuxed(
    octx: &mut format::context::Output,
    mut pkt: ff::Packet,
    dts_fill: &mut DtsFill,
    start_ns: i64,
    tb: Rational,
    out_index: Option<usize>,
    out_tb: &[Rational],
) -> Result<(), EncodeError> {
    let Some(o) = out_index else { return Ok(()) };
    dts_fill.apply(&mut pkt);
    let off = start_ns.rescale(Rational(1, 1_000_000_000), tb);
    if let Some(p) = pkt.pts() {
        pkt.set_pts(Some(p - off));
    }
    if let Some(d) = pkt.dts() {
        pkt.set_dts(Some(d - off));
    }
    pkt.rescale_ts(tb, out_tb[o]);
    let (pts, dts) = sanitize_packet_ts(
        pkt.pts().unwrap_or(0),
        pkt.dts().unwrap_or(0),
        &mut dts_fill.out_last_dts,
    );
    pkt.set_pts(Some(pts));
    pkt.set_dts(Some(dts));
    pkt.set_stream(o);
    pkt.set_position(-1);
    pkt.write_interleaved(octx)?;
    Ok(())
}

/// What `remux` does with one input packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pick {
    Write,
    /// Keep the packet until the start is known, then ask again.
    Hold,
    Skip,
    /// All kept streams passed the range end.
    Stop,
    /// No reference keyframe came within `MAX_HOLD_NS` of the first held
    /// packet: the range has no start.
    NoStart,
}

/// How long other streams wait for the reference keyframe of a range.
const MAX_HOLD_NS: i64 = 30_000_000_000;

/// Packet selection of `remux`. It has no I/O, so unit tests cover it.
///
/// - Without a range, all packets of kept streams are written.
/// - With a range `[in, out)`, the reference stream starts at its first
///   keyframe (the seek puts it at or before `in`). Its pts sets the start.
///   It skips later packets with a pts before the start (open GOP).
///   The reference stream ends at the first packet with dts at or after
///   `out`.
/// - Each other stream is selected by its own timestamps: a packet is
///   written if `start <= pts < out`. Packets read before the start is known
///   are held and asked again. A hold longer than `MAX_HOLD_NS` gives
///   `NoStart`.
/// - A stream is done at its first packet with a timestamp at or after
///   `out`. When all kept streams are done, the selection stops.
pub(crate) struct Selector {
    end_ns: Option<i64>,
    reference: usize,
    start_ns: Option<i64>,
    /// For each input stream: dropped, or past the range end.
    done: Vec<bool>,
    /// The reference stream is decoded and cut later, so it keeps its
    /// packets before the start (the decoder needs them).
    preroll: bool,
    /// The time of the first held packet.
    hold_from: Option<i64>,
}

impl Selector {
    pub(crate) fn new(range_ns: Option<(i64, i64)>, reference: usize, kept: &[bool]) -> Self {
        Self {
            end_ns: range_ns.map(|(_, b)| b),
            reference,
            start_ns: if range_ns.is_some() { None } else { Some(0) },
            done: kept.iter().map(|k| !k).collect(),
            preroll: false,
            hold_from: None,
        }
    }

    /// A selection for a reference stream that the caller re-encodes. The
    /// output starts at `range.0` exactly, not at a keyframe. The reference
    /// stream keeps all packets from the first one (a keyframe before the
    /// start) up to the end.
    pub(crate) fn exact(range_ns: (i64, i64), reference: usize, kept: &[bool]) -> Self {
        Self {
            start_ns: Some(range_ns.0),
            preroll: true,
            ..Self::new(Some(range_ns), reference, kept)
        }
    }

    /// The start of the output in ns, once known.
    pub(crate) fn start_ns(&self) -> Option<i64> {
        self.start_ns
    }

    pub(crate) fn pick(
        &mut self,
        i: usize,
        key: bool,
        pts_ns: Option<i64>,
        dts_ns: Option<i64>,
    ) -> Pick {
        if self.done.get(i).copied().unwrap_or(true) {
            return Pick::Skip;
        }
        let Some(end) = self.end_ns else {
            return Pick::Write;
        };
        let pick = if i == self.reference {
            if self.start_ns.is_none() {
                if !key {
                    return Pick::Skip;
                }
                self.start_ns = Some(pts_ns.or(dts_ns).unwrap_or(0));
            }
            // An open GOP has leading pictures that show before the
            // keyframe and need frames before it. They would get a
            // negative pts, and a decoder cannot show them.
            if !self.preroll && pts_ns.is_some_and(|t| self.start_ns.is_some_and(|s| t < s)) {
                return Pick::Skip;
            }
            // Decode order: a packet with dts before the end can still be
            // a reference for a frame shown before the end.
            if dts_ns.or(pts_ns).is_some_and(|t| t >= end) {
                self.done[i] = true;
                Pick::Skip
            } else {
                Pick::Write
            }
        } else {
            let Some(start) = self.start_ns else {
                if let Some(t) = pts_ns.or(dts_ns)
                    && t - *self.hold_from.get_or_insert(t) > MAX_HOLD_NS
                {
                    return Pick::NoStart;
                }
                return Pick::Hold;
            };
            match pts_ns.or(dts_ns) {
                Some(t) if t >= end => {
                    if dts_ns.unwrap_or(t) >= end {
                        self.done[i] = true;
                    }
                    Pick::Skip
                }
                Some(t) if t < start => Pick::Skip,
                _ => Pick::Write,
            }
        };
        if self.done.iter().all(|d| *d) {
            Pick::Stop
        } else {
            pick
        }
    }
}

/// Copy `input` to `output` with stream copy. No re-encode.
///
/// The output container comes from the output extension (`Container::from_path`).
pub fn remux(input: &Path, output: &Path, opts: &RemuxOptions) -> Result<(), EncodeError> {
    remux_with_container(input, output, Container::from_path(output), opts, None)
}

/// Like [`remux`], with an explicit container (for temporary `.part` paths)
/// and an optional title override for copied audio streams.
pub(crate) fn remux_with_container(
    input: &Path,
    output: &Path,
    container: Container,
    opts: &RemuxOptions,
    audio_title: Option<&str>,
) -> Result<(), EncodeError> {
    let res = remux_inner(input, output, container, opts, audio_title);
    if res.is_err() {
        let _ = std::fs::remove_file(output);
    }
    res
}

fn remux_inner(
    input: &Path,
    output: &Path,
    container: Container,
    opts: &RemuxOptions,
    audio_title: Option<&str>,
) -> Result<(), EncodeError> {
    init()?;
    let mut ictx = crate::open_local(input)?;
    let mut octx = open_output(output, container)?;

    // Input index -> output index.
    let mut map: Vec<Option<usize>> = Vec::new();
    let mut in_tb: Vec<Rational> = Vec::new();
    let mut dts_fill: Vec<DtsFill> = Vec::new();
    for ist in ictx.streams() {
        in_tb.push(ist.time_base());
        dts_fill.push(DtsFill::new(&ist));
        if opts.drop_streams.contains(&ist.index()) {
            map.push(None);
        } else {
            map.push(Some(octx.nb_streams() as usize));
            let mut meta = copied_metadata(&ist);
            if let Some(title) = audio_title
                && ist.parameters().medium() == media::Type::Audio
            {
                meta.set("title", title);
            }
            add_copy_stream(&mut octx, ist.parameters(), meta)?;
        }
    }
    let reference = ictx
        .streams()
        .best(media::Type::Video)
        .map(|s| s.index())
        .filter(|i| map[*i].is_some())
        .or_else(|| map.iter().position(Option::is_some))
        .ok_or(EncodeError::Empty)?;

    mark_default_streams(&mut octx);
    octx.write_header_with(container.export_options())?;
    let out_tb: Vec<Rational> = octx.streams().map(|s| s.time_base()).collect();

    if let Some((a, _)) = opts.range_ns {
        // `seek` uses AV_TIME_BASE (microseconds). FFmpeg-next passes the
        // range end as the inclusive max, so the demuxer picks the
        // keyframe at or before the in point.
        let ts = a / 1000;
        ictx.seek(ts, ..ts)?;
    }
    let kept: Vec<bool> = map.iter().map(Option::is_some).collect();
    let mut select = Selector::new(opts.range_ns, reference, &kept);
    // Packets read before the start is known, with their input index.
    let mut held: Vec<(usize, ff::Packet)> = Vec::new();
    let mut written = 0usize;

    for (ist, pkt) in ictx.packets() {
        let i = ist.index();
        let tb = in_tb[i];
        let pts_ns = pkt.pts().map(|t| to_ns(t, tb));
        let dts_ns = pkt.dts().map(|t| to_ns(t, tb));
        match select.pick(i, pkt.is_key(), pts_ns, dts_ns) {
            Pick::Skip => continue,
            Pick::Stop => break,
            Pick::Hold => {
                held.push((i, pkt));
                continue;
            }
            Pick::NoStart => return Err(EncodeError::Empty),
            Pick::Write => {}
        }
        let start = select.start_ns().unwrap_or(0);
        // The first written packet sets the start. Write the held packets
        // that are in range first.
        for (hi, hpkt) in std::mem::take(&mut held) {
            let htb = in_tb[hi];
            let hpts = hpkt.pts().map(|t| to_ns(t, htb));
            let hdts = hpkt.dts().map(|t| to_ns(t, htb));
            if select.pick(hi, hpkt.is_key(), hpts, hdts) == Pick::Write {
                write_remuxed(
                    &mut octx,
                    hpkt,
                    &mut dts_fill[hi],
                    start,
                    htb,
                    map[hi],
                    &out_tb,
                )?;
                written += 1;
            }
        }
        write_remuxed(&mut octx, pkt, &mut dts_fill[i], start, tb, map[i], &out_tb)?;
        written += 1;
    }
    if written == 0 {
        return Err(EncodeError::Empty);
    }
    octx.write_trailer()?;
    Ok(())
}

/// Keep `[in_ns, out_ns)` of `input`. The start snaps back to a keyframe.
pub fn trim(input: &Path, output: &Path, in_ns: i64, out_ns: i64) -> Result<(), EncodeError> {
    if out_ns <= in_ns {
        return Err(EncodeError::BadRange(in_ns, out_ns));
    }
    remux(
        input,
        output,
        &RemuxOptions {
            range_ns: Some((in_ns, out_ns)),
            drop_streams: Vec::new(),
        },
    )
}

/// Copy `input` without the given stream indices.
pub fn mute_tracks(input: &Path, output: &Path, tracks: &[usize]) -> Result<(), EncodeError> {
    remux(
        input,
        output,
        &RemuxOptions {
            range_ns: None,
            drop_streams: tracks.to_vec(),
        },
    )
}

/// Copy the streams of all `inputs` into one `output`, in input order, by
/// stream copy. Timestamps stay as they are, so the inputs must share a
/// start (see [`StreamWriter::create_at`]). The `video_encoder` tag and the
/// chapters of the first input stay.
pub fn merge(inputs: &[&Path], output: &Path) -> Result<(), EncodeError> {
    let res = merge_inner(inputs, output);
    if res.is_err() {
        let _ = std::fs::remove_file(output);
    }
    res
}

/// One input of [`merge`] and its next packet.
struct MergeInput {
    ictx: format::context::Input,
    /// The output index of its first stream.
    base: usize,
    tb: Vec<Rational>,
    fill: Vec<DtsFill>,
    /// `(dts in ns, stream, packet)`.
    next: Option<(i64, usize, ff::Packet)>,
}

impl MergeInput {
    fn read(&mut self) -> Result<(), EncodeError> {
        let mut pkt = ff::Packet::empty();
        self.next = match pkt.read(&mut self.ictx) {
            Ok(()) => {
                let s = pkt.stream();
                self.fill[s].apply(&mut pkt);
                Some((to_ns(pkt.dts().unwrap_or(0), self.tb[s]), s, pkt))
            }
            Err(ff::Error::Eof) => None,
            Err(e) => return Err(e.into()),
        };
        Ok(())
    }
}

fn merge_inner(inputs: &[&Path], output: &Path) -> Result<(), EncodeError> {
    init()?;
    let container = Container::from_path(output);
    let mut octx = open_output(output, container)?;
    let mut ins = Vec::with_capacity(inputs.len());
    for path in inputs {
        let ictx = crate::open_local(path)?;
        let base = octx.nb_streams() as usize;
        let (mut tb, mut fill) = (Vec::new(), Vec::new());
        for ist in ictx.streams() {
            tb.push(ist.time_base());
            fill.push(DtsFill::new(&ist));
            add_copy_stream(&mut octx, ist.parameters(), copied_metadata(&ist))?;
        }
        ins.push(MergeInput {
            ictx,
            base,
            tb,
            fill,
            next: None,
        });
    }
    let first = ins.first().ok_or(EncodeError::Empty)?;
    let mut meta = Dictionary::new();
    if let Some((_, v)) = first
        .ictx
        .metadata()
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("video_encoder"))
    {
        meta.set("video_encoder", v);
    }
    octx.set_metadata(meta);
    for (i, c) in first.ictx.chapters().enumerate() {
        let title = c.metadata().get("title").unwrap_or_default().to_string();
        octx.add_chapter(i as i64 + 1, c.time_base(), c.start(), c.end(), title)?;
    }
    mark_default_streams(&mut octx);
    octx.write_header_with(container.header_options())?;
    let out_tb: Vec<Rational> = octx.streams().map(|s| s.time_base()).collect();
    for i in &mut ins {
        i.read()?;
    }
    // Always the input with the earliest next packet, so the muxer
    // interleaves without a large queue.
    while let Some(i) = ins
        .iter_mut()
        .filter(|i| i.next.is_some())
        .min_by_key(|i| i.next.as_ref().map(|n| n.0))
    {
        let Some((_, s, pkt)) = i.next.take() else {
            break;
        };
        let o = i.base + s;
        write_remuxed(&mut octx, pkt, &mut i.fill[s], 0, i.tb[s], Some(o), &out_tb)?;
        i.read()?;
    }
    octx.write_trailer()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;

    #[test]
    fn offsets_rescale_into_each_time_base() {
        let us = Rational(1, 1_000_000);
        let audio = Rational(1, 48_000);
        // 2.5 s in microseconds.
        let off = stream_offsets(2_500_000, us, &[us, audio]);
        assert_eq!(off, vec![2_500_000, 120_000]);
        // Start from an audio packet: 48000 ticks is 1 s.
        let off = stream_offsets(48_000, audio, &[us, audio]);
        assert_eq!(off, vec![1_000_000, 48_000]);
    }

    #[test]
    fn chapter_starts_count_from_the_start_of_their_file() {
        // The file after a pause starts at 60 s on the clock.
        let first = 60_000 * MS;
        let marks = [65_000 * MS, 61_500 * MS, 65_000 * MS];
        assert_eq!(
            chapter_starts(&marks, first, 10_000 * MS),
            [1_500 * MS, 5_000 * MS]
        );
        // Packets end a little before a press at the end of the file.
        assert_eq!(
            chapter_starts(&marks, first, 4_000 * MS).last(),
            Some(&(4_000 * MS))
        );
        assert_eq!(chapter_starts(&[first - 1], first, MS), [0]);
        assert!(chapter_starts(&[], first, MS).is_empty());
    }

    #[test]
    fn mute_copies_audio_before_first_keyframe() {
        let mut s = Selector::new(None, 0, &[true, true, false]);
        assert_eq!(s.pick(1, true, Some(0), Some(0)), Pick::Write);
        assert_eq!(s.pick(0, false, Some(0), Some(0)), Pick::Write);
        assert_eq!(s.pick(2, true, Some(0), Some(0)), Pick::Skip);
        assert_eq!(s.pick(1, true, Some(10_000 * MS), None), Pick::Write);
        assert_eq!(s.start_ns(), Some(0));
    }

    #[test]
    fn trim_holds_audio_until_video_keyframe() {
        let mut s = Selector::new(Some((1000 * MS, 3000 * MS)), 0, &[true, true]);
        // Audio before the keyframe in demux order.
        assert_eq!(s.pick(1, true, Some(900 * MS), None), Pick::Hold);
        assert_eq!(s.pick(1, true, Some(950 * MS), None), Pick::Hold);
        // Video before its keyframe is skipped.
        assert_eq!(s.pick(0, false, Some(850 * MS), None), Pick::Skip);
        assert_eq!(s.pick(0, true, Some(920 * MS), None), Pick::Write);
        assert_eq!(s.start_ns(), Some(920 * MS));
        // Held packets asked again: before the start, skip; after, write.
        assert_eq!(s.pick(1, true, Some(900 * MS), None), Pick::Skip);
        assert_eq!(s.pick(1, true, Some(950 * MS), None), Pick::Write);
    }

    #[test]
    fn trim_stops_holding_without_video_keyframe() {
        let mut s = Selector::new(Some((1000 * MS, 3000 * MS)), 0, &[true, true]);
        assert_eq!(s.pick(1, true, Some(900 * MS), None), Pick::Hold);
        assert_eq!(s.pick(0, false, Some(950 * MS), None), Pick::Skip);
        assert_eq!(
            s.pick(1, true, Some(900 * MS + MAX_HOLD_NS), None),
            Pick::Hold
        );
        assert_eq!(
            s.pick(1, true, Some(901 * MS + MAX_HOLD_NS), None),
            Pick::NoStart
        );
    }

    #[test]
    fn trim_keeps_audio_after_video_end() {
        let mut s = Selector::new(Some((0, 2000 * MS)), 0, &[true, true]);
        assert_eq!(s.pick(0, true, Some(0), Some(0)), Pick::Write);
        // Video passes the end first.
        assert_eq!(
            s.pick(0, false, Some(2000 * MS), Some(2000 * MS)),
            Pick::Skip
        );
        assert_eq!(
            s.pick(0, false, Some(2100 * MS), Some(2100 * MS)),
            Pick::Skip
        );
        // In-range audio after the video end is still written.
        assert_eq!(s.pick(1, true, Some(1990 * MS), None), Pick::Write);
        // Audio at the end: all streams done.
        assert_eq!(s.pick(1, true, Some(2000 * MS), None), Pick::Stop);
    }

    #[test]
    fn trim_video_reference_frame_before_end_is_written() {
        let mut s = Selector::new(Some((0, 1000 * MS)), 0, &[true]);
        assert_eq!(s.pick(0, true, Some(0), Some(0)), Pick::Write);
        // pts after the end, dts before: other frames may refer to it.
        assert_eq!(
            s.pick(0, false, Some(1050 * MS), Some(990 * MS)),
            Pick::Write
        );
        assert_eq!(
            s.pick(0, false, Some(1000 * MS), Some(1000 * MS)),
            Pick::Stop
        );
    }

    #[test]
    fn trim_skips_leading_pictures_of_an_open_gop() {
        let mut s = Selector::new(Some((1000 * MS, 3000 * MS)), 0, &[true]);
        assert_eq!(
            s.pick(0, true, Some(1000 * MS), Some(1000 * MS)),
            Pick::Write
        );
        // Shown before the keyframe, decoded after it.
        assert_eq!(
            s.pick(0, false, Some(960 * MS), Some(1040 * MS)),
            Pick::Skip
        );
        assert_eq!(
            s.pick(0, false, Some(1080 * MS), Some(1080 * MS)),
            Pick::Write
        );
    }

    #[test]
    fn dts_fill_zero_duration_stays_monotonic() {
        let mut fill = DtsFill {
            delay: 0,
            frame: 0,
            prev: None,
            next: None,
            out_last_dts: None,
        };
        let mut p0 = ff::Packet::empty();
        p0.set_pts(Some(0));
        fill.apply(&mut p0);
        assert_eq!(p0.dts(), Some(0));

        let mut p1 = ff::Packet::empty();
        p1.set_pts(Some(20));
        fill.apply(&mut p1);
        assert_eq!(p1.dts(), Some(20));

        let mut p2 = ff::Packet::empty();
        fill.apply(&mut p2);
        assert_eq!(p2.dts(), Some(21));
    }

    #[test]
    fn dts_fill_does_not_ratchet_or_exceed_pts() {
        let mut fill = DtsFill {
            delay: 0,
            frame: 17,
            prev: None,
            next: None,
            out_last_dts: None,
        };
        for ts in [0, 16, 33, 50] {
            let mut p = ff::Packet::empty();
            p.set_pts(Some(ts));
            p.set_dts(Some(ts));
            fill.apply(&mut p);
            assert_eq!(p.dts(), Some(ts));
        }
        // Synthesized DTS clamps to pts (66) instead of emitting 67 > 66.
        let mut p = ff::Packet::empty();
        p.set_pts(Some(66));
        fill.apply(&mut p);
        assert_eq!(p.dts(), Some(66));
    }

    #[test]
    fn sanitize_packet_ts_clamps_non_monotonic_and_inverted() {
        let mut last = None;
        // Valid negative B-frame DTS is preserved.
        assert_eq!(sanitize_packet_ts(0, -2, &mut last), (0, -2));
        // Duplicate DTS after coarse timebase rescale bumps by 1.
        assert_eq!(sanitize_packet_ts(0, -2, &mut last), (0, -1));
        // Backwards DTS clamps above previous DTS.
        assert_eq!(sanitize_packet_ts(0, -5, &mut last), (0, 0));
        // Normal B-frame with pts > dts is preserved.
        assert_eq!(sanitize_packet_ts(50, 17, &mut last), (50, 17));
        // Inverted pts < dts clamps pts up to dts.
        assert_eq!(sanitize_packet_ts(10, 33, &mut last), (33, 33));
    }
}
