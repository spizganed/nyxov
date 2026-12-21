//! The editor: one screen. The left column holds the 16:9 picture, the
//! scrubber, the transport row and the timeline (ruler and filmstrip with
//! the kept parts). The right inspector holds the clip header, the action
//! tiles, the audio tracks and the Save & Share box. Save, Save & Share
//! and Replace Original run as one job at a time.
//!
//! The decoder thread runs ahead into a small queue. On each display frame
//! while the clip plays, `advance` takes the newest frame whose time has
//! come and shows it. A frame that is replaced before it was drawn counts
//! as dropped. With a trim range, playback stops at the last Out, or loops
//! to the first In when Loop is on.

mod dialogs;
mod effects;
mod inspector;
mod jobs;
mod timeline;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::InputState;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Animation, AnimationExt, AnyElement, App, AppContext, Bounds, ClickEvent, Context,
    DevicePixels, DynamicTexture, ElementId, Entity, EventEmitter, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels,
    Point, Rems, Render, SharedString, Size, StatefulInteractiveElement, Styled, Subscription,
    Task, WeakEntity, Window, canvas, div, relative, rems,
};

use dialogs::{Modal, ShareOpts};
use jobs::Job;

use super::widgets::{ClipAction, Toast, message};
use crate::assets::{Lucide, VOLUME_ON, VOLUME_X};
use crate::edit::{self, DragMode, Format, MAX_GAIN, SaveBlock, SaveFacts, TrackMix, Trim};
use crate::i18n::{t, tf};
use crate::library::{Clip, format_timecode};
use crate::media::{
    self, ClipFacts, Decoder, DecoderEvent, Picture, PictureData, VideoFrame, VideoInfo,
};
use crate::playback::{self, Player};
use crate::tokens::{CONTROLS_HIDE, Look, Motion, PROGRESS_DELAY, player, size, space, text};

/// A new picture size goes to the decoder only when it differs by more
/// than this many pixels, so a window drag does not rebuild the scaler on
/// each frame.
const RESIZE_SLACK: u32 = 16;
/// Lead time before a frame's PTS to wake and present for the next VSync,
/// absorbing main-thread wake jitter without redrawing at display refresh.
const EARLY_WAKE: Duration = Duration::from_millis(2);
/// Width of the right inspector (about 315 px).
const INSPECTOR_W: Rems = rems(22.);
/// Height of the scrubber hit area under the picture.
const SCRUB_HIT: Rems = rems(1.);
/// Height of the scrubber bar.
const SCRUB_BAR: Pixels = gpui_kit::px(4.);
/// Size of the scrubber thumb, and its shift to center it on the playhead.
const SCRUB_THUMB: Pixels = gpui_kit::px(12.);
const SCRUB_THUMB_SHIFT: Pixels = gpui_kit::px(-6.);
/// Shift of the time tooltip so it centers on the pointer.
const SCRUB_TIP_SHIFT: Pixels = gpui_kit::px(-30.);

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
    /// `duration · size · date`, under the title.
    pub detail: SharedString,
    /// File size, for the estimate and the upload host limits.
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageEvent {
    /// Save, Shrink or Replace wrote `path`. The app scans the folder again.
    Created { path: PathBuf },
    /// The Open action of the Saved toast: show `path` in the editor.
    Open(PathBuf),
    /// The user changed the player volume (percent) or mute. The app saves
    /// it.
    Volume { volume: u8, muted: bool },
    /// The user set the volume of a track (percent). The app keeps it for
    /// the next clips.
    TrackGain { title: String, percent: u16 },
    /// A star, copy, rename, show or (confirmed) delete of the open clip.
    Clip(ClipAction),
    /// Step to the previous clip in the current library order.
    PrevClip,
    /// Step to the next clip in the current library order.
    NextClip,
    /// Toggle "Always mute" default for an audio track title.
    ToggleDefaultMute(String),
    /// Escape in the rename field.
    CancelRename,
    /// The result of a job whose clip is closed.
    Message { error: bool, text: String },
}

struct Bench {
    length: Duration,
    started: Option<(Instant, f64, u64)>,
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
    Wave(Vec<f32>),
}

/// The edit of the open clip. A new clip gets a new editor, so a clip
/// switch drops the trims without a question.
struct Editor {
    /// File size, for the estimate.
    bytes: u64,
    facts: Load<ClipFacts>,
    strip: Vec<Option<Result<PathBuf, String>>>,
    /// Peak levels for the waveform under the filmstrip; empty until read.
    wave: Vec<f32>,
    /// Set when the decoder reports the duration.
    trim: Option<Trim>,
    /// Trims before each edit (Undo) and after each undo (Redo).
    undo: Vec<Trim>,
    redo: Vec<Trim>,
    mix: Vec<TrackMix>,
    sliders: Vec<Entity<SliderState>>,
    drag: Option<DragMode>,
    /// The trim at the press of a drag, for Undo.
    drag_from: Option<Trim>,
    /// Fraction of the clip from the pointer to the grabbed handle or
    /// segment start at press.
    grab: f32,
    /// Fraction of the clip under the pointer at press.
    press: f32,
    /// Non-destructive video effects (censors, crop/zoom, speed).
    effects: nyxov_core::effects::VideoEffects,
    /// Currently selected censor box index.
    selected_censor: Option<usize>,
    /// True while dragging/resizing the crop rectangle.
    crop_editing: bool,
    /// Active drag inside the video effects overlay.
    effects_drag: Option<effects::EffectsDrag>,
    /// Hex color text input for Color/Tape censor styles.
    censor_hex_input: Option<Entity<InputState>>,
    censor_hex_sub: Option<Subscription>,
    /// Stops the loader work.
    cancel: Arc<AtomicBool>,
    /// The loader found everything.
    loaded: bool,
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
    /// The rename field (shared with the app) and its error, while the title is edited.
    rename: Option<(Entity<InputState>, Option<String>)>,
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
    /// Play loops inside the kept parts.
    looping: bool,
    /// Wall time and media time at the last play or resync.
    clock: Option<(Instant, Duration)>,
    position: Duration,
    ended: bool,
    current: Option<VideoFrame>,
    /// Set when the picture view drew `current` (it only reads the stage).
    current_drawn: Cell<bool>,
    next: Option<VideoFrame>,
    /// The texture that shows the picture.
    screen: Rc<RefCell<Screen>>,
    stats: Cell<PlayStats>,
    /// The picture area on screen, and the size last sent to the decoder.
    picture_bounds: Rc<Cell<Bounds<Pixels>>>,
    picture_px: (u32, u32),
    bench: Option<Bench>,
    cache_dir: PathBuf,
    socket: PathBuf,
    editor: Option<Editor>,
    /// Shrink with the slower 2-pass (or multipass) encode.
    two_pass: bool,
    strip_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Trim handle under the pointer (`true` is In).
    handle_hover: Option<bool>,
    /// Kept segment under the pointer, for its delete button.
    segment_hover: Option<usize>,
    scrub_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Fraction of the clip under the pointer on the scrubber.
    scrub_hover: Option<f32>,
    scrubbing: bool,
    /// A track slider let go near 100 %: the next render snaps it there.
    snap: Option<usize>,
    job: Option<Job>,
    daemon_running: bool,
    shrink_input: Option<Entity<InputState>>,
    shrink_error: Option<String>,
    snack: Option<Toast>,
    snack_id: u64,
    /// The file the Open action of the toast shows.
    snack_open: Option<PathBuf>,
    /// The Clipboard tile shows "Copied" while this matches the copy count.
    copied: Option<u64>,
    copies: u64,
    share_hosts: nyxov_cloud::ShareHosts,
    share: ShareOpts,
    modal: Option<Modal>,
    /// Counter that keys the reveal of a new editor.
    editor_seq: u64,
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
    /// Tick when the next video frame is due (see `frame_due`).
    wake: Option<Task<()>>,
    /// A tick waits for the next display frame.
    tick_queued: bool,
    /// Whether the transport speed preset pill strip is open.
    speed_menu_open: bool,
    /// Sync the censor hex text input value on the next render.
    sync_censor_hex_value: bool,
    /// The views redrawn on each video frame, in `LivePart` order.
    live: Vec<Entity<Live>>,
}

impl EventEmitter<StageEvent> for Stage {}

impl Stage {
    /// `cache_dir` holds the strip frames; `socket` is the daemon socket
    /// for Shrink; `share_hosts` are the link hosts of Upload.
    pub fn new(cache_dir: PathBuf, socket: PathBuf, share_hosts: nyxov_cloud::ShareHosts) -> Self {
        Self {
            clip: None,
            starred: false,
            star_pops: 0,
            has_prev: false,
            has_next: false,
            default_muted: Vec::new(),
            rename: None,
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
            looping: false,
            clock: None,
            position: Duration::ZERO,
            ended: false,
            current: None,
            current_drawn: Cell::new(false),
            next: None,
            screen: Rc::default(),
            stats: Cell::default(),
            picture_bounds: Rc::default(),
            picture_px: (0, 0),
            bench: None,
            cache_dir,
            socket,
            editor: None,
            two_pass: false,
            strip_bounds: Rc::default(),
            handle_hover: None,
            segment_hover: None,
            scrub_bounds: Rc::default(),
            scrub_hover: None,
            scrubbing: false,
            snap: None,
            job: None,
            daemon_running: false,
            shrink_input: None,
            shrink_error: None,
            snack: None,
            snack_id: 0,
            snack_open: None,
            copied: None,
            copies: 0,
            share_hosts,
            share: ShareOpts::default(),
            modal: None,
            editor_seq: 0,
            _input_subs: Vec::new(),
            fullscreen: false,
            fullscreen_seen: false,
            last_motion: Instant::now(),
            hide_task: None,
            wake: None,
            tick_queued: false,
            speed_menu_open: false,
            sync_censor_hex_value: false,
            live: Vec::new(),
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

    /// Show the rename field (and its error) in the inspector, or the title.
    pub fn set_rename(
        &mut self,
        rename: Option<(Entity<InputState>, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        if self.rename != rename {
            self.rename = rename;
            cx.notify();
        }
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
        self.stats.get()
    }

    pub fn position(&self) -> Duration {
        self.position
    }

    pub fn trim(&self) -> Option<Trim> {
        self.editor.as_ref().and_then(|e| e.trim.clone())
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

    /// Open a clip, paused at its first frame. The same clip keeps its
    /// state; another clip drops the edits of this one.
    pub fn open(&mut self, clip: StageClip, cx: &mut Context<Self>) {
        if self.clip.as_ref().is_some_and(|c| c.path == clip.path) {
            self.clip = Some(clip);
            cx.notify();
            return;
        }
        self.load(clip, cx);
    }

    /// Open `clip` from its first frame with a new editor.
    fn load(&mut self, clip: StageClip, cx: &mut Context<Self>) {
        self.close_decoder();
        self.handle_hover = None;
        self.segment_hover = None;
        self.scrub_hover = None;
        self.copied = None;
        self.star_pops = 0;
        // A dialog belongs to the clip it was opened for.
        self.modal = None;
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
        self.stats.set(PlayStats::default());
        self.shrink_error = None;
        // Back on a clip that Replace Original still writes over: Windows
        // cannot replace an open file. The end of the job opens it.
        if cfg!(windows) && self.replacing() {
            self.release_file(cx);
        }
        cx.notify();
    }

    /// The open file moved or got a new title. Keep the decoder, the editor
    /// and the playhead.
    pub fn set_path(&mut self, clip: StageClip, cx: &mut Context<Self>) {
        self.clip = Some(clip);
        cx.notify();
    }

    /// Let go of the file, so Windows can rename, delete or replace it. The
    /// clip, the editor and the playhead stay for `reopen`.
    pub fn release_file(&mut self, cx: &mut Context<Self>) {
        self.position = self.media_now();
        if let Some(info) = self.info {
            // A seek to the very end finds no frame.
            let last = info.duration.saturating_sub(info.frame);
            self.position = self.position.min(last);
        }
        self.close_decoder();
        // Not ready: nothing may read the file until `reopen`.
        self.phase = Phase::Opening {
            since: Instant::now(),
        };
        if let Some(ed) = self.editor.as_mut().filter(|e| !e.loaded) {
            ed.cancel.store(true, Ordering::Relaxed);
            ed._load = Task::ready(());
        }
        cx.notify();
    }

    /// Open the file again after `release_file`, paused where it was. Does
    /// nothing while the file is open.
    pub fn reopen(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.clip.as_ref().map(|c| c.path.clone()) else {
            return;
        };
        if self.decoder.is_some() {
            return;
        }
        let decoder = Decoder::open(path.clone(), self.picture_px, self.generation);
        if !self.position.is_zero() {
            self.generation += 1;
            decoder.seek(self.position, self.generation);
        }
        self.decoder = Some(decoder);
        self.phase = Phase::Opening {
            since: Instant::now(),
        };
        self.seeking = true;
        if let Some(facts) = (self.editor.as_ref())
            .filter(|e| !e.loaded)
            .map(|e| !matches!(e.facts, Load::Ready(_)))
        {
            let (cancel, load) = self.loader(&path, facts, cx);
            if let Some(ed) = self.editor.as_mut() {
                ed.cancel = cancel;
                ed._load = load;
            }
        }
        self.start_audio();
        cx.notify();
    }

    /// Start the loader task of a clip. Without `with_facts` it leaves the
    /// audio facts, and the mix that hangs on them, alone.
    fn loader(
        &self,
        path: &std::path::Path,
        with_facts: bool,
        cx: &mut Context<Self>,
    ) -> (Arc<AtomicBool>, Task<()>) {
        let meta = std::fs::metadata(path).ok();
        let clip = Clip {
            path: path.to_path_buf(),
            title: String::new(),
            bytes: meta.as_ref().map_or(0, |m| m.len()),
            modified: meta
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH),
        };
        let outs = crate::thumbs::strip_paths(&self.cache_dir, &clip, size::STRIP_COUNT);
        let cancel = Arc::new(AtomicBool::new(false));
        // FFmpeg runs on the background executor: audio facts, the strip
        // frames, then the waveform. A new clip drops this task with the
        // old editor, so a result never reaches the wrong editor.
        let load = {
            let (path, cancel) = (path.to_path_buf(), cancel.clone());
            cx.spawn(async move |this, cx| {
                let bg = cx.background_executor().clone();
                if with_facts {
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
                }
                let (p, c) = (path.clone(), cancel.clone());
                let frames = bg
                    .spawn(async move {
                        let mut frames = Vec::new();
                        let _ = media::strip(&p, &outs, size::STRIP_PX, &c, &mut |n, r| {
                            frames.push((n, r.map_err(|e| e.0)));
                        });
                        frames
                    })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        for (n, r) in frames {
                            this.on_loaded(Loaded::Strip(n, r), cx);
                        }
                    })
                    .is_err()
                {
                    return;
                }
                let wave = bg
                    .spawn(async move { timeline::peaks(&path, timeline::WAVE_BARS, &cancel) })
                    .await;
                let _ = this.update(cx, |this, cx| this.on_loaded(Loaded::Wave(wave), cx));
            })
        };
        (cancel, load)
    }

    fn new_editor(&self, path: &std::path::Path, cx: &mut Context<Self>) -> Editor {
        let (cancel, load) = self.loader(path, true, cx);
        Editor {
            bytes: std::fs::metadata(path).map_or(0, |m| m.len()),
            facts: Load::Loading,
            strip: vec![None; size::STRIP_COUNT],
            wave: Vec::new(),
            trim: None,
            undo: Vec::new(),
            redo: Vec::new(),
            mix: Vec::new(),
            sliders: Vec::new(),
            drag: None,
            drag_from: None,
            grab: 0.0,
            press: 0.0,
            effects: nyxov_core::effects::VideoEffects::default(),
            selected_censor: None,
            crop_editing: false,
            effects_drag: None,
            censor_hex_input: None,
            censor_hex_sub: None,
            cancel,
            loaded: false,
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
                        let (SliderEvent::Change(v) | SliderEvent::Release(v)) = ev;
                        // Near the 100 % tick the level snaps to it.
                        let percent = snap_percent(v.start());
                        if let SliderEvent::Release(_) = ev {
                            if percent != v.start() {
                                this.snap = Some(ix);
                            }
                            cx.emit(StageEvent::TrackGain {
                                title: title.clone(),
                                percent: percent.round() as u16,
                            });
                        }
                        this.set_gain(ix, percent / 100.0, cx);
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
            Loaded::Wave(wave) => {
                ed.wave = wave;
                ed.loaded = true;
            }
        }
        cx.notify();
    }

    /// Close the clip (it left the library or the editor).
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.close_decoder();
        self.clip = None;
        self.editor = None;
        // The strip leaves without a hover-out event.
        self.handle_hover = None;
        self.segment_hover = None;
        self.scrub_hover = None;
        self.phase = Phase::Empty;
        self.modal = None;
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
        self.current = None;
        self.next = None;
        self.screen.borrow_mut().retire();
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
            (true, Some((wall, media))) => {
                (media + wall.elapsed().mul_f32(self.speed())).min(self.duration())
            }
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
        player.set_speed(self.speed());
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

    /// The range that playback stays in: only a real trim, not the whole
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

    /// Loop inside the kept parts (or the whole clip without a trim).
    pub fn toggle_loop(&mut self, cx: &mut Context<Self>) {
        self.looping = !self.looping;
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
        self.seek_mode(to, false);
        cx.notify();
    }

    pub(super) fn seek_scrub(&mut self, to: Duration, cx: &mut Context<Self>) {
        self.seek_mode(to, true);
        cx.notify();
    }

    fn seek_to(&mut self, to: Duration) {
        self.seek_mode(to, false);
    }

    fn seek_mode(&mut self, to: Duration, scrub: bool) {
        let Some(decoder) = &self.decoder else {
            return;
        };
        let to = to.min(self.duration());
        self.generation += 1;
        if scrub {
            decoder.seek_scrub(to, self.generation);
        } else {
            decoder.seek(to, self.generation);
        }
        if let Some(audio) = &self.audio {
            audio.seek(to);
        }
        self.seeking = true;
        self.ended = false;
        self.position = to;
        if self.playing {
            self.clock = Some((Instant::now(), to));
        }
        self.next = None;
    }

    /// Change the trim with `f`, kept for Undo when it changed something.
    fn edit_trim(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Trim) -> bool) {
        if self.clip_job().is_some() {
            return;
        }
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let Some(before) = ed.trim.clone() else {
            return;
        };
        let trim = ed.trim.as_mut().expect("checked above");
        if f(trim) && *trim != before {
            ed.undo.push(before);
            ed.redo.clear();
            self.segment_hover = None;
            cx.notify();
        }
    }

    /// The I key: In at the playhead.
    pub fn mark_in(&mut self, cx: &mut Context<Self>) {
        let now = self.media_now();
        self.edit_trim(cx, |t| {
            t.mark_in(now);
            true
        });
    }

    /// The O key: Out at the playhead.
    pub fn mark_out(&mut self, cx: &mut Context<Self>) {
        let now = self.media_now();
        self.edit_trim(cx, |t| {
            t.mark_out(now);
            true
        });
    }

    /// Split the kept segment at the current playhead into two segments.
    pub fn split_at_playhead(&mut self, cx: &mut Context<Self>) {
        let now = self.media_now();
        self.edit_trim(cx, |t| t.split_at(now));
    }

    /// Remove kept segment `ix` when 2+ segments exist.
    pub fn remove_trim_segment(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.edit_trim(cx, |t| t.remove_segment(ix));
    }

    /// Reset: one part over the whole clip.
    pub fn reset_trim(&mut self, cx: &mut Context<Self>) {
        self.edit_trim(cx, |t| {
            t.reset();
            true
        });
    }

    /// Step the trim back (`redo` false) or forward through its history.
    pub fn undo_trim(&mut self, redo: bool, cx: &mut Context<Self>) {
        if self.clip_job().is_some() {
            return;
        }
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let (from, to) = if redo {
            (&mut ed.redo, &mut ed.undo)
        } else {
            (&mut ed.undo, &mut ed.redo)
        };
        if let (Some(prev), Some(now)) = (from.pop(), ed.trim.take()) {
            to.push(now);
            ed.trim = Some(prev);
            self.segment_hover = None;
            cx.notify();
        }
    }

    /// Cycle the format of Save & Share: MKV, MP4, WebM (Shift+F).
    pub fn toggle_format(&mut self, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        let next = match self.share.format {
            Format::Mkv => Format::Mp4,
            Format::Mp4 => Format::WebM,
            Format::WebM => Format::Mkv,
        };
        self.set_format(next, cx);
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

    /// Put the slider of track `ix` and its level at 100 % (double click).
    fn snap_to_unity(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(slider) = self.editor.as_ref().and_then(|e| e.sliders.get(ix)) {
            slider.update(cx, |s, cx| s.set_value(100.0, window, cx));
        }
        self.set_gain(ix, 1.0, cx);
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
            effects_changed: ed.is_some_and(|e| !e.effects.is_empty()),
        }
    }

    /// Why Save (and Replace Original) cannot run now, or `None`.
    pub fn save_block(&self) -> Option<SaveBlock> {
        edit::save_block(self.save_facts())
    }

    /// The clip has cuts, a changed mix, or active video effects.
    fn has_edits(&self) -> bool {
        let f = self.save_facts();
        f.trimmed || f.tracks_changed || f.effects_changed
    }

    /// Why Shrink cannot run now, or `None`.
    pub fn shrink_block(&self) -> Option<&'static str> {
        let facts = self.save_facts();
        if self.phase != Phase::Ready {
            Some(t("The clip is still opening."))
        } else if !self.daemon_running {
            Some(t("Start the daemon to shrink."))
        } else if self.job.is_some() {
            Some(t("Wait until the current save, shrink or upload ends."))
        } else if facts.empty_range {
            Some(SaveBlock::EmptyRange.reason())
        } else {
            None
        }
    }

    /// Escape: close the dialog, else cancel the running job, else hide
    /// the message. False when there was nothing to do, so the app can
    /// leave the clip.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        let done = if self.modal.is_some() {
            self.modal = None;
            true
        } else if self.clip_job().is_some() {
            self.cancel_job(cx);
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
                        // `reopen` found no frame at the old playhead.
                        if matches!(self.phase, Phase::Opening { .. }) && !self.position.is_zero() {
                            self.seek_to(Duration::ZERO);
                        }
                    }
                }
                DecoderEvent::Frame(frame) if frame.generation != self.generation => {}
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
                    } else if self.playing
                        && frame.pts <= self.media_now().saturating_add(EARLY_WAKE)
                    {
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
                // Play stops at the last Out (or loops); in multi-segment
                // mode it skips the gaps.
                if !self.seeking {
                    if range_finished(Some(&range), now) {
                        if self.looping {
                            self.seek_to(range.segments()[0].start);
                        } else {
                            self.position = range.end_max();
                            self.playing = false;
                            self.clock = None;
                        }
                    } else {
                        let next = range.wrap(now);
                        if next != now {
                            self.seek_to(next);
                        }
                    }
                }
            } else if self.ended && self.next.is_none() && now >= self.duration() {
                if self.looping {
                    self.seek_to(Duration::ZERO);
                } else {
                    self.playing = false;
                    self.clock = None;
                }
            }
        }
        if let Some(audio) = &self.audio {
            audio.set_playing(self.playing);
        }
    }

    fn show(&mut self, frame: VideoFrame) {
        if self.current.replace(frame).is_some() && !self.current_drawn.get() {
            let mut stats = self.stats.get();
            stats.dropped += 1;
            self.stats.set(stats);
        }
        self.current_drawn.set(false);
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

    /// Wake slightly before a frame's PTS and pick frames within this lead so
    /// main-thread wake jitter still lands before the next VSync.
    fn frame_due(&self) -> Option<Duration> {
        if !self.playing || self.seeking {
            return None;
        }
        let next = self.next.as_ref()?;
        Some(
            next.pts
                .saturating_sub(self.media_now().saturating_add(EARLY_WAKE))
                .div_f32(self.speed()),
        )
    }

    /// Take decoder events, free old images, size the decoder, count the
    /// bench.
    fn pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.advance();
        self.release(window);
        self.fit_decoder(window);
        self.bench_tick(cx);
    }

    /// While the clip plays, opens or seeks: tick when the next video frame
    /// is due, or on the next display frame. One tick waits at a time; a
    /// newer timer replaces (cancels) the older one.
    fn schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let live = self.playing
            || self.seeking
            || matches!(self.phase, Phase::Opening { .. })
            || !self.screen.borrow().retired.is_empty();
        if self.decoder.is_none() || !live || self.tick_queued {
            return;
        }
        match self.frame_due() {
            Some(wait) if !wait.is_zero() => {
                self.wake = Some(cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update_in(cx, |s, window, cx| s.tick(window, cx));
                }));
            }
            _ => {
                self.wake = None;
                self.tick_queued = true;
                let this = cx.entity().downgrade();
                window.on_next_frame(move |window, cx| {
                    let _ = this.update(cx, |s, cx| s.tick(window, cx));
                });
            }
        }
    }

    /// One playback step, outside drawing. It notifies only the live views
    /// that changed, so the rest of the stage is drawn from the last frame;
    /// the whole stage only when the step changed what it shows.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tick_queued = false;
        let (coarse, position, censor_sig) =
            (self.coarse(), self.position, self.active_censor_signature());
        self.pump(window, cx);
        if self.coarse() != coarse || self.active_censor_signature() != censor_sig {
            cx.notify();
        } else {
            let moved = self.position != position;
            let shown = self.current.is_some() && !self.current_drawn.get();
            for (view, part) in self.live.iter().zip(LivePart::ALL) {
                let changed = if part == LivePart::Picture {
                    shown
                } else {
                    moved
                };
                if changed {
                    view.update(cx, |_, cx| cx.notify());
                }
            }
        }
        self.schedule(window, cx);
    }

    /// The state a tick changes that the stage shows outside the live views.
    fn coarse(&self) -> (Phase, bool, bool, bool, bool, Duration, bool) {
        (
            self.phase.clone(),
            self.opening_long(),
            self.playing,
            self.seeking,
            self.ended,
            self.duration(),
            self.can_split(),
        )
    }

    fn opening_long(&self) -> bool {
        matches!(self.phase, Phase::Opening { since } if since.elapsed() >= PROGRESS_DELAY)
    }

    /// Split works here: the playhead is inside a kept part with room.
    fn can_split(&self) -> bool {
        self.phase == Phase::Ready
            && self.clip_job().is_none()
            && !self.fullscreen
            && self
                .editor
                .as_ref()
                .and_then(|e| e.trim.as_ref())
                .is_some_and(|t| t.can_split_at(self.position))
    }

    /// Remove textures two ticks after they left the screen, so a frame in
    /// flight never loses its texture.
    fn release(&mut self, window: &mut Window) {
        let mut screen = self.screen.borrow_mut();
        for entry in &mut screen.retired {
            entry.1 += 1;
        }
        let (old, keep): (Vec<_>, Vec<_>) = screen.retired.drain(..).partition(|(_, age)| *age > 2);
        screen.retired = keep;
        for (texture, _) in old {
            match texture {
                Retired::Bgra(texture) => window.remove_dynamic_texture(texture),
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                Retired::Gpu(_) => {}
            }
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        screen.drop_lost();
    }

    fn bench_tick(&mut self, cx: &mut Context<Self>) {
        let Some(bench) = &mut self.bench else {
            return;
        };
        if let Phase::Failed(err) = &self.phase {
            eprintln!("bench: failed: {err}");
            self.bench = None;
            cx.quit();
            return;
        }
        if self.phase != Phase::Ready {
            return;
        }
        let Some((start, cpu0, vsync0)) = bench.started else {
            bench.started = Some((
                Instant::now(),
                cpu_seconds(),
                nyxov_core::logger::extra_trace_hits(),
            ));
            self.stats.set(PlayStats::default());
            return;
        };
        let wall = start.elapsed();
        if wall < bench.length && self.playing {
            return;
        }
        let cpu = cpu_seconds() - cpu0;
        let vsync_fallbacks = nyxov_core::logger::extra_trace_hits().saturating_sub(vsync0);
        let secs = wall.as_secs_f64();
        let stats = self.stats.get();
        let fps = stats.presented as f64 / secs;
        let decoder = self
            .info
            .and_then(|i| i.hw)
            .map_or("CPU", media::HwDecode::label);
        let (w, h) = self
            .current
            .as_ref()
            .map_or((0, 0), |f| (f.picture.width, f.picture.height));
        println!(
            "bench: {secs:.1} s, presented {} ({fps:.1} fps), dropped {}, cpu {:.1} % of one core, \
             decoder {decoder}, picture {w}x{h}, vsync_fallbacks {vsync_fallbacks}",
            stats.presented,
            stats.dropped,
            cpu / secs * 100.0
        );
        self.bench = None;
        cx.quit();
    }

    /// Exact 16:9 height for the editor's left column, so tall windows do not
    /// waste vertical space on letterbox bars above and below a 16:9 clip.
    fn picture_max_16_9(window: &Window) -> Pixels {
        let rem = window.rem_size().as_f32();
        let col_w = (window.viewport_size().width.as_f32() - INSPECTOR_W.0 * rem).max(320.0);
        gpui_kit::px(col_w * 9.0 / 16.0)
    }

    fn render_picture(
        &self,
        max_h: Option<Pixels>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let opening_long = self.opening_long();
        let bounds = self.picture_bounds.clone();
        div()
            .id("stage-picture")
            .flex_1()
            .min_h_0()
            .when_some(max_h, |el, h| el.max_h(h))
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
            .child(self.live_view(LivePart::Picture))
            .when(!self.fullscreen, |el| {
                el.child(self.render_picture_effects(look, cx))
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
            // inspector.
            .children(self.render_snack(look, cx))
    }

    /// The clip cannot play: say why.
    fn render_failure(&self, msg: &str, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self
            .clip
            .as_ref()
            .map_or_else(String::new, |c| c.title.to_string());
        div()
            .flex_1()
            .min_h_0()
            .relative()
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
            .children(self.render_snack(look, cx))
    }

    /// The fraction of the scrubber under `x`, clamped.
    fn scrub_fraction(&self, x: Pixels) -> f32 {
        let b = self.scrub_bounds.get();
        let w = b.size.width.as_f32();
        if w <= 0.0 {
            return 0.0;
        }
        ((x - b.origin.x).as_f32() / w).clamp(0.0, 1.0)
    }

    fn scrub_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let at = self.scrub_fraction(x);
        self.scrub_hover = Some(at);
        let to = self.duration().mul_f32(at);
        if to.abs_diff(self.position) >= Duration::from_millis(16) {
            self.seek_scrub(to, cx);
        } else {
            cx.notify();
        }
    }

    /// The thin accent bar under the picture: a press or a drag seeks; the
    /// time under the pointer floats over it.
    fn render_scrubber(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.phase == Phase::Ready;
        let bounds = self.scrub_bounds.clone();
        let scrubbing = self.scrubbing;
        let this = cx.entity().downgrade();
        div()
            .id("scrubber")
            .flex_shrink_0()
            .h(SCRUB_HIT)
            .mx(space::MD)
            .relative()
            .flex()
            .items_center()
            .when(ready, |el| {
                el.cursor_pointer()
                    .on_hover(cx.listener(|this, on: &bool, _, cx| {
                        if !*on && this.scrub_hover.take().is_some() {
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            this.scrubbing = true;
                            this.scrub_to(ev.position.x, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        // A drag is handled by the window listener below.
                        if !this.scrubbing {
                            this.scrub_hover = Some(this.scrub_fraction(ev.position.x));
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if this.scrubbing {
                                this.scrubbing = false;
                                this.seek(this.position, cx);
                            }
                        }),
                    )
            })
            .child(
                canvas(
                    move |b, _, _| bounds.set(b),
                    move |_, _, window, _| {
                        // While scrubbing, the window gets the pointer, so the
                        // drag goes on outside the thin bar (as in the timeline).
                        if !scrubbing {
                            return;
                        }
                        let moved = this.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                            if !phase.bubble() {
                                return;
                            }
                            let _ = moved.update(cx, |s, cx| {
                                if ev.pressed_button == Some(MouseButton::Left) {
                                    s.scrub_to(ev.position.x, cx);
                                } else {
                                    // The release happened outside the window.
                                    s.scrubbing = false;
                                    s.scrub_hover = None;
                                    s.seek(s.position, cx);
                                }
                            });
                        });
                        let released = this.clone();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase.bubble() {
                                let _ = released.update(cx, |s, cx| {
                                    if s.scrubbing {
                                        s.scrubbing = false;
                                        // The release may be off the bar: drop the
                                        // time tip; a move over the bar shows it again.
                                        s.scrub_hover = None;
                                        s.seek(s.position, cx);
                                    }
                                });
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .w_full()
                    .h(SCRUB_BAR)
                    .rounded_full()
                    .bg(look.c(|p| p.border)),
            )
            .child(self.live_view(LivePart::Scrubber))
    }

    /// Over the scrubber: the played part, the thumb and the time tip.
    fn render_scrub_live(&self, look: &Look) -> AnyElement {
        let ready = self.phase == Phase::Ready;
        let duration = self.duration();
        let played = edit::fraction(self.position, duration);
        let tip = if self.scrubbing {
            Some(played)
        } else {
            self.scrub_hover
        };
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .child(
                div().relative().w_full().h(SCRUB_BAR).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(relative(played))
                        .rounded_full()
                        .bg(look.accent()),
                ),
            )
            .when(ready, |el| {
                el.child(
                    div()
                        .absolute()
                        .left(relative(played))
                        .ml(SCRUB_THUMB_SHIFT)
                        .size(SCRUB_THUMB)
                        .rounded_full()
                        .bg(look.accent()),
                )
            })
            .when_some(tip.filter(|_| ready), |el, at| {
                el.child(
                    div()
                        .id("scrub-tip")
                        .absolute()
                        .bottom(SCRUB_HIT)
                        .left(relative(at))
                        .child(
                            div()
                                .relative()
                                .left(SCRUB_TIP_SHIFT)
                                .px(space::XS)
                                .rounded(size::RADIUS)
                                .bg(look.c(|p| p.panel))
                                .border_1()
                                .border_color(look.c(|p| p.border))
                                .font_features(crate::fonts::tnum())
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text))
                                .whitespace_nowrap()
                                .child(format_timecode(duration.mul_f32(at))),
                        ),
                )
            })
            .into_any_element()
    }

    /// Play, the timecode, the trim tools, the preview volume and full
    /// screen.
    fn render_transport(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let duration = self.duration();
        let ready = self.phase == Phase::Ready;
        let (icon, label) = if self.playing {
            (IconName::Pause, t("Pause (Space)"))
        } else {
            (IconName::Play, t("Play (Space)"))
        };
        let trim = self.trim();
        let busy = self.clip_job().is_some();
        let editable = ready && !busy && trim.is_some() && !self.fullscreen;
        let can_split = self.can_split();
        let (can_undo, can_redo) = self
            .editor
            .as_ref()
            .map_or((false, false), |e| (!e.undo.is_empty(), !e.redo.is_empty()));
        let modified = trim.as_ref().is_some_and(|t| !t.is_full());
        let tool = |id: &'static str| Button::new(id).ghost().small();
        let divider = || {
            div()
                .w(size::HAIRLINE)
                .h(space::LG)
                .bg(look.c(|p| p.border))
        };
        h_flex()
            .id("transport")
            .flex_shrink_0()
            .h(size::BAR)
            .px(space::MD)
            .gap(space::XS)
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
                    .mr(space::SM)
                    .font_features(crate::fonts::tnum())
                    .text_size(text::BODY)
                    .child(self.live_view(LivePart::Time))
                    .child(
                        div()
                            .text_color(look.c(|p| p.text_muted))
                            .child(format!(" / {}", format_timecode(duration))),
                    ),
            )
            .when(!self.fullscreen, |el| {
                el.child(divider())
                    .child(
                        tool("split-trim")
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
                    .child(
                        tool("undo")
                            .icon(Icon::new(Lucide::Undo2))
                            .tooltip(t("Undo"))
                            .disabled(!editable || !can_undo)
                            .on_click(cx.listener(|this, _, _, cx| this.undo_trim(false, cx))),
                    )
                    .child(
                        tool("redo")
                            .icon(Icon::new(Lucide::Redo2))
                            .tooltip(t("Redo"))
                            .disabled(!editable || !can_redo)
                            .on_click(cx.listener(|this, _, _, cx| this.undo_trim(true, cx))),
                    )
                    .child(
                        tool("mark-in")
                            .icon(Icon::new(IconName::ArrowLeft))
                            .label(t("In"))
                            .tooltip(t("Set In at the playhead (I)"))
                            .disabled(!editable)
                            .on_click(cx.listener(|this, _, _, cx| this.mark_in(cx))),
                    )
                    .child(
                        // The arrow follows the label: `Out →`.
                        tool("mark-out")
                            .child(
                                h_flex()
                                    .gap(space::XS)
                                    .child(t("Out"))
                                    .child(Icon::new(IconName::ArrowRight).small()),
                            )
                            .tooltip(t("Set Out at the playhead (O)"))
                            .disabled(!editable)
                            .on_click(cx.listener(|this, _, _, cx| this.mark_out(cx))),
                    )
                    .child(
                        tool("reset-trim")
                            .icon(Icon::new(Lucide::RotateCcw))
                            .tooltip(t("Reset trim to the full clip"))
                            .disabled(!editable || !modified)
                            .on_click(cx.listener(|this, _, _, cx| this.reset_trim(cx))),
                    )
                    .child(
                        tool("loop")
                            .icon(Icon::new(Lucide::Repeat))
                            .tooltip(t("Loop inside the kept parts"))
                            .selected(self.looping)
                            .when(self.looping, |b| b.text_color(look.accent()))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_loop(cx))),
                    )
                    .child(divider())
                    .child(
                        tool("censor-add-btn")
                            .label(t("Censor"))
                            .tooltip(t("Add a censor box at the playhead"))
                            .disabled(!editable)
                            .selected(
                                self.editor
                                    .as_ref()
                                    .is_some_and(|e| !e.effects.censors.is_empty()),
                            )
                            .when(
                                self.editor
                                    .as_ref()
                                    .is_some_and(|e| !e.effects.censors.is_empty()),
                                |b| b.text_color(look.accent()),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.add_censor(cx))),
                    )
                    .child(
                        tool("crop-toggle-btn")
                            .label(t("Crop"))
                            .tooltip(t("Crop or zoom the video"))
                            .disabled(!editable)
                            .selected(self.editor.as_ref().is_some_and(|e| {
                                e.crop_editing || e.effects.crop.is_some_and(|c| !c.is_full_frame())
                            }))
                            .when(
                                self.editor.as_ref().is_some_and(|e| {
                                    e.crop_editing
                                        || e.effects.crop.is_some_and(|c| !c.is_full_frame())
                                }),
                                |b| b.text_color(look.accent()),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_crop_editing(cx))),
                    )
                    .child(self.render_speed_control(look, cx))
            })
            .child(div().flex_1())
            .child(self.render_volume(look, cx))
            .child(self.render_fullscreen_button(cx))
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
        v_flex()
            .id("fullscreen-controls")
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .bg(look.c(|p| p.panel))
            .child(self.render_scrubber(look, cx))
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
                            .text_color(look.c(|p| p.text))
                            .disabled(self.muted)
                            .accessibility_label(t("Volume")),
                    ),
                )
            })
            .text_color(look.c(|p| p.text_muted))
    }
}

/// A track level (percent) near the 100 % tick snaps to it.
fn snap_percent(percent: f32) -> f32 {
    if (percent - 100.0).abs() <= 4.0 {
        100.0
    } else {
        percent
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

#[cfg(windows)]
fn cpu_seconds() -> f64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the pseudo handle of this process and four FILETIMEs we own.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    }
    .is_err()
    {
        return 0.0;
    }
    // 100 ns units.
    let t = |f: FILETIME| {
        ((u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)) as f64 / 1e7
    };
    t(kernel) + t(user)
}

/// A part of the stage that changes on each video frame. It reads the
/// stage and draws again alone when the stage ticks (see `Stage::tick`).
#[derive(Clone, Copy, PartialEq)]
enum LivePart {
    Picture,
    Scrubber,
    Time,
    StripPlayhead,
    RulerPlayhead,
}

impl LivePart {
    const ALL: [Self; 5] = [
        Self::Picture,
        Self::Scrubber,
        Self::Time,
        Self::StripPlayhead,
        Self::RulerPlayhead,
    ];
}

/// One GPU texture that shows the video. Each new picture is written into
/// it in place (no new image and atlas tile per frame). The upload runs
/// while the picture view paints, so it does not redraw the whole window.
/// On Linux a CUDA picture goes into its own texture on the GPU (`gpu`).
#[derive(Default)]
struct Screen {
    texture: Option<(DynamicTexture, Size<DevicePixels>)>,
    /// The picture in the texture.
    shown: Option<Arc<Picture>>,
    /// Old textures and their age in ticks, removed after they left the
    /// screen.
    retired: Vec<(Retired, u8)>,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    gpu: Option<crate::video_gpu::Target>,
}

/// A texture that left the screen.
enum Retired {
    Bgra(DynamicTexture),
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    Gpu(Box<crate::video_gpu::Target>),
}

impl Screen {
    fn retire(&mut self) {
        if let Some((texture, _)) = self.texture.take() {
            self.retired.push((Retired::Bgra(texture), 0));
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        if let Some(target) = self.gpu.take() {
            self.retired.push((Retired::Gpu(Box::new(target)), 0));
        }
        self.shown = None;
    }

    /// Drop GPU targets of a lost device at once: they hold the device.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn drop_lost(&mut self) {
        if self.gpu.as_ref().is_some_and(|t| t.lost()) {
            self.gpu = None;
            self.shown = None;
        }
        self.retired
            .retain(|(t, _)| !matches!(t, Retired::Gpu(t) if t.lost()));
    }

    fn paint(
        &mut self,
        picture: &Arc<Picture>,
        bounds: Bounds<Pixels>,
        crop: Option<nyxov_core::effects::CropRect>,
        window: &mut Window,
    ) {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        self.drop_lost();
        match &picture.data {
            PictureData::Bgra(bgra) => {
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                if self.gpu.is_some() {
                    self.retire();
                }
                self.paint_bgra(picture, bgra, bounds, crop, window);
            }
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            PictureData::Gpu(frame) => {
                if crate::video_gpu::enabled() {
                    match self.paint_gpu(picture, frame, bounds, crop, window) {
                        Ok(()) => return,
                        Err(e) => {
                            crate::video_gpu::disable(&e);
                            self.retire();
                        }
                    }
                }
                match frame.download() {
                    Ok(bgra) => self.paint_bgra(picture, &bgra, bounds, crop, window),
                    Err(e) => log::warn!("video frame download failed: {}", e.0),
                }
            }
        }
    }

    /// Show a GPU picture without a copy through memory.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn paint_gpu(
        &mut self,
        picture: &Arc<Picture>,
        frame: &crate::video_gpu::GpuFrame,
        bounds: Bounds<Pixels>,
        crop: Option<nyxov_core::effects::CropRect>,
        window: &mut Window,
    ) -> Result<(), String> {
        if !self.gpu.as_ref().is_some_and(|t| t.fits(frame)) {
            self.retire();
            self.gpu = Some(crate::video_gpu::Target::new(frame)?);
        }
        let target = self.gpu.as_mut().expect("target set above");
        if !self.shown.as_ref().is_some_and(|p| Arc::ptr_eq(p, picture)) {
            target.show(frame, window)?;
            self.shown = Some(picture.clone());
        }
        match crop.filter(|c| !c.is_full_frame()) {
            Some(c) => {
                let sz = target.size();
                let fit = effects::fitted_video_bounds(
                    bounds,
                    sz.width.0.max(1) as u32,
                    sz.height.0.max(1) as u32,
                    Some(c),
                );
                let cw = c.w.clamp(0.05, 1.0);
                let ch = c.h.clamp(0.05, 1.0);
                let expanded = Bounds {
                    origin: Point {
                        x: fit.origin.x - fit.size.width * (c.x / cw),
                        y: fit.origin.y - fit.size.height * (c.y / ch),
                    },
                    size: Size {
                        width: fit.size.width / cw,
                        height: fit.size.height / ch,
                    },
                };
                window.with_content_mask(Some(gpui_kit::ContentMask { bounds: fit }), |window| {
                    target.paint(window, expanded)
                })
            }
            None => {
                let fit = ObjectFit::Contain.get_bounds(bounds, target.size());
                target.paint(window, fit)
            }
        }
    }

    fn paint_bgra(
        &mut self,
        picture: &Arc<Picture>,
        bgra: &[u8],
        bounds: Bounds<Pixels>,
        crop: Option<nyxov_core::effects::CropRect>,
        window: &mut Window,
    ) {
        let size = Size {
            width: DevicePixels(picture.width as i32),
            height: DevicePixels(picture.height as i32),
        };
        let row = picture.width * 4;
        if self.texture.is_some_and(|(_, s)| s != size) {
            self.retire();
        }
        let texture = match self.texture {
            Some((texture, _)) => {
                if !self.shown.as_ref().is_some_and(|p| Arc::ptr_eq(p, picture)) {
                    let all = Bounds {
                        origin: Point::default(),
                        size,
                    };
                    match window.update_dynamic_texture(texture, all, bgra, row) {
                        Ok(()) => self.shown = Some(picture.clone()),
                        Err(e) => log::warn!("video texture update failed: {e:#}"),
                    }
                }
                texture
            }
            None => match window.create_dynamic_texture(size, bgra, row) {
                Ok(texture) => {
                    self.texture = Some((texture, size));
                    self.shown = Some(picture.clone());
                    texture
                }
                Err(e) => {
                    log::warn!("video texture failed: {e:#}");
                    return;
                }
            },
        };
        match crop.filter(|c| !c.is_full_frame()) {
            Some(c) => {
                let fit =
                    effects::fitted_video_bounds(bounds, picture.width, picture.height, Some(c));
                let cw = c.w.clamp(0.05, 1.0);
                let ch = c.h.clamp(0.05, 1.0);
                let expanded = Bounds {
                    origin: Point {
                        x: fit.origin.x - fit.size.width * (c.x / cw),
                        y: fit.origin.y - fit.size.height * (c.y / ch),
                    },
                    size: Size {
                        width: fit.size.width / cw,
                        height: fit.size.height / ch,
                    },
                };
                window.with_content_mask(Some(gpui_kit::ContentMask { bounds: fit }), |window| {
                    if let Err(e) = window.paint_dynamic_texture(expanded, texture) {
                        log::warn!("video texture paint failed: {e:#}");
                    }
                });
            }
            None => {
                let fit = ObjectFit::Contain.get_bounds(bounds, size);
                if let Err(e) = window.paint_dynamic_texture(fit, texture) {
                    log::warn!("video texture paint failed: {e:#}");
                }
            }
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.retire();
        for (texture, _) in self.retired.drain(..) {
            match texture {
                Retired::Bgra(texture) => texture.remove(),
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                Retired::Gpu(_) => {}
            }
        }
    }
}

struct Live {
    stage: WeakEntity<Stage>,
    part: LivePart,
}

impl Render for Live {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = *Look::global(cx);
        match self.stage.upgrade() {
            Some(stage) => stage.read(cx).render_live(self.part, &look),
            None => div().into_any_element(),
        }
    }
}

impl Stage {
    fn live_view(&self, part: LivePart) -> Entity<Live> {
        self.live[part as usize].clone()
    }

    fn render_live(&self, part: LivePart, look: &Look) -> AnyElement {
        let playhead = |id: &'static str| {
            div()
                .absolute()
                .inset_0()
                .child(
                    div()
                        .id(id)
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(edit::fraction(self.position, self.duration())))
                        .w(size::STRIP_PLAYHEAD_W)
                        .bg(look.accent()),
                )
                .into_any_element()
        };
        match part {
            LivePart::Picture => match &self.current {
                Some(frame) => {
                    if !self.current_drawn.replace(true) {
                        let mut stats = self.stats.get();
                        stats.presented += 1;
                        self.stats.set(stats);
                    }
                    let picture = frame.picture.clone();
                    let screen = self.screen.clone();
                    let crop = self.preview_crop();
                    canvas(
                        |_, _, _| (),
                        move |bounds, (), window, _| {
                            screen.borrow_mut().paint(&picture, bounds, crop, window);
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full()
                    .into_any_element()
                }
                None => div().absolute().into_any_element(),
            },
            LivePart::Scrubber => self.render_scrub_live(look),
            LivePart::Time => div()
                .text_color(look.c(|p| p.text))
                .child(format_timecode(self.position))
                .into_any_element(),
            LivePart::StripPlayhead => playhead("strip-playhead"),
            LivePart::RulerPlayhead => playhead("playhead"),
        }
    }
}

impl Render for Stage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.live.is_empty() {
            let stage = cx.entity().downgrade();
            self.live = LivePart::ALL
                .map(|part| {
                    let stage = stage.clone();
                    cx.new(|_| Live { stage, part })
                })
                .to_vec();
        }
        self.pump(window, cx);
        self.schedule(window, cx);
        self.ensure_shrink_input(window, cx);
        self.ensure_censor_hex_input(window, cx);
        if let Some(ix) = self.snap.take() {
            self.snap_to_unity(ix, window, cx);
        }
        let look = *Look::global(cx);
        let has_clip = self.clip.is_some();
        let failed = match &self.phase {
            Phase::Failed(msg) => Some(msg.clone()),
            _ => None,
        };
        let fullscreen = self.fullscreen && has_clip;
        let root = h_flex()
            .id("stage")
            .size_full()
            .relative()
            .items_start()
            .bg(look.c(|p| p.canvas));
        if !has_clip {
            return root;
        }
        if fullscreen && failed.is_none() {
            return root
                .on_mouse_move(cx.listener(|this, _, _, cx| this.note_motion(cx)))
                .child(
                    v_flex()
                        .size_full()
                        .relative()
                        .child(self.render_picture(None, &look, cx))
                        .child(self.render_overlay(&look, cx)),
                );
        }
        let max_16_9 = Self::picture_max_16_9(window);
        let main = match failed {
            Some(msg) => v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(self.render_failure(&msg, &look, cx)),
            None => v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(self.render_picture(Some(max_16_9), &look, cx))
                .child(self.render_scrubber(&look, cx))
                .child(self.render_transport(&look, cx))
                .child(self.render_timeline(window, max_16_9, &look, cx)),
        };
        root.child(main)
            .child(
                v_flex()
                    .id("inspector")
                    .flex_shrink_0()
                    .w(INSPECTOR_W)
                    .h_full()
                    .bg(look.c(|p| p.panel))
                    .border_l_1()
                    .border_color(look.c(|p| p.border))
                    .child(self.render_inspector(&look, cx)),
            )
            .children(self.render_modal(&look, cx))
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

    #[test]
    fn track_levels_snap_near_100() {
        assert_eq!(snap_percent(97.0), 100.0);
        assert_eq!(snap_percent(104.0), 100.0);
        assert_eq!(snap_percent(90.0), 90.0);
        assert_eq!(snap_percent(150.0), 150.0);
    }
}
