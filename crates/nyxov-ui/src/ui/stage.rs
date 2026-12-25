//! The editor: one screen. The left column holds the picture, the
//! transport row and the timeline (ruler and filmstrip with the kept parts).
//! The right inspector holds the clip header with its action buttons, the
//! audio tracks and the Save & Share box. Save, Save & Share and Replace
//! Original run as one job at a time.
//!
//! The decoder thread runs ahead into a small queue. On each display frame
//! while the clip plays, `advance` takes the newest frame whose time has
//! come and shows it. A frame that is replaced before it was drawn counts
//! as dropped. With a trim range, playback stops at the last Out, or loops
//! to the first In when Loop is on.

mod dialogs;
mod edits;
mod effects;
mod inspector;
mod jobs;
mod loading;
mod playing;
mod timeline;
mod transport;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use crate::ui::button::Button;
use gpui_kit::TestSupportExt;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::InputState;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AccessibleAction, Animation, AnimationExt, AnyElement, App, AppContext, Bounds, ClickEvent,
    Context, DevicePixels, Div, DynamicTexture, ElementId, Entity, EventEmitter,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Orientation, ParentElement, Pixels, Point, Rems, Render, Role, ScrollHandle,
    SharedString, Size, Stateful, StatefulInteractiveElement, Styled, Subscription, Task,
    WeakEntity, Window, accesskit::ActionData, canvas, div, relative, rems,
};

pub use dialogs::{Links, all_hosts, host_logo, host_note};
use dialogs::{Modal, ShareOpts};
use edits::EditState;
use jobs::Job;
pub use jobs::QuickShare;

use super::SEEK_STEP;
use super::widgets::{
    ClipAction, Eased, Toast, enter_from, focus_ring, glide, message, pick_text, shade_out,
};
use crate::assets::{Lucide, VOLUME_ON, VOLUME_X};
use nyxov_core::effects::{CensorRegion, CropRect};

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
/// A frame this close to its PTS shows now. More than `EARLY_WAKE`: the clock
/// follows the sound, so at the wake it can be a little behind the plan. With
/// the same value the wake came again and again, about 10 times per frame.
const EARLY_SHOW: Duration = Duration::from_millis(3);
/// Pause this long and the decoder, its GPU memory and the audio stream go.
const REST_AFTER: Duration = Duration::from_secs(30);
/// Width of the right inspector. In a window that is wide for the clip it
/// grows to the most.
const INSPECTOR_W: Rems = rems(22.);
const INSPECTOR_MAX_W: Rems = rems(34.);
/// The inspector does not grow into this width of the left column: the
/// transport buttons keep their one line.
const COLUMN_MIN_W: Rems = rems(56.);
/// Height of the scrubber hit area (full screen).
const SCRUB_HIT: Rems = rems(1.);
/// Height of the scrubber bar.
const SCRUB_BAR: Pixels = gpui_kit::px(4.);
/// Size of the scrubber thumb, and its shift to center it on the playhead.
const SCRUB_THUMB: Pixels = gpui_kit::px(12.);
const SCRUB_THUMB_SHIFT: Pixels = gpui_kit::px(-6.);
/// Room for the time at the pointer, which sits in the middle of it.
const TIP_W: Rems = rems(5.);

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
    /// The user picked Streamable without an account: show its setting.
    ConnectStreamable,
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
    Wave(Vec<u8>),
}

/// The edit of the open clip. A new clip gets a new editor, so a clip
/// switch drops the trims without a question.
struct Editor {
    /// File size, for the estimate.
    bytes: u64,
    facts: Load<ClipFacts>,
    strip: Vec<Option<Result<PathBuf, String>>>,
    /// Loudness for the waveform under the pictures; empty until read.
    wave: Rc<[u8]>,
    /// Set when the decoder reports the duration.
    trim: Option<Trim>,
    /// The edit before each change (Undo) and after each undo (Redo).
    undo: Vec<EditState>,
    redo: Vec<EditState>,
    /// The edit at the start of a drag: the whole drag is one Undo step.
    gesture: Option<EditState>,
    mix: Vec<TrackMix>,
    sliders: Vec<Entity<SliderState>>,
    drag: Option<DragMode>,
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
    /// The shape the crop keeps, as width and height. `None` is free.
    crop_shape: Option<(u32, u32)>,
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
    /// 1 after a step to the next clip, -1 after one back, else 0: the new
    /// title comes from that side.
    step: f32,
    /// The crop the picture shows now, on its way to `preview_crop`.
    crop_now: Option<CropRect>,
    /// The height of the row of the censor boxes now, on its way to
    /// `censor_lane_h`.
    lane_now: Pixels,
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
    /// The decoder opens again after a rest: the sound waits for its first
    /// picture (about 0.2 s), or the picture would jump to catch up.
    waking: bool,
    playing: bool,
    /// Play loops inside the kept parts.
    looping: bool,
    /// Wall time and media time at the last play or resync.
    clock: Option<(Instant, Duration)>,
    position: Duration,
    /// The position that the live bars show.
    drawn_position: Duration,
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
    /// Width / height of the clip and whether it has sound, for the layout.
    /// A new clip keeps the old ones until its own are known (`settle`).
    aspect: f32,
    sound: bool,
    /// What the window has around the stage, and the height of the button
    /// row, as last drawn. Neither depends on the shape of the clip.
    chrome: Rc<Cell<Option<Size<Pixels>>>>,
    transport_h: Rc<Cell<Option<Pixels>>>,
    /// The speed menu in the player bar shows.
    speed_open: bool,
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
    /// Fraction of the clip under the pointer on the timeline or the scrubber.
    scrub_hover: Option<f32>,
    scrubbing: bool,
    /// A track slider let go near 100 %: the next render snaps it there.
    snap: Option<usize>,
    job: Option<Job>,
    /// A frame is being saved as a PNG: one at a time.
    saving_frame: bool,
    daemon_running: bool,
    shrink_input: Option<Entity<InputState>>,
    shrink_error: Option<String>,
    snack: Option<Toast>,
    snack_id: u64,
    /// The file the Open action of the toast shows.
    snack_open: Option<PathBuf>,
    /// The copy button shows a check while this matches the copy count.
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
    /// Runs while the clip is paused (see `rest`).
    rest: Option<Task<()>>,
    /// Keeps the file of the clip open, also while the decoder rests: the
    /// daemon does not auto-delete an open file (`cleanup::in_use`).
    #[cfg(target_os = "linux")]
    _held: Option<std::fs::File>,
    /// Sync the censor hex text input value on the next render.
    sync_censor_hex_value: bool,
    /// The scroll position of the inspector.
    panel_scroll: ScrollHandle,
    /// Put the track sliders on their levels on the next render.
    sync_sliders: bool,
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
            step: 0.0,
            crop_now: None,
            lane_now: Pixels::ZERO,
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
            waking: false,
            playing: false,
            looping: false,
            clock: None,
            position: Duration::ZERO,
            drawn_position: Duration::ZERO,
            ended: false,
            current: None,
            current_drawn: Cell::new(false),
            next: None,
            screen: Rc::default(),
            stats: Cell::default(),
            picture_bounds: Rc::default(),
            picture_px: (0, 0),
            aspect: 16.0 / 9.0,
            sound: true,
            chrome: Rc::default(),
            transport_h: Rc::default(),
            speed_open: false,
            bench: None,
            cache_dir,
            socket,
            editor: None,
            two_pass: true,
            strip_bounds: Rc::default(),
            handle_hover: None,
            segment_hover: None,
            scrub_bounds: Rc::default(),
            scrub_hover: None,
            scrubbing: false,
            snap: None,
            job: None,
            saving_frame: false,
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
            rest: None,
            #[cfg(target_os = "linux")]
            _held: None,
            sync_censor_hex_value: false,
            panel_scroll: ScrollHandle::new(),
            sync_sliders: false,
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
        self.scrub_hover = None;
        self.scrubbing = false;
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
            self.scrub_hover = None;
            // The bar that waits for the mouse button to go up is gone.
            self.scrubbing = false;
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

    /// The mix of the track `title` in a newly opened clip.
    fn default_mix(&self, title: &str) -> TrackMix {
        TrackMix {
            muted: self.is_default_muted(title),
            gain: self.default_gain(title),
        }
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

    /// The video effects of the edit.
    pub fn effects(&self) -> Option<&nyxov_core::effects::VideoEffects> {
        self.editor.as_ref().map(|e| &e.effects)
    }

    /// The loudness of the clip over its length, once it is known.
    pub fn waveform(&self) -> &[u8] {
        self.editor.as_ref().map_or(&[], |e| &e.wave)
    }

    /// Mute and level of each audio track.
    pub fn mix(&self) -> &[TrackMix] {
        self.editor.as_ref().map_or(&[], |e| &e.mix)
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
            self.end_crop_editing(cx)
        };
        cx.notify();
        done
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

    /// Fix the shape of the layout for the open clip once the decoder and the
    /// audio facts are known: both at once, so it moves once at most.
    fn settle(&mut self) {
        let sound = match self.editor.as_ref().map(|e| &e.facts) {
            Some(Load::Ready(facts)) => !facts.audio.is_empty(),
            Some(Load::Failed(_)) => false,
            _ => return,
        };
        if let Some(info) = self.info.filter(|i| i.width > 0 && i.height > 0) {
            self.aspect = info.width as f32 / info.height as f32;
            self.sound = sound;
        }
    }

    /// The width of the inspector and the height of the waveform now.
    fn shares(&self, window: &Window) -> (Pixels, Pixels) {
        let rem = window.rem_size();
        let chrome = self.chrome.get().unwrap_or(Size {
            width: Pixels::ZERO,
            height: size::TOP_BAR.to_pixels(rem) + size::HAIRLINE,
        });
        let transport =
            (self.transport_h.get()).unwrap_or(size::BAR.to_pixels(rem)) + self.lane_now;
        share_room(window.viewport_size() - chrome, transport, self.aspect, rem)
    }

    /// The crop of the picture and the room for the censor boxes glide to a
    /// new value. While the pointer drags, the crop follows at once.
    fn glide_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let seq = self.editor_seq as usize;
        let held = (self.editor.as_ref()).is_some_and(|e| e.effects_drag.is_some());
        let to = self.preview_crop().unwrap_or(CropRect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        });
        let at = glide(
            ("crop-now", seq),
            &[to.x, to.y, to.w, to.h],
            held,
            window,
            cx,
        );
        self.crop_now = Some(CropRect {
            x: at[0],
            y: at[1],
            w: at[2],
            h: at[3],
        })
        .filter(|c| !c.is_full_frame());
        let lane = f32::from(self.censor_lane_h(window.rem_size()));
        self.lane_now = gpui_kit::px(glide(("lane-now", seq), &[lane], false, window, cx)[0]);
    }

    /// The app stepped to the clip next to the last one.
    pub fn stepped(&mut self, next: bool) {
        self.step = if next { 1.0 } else { -1.0 };
    }

    /// Text of the new clip comes from the side of the step.
    fn step_in<E>(&self, el: E, id: &'static str, cx: &App) -> AnyElement
    where
        E: IntoElement + Styled + 'static,
    {
        if self.step == 0.0 {
            return el.into_any_element();
        }
        let from = gpui_kit::point(size::STEP_SHIFT * self.step, gpui_kit::px(0.));
        enter_from(el, (id, self.editor_seq as usize), from, cx.reduce_motion())
    }

    /// Keep what `read` measures in `cell`, and draw again when it changed.
    fn measure<T: Copy + PartialEq + 'static>(
        &self,
        cell: &Rc<Cell<Option<T>>>,
        read: impl Fn(Size<Pixels>, &Window) -> T + 'static,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (cell, this) = (cell.clone(), cx.entity().downgrade());
        let canvas = canvas(
            move |b, window, cx| {
                let now = Some(read(b.size, window));
                if cell.replace(now) != now {
                    let this = this.clone();
                    cx.defer(move |cx| {
                        let _ = this.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        );
        canvas
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .into_any_element()
    }

    /// The picture sits in the middle of all the room above the controls.
    fn render_picture(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let opening_long = self.opening_long();
        let bounds = self.picture_bounds.clone();
        // What the clip leaves free looks like the page, not like a bar. Only
        // full screen is black.
        let (free, mark) = if self.fullscreen {
            (look.c(|p| p.stage), look.c(|p| p.on_stage))
        } else {
            (look.c(|p| p.canvas), look.c(|p| p.text))
        };
        div()
            .id("stage-picture")
            .flex_1()
            .min_h_0()
            .relative()
            .bg(free)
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
            // The first picture fades in: a cover over it fades out.
            .child(Eased::new(
                "picture-cover",
                self.current.is_none(),
                move |t| match t {
                    0.0 => div().absolute().into_any_element(),
                    t => div()
                        .absolute()
                        .inset_0()
                        .bg(free.opacity(t))
                        .into_any_element(),
                },
            ))
            .child(self.render_picture_effects(look, cx))
            .when(opening_long, |el| {
                el.child(reveal(
                    div()
                        .id("stage-loading")
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Spinner::new().large().color(mark)),
                    "stage-loading-fade",
                    cx,
                ))
            })
            // The message sits over the picture, so it never covers the
            // inspector.
            .children(self.render_snack(look, cx))
            .test_support()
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
}

/// The width of the inspector and the height of the waveform, so that a clip
/// of `aspect` (width / height) fills the room above the controls in a stage
/// of the size `stage`. `transport` is the height of the button row.
fn share_room(
    stage: Size<Pixels>,
    transport: Pixels,
    aspect: f32,
    rem: Pixels,
) -> (Pixels, Pixels) {
    let px = |r: Rems| r.to_pixels(rem);
    let timeline = size::HAIRLINE + px(size::RULER + space::XXS + size::STRIP + space::MD);
    let room = (stage.height - transport - timeline).max(Pixels::ZERO);
    let least = px(INSPECTOR_W);
    let most = (stage.width - px(COLUMN_MIN_W)).clamp(least, px(INSPECTOR_MAX_W));
    let panel = (stage.width - room * aspect).clamp(least, most);
    let picture = (stage.width - panel) / aspect;
    let wave = px(size::WAVE) + (room - picture).max(Pixels::ZERO);
    (panel, wave.min(px(size::WAVE_MAX)))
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
    // A broken file can claim any length.
    let mut minor = 120.0;
    while secs / minor > 40.0 {
        minor *= 2.0;
    }
    (minor * 5.0, minor)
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
    /// The blurred pixels of each blur box on screen, and what they show.
    blurs: Vec<(DynamicTexture, Size<DevicePixels>)>,
    blurred: Option<(Arc<Picture>, Vec<CensorRegion>)>,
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

    /// Paint `picture`; `at` is from `effects::placed`.
    fn paint(
        &mut self,
        picture: &Arc<Picture>,
        at: (Bounds<Pixels>, Bounds<Pixels>),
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
                self.paint_bgra(picture, bgra, at, window);
            }
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            PictureData::Gpu(frame) => {
                if crate::video_gpu::enabled() {
                    match self.paint_gpu(picture, frame, at, window) {
                        Ok(()) => return,
                        Err(e) => {
                            // A frame from before a device reset fails alone.
                            #[cfg(target_os = "windows")]
                            let ours = frame.on_our_device();
                            #[cfg(target_os = "linux")]
                            let ours = true;
                            if ours {
                                crate::video_gpu::disable(&e);
                            }
                            self.retire();
                        }
                    }
                }
                // The picture is in the texture already: no new download.
                if self.texture.is_some()
                    && self.shown.as_ref().is_some_and(|p| Arc::ptr_eq(p, picture))
                {
                    return self.paint_bgra(picture, &[], at, window);
                }
                match frame.download() {
                    Ok(bgra) => self.paint_bgra(picture, &bgra, at, window),
                    Err(e) => log::warn!("video frame download failed: {}", e.0),
                }
            }
        }
    }

    /// Paint the blur boxes over the picture, as an export makes them. They
    /// are made again only for a new picture or a moved box.
    fn paint_blurs(
        &mut self,
        picture: &Arc<Picture>,
        boxes: Vec<CensorRegion>,
        (shown, whole): (Bounds<Pixels>, Bounds<Pixels>),
        window: &mut Window,
    ) {
        if boxes.is_empty() {
            self.blurred = None;
            let old = self.blurs.drain(..);
            self.retired.extend(old.map(|(t, _)| (Retired::Bgra(t), 0)));
            return;
        }
        let same =
            (self.blurred.as_ref()).is_some_and(|(p, b)| Arc::ptr_eq(p, picture) && *b == boxes);
        if !same {
            let copy;
            let pixels: &[u8] = match &picture.data {
                PictureData::Bgra(bgra) => bgra,
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                PictureData::Gpu(frame) => match frame.download() {
                    Ok(bgra) => {
                        copy = bgra;
                        &copy
                    }
                    Err(e) => {
                        log::warn!("blur preview: {}", e.0);
                        return;
                    }
                },
            };
            let frame = (picture.width, picture.height);
            let row = picture.width as usize * 4;
            let mut old = std::mem::take(&mut self.blurs).into_iter();
            for region in &boxes {
                let Some((small, w, h)) = nyxov_encode::blurred_small(pixels, row, frame, region)
                else {
                    continue;
                };
                let size = Size {
                    width: DevicePixels(w as i32),
                    height: DevicePixels(h as i32),
                };
                let all = Bounds {
                    origin: Point::default(),
                    size,
                };
                let texture = match old.next() {
                    Some((t, s)) if s == size => window
                        .update_dynamic_texture(t, all, &small, w * 4)
                        .map(|()| t),
                    other => {
                        self.retired
                            .extend(other.map(|(t, _)| (Retired::Bgra(t), 0)));
                        window.create_dynamic_texture(size, &small, w * 4)
                    }
                };
                match texture {
                    Ok(t) => self.blurs.push((t, size)),
                    Err(e) => log::warn!("blur preview: {e:#}"),
                }
            }
            self.retired.extend(old.map(|(t, _)| (Retired::Bgra(t), 0)));
            self.blurred = Some((picture.clone(), boxes));
        }
        let Some((_, boxes)) = &self.blurred else {
            return;
        };
        window.with_content_mask(Some(gpui_kit::ContentMask { bounds: shown }), |window| {
            for (region, (texture, _)) in boxes.iter().zip(&self.blurs) {
                let at = Bounds {
                    origin: Point {
                        x: whole.origin.x + whole.size.width * region.x,
                        y: whole.origin.y + whole.size.height * region.y,
                    },
                    size: Size {
                        width: whole.size.width * region.w,
                        height: whole.size.height * region.h,
                    },
                };
                if let Err(e) = window.paint_dynamic_texture(at, *texture) {
                    log::warn!("blur preview paint: {e:#}");
                }
            }
        });
    }

    /// Show a GPU picture without a copy through memory.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn paint_gpu(
        &mut self,
        picture: &Arc<Picture>,
        frame: &crate::video_gpu::GpuFrame,
        at: (Bounds<Pixels>, Bounds<Pixels>),
        window: &mut Window,
    ) -> Result<(), String> {
        if !self.gpu.as_ref().is_some_and(|t| t.fits(frame)) {
            self.retire();
            self.gpu = Some(crate::video_gpu::Target::new(frame)?);
        }
        let (shown, whole) = at;
        let target = self.gpu.as_mut().expect("target set above");
        if !self.shown.as_ref().is_some_and(|p| Arc::ptr_eq(p, picture)) {
            target.show(frame, window)?;
            self.shown = Some(picture.clone());
        }
        window.with_content_mask(Some(gpui_kit::ContentMask { bounds: shown }), |window| {
            target.paint(window, whole)
        })
    }

    fn paint_bgra(
        &mut self,
        picture: &Arc<Picture>,
        bgra: &[u8],
        at: (Bounds<Pixels>, Bounds<Pixels>),
        window: &mut Window,
    ) {
        let size = Size {
            width: DevicePixels(picture.width as i32),
            height: DevicePixels(picture.height as i32),
        };
        let (shown, whole) = at;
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
        window.with_content_mask(Some(gpui_kit::ContentMask { bounds: shown }), |window| {
            if let Err(e) = window.paint_dynamic_texture(whole, texture) {
                log::warn!("video texture paint failed: {e:#}");
            }
        });
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.retire();
        let blurs = self.blurs.drain(..);
        self.retired
            .extend(blurs.map(|(t, _)| (Retired::Bgra(t), 0)));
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = *Look::global(cx);
        match self.stage.upgrade() {
            Some(stage) => stage.read(cx).render_live(self.part, &look, window),
            None => div().into_any_element(),
        }
    }
}

impl Stage {
    fn live_view(&self, part: LivePart) -> Entity<Live> {
        self.live[part as usize].clone()
    }

    fn render_live(&self, part: LivePart, look: &Look, window: &Window) -> AnyElement {
        let playhead = |id: &'static str| {
            div().absolute().inset_0().child(
                div()
                    .id(id)
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(edit::fraction(self.position, self.duration())))
                    .w(size::STRIP_PLAYHEAD_W)
                    .bg(look.accent()),
            )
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
                    let crop = self.crop_now;
                    let blurs = self.shown_blurs();
                    let shape = (self.info)
                        .map_or((picture.width, picture.height), |i| (i.width, i.height));
                    canvas(
                        |_, _, _| (),
                        move |bounds, (), window, _| {
                            let at = effects::placed(bounds, shape, crop);
                            let mut screen = screen.borrow_mut();
                            screen.paint(&picture, at, window);
                            screen.paint_blurs(&picture, blurs, at, window);
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full()
                    .into_any_element()
                }
                None => div().absolute().into_any_element(),
            },
            LivePart::Scrubber => self.render_scrub_live(look, window),
            LivePart::Time => div()
                .text_color(look.c(|p| p.text))
                .child(format_timecode(self.position))
                .into_any_element(),
            LivePart::StripPlayhead => playhead("strip-playhead").into_any_element(),
            LivePart::RulerPlayhead => playhead("playhead")
                .children(
                    self.time_tip(self.strip_bounds.get(), look, window)
                        .map(|tip| tip.test_support()),
                )
                .into_any_element(),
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
        self.sync_track_sliders(window, cx);
        self.glide_layout(window, cx);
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
                        .child(self.render_picture(&look, cx))
                        .child(self.render_overlay(&look, cx)),
                )
                .child(shade_out("stage-shade", self.dialog().is_some()))
                .children(self.render_modal(&look, cx));
        }
        let (panel_w, wave_h) = self.shares(window);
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
                .child(self.render_picture(&look, cx))
                .child(self.render_transport(&look, cx))
                .child(self.render_timeline(wave_h, window.rem_size(), &look, cx)),
        };
        let chrome = self.measure(&self.chrome, |s, w| w.viewport_size() - s, cx);
        root.child(chrome)
            .child(main)
            .child(
                v_flex()
                    .id("inspector")
                    .flex_shrink_0()
                    .w(panel_w)
                    .h_full()
                    .bg(look.c(|p| p.panel))
                    .border_l_1()
                    .border_color(look.c(|p| p.border))
                    .child(self.render_inspector(&look, cx)),
            )
            .child(shade_out("stage-shade", self.dialog().is_some()))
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

    /// Only a render cancels the timer else, and a minimized window has none.
    #[gpui_kit::test]
    async fn a_rest_never_takes_the_decoder_of_an_opening_clip(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let stage = cx.update(|cx| {
            cx.new(|_| Stage::new(dir.path().into(), dir.path().into(), Default::default()))
        });
        let clip = |name: &str| StageClip {
            path: dir.path().join(name),
            title: "".into(),
            detail: "".into(),
            bytes: 0,
        };
        cx.update(|cx| {
            stage.update(cx, |s, cx| {
                s.open(clip("a.mkv"), cx);
                s.rest = Some(Task::ready(()));
                s.open(clip("b.mkv"), cx);
                assert!(s.rest.is_none());
                s.rest(cx);
                assert!(s.decoder.is_some(), "opening");
                s.phase = Phase::Ready;
                s.rest(cx);
                assert!(s.decoder.is_some(), "a seek runs");
                s.seeking = false;
                s.playing = true;
                s.rest(cx);
                assert!(s.decoder.is_some(), "playing");
                s.playing = false;
                s.rest(cx);
                assert!(s.decoder.is_none());
            })
        });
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
        assert_eq!(tick_steps(Duration::from_secs(7200)), (1200.0, 240.0));
        // The length in a broken file.
        let (_, minor) = tick_steps(Duration::MAX);
        assert!(Duration::MAX.as_secs_f32() / minor <= 40.0);
    }

    /// Every clip shape and window: the panel and the waveform stay in their
    /// limits, and take what the clip leaves free.
    #[test]
    fn the_room_a_clip_leaves_goes_to_the_panel_or_the_waveform() {
        let rem = gpui_kit::px(18.);
        let r = |v: f32| rem * v;
        let share = |w: f32, h: f32, aspect: f32| {
            let stage = gpui_kit::size(gpui_kit::px(w), gpui_kit::px(h));
            let (panel, wave) = share_room(stage, r(3.5), aspect, rem);
            assert!(panel >= r(22.) && panel <= r(34.), "{panel:?}");
            assert!(
                wave >= size::WAVE.to_pixels(rem) && wave <= r(4.),
                "{wave:?}"
            );
            // What stays free: at the sides (> 0) or above and below (< 0).
            let timeline = r(1.5 + 0.1875 + 5.25 + 0.9375 - 1.75) + size::HAIRLINE + wave;
            let room = stage.height - r(3.5) - timeline;
            let free = f32::from(stage.width - panel) - f32::from(room) * aspect;
            (panel, wave, free)
        };
        let base = size::WAVE.to_pixels(rem);
        // 16:9, too wide: the panel grows and nothing stays free.
        let (panel, wave, free) = share(1920., 992., 16. / 9.);
        assert!(panel > r(28.) && wave == base && free.abs() < 0.1, "{free}");
        // 16:9, too high: the waveform grows, the panel does not.
        let (panel, wave, free) = share(1920., 1152., 16. / 9.);
        assert!(panel == r(22.) && wave == r(4.) && free < 0.0, "{free}");
        // 4:3 and 9:16: the panel is at its most, the sides stay free.
        for aspect in [4. / 3., 9. / 16.] {
            let (panel, wave, free) = share(1920., 992., aspect);
            assert!(panel == r(34.) && wave == base && free > 0.0, "{free}");
        }
        // 21:9: the width counts, the waveform takes the height.
        let (panel, wave, free) = share(1920., 992., 21. / 9.);
        assert!(panel == r(22.) && wave == r(4.) && free < 0.0, "{free}");
        // The smallest window: the panel never grows into the button row.
        for aspect in [9. / 16., 4. / 3., 16. / 9., 21. / 9.] {
            assert_eq!(share(1040., 632., aspect).0, r(22.));
        }
        // A window step gives one step of the panel, never a jump.
        let mut last = share(1600., 992., 16. / 9.).0;
        for w in 1601..2400 {
            let next = share(w as f32, 992., 16. / 9.).0;
            assert!(next >= last && next - last <= gpui_kit::px(1.01), "{w}");
            last = next;
        }
    }

    #[test]
    fn track_levels_snap_near_100() {
        assert_eq!(snap_percent(97.0), 100.0);
        assert_eq!(snap_percent(104.0), 100.0);
        assert_eq!(snap_percent(90.0), 90.0);
        assert_eq!(snap_percent(150.0), 150.0);
    }
}
