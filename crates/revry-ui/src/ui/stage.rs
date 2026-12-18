//! The stage: the player picture, the transport and the panel of the
//! current step under it. The steps are Edit (the editor deck), Export
//! (original quality or a target size) and Share.
//!
//! The decoder thread runs ahead into a small queue. On each display frame
//! while the clip plays, `advance` takes the newest frame whose time has
//! come and shows it. A frame that is replaced before it was drawn counts
//! as dropped. With a trim range, playback loops inside the range.

mod deck;
mod jobs;
mod upload;

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::InputState;
use gpui_kit::component::menu::ContextMenuExt;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Animation, AnimationExt, AnyElement, App, AppContext, Bounds, ClickEvent, Context, ElementId,
    Entity, EventEmitter, InteractiveElement, IntoElement, ObjectFit, ParentElement, Pixels,
    Render, RenderImage, SharedString, Styled, StyledImage, Subscription, Task, Window, canvas,
    div, img,
};

pub use deck::DeckTab;
use jobs::Job;

use super::widgets::{ClipAction, Toast, choice, clip_menu, favorite_icon, message, star_pop};
use crate::assets::{Lucide, PENCIL, TRASH, VOLUME_ON, VOLUME_X};
use crate::edit::{self, DragMode, Format, MAX_GAIN, SaveBlock, SaveFacts, TrackMix, Trim};
use crate::i18n::{t, tf};
use crate::library::{Clip, format_timecode};
use crate::media::{self, ClipFacts, Decoder, DecoderEvent, VideoFrame, VideoInfo};
use crate::playback::{self, Player};
use crate::tokens::{CONTROLS_HIDE, Look, Motion, PROGRESS_DELAY, player, size, space, text};

/// A new picture size goes to the decoder only when it differs by more
/// than this many pixels, so a window drag does not rebuild the scaler on
/// each frame.
const RESIZE_SLACK: u32 = 16;

/// Player counters, for the spike and the bench mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlayStats {
    /// Frames drawn.
    pub presented: u64,
    /// Frames decoded but replaced before they were drawn.
    pub dropped: u64,
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Empty,
    Opening { since: Instant },
    Ready,
    Failed(String),
}

/// The open clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageClip {
    pub path: PathBuf,
    pub title: SharedString,
    pub detail: SharedString,
    /// File size, shown on Share and checked against the upload host limits.
    pub bytes: u64,
}

/// The steps of the stage, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Edit,
    Export,
    Share,
}

/// A new clip file from Save or Shrink. The app scans the folder again and
/// selects the new clip if the stage still shows `source`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageEvent {
    Created {
        path: PathBuf,
        source: PathBuf,
    },
    /// The user changed the player volume (percent) or mute. The app saves
    /// it.
    Volume {
        volume: u8,
        muted: bool,
    },
    /// The user set the volume of a track (percent). The app keeps it for
    /// the next clips.
    TrackGain {
        title: String,
        percent: u16,
    },
    /// A rename, show or delete of the open clip.
    Clip(ClipAction),
    /// The back button: leave the clip for the library.
    Back,
    /// Step to the previous clip in the current library order.
    PrevClip,
    /// Step to the next clip in the current library order.
    NextClip,
    /// Toggle "Always mute" default for an audio track title.
    ToggleDefaultMute(String),
}

struct Bench {
    length: Duration,
    started: Option<(Instant, f64)>,
}

/// A fact that a background thread finds.
#[derive(Debug, Clone, PartialEq)]
enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

/// What the loader task of a clip finds.
enum Loaded {
    Facts(Result<ClipFacts, String>),
    Strip(usize, Result<PathBuf, String>),
}

/// The edit of the open clip. A new clip gets a new editor.
struct Editor {
    /// File size, for the estimate.
    bytes: u64,
    facts: Load<ClipFacts>,
    strip: Vec<Option<Result<PathBuf, String>>>,
    /// Set when the decoder reports the duration.
    trim: Option<Trim>,
    mix: Vec<TrackMix>,
    sliders: Vec<Entity<SliderState>>,
    source_format: Format,
    format: Format,
    drag: Option<DragMode>,
    /// Fraction of the clip from the pointer to the grabbed handle or
    /// segment start at press.
    grab: f32,
    /// Fraction of the clip under the pointer at press.
    press: f32,
    /// Stops the loader work.
    cancel: Arc<AtomicBool>,
    _subs: Vec<Subscription>,
    _load: Task<()>,
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Editor {
    fn tracks_changed(&self) -> bool {
        self.mix.iter().any(TrackMix::is_changed)
    }

    /// Estimated size of the saved file.
    fn estimate(&self) -> Option<u64> {
        let trim = self.trim.as_ref()?;
        let dropped = match &self.facts {
            Load::Ready(f) => edit::dropped_bps(
                &f.audio
                    .iter()
                    .zip(&self.mix)
                    .map(|(t, m)| (t.bitrate, *m))
                    .collect::<Vec<_>>(),
            ),
            _ => 0,
        };
        Some(edit::estimate_bytes(
            self.bytes,
            trim.duration(),
            trim.length(),
            dropped,
        ))
    }
}

pub struct Stage {
    clip: Option<StageClip>,
    starred: bool,
    /// Star toggles on this clip: a new count replays the star pop.
    star_pops: usize,
    has_prev: bool,
    has_next: bool,
    default_muted: Vec<String>,
    /// Remembered track volumes in percent, keyed by lowercase title.
    default_gains: std::collections::BTreeMap<String, u16>,
    phase: Phase,
    decoder: Option<Decoder>,
    /// The audio of the clip. `None` until the tracks are known, and for a
    /// clip without audio.
    audio: Option<Player>,
    /// Player volume in percent and mute. They do not belong to a clip.
    volume: u8,
    muted: bool,
    volume_slider: Option<Entity<SliderState>>,
    _volume_sub: Option<Subscription>,
    info: Option<VideoInfo>,
    generation: u64,
    /// A seek waits for its first frame.
    seeking: bool,
    playing: bool,
    /// Wall time and media time at the last play or resync.
    clock: Option<(Instant, Duration)>,
    position: Duration,
    ended: bool,
    current: Option<VideoFrame>,
    current_drawn: bool,
    next: Option<VideoFrame>,
    /// Images to remove from the GPU atlas after they left the screen.
    retired: Vec<(Arc<RenderImage>, u8)>,
    stats: PlayStats,
    /// The picture area on screen, and the size last sent to the decoder.
    picture_bounds: Rc<Cell<Bounds<Pixels>>>,
    picture_px: (u32, u32),
    bench: Option<Bench>,
    cache_dir: PathBuf,
    socket: PathBuf,
    editor: Option<Editor>,
    step: Step,
    /// The file an export makes: the stage opens it on the Share step.
    share_next: Option<PathBuf>,
    /// Shrink with the slower 2-pass (or multipass) encode.
    two_pass: bool,
    tab: DeckTab,
    strip_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Trim handle under the pointer (`true` is In).
    handle_hover: Option<bool>,
    /// Kept segment under the pointer, for its delete button.
    segment_hover: Option<usize>,
    job: Option<Job>,
    daemon_running: bool,
    shrink_input: Option<Entity<InputState>>,
    shrink_error: Option<String>,
    snack: Option<Toast>,
    snack_id: u64,
    share_hosts: revry_cloud::ShareHosts,
    upload_open: bool,
    share_expiry: revry_cloud::Expiry,
    /// Counters that key the reveal animations: each new editor, tab
    /// change and job replays its fade.
    editor_seq: u64,
    tab_seq: u64,
    job_seq: u64,
    _input_subs: Vec<Subscription>,
    /// The player fills the window. The stage keeps the flag, the window
    /// follows it.
    fullscreen: bool,
    /// The window reported full screen since the flag was set. A later
    /// report of no full screen means the window manager left it.
    fullscreen_seen: bool,
    /// Last pointer movement, for the hide of the controls.
    last_motion: Instant,
    hide_task: Option<Task<()>>,
}

impl EventEmitter<StageEvent> for Stage {}

impl Stage {
    /// `cache_dir` holds the strip frames; `socket` is the daemon socket
    /// for Shrink; `share_hosts` are the link hosts of Upload.
    pub fn new(cache_dir: PathBuf, socket: PathBuf, share_hosts: revry_cloud::ShareHosts) -> Self {
        Self {
            clip: None,
            starred: false,
            star_pops: 0,
            has_prev: false,
            has_next: false,
            default_muted: Vec::new(),
            default_gains: Default::default(),
            phase: Phase::Empty,
            decoder: None,
            audio: None,
            volume: 100,
            muted: false,
            volume_slider: None,
            _volume_sub: None,
            info: None,
            generation: 0,
            seeking: false,
            playing: false,
            clock: None,
            position: Duration::ZERO,
            ended: false,
            current: None,
            current_drawn: false,
            next: None,
            retired: Vec::new(),
            stats: PlayStats::default(),
            picture_bounds: Rc::default(),
            picture_px: (0, 0),
            bench: None,
            cache_dir,
            socket,
            editor: None,
            step: Step::Edit,
            share_next: None,
            two_pass: false,
            tab: DeckTab::Trim,
            strip_bounds: Rc::default(),
            handle_hover: None,
            segment_hover: None,
            job: None,
            daemon_running: false,
            shrink_input: None,
            shrink_error: None,
            snack: None,
            snack_id: 0,
            share_hosts,
            upload_open: false,
            share_expiry: revry_cloud::Expiry::Hours24,
            editor_seq: 0,
            tab_seq: 0,
            job_seq: 0,
            _input_subs: Vec::new(),
            fullscreen: false,
            fullscreen_seen: false,
            last_motion: Instant::now(),
            hide_task: None,
        }
    }

    pub fn set_nav(&mut self, has_prev: bool, has_next: bool, cx: &mut Context<Self>) {
        if self.has_prev != has_prev || self.has_next != has_next {
            self.has_prev = has_prev;
            self.has_next = has_next;
            cx.notify();
        }
    }

    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// Enter or leave full screen. The clip, the decoder and the play
    /// clock stay as they are.
    pub fn set_fullscreen(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.fullscreen == on {
            return;
        }
        self.fullscreen = on;
        self.fullscreen_seen = false;
        window.toggle_fullscreen();
        self.note_motion(cx);
        cx.notify();
    }

    pub fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_fullscreen(!self.fullscreen, window, cx);
    }

    /// Follow the window: drop the flag when the window manager left full
    /// screen. The app calls it on each render.
    pub fn sync_fullscreen(&mut self, window: &Window) {
        if !self.fullscreen {
            return;
        }
        if window.is_fullscreen() {
            self.fullscreen_seen = true;
        } else if self.fullscreen_seen {
            self.fullscreen = false;
        }
    }

    /// The pointer moved: show the controls and start the hide timer when
    /// none runs.
    fn note_motion(&mut self, cx: &mut Context<Self>) {
        if !self.fullscreen {
            return;
        }
        let hidden = self.last_motion.elapsed() >= CONTROLS_HIDE;
        self.last_motion = Instant::now();
        if hidden {
            cx.notify();
        }
        if self.hide_task.is_some() {
            return;
        }
        self.hide_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let left = this
                    .update(cx, |this, _| {
                        CONTROLS_HIDE.saturating_sub(this.last_motion.elapsed())
                    })
                    .unwrap_or_default();
                if left.is_zero() {
                    break;
                }
                cx.background_executor().timer(left).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.hide_task = None;
                cx.notify();
            });
        }));
    }

    fn controls_shown(&self) -> bool {
        !self.fullscreen || self.last_motion.elapsed() < CONTROLS_HIDE
    }

    /// The user toggled the star of the shown clip: set it and pop it.
    pub fn star_toggled(&mut self, starred: bool, cx: &mut Context<Self>) {
        self.star_pops += 1;
        self.starred = starred;
        cx.notify();
    }

    pub fn set_starred(&mut self, starred: bool, cx: &mut Context<Self>) {
        if self.starred != starred {
            self.starred = starred;
            cx.notify();
        }
    }

    pub fn set_default_muted(&mut self, tracks: Vec<String>, cx: &mut Context<Self>) {
        self.default_muted = tracks;
        cx.notify();
    }

    pub fn set_default_gains(
        &mut self,
        gains: std::collections::BTreeMap<String, u16>,
        cx: &mut Context<Self>,
    ) {
        self.default_gains = gains;
        cx.notify();
    }

    /// The remembered volume of `title`, 1.0 when none.
    fn default_gain(&self, title: &str) -> f32 {
        self.default_gains
            .get(&title.trim().to_lowercase())
            .map_or(1.0, |p| (f32::from(*p) / 100.0).clamp(0.0, MAX_GAIN))
    }

    pub(super) fn is_default_muted(&self, title: &str) -> bool {
        let lower = title.trim().to_lowercase();
        !lower.is_empty()
            && self
                .default_muted
                .iter()
                .any(|t| t.trim().to_lowercase() == lower)
    }

    pub fn clip(&self) -> Option<&StageClip> {
        self.clip.as_ref()
    }

    /// The source clip path of the active Save, Shrink, or Upload job.
    pub fn job_source(&self) -> Option<&std::path::Path> {
        self.job.as_ref().map(|j| j.source.as_path())
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// The first frame is on screen.
    pub fn is_ready(&self) -> bool {
        self.phase == Phase::Ready
    }

    pub fn stats(&self) -> PlayStats {
        self.stats
    }

    pub fn position(&self) -> Duration {
        self.position
    }

    pub fn trim(&self) -> Option<Trim> {
        self.editor.as_ref().and_then(|e| e.trim.clone())
    }

    pub fn tab(&self) -> DeckTab {
        self.tab
    }

    pub fn step(&self) -> Step {
        self.step
    }

    /// Go to `step`. A step change closes the upload popover.
    pub fn set_step(&mut self, step: Step, cx: &mut Context<Self>) {
        if self.step != step {
            self.step = step;
            self.upload_open = false;
            self.handle_hover = None;
            self.segment_hover = None;
            cx.notify();
        }
    }

    pub fn two_pass(&self) -> bool {
        self.two_pass
    }

    /// The daemon answers: Shrink can run.
    pub fn set_daemon_running(&mut self, running: bool, cx: &mut Context<Self>) {
        if self.daemon_running != running {
            self.daemon_running = running;
            cx.notify();
        }
    }

    /// Play the clip for `length`, print the counters and quit.
    pub fn start_bench(&mut self, length: Duration) {
        self.bench = Some(Bench {
            length,
            started: None,
        });
    }

    /// Open a clip, paused at its first frame. The same clip keeps its state.
    pub fn open(&mut self, clip: StageClip, cx: &mut Context<Self>) {
        if self.clip.as_ref().is_some_and(|c| c.path == clip.path) {
            self.clip = Some(clip);
            cx.notify();
            return;
        }
        self.close_decoder();
        self.handle_hover = None;
        self.segment_hover = None;
        self.star_pops = 0;
        // An export opens its new file on Share; any other clip on Edit.
        self.step = if self.share_next.as_ref() == Some(&clip.path) {
            Step::Share
        } else {
            Step::Edit
        };
        self.share_next = None;
        let max = if self.picture_px.0 > 0 {
            self.picture_px
        } else {
            size::PICTURE_MAX_PX
        };
        self.decoder = Some(Decoder::open(clip.path.clone(), max, self.generation));
        self.picture_px = max;
        self.editor = Some(self.new_editor(&clip.path, cx));
        self.editor_seq += 1;
        self.clip = Some(clip);
        self.phase = Phase::Opening {
            since: Instant::now(),
        };
        self.seeking = true;
        self.playing = self.bench.is_some();
        self.position = Duration::ZERO;
        self.stats = PlayStats::default();
        self.shrink_error = None;
        self.upload_open = false;
        cx.notify();
    }

    /// The open file moved or got a new title. Keep the decoder, the editor
    /// and the playhead.
    pub fn set_path(&mut self, clip: StageClip, cx: &mut Context<Self>) {
        self.clip = Some(clip);
        cx.notify();
    }

    fn new_editor(&self, path: &std::path::Path, cx: &mut Context<Self>) -> Editor {
        let meta = std::fs::metadata(path).ok();
        let bytes = meta.as_ref().map_or(0, |m| m.len());
        let clip = Clip {
            path: path.to_path_buf(),
            title: String::new(),
            bytes,
            modified: meta
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH),
        };
        let outs = crate::thumbs::strip_paths(&self.cache_dir, &clip, size::STRIP_COUNT);
        let cancel = Arc::new(AtomicBool::new(false));
        // FFmpeg runs on the background executor: audio facts,
        // then the strip frames. A new clip drops this task with the old
        // editor, so a result never reaches the wrong editor.
        let load = {
            let (path, cancel) = (path.to_path_buf(), cancel.clone());
            cx.spawn(async move |this, cx| {
                let bg = cx.background_executor().clone();
                let p = path.clone();
                let facts = bg
                    .spawn(async move { media::clip_facts(&p).map_err(|e| e.0) })
                    .await;
                if this
                    .update(cx, |this, cx| this.on_loaded(Loaded::Facts(facts), cx))
                    .is_err()
                {
                    return;
                }
                let frames = bg
                    .spawn(async move {
                        let mut frames = Vec::new();
                        let _ = media::strip(&path, &outs, size::STRIP_PX, &cancel, &mut |n, r| {
                            frames.push((n, r.map_err(|e| e.0)));
                        });
                        frames
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    for (n, r) in frames {
                        this.on_loaded(Loaded::Strip(n, r), cx);
                    }
                });
            })
        };
        let format = Format::from_path(path);
        Editor {
            bytes,
            facts: Load::Loading,
            strip: vec![None; size::STRIP_COUNT],
            trim: None,
            mix: Vec::new(),
            sliders: Vec::new(),
            source_format: format,
            format,
            drag: None,
            grab: 0.0,
            press: 0.0,
            cancel,
            _subs: Vec::new(),
            _load: load,
        }
    }

    fn on_loaded(&mut self, msg: Loaded, cx: &mut Context<Self>) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        match msg {
            Loaded::Facts(Ok(mut facts)) => {
                // A track titled "All" is the sum of the others when separate
                // per-app tracks exist. If only `["All", "Mic"]` (or `["All"]`)
                // exist, keep `"All"` visible and playable.
                let titles: Vec<&str> = facts.audio.iter().map(|t| t.title.as_str()).collect();
                let mut derived = playback::derived_all_tracks(&titles).into_iter();
                facts.audio.retain(|_| !derived.next().unwrap_or(false));
                let mut subs = Vec::new();
                let mut sliders = Vec::new();
                for (ix, track) in facts.audio.iter().enumerate() {
                    let start = self.default_gain(&track.title) * 100.0;
                    let slider = cx.new(|_| {
                        SliderState::new()
                            .min(0.0)
                            .max(MAX_GAIN * 100.0)
                            .step(1.0)
                            .default_value(start)
                    });
                    let title = track.title.clone();
                    subs.push(cx.subscribe(&slider, move |this, _, ev: &SliderEvent, cx| {
                        let v = match ev {
                            SliderEvent::Change(v) => v,
                            SliderEvent::Release(v) => {
                                cx.emit(StageEvent::TrackGain {
                                    title: title.clone(),
                                    percent: v.start().round() as u16,
                                });
                                v
                            }
                        };
                        this.set_gain(ix, v.start() / 100.0, cx);
                    }));
                    sliders.push(slider);
                }
                let mix: Vec<TrackMix> = facts
                    .audio
                    .iter()
                    .map(|t| TrackMix {
                        muted: self.is_default_muted(&t.title),
                        gain: self.default_gain(&t.title),
                    })
                    .collect();
                let ed = self.editor.as_mut().expect("checked above");
                ed.mix = mix;
                ed.sliders = sliders;
                ed._subs = subs;
                ed.facts = Load::Ready(facts);
                self.start_audio();
            }
            Loaded::Facts(Err(e)) => ed.facts = Load::Failed(e),
            Loaded::Strip(n, result) => {
                if let Some(slot) = ed.strip.get_mut(n) {
                    *slot = Some(result);
                }
            }
        }
        cx.notify();
    }

    /// Close the clip (it left the library).
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.close_decoder();
        self.clip = None;
        self.editor = None;
        // The strip leaves without a hover-out event.
        self.handle_hover = None;
        self.segment_hover = None;
        self.phase = Phase::Empty;
        self.upload_open = false;
        cx.notify();
    }

    fn close_decoder(&mut self) {
        self.decoder = None;
        self.audio = None;
        self.info = None;
        self.generation += 1;
        self.playing = false;
        self.clock = None;
        self.ended = false;
        self.seeking = false;
        for frame in [self.current.take(), self.next.take()]
            .into_iter()
            .flatten()
        {
            self.retired.push((frame.image, 0));
        }
    }

    fn duration(&self) -> Duration {
        self.info.map_or(Duration::ZERO, |i| i.duration)
    }

    fn media_now(&self) -> Duration {
        match (self.playing, self.clock) {
            // The sound is the clock when it plays; the picture follows it.
            (true, _) if self.audio.as_ref().is_some_and(Player::ready) => self
                .audio
                .as_ref()
                .map_or(self.position, Player::position)
                .min(self.duration()),
            (true, Some((wall, media))) => (media + wall.elapsed()).min(self.duration()),
            _ => self.position,
        }
    }

    /// Open the audio player for the tracks of the clip. The editor mix
    /// gives the gains, so the preview is what Save writes.
    fn start_audio(&mut self) {
        let (Some(clip), Some(ed)) = (&self.clip, &self.editor) else {
            return;
        };
        let Load::Ready(facts) = &ed.facts else {
            return;
        };
        let titles: Vec<&str> = facts.audio.iter().map(|t| t.title.as_str()).collect();
        let picked = playback::select_tracks(&titles);
        if picked.is_empty() {
            return;
        }
        let streams = picked.iter().map(|&i| facts.audio[i].stream).collect();
        let player = Player::open(clip.path.clone(), streams, Vec::new(), self.position);
        player.set_volume(playback::volume_gain(
            f32::from(self.volume) / 100.0,
            self.muted,
        ));
        player.set_playing(self.playing);
        self.audio = Some(player);
        self.push_gains();
    }

    /// Send the gains of the editor to the audio player.
    fn push_gains(&self) {
        let (Some(audio), Some(ed)) = (&self.audio, &self.editor) else {
            return;
        };
        let Load::Ready(facts) = &ed.facts else {
            return;
        };
        let titles: Vec<&str> = facts.audio.iter().map(|t| t.title.as_str()).collect();
        let gains = playback::select_tracks(&titles)
            .into_iter()
            .map(|i| ed.mix.get(i).map_or(1.0, |m| m.output_gain()))
            .collect();
        audio.set_gains(gains);
    }

    /// The range that playback loops in: only a real trim, not the whole
    /// clip.
    fn loop_range(&self) -> Option<Trim> {
        self.trim()
            .filter(|t| !t.is_full() && !t.length().is_zero())
    }

    pub fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.decoder.is_none() || matches!(self.phase, Phase::Failed(_)) {
            return;
        }
        if self.playing {
            self.position = self.media_now();
            self.playing = false;
            self.clock = None;
        } else {
            let range = self.loop_range();
            if let Some(to) = play_from(range.as_ref(), self.position, self.duration(), self.ended)
            {
                self.seek_to(to);
            }
            self.playing = true;
            self.clock = Some((Instant::now(), self.position));
        }
        if let Some(audio) = &self.audio {
            audio.set_playing(self.playing);
        }
        cx.notify();
    }

    /// Set the saved volume and mute (the app calls it once at start).
    pub fn init_volume(&mut self, volume: u8, muted: bool, cx: &mut Context<Self>) {
        self.volume = volume.min(100);
        self.muted = muted;
        let slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(f32::from(self.volume))
        });
        self._volume_sub = Some(cx.subscribe(&slider, |this, _, ev: &SliderEvent, cx| {
            // The file is written when the drag ends.
            let (SliderEvent::Change(v) | SliderEvent::Release(v)) = ev;
            let commit = matches!(ev, SliderEvent::Release(_));
            this.set_volume(v.start().round() as u8, commit, cx);
        }));
        self.volume_slider = Some(slider);
        self.apply_volume();
        cx.notify();
    }

    /// The M key and the speaker button.
    pub fn toggle_volume_mute(&mut self, cx: &mut Context<Self>) {
        self.muted = !self.muted;
        self.apply_volume();
        cx.emit(StageEvent::Volume {
            volume: self.volume,
            muted: self.muted,
        });
        cx.notify();
    }

    /// A move of the volume slider unmutes. `commit` ends a drag and saves.
    fn set_volume(&mut self, volume: u8, commit: bool, cx: &mut Context<Self>) {
        self.volume = volume.min(100);
        if volume > 0 {
            self.muted = false;
        }
        self.apply_volume();
        if commit {
            cx.emit(StageEvent::Volume {
                volume: self.volume,
                muted: self.muted,
            });
        }
        cx.notify();
    }

    fn apply_volume(&self) {
        if let Some(audio) = &self.audio {
            audio.set_volume(playback::volume_gain(
                f32::from(self.volume) / 100.0,
                self.muted,
            ));
        }
    }

    /// Seek by `step` back or forward.
    pub fn seek_by(&mut self, back: bool, step: Duration, cx: &mut Context<Self>) {
        let to = edit::step(self.media_now(), back, step, self.duration());
        self.seek(to, cx);
    }

    pub fn seek(&mut self, to: Duration, cx: &mut Context<Self>) {
        self.seek_to(to);
        cx.notify();
    }

    fn seek_to(&mut self, to: Duration) {
        let Some(decoder) = &self.decoder else {
            return;
        };
        let to = to.min(self.duration());
        self.generation += 1;
        decoder.seek(to, self.generation);
        if let Some(audio) = &self.audio {
            audio.seek(to);
        }
        self.seeking = true;
        self.ended = false;
        self.position = to;
        if self.playing {
            self.clock = Some((Instant::now(), to));
        }
        if let Some(next) = self.next.take() {
            self.retired.push((next.image, 0));
        }
    }

    /// The I key: In at the playhead.
    pub fn mark_in(&mut self, cx: &mut Context<Self>) {
        let now = self.media_now();
        if let Some(trim) = self.editor.as_mut().and_then(|e| e.trim.as_mut()) {
            trim.mark_in(now);
            cx.notify();
        }
    }

    /// The O key: Out at the playhead.
    pub fn mark_out(&mut self, cx: &mut Context<Self>) {
        let now = self.media_now();
        if let Some(trim) = self.editor.as_mut().and_then(|e| e.trim.as_mut()) {
            trim.mark_out(now);
            cx.notify();
        }
    }

    /// Split the kept segment at the current playhead into two segments.
    pub fn split_at_playhead(&mut self, cx: &mut Context<Self>) {
        let now = self.media_now();
        if let Some(trim) = self.editor.as_mut().and_then(|e| e.trim.as_mut())
            && trim.split_at(now)
        {
            cx.notify();
        }
    }

    /// Select kept segment `ix` as active for the In/Out handles.
    pub fn select_trim_segment(&mut self, ix: usize, cx: &mut Context<Self>) {
        let start = if let Some(trim) = self.editor.as_mut().and_then(|e| e.trim.as_mut()) {
            trim.select_segment(ix);
            Some(trim.start())
        } else {
            None
        };
        if let Some(start) = start {
            self.seek(start, cx);
        }
    }

    /// Remove kept segment `ix` when 2+ segments exist.
    pub fn remove_trim_segment(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(trim) = self.editor.as_mut().and_then(|e| e.trim.as_mut())
            && trim.remove_segment(ix)
        {
            self.segment_hover = None;
            cx.notify();
        }
    }

    /// Reset trim back to the full clip.
    pub fn reset_trim(&mut self, cx: &mut Context<Self>) {
        if let Some(trim) = self.editor.as_mut().and_then(|e| e.trim.as_mut()) {
            trim.reset();
            cx.notify();
        }
    }

    pub fn set_tab(&mut self, tab: DeckTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.tab_seq += 1;
            self.handle_hover = None;
            cx.notify();
        }
    }

    pub fn toggle_format(&mut self, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        if let Some(ed) = self.editor.as_mut() {
            ed.format = match ed.format {
                Format::Mkv => Format::Mp4,
                Format::Mp4 => Format::Mkv,
            };
            cx.notify();
        }
    }

    pub fn set_format(&mut self, format: Format, cx: &mut Context<Self>) {
        if let Some(ed) = self.editor.as_mut() {
            ed.format = format;
            cx.notify();
        }
    }

    /// Mute or unmute audio track `ix` (0-based).
    pub fn toggle_mute(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(mix) = self.editor.as_mut().and_then(|e| e.mix.get_mut(ix)) {
            mix.muted = !mix.muted;
            self.push_gains();
            cx.notify();
        }
    }

    fn set_gain(&mut self, ix: usize, gain: f32, cx: &mut Context<Self>) {
        if let Some(mix) = self.editor.as_mut().and_then(|e| e.mix.get_mut(ix)) {
            mix.gain = gain.clamp(0.0, MAX_GAIN);
            self.push_gains();
            cx.notify();
        }
    }

    fn save_facts(&self) -> SaveFacts {
        let ed = self.editor.as_ref();
        let trim = ed.and_then(|e| e.trim.as_ref());
        SaveFacts {
            ready: self.phase == Phase::Ready && trim.is_some(),
            failed: matches!(self.phase, Phase::Failed(_)),
            busy: self.job.is_some(),
            trimmed: trim.is_some_and(|t| !t.is_full()),
            empty_range: trim.is_some_and(|t| t.length().is_zero() || t.has_empty_segment()),
            tracks_changed: ed.is_some_and(Editor::tracks_changed),
            format_changed: ed.is_some_and(|e| e.format != e.source_format),
        }
    }

    /// Why Save cannot run now, or `None`.
    pub fn save_block(&self) -> Option<SaveBlock> {
        edit::save_block(self.save_facts())
    }

    /// Why Shrink cannot run now, or `None`.
    pub fn shrink_block(&self) -> Option<&'static str> {
        let facts = self.save_facts();
        if self.phase != Phase::Ready {
            Some(t("The clip is still opening."))
        } else if !self.daemon_running {
            Some(t(
                "The daemon runs Shrink. Start it with the button at the bottom of the sidebar.",
            ))
        } else if self.job.is_some() {
            Some(t("Wait until the current save, shrink or upload ends."))
        } else if facts.empty_range {
            Some(SaveBlock::EmptyRange.reason())
        } else {
            None
        }
    }

    /// Ctrl+Shift+S: the Export step.
    pub fn open_shrink(&mut self, cx: &mut Context<Self>) {
        if self.clip.is_some() && !matches!(self.phase, Phase::Failed(_)) {
            self.shrink_error = None;
            self.set_step(Step::Export, cx);
        }
    }

    /// Escape: close the popover or the message. A running job only stops
    /// on its Cancel button. False when there was nothing to dismiss, so
    /// the app can leave the clip.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        let done = if self.upload_open {
            self.upload_open = false;
            true
        } else if self.snack.as_ref().is_some_and(|s| !s.leaving) {
            self.hide_snack(cx);
            true
        } else {
            false
        };
        cx.notify();
        done
    }

    /// Take decoder events and pick the frame to show now.
    fn advance(&mut self) {
        if self.decoder.is_none() {
            return;
        }
        loop {
            let event = match self.next.take() {
                Some(frame) => DecoderEvent::Frame(frame),
                None => match self.decoder.as_ref().and_then(Decoder::try_next) {
                    Some(event) => event,
                    None => break,
                },
            };
            match event {
                DecoderEvent::Opened(info) => {
                    self.info = Some(info);
                    if let Some(ed) = self.editor.as_mut() {
                        ed.trim.get_or_insert(Trim::new(info.duration));
                    }
                }
                DecoderEvent::Failed(msg) => {
                    self.phase = Phase::Failed(msg);
                    self.playing = false;
                    break;
                }
                DecoderEvent::End(generation) => {
                    if generation == self.generation {
                        self.ended = true;
                        self.seeking = false;
                    }
                }
                DecoderEvent::Frame(frame) if frame.generation != self.generation => {
                    self.retired.push((frame.image, 0));
                }
                DecoderEvent::Frame(frame) => {
                    if self.seeking {
                        // The first frame after open or seek shows at once.
                        self.seeking = false;
                        self.phase = Phase::Ready;
                        if self.playing {
                            self.clock = Some((Instant::now(), frame.pts));
                        }
                        self.position = frame.pts;
                        self.show(frame);
                    } else if self.playing && frame.pts <= self.media_now() {
                        self.show(frame);
                    } else {
                        self.next = Some(frame);
                        break;
                    }
                }
            }
        }
        if self.playing {
            let now = self.media_now();
            self.position = now;
            if let Some(range) = self.loop_range() {
                // Play stops at the last Out; in multi-segment mode it skips gaps.
                if !self.seeking {
                    if range_finished(Some(&range), now) {
                        self.position = range.end_max();
                        self.playing = false;
                        self.clock = None;
                    } else {
                        let next = range.wrap(now);
                        if next != now {
                            self.seek_to(next);
                        }
                    }
                }
            } else if self.ended && self.next.is_none() && now >= self.duration() {
                self.playing = false;
                self.clock = None;
            }
        }
        if let Some(audio) = &self.audio {
            audio.set_playing(self.playing);
        }
    }

    fn show(&mut self, frame: VideoFrame) {
        if let Some(old) = self.current.replace(frame) {
            if !self.current_drawn {
                self.stats.dropped += 1;
            }
            self.retired.push((old.image, 0));
        }
        self.current_drawn = false;
    }

    /// Send the picture size on screen to the decoder, so it scales each
    /// frame to what the screen shows and not more.
    fn fit_decoder(&mut self, window: &Window) {
        let Some(decoder) = &self.decoder else {
            return;
        };
        let b = self.picture_bounds.get();
        let scale = window.scale_factor();
        let px = |v: Pixels| (v.as_f32() * scale).round().max(0.0) as u32;
        let (w, h) = (px(b.size.width), px(b.size.height));
        if w < 2 || h < 2 {
            return;
        }
        let want = (w.min(size::PICTURE_MAX_PX.0), h.min(size::PICTURE_MAX_PX.1));
        let (old_w, old_h) = self.picture_px;
        if want.0.abs_diff(old_w) > RESIZE_SLACK || want.1.abs_diff(old_h) > RESIZE_SLACK {
            self.picture_px = want;
            decoder.resize(want);
        }
    }

    /// Remove images from the atlas two frames after they left the screen,
    /// so a frame in flight never loses its texture.
    fn release(&mut self, window: &mut Window) {
        for entry in &mut self.retired {
            entry.1 += 1;
        }
        let (old, keep): (Vec<_>, Vec<_>) = self.retired.drain(..).partition(|(_, age)| *age > 2);
        self.retired = keep;
        for (image, _) in old {
            let _ = window.drop_image(image);
        }
    }

    fn bench_tick(&mut self, cx: &mut Context<Self>) {
        let Some(bench) = &mut self.bench else {
            return;
        };
        if self.phase != Phase::Ready {
            return;
        }
        let Some((start, cpu0)) = bench.started else {
            bench.started = Some((Instant::now(), cpu_seconds()));
            self.stats = PlayStats::default();
            return;
        };
        let wall = start.elapsed();
        if wall < bench.length && self.playing {
            return;
        }
        let cpu = cpu_seconds() - cpu0;
        let secs = wall.as_secs_f64();
        let fps = self.stats.presented as f64 / secs;
        let decoder = self
            .info
            .and_then(|i| i.hw)
            .map_or("CPU", media::HwDecode::label);
        let (w, h) = self.current.as_ref().map_or((0, 0), |f| {
            let s = f.image.size(0);
            (s.width.0, s.height.0)
        });
        println!(
            "bench: {secs:.1} s, presented {} ({fps:.1} fps), dropped {}, cpu {:.1} % of one core, \
             decoder {decoder}, picture {w}x{h}",
            self.stats.presented,
            self.stats.dropped,
            cpu / secs * 100.0
        );
        self.bench = None;
        cx.quit();
    }

    fn render_picture(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let opening_long =
            matches!(self.phase, Phase::Opening { since } if since.elapsed() >= PROGRESS_DELAY);
        let bounds = self.picture_bounds.clone();
        div()
            .id("stage-picture")
            .flex_1()
            .min_h_0()
            .relative()
            .bg(look.c(|p| p.stage))
            .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                if ev.click_count() == 2 {
                    this.toggle_fullscreen(window, cx);
                }
            }))
            .child(
                canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .when_some(self.current.as_ref(), |el, frame| {
                el.child(
                    img(frame.image.clone())
                        .id("video-frame")
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
            })
            .when(opening_long, |el| {
                el.child(reveal(
                    div()
                        .id("stage-loading")
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Spinner::new().large().color(look.c(|p| p.focus))),
                    "stage-loading-fade",
                    cx,
                ))
            })
            // The message sits over the picture, so it never covers the
            // deck.
            .children(self.render_snack(look, cx))
    }

    /// The clip cannot play: say why.
    fn render_failure(&self, msg: &str, look: &Look) -> impl IntoElement {
        let name = self
            .clip
            .as_ref()
            .map_or_else(String::new, |c| c.title.to_string());
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .p(space::XL)
            .child(
                message(
                    tf("Cannot play {0}", &[&name]),
                    tf(
                        "FFmpeg: {0}. The file may be cut short or still being written. Open the clip folder and check the file.",
                        &[&msg],
                    ),
                    look,
                )
                .id("stage-error"),
            )
    }

    fn render_transport(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let duration = self.duration();
        let now = self.position;
        let ready = self.phase == Phase::Ready;
        let (icon, label) = if self.playing {
            (IconName::Pause, t("Pause (Space)"))
        } else {
            (IconName::Play, t("Play (Space)"))
        };
        h_flex()
            .id("transport")
            .flex_shrink_0()
            .h(size::BAR)
            .px(space::MD)
            .gap(space::MD)
            .bg(look.c(|p| p.panel))
            .border_t_1()
            .border_color(look.c(|p| p.border))
            .child(
                Button::new("play")
                    .ghost()
                    .icon(icon)
                    .tooltip(label)
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))),
            )
            .child(
                h_flex()
                    .id("timecode")
                    .flex_shrink_0()
                    .w(size::READOUT_W)
                    .font_features(crate::fonts::tnum())
                    .text_size(text::READOUT)
                    .child(
                        div()
                            .text_color(look.c(|p| p.text))
                            .child(format_timecode(now)),
                    )
                    .child(
                        div()
                            .text_color(look.c(|p| p.text_muted))
                            .child(format!(" / {}", format_timecode(duration))),
                    ),
            )
            .when(self.step == Step::Edit && !self.fullscreen, |el| {
                let can_split = self.job.is_none()
                    && self.trim().is_some_and(|t| t.can_split_at(self.position));
                el.child(
                    Button::new("split-trim")
                        .ghost()
                        .icon(Icon::new(Lucide::Scissors))
                        .label(t("Split"))
                        .tooltip(if can_split {
                            t("Split the kept part at the playhead (S)")
                        } else {
                            t("Move the playhead inside a kept part to split it")
                        })
                        .disabled(!can_split)
                        .on_click(cx.listener(|this, _, _, cx| this.split_at_playhead(cx))),
                )
            })
            .child(div().flex_1())
            .child(self.render_volume(look, cx))
            .child(self.render_fullscreen_button(cx))
    }

    /// `1. Edit › 2. Export › 3. Share`: the current step is selected; a
    /// click goes to any step.
    fn render_stepper(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let failed = matches!(self.phase, Phase::Failed(_));
        let steps = [
            (Step::Edit, t("1. Edit")),
            (Step::Export, t("2. Export")),
            (Step::Share, t("3. Share")),
        ];
        h_flex()
            .id("stepper")
            .flex_shrink_0()
            .gap(space::XXS)
            .children(
                steps
                    .into_iter()
                    .enumerate()
                    .flat_map(|(ix, (step, label))| {
                        let selected = self.step == step;
                        let chevron = (ix > 0).then(|| {
                            Icon::new(IconName::ChevronRight)
                                .small()
                                .text_color(look.c(|p| p.text_muted))
                                .into_any_element()
                        });
                        let button = choice(Button::new(("step", ix)), selected, failed, look)
                            .label(label)
                            .when(selected, |b| {
                                b.border_b_2().border_color(look.c(|p| p.signal))
                            })
                            .disabled(failed)
                            .on_click(cx.listener(move |this, _, _, cx| this.set_step(step, cx)))
                            .into_any_element();
                        chevron.into_iter().chain([button])
                    }),
            )
    }

    fn render_fullscreen_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (icon, tip) = if self.fullscreen {
            (IconName::Minimize, t("Exit full screen (F)"))
        } else {
            (IconName::Maximize, t("Full screen (F)"))
        };
        Button::new("fullscreen")
            .ghost()
            .w(size::TARGET)
            .h(size::TARGET)
            .child(Icon::new(icon).w(size::ICON).h(size::ICON))
            .accessibility_label(t("Full screen"))
            .tooltip(tip)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_fullscreen(window, cx)))
    }

    /// The controls over the picture in full screen. They fade out after
    /// `CONTROLS_HIDE` without pointer movement and back in on movement.
    fn render_overlay(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.controls_shown();
        let motion = Motion::Reveal.duration(cx.reduce_motion());
        div()
            .id("fullscreen-controls")
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .child(self.render_transport(look, cx))
            .with_animation(
                ("fullscreen-controls", usize::from(shown)),
                Animation::new(motion).with_easing(Motion::ease),
                move |el, t| el.opacity(if shown { t } else { 1.0 - t }),
            )
    }

    fn render_volume(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let silent = self.muted || self.volume == 0;
        let (icon, tip) = if self.muted {
            (VOLUME_X, t("Unmute (M)"))
        } else if self.volume == 0 {
            (VOLUME_X, t("Mute (M)"))
        } else {
            (VOLUME_ON, t("Mute (M)"))
        };
        h_flex()
            .id("volume")
            .flex_shrink_0()
            .gap(space::SM)
            .child(
                Button::new("mute")
                    .ghost()
                    .w(size::TARGET)
                    .h(size::TARGET)
                    .child(reveal(
                        Icon::empty().path(icon).w(size::ICON).h(size::ICON),
                        ("volume-icon", usize::from(silent)),
                        cx,
                    ))
                    .accessibility_label(t("Mute"))
                    .tooltip(tip)
                    .selected(self.muted)
                    .toggled(self.muted)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_volume_mute(cx))),
            )
            .when_some(self.volume_slider.as_ref(), |el, slider| {
                el.child(
                    div().w(player::VOLUME_W).child(
                        Slider::new(slider)
                            .horizontal()
                            .disabled(self.muted)
                            .accessibility_label(t("Volume")),
                    ),
                )
            })
            .text_color(look.c(|p| p.text_muted))
    }
}

/// Where Play starts. `None` plays from the playhead. With a trim range,
/// a playhead outside the range goes to In. Without one, a clip that ended
/// goes to 0.
fn play_from(
    range: Option<&Trim>,
    now: Duration,
    duration: Duration,
    ended: bool,
) -> Option<Duration> {
    match range {
        Some(range) => Some(range.wrap(now)).filter(|to| *to != now),
        None => (ended && now + Duration::from_millis(50) >= duration).then_some(Duration::ZERO),
    }
}

/// True when playback must stop: the playhead reached the last Out.
fn range_finished(range: Option<&Trim>, now: Duration) -> bool {
    range.is_some_and(|r| now >= r.end_max())
}

/// Fade `el` in with the Reveal role. A new `id` replays the fade. With
/// reduced motion the fade stays (it does not move content).
pub(crate) fn reveal<E>(el: E, id: impl Into<ElementId>, cx: &App) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    let motion = Motion::Reveal.duration(cx.reduce_motion());
    if motion.is_zero() {
        return el.into_any_element();
    }
    el.with_animation(
        id,
        Animation::new(motion).with_easing(Motion::ease),
        |el, t| el.opacity(t),
    )
    .into_any_element()
}

/// Tick spacing in seconds (major, minor) for a clip length: about 10 to
/// 30 minor ticks.
pub fn tick_steps(duration: Duration) -> (f32, f32) {
    let secs = duration.as_secs_f32();
    for (major, minor) in [
        (5.0, 1.0),
        (10.0, 2.0),
        (30.0, 5.0),
        (60.0, 10.0),
        (300.0, 60.0),
    ] {
        if secs / minor <= 40.0 {
            return (major, minor);
        }
    }
    (600.0, 120.0)
}

/// CPU time of this process (all threads), in seconds.
#[cfg(unix)]
fn cpu_seconds() -> f64 {
    // SAFETY: `getrusage` writes into the zeroed struct that we own.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let tv = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    tv(usage.ru_utime) + tv(usage.ru_stime)
}

#[cfg(not(unix))]
fn cpu_seconds() -> f64 {
    0.0
}

impl Render for Stage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.advance();
        self.release(window);
        self.fit_decoder(window);
        self.bench_tick(cx);
        self.ensure_shrink_input(window, cx);
        let live = self.playing
            || self.seeking
            || matches!(self.phase, Phase::Opening { .. })
            || !self.retired.is_empty();
        if self.decoder.is_some() && live {
            window.request_animation_frame();
        }
        if self.current.is_some() && !self.current_drawn {
            self.current_drawn = true;
            self.stats.presented += 1;
        }
        let look = *Look::global(cx);
        let has_clip = self.clip.is_some();
        let failed = match &self.phase {
            Phase::Failed(msg) => Some(msg.clone()),
            _ => None,
        };
        let title = self.clip.as_ref().map(|clip| {
            h_flex()
                .id("stage-title")
                .flex_shrink_0()
                .h(size::BAR)
                .px(space::LG)
                .gap(space::MD)
                .bg(look.c(|p| p.panel))
                .border_b_1()
                .border_color(look.c(|p| p.border))
                .child(
                    Button::new("back-to-library")
                        .ghost()
                        .h(size::TARGET)
                        .child(
                            h_flex()
                                .items_center()
                                .gap(space::XS)
                                .child(Icon::new(IconName::ArrowLeft).w(size::ICON).h(size::ICON))
                                .child(t("Library")),
                        )
                        .tooltip(t("Back to the library (Esc)"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(StageEvent::Back))),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap(space::XXS)
                        .child(
                            Button::new("prev-clip")
                                .ghost()
                                .w(size::TARGET)
                                .h(size::TARGET)
                                .child(Icon::new(IconName::ChevronLeft).w(size::ICON).h(size::ICON))
                                .disabled(!self.has_prev)
                                .tooltip(t("Previous clip ([ or Alt+Left)"))
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(StageEvent::PrevClip))),
                        )
                        .child(
                            Button::new("next-clip")
                                .ghost()
                                .w(size::TARGET)
                                .h(size::TARGET)
                                .child(
                                    Icon::new(IconName::ChevronRight)
                                        .w(size::ICON)
                                        .h(size::ICON),
                                )
                                .disabled(!self.has_next)
                                .tooltip(t("Next clip (] or Alt+Right)"))
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(StageEvent::NextClip))),
                        ),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(space::MD)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(text::BODY)
                                .text_color(look.c(|p| p.text))
                                .child(clip.title.clone()),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(space::XS)
                                .child(
                                    Button::new("star-clip")
                                        .ghost()
                                        .w(size::TARGET)
                                        .h(size::TARGET)
                                        .child({
                                            let icon = favorite_icon(self.starred, &look)
                                                .w(size::ICON)
                                                .h(size::ICON);
                                            if self.star_pops == 0 {
                                                icon.into_any_element()
                                            } else {
                                                star_pop(
                                                    icon,
                                                    ("star-pop", self.star_pops),
                                                    self.starred,
                                                    cx.reduce_motion(),
                                                )
                                            }
                                        })
                                        .tooltip(if self.starred {
                                            t("Remove favorite")
                                        } else {
                                            t("Favorite clip")
                                        })
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(StageEvent::Clip(ClipAction::ToggleStar))
                                        })),
                                )
                                .child(
                                    Button::new("copy-clip")
                                        .ghost()
                                        .w(size::TARGET)
                                        .h(size::TARGET)
                                        .child(
                                            Icon::new(IconName::Copy).w(size::ICON).h(size::ICON),
                                        )
                                        .tooltip(t("Copy clip to clipboard"))
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(StageEvent::Clip(ClipAction::CopyFile))
                                        })),
                                )
                                .child(
                                    Button::new("rename-clip")
                                        .ghost()
                                        .w(size::TARGET)
                                        .h(size::TARGET)
                                        .child(
                                            Icon::empty().path(PENCIL).w(size::ICON).h(size::ICON),
                                        )
                                        .tooltip(t("Rename"))
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(StageEvent::Clip(ClipAction::Rename))
                                        })),
                                )
                                .child(
                                    Button::new("show-clip")
                                        .ghost()
                                        .w(size::TARGET)
                                        .h(size::TARGET)
                                        .child(
                                            Icon::new(IconName::FolderOpen)
                                                .w(size::ICON)
                                                .h(size::ICON),
                                        )
                                        .tooltip(t("Show in file manager"))
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(StageEvent::Clip(ClipAction::ShowInFileManager))
                                        })),
                                )
                                .child(
                                    Button::new("delete-clip")
                                        .ghost()
                                        .w(size::TARGET)
                                        .h(size::TARGET)
                                        .child(
                                            Icon::empty()
                                                .path(TRASH)
                                                .w(size::ICON)
                                                .h(size::ICON)
                                                .text_color(look.c(|p| p.danger_text)),
                                        )
                                        .tooltip(t("Delete"))
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(StageEvent::Clip(ClipAction::Delete))
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_features(crate::fonts::tnum())
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text_muted))
                                .child(clip.detail.clone()),
                        ),
                )
        });
        let fullscreen = self.fullscreen && has_clip;
        v_flex()
            .id("stage")
            .size_full()
            .relative()
            .bg(look.c(|p| p.canvas))
            .when(fullscreen, |el| {
                el.on_mouse_move(cx.listener(|this, _, _, cx| this.note_motion(cx)))
            })
            .when_some(title.filter(|_| !fullscreen), |el, title| {
                let stage = cx.entity();
                let favorited = self.starred;
                el.child(
                    title
                        .children(self.render_actions(&look, cx))
                        .child(self.render_stepper(&look, cx))
                        .context_menu(move |menu, _, _| {
                            let stage = stage.clone();
                            clip_menu(menu, favorited, move |action, _, cx| {
                                stage.update(cx, |_, cx| cx.emit(StageEvent::Clip(action)))
                            })
                        }),
                )
            })
            .map(|el| match failed {
                Some(msg) => el
                    .child(self.render_failure(&msg, &look))
                    .children(self.render_snack(&look, cx)),
                None if fullscreen => el
                    .child(self.render_picture(&look, cx))
                    .child(self.render_overlay(&look, cx)),
                None if has_clip => {
                    let panel = match self.step {
                        Step::Edit => self.render_deck(&look, cx).into_any_element(),
                        Step::Export => self.render_export(&look, cx),
                        Step::Share => self.render_share(&look, cx),
                    };
                    el.child(self.render_picture(&look, cx))
                        .child(self.render_transport(&look, cx))
                        .child(reveal(
                            div().flex_shrink_0().child(panel),
                            ("step-panel", self.step as usize),
                            cx,
                        ))
                }
                None => el,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(from: u64, to: u64) -> Trim {
        let mut t = Trim::new(Duration::from_secs(60));
        t.set_end(Duration::from_secs(to));
        t.set_start(Duration::from_secs(from));
        t
    }

    #[test]
    fn play_starts_at_in_when_outside_the_range() {
        let s = Duration::from_secs;
        let r = range(10, 20);
        assert_eq!(play_from(Some(&r), s(3), s(60), false), Some(s(10)));
        assert_eq!(play_from(Some(&r), s(40), s(60), false), Some(s(10)));
        // At Out (where a stopped play rests), Play restarts at In.
        assert_eq!(play_from(Some(&r), s(20), s(60), false), Some(s(10)));
        assert_eq!(play_from(Some(&r), s(15), s(60), false), None);
        assert_eq!(play_from(Some(&r), s(10), s(60), false), None);
    }

    #[test]
    fn play_without_a_range_restarts_only_after_the_end() {
        let s = Duration::from_secs;
        assert_eq!(play_from(None, s(30), s(60), false), None);
        assert_eq!(play_from(None, s(60), s(60), true), Some(Duration::ZERO));
        assert_eq!(play_from(None, s(30), s(60), true), None);
    }

    #[test]
    fn play_stops_at_out() {
        let s = Duration::from_secs;
        let r = range(10, 20);
        assert!(!range_finished(Some(&r), s(19)));
        assert!(range_finished(Some(&r), s(20)));
        assert!(range_finished(Some(&r), s(25)));
        assert!(!range_finished(None, s(25)));
    }

    #[test]
    fn tick_steps_scale_with_length() {
        assert_eq!(tick_steps(Duration::from_secs(30)), (5.0, 1.0));
        assert_eq!(tick_steps(Duration::from_secs(60)), (10.0, 2.0));
        assert_eq!(tick_steps(Duration::from_secs(120)), (30.0, 5.0));
        assert_eq!(tick_steps(Duration::from_secs(3600)), (600.0, 120.0));
    }
}
