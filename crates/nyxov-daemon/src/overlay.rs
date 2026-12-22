//! The on-screen note (`[overlay]`): a small text in a screen corner after a
//! key press, a saved clip or a warning. Off by default.
//!
//! Nothing is injected into the game. The note is a window of the daemon,
//! drawn once on the CPU, without focus and without mouse input. The window
//! and its thread exist only while a note shows. All fails soft: one log line.

use std::error::Error;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use nyxov_core::config::{Corner, OverlayConfig, OverlayEvent};
use nyxov_core::i18n::{self, t};
use ttf_parser::{Face, GlyphId, OutlineBuilder, Tag};
use zeno::{Command, Mask, PathBuilder};

use crate::cue::KeyCue;
use crate::lock;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use self::linux as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use self::windows as platform;

/// The font of the UI. It has no Chinese, Japanese or Korean glyphs.
const GEIST: &[u8] = include_bytes!("../../nyxov-ui/assets/fonts/Geist[wght].ttf");

// Sizes in logical pixels.
/// From the note to the screen edges.
const MARGIN: f32 = 24.0;
const HEIGHT: f32 = 40.0;
const RADIUS: f32 = 10.0;
const PADDING: f32 = 16.0;
const DOT: f32 = 10.0;
const DOT_GAP: f32 = 10.0;
const TEXT: f32 = 15.0;

/// What a note tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// A press of the pause, record or marker key.
    Key(KeyCue),
    /// A clip is saved.
    Clip,
    /// A warning with this (translated) title.
    Warning(&'static str),
}

impl Note {
    fn event(self) -> OverlayEvent {
        match self {
            Self::Key(KeyCue::Pause | KeyCue::Resume) => OverlayEvent::Buffer,
            Self::Key(KeyCue::RecordStart | KeyCue::RecordStop) => OverlayEvent::Recording,
            Self::Key(KeyCue::Marker) => OverlayEvent::Marker,
            Self::Clip => OverlayEvent::Clip,
            Self::Warning(_) => OverlayEvent::Warnings,
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::Key(KeyCue::Pause) => t("Paused"),
            Self::Key(KeyCue::Resume) => t("Resumed"),
            Self::Key(KeyCue::RecordStart) => t("Recording started"),
            Self::Key(KeyCue::RecordStop) => t("Recording stopped"),
            Self::Key(KeyCue::Marker) => t("Marker set"),
            Self::Clip => t("Clip saved"),
            Self::Warning(title) => title,
        }
    }

    /// The colour of the dot (`0xRRGGBB`).
    fn color(self) -> u32 {
        match self {
            Self::Key(KeyCue::RecordStart) => 0xE53935,
            Self::Key(KeyCue::Pause | KeyCue::RecordStop) => 0x9E9E9E,
            Self::Key(KeyCue::Marker) => 0x42A5F5,
            Self::Key(KeyCue::Resume) | Self::Clip => 0x4CAF50,
            Self::Warning(_) => 0xFFB300,
        }
    }
}

struct Job {
    note: Note,
    corner: Corner,
    time: Duration,
}

struct Slot {
    /// The note to show next. A newer one takes its place.
    next: Option<Job>,
    /// The note thread lives and will look at `next` again.
    running: bool,
}

static SLOT: Mutex<Slot> = Mutex::new(Slot {
    next: None,
    running: false,
});

fn wanted(config: &OverlayConfig, note: Note) -> bool {
    config.enabled && config.events.contains(&note.event())
}

/// Show `note` in the background, in place of the one on the screen. Does
/// nothing when the setting is off. Never blocks. Errors are logged.
pub fn show(config: &OverlayConfig, note: Note) {
    if wanted(config, note) {
        post(config, note);
    }
}

/// Show each kind of note once, also when the setting is off, and block until
/// the last one is gone.
pub fn test(config: &OverlayConfig) {
    i18n::set_language(i18n::ui_language());
    for note in [
        Note::Clip,
        Note::Key(KeyCue::RecordStart),
        Note::Key(KeyCue::RecordStop),
        Note::Key(KeyCue::Pause),
        Note::Key(KeyCue::Resume),
        Note::Key(KeyCue::Marker),
        Note::Warning(t("Clip failed")),
    ] {
        post(config, note);
        while lock(&SLOT).running {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn post(config: &OverlayConfig, note: Note) {
    let mut slot = lock(&SLOT);
    slot.next = Some(Job {
        note,
        corner: config.corner,
        time: Duration::from_millis(config.millis.into()),
    });
    let running = std::mem::replace(&mut slot.running, true);
    drop(slot);
    if running {
        platform::wake();
        return;
    }
    let thread = std::thread::Builder::new().name("nyxov-note".into());
    if let Err(e) = thread.spawn(run) {
        lock(&SLOT).running = false;
        log::warn!("on-screen note: {e}");
    }
}

/// The note thread: show the notes, and end when the last one had its time.
fn run() {
    i18n::set_language(i18n::ui_language());
    let mut until = Instant::now();
    // Only held: its drop closes the window.
    let mut window: Option<platform::Window>;
    loop {
        platform::wait(until);
        let job = lock(&SLOT).next.take();
        // The old window closes after the new one is up.
        window = job.and_then(|job| {
            let opened = platform::Window::open(job.corner, job.note);
            until = Instant::now() + job.time;
            opened
                .inspect_err(|e| log::warn!("on-screen note: {e}"))
                .ok()
        });
        if window.is_none() {
            let mut slot = lock(&SLOT);
            if slot.next.is_none() {
                slot.running = false;
                return;
            }
        }
    }
}

/// The top left point of a note of `size` in a corner of `monitor`
/// (x, y, width, height), all in pixels.
fn place(corner: Corner, monitor: [i32; 4], size: (i32, i32), margin: i32) -> (i32, i32) {
    let [x, y, w, h] = monitor;
    let (left, top) = (x + margin, y + margin);
    let (right, bottom) = (x + w - size.0 - margin, y + h - size.1 - margin);
    match corner {
        Corner::TopLeft => (left, top),
        Corner::TopRight => (right, top),
        Corner::BottomLeft => (left, bottom),
        Corner::BottomRight => (right, bottom),
    }
}

/// A drawn note: rows from the top, 4 bytes per pixel (B, G, R, A) with
/// premultiplied alpha. Windows, Wayland and X11 all take this format.
struct Image {
    width: i32,
    height: i32,
    pixels: Vec<u8>,
}

impl Image {
    /// Blend `path` in `color` (`0xRRGGBB`) over the image.
    fn fill(&mut self, path: &[Command], color: u32, alpha: f32) {
        let mut mask = vec![0u8; self.pixels.len() / 4];
        Mask::new(path)
            .size(self.width as u32, self.height as u32)
            .render_into(&mut mask, None);
        let [b, g, r, _] = color.to_le_bytes();
        for (pixel, coverage) in self.pixels.as_chunks_mut::<4>().0.iter_mut().zip(mask) {
            let a = f32::from(coverage) / 255.0 * alpha;
            for (old, new) in pixel.iter_mut().zip([b, g, r, 255]) {
                *old = (f32::from(new) * a + f32::from(*old) * (1.0 - a)).round() as u8;
            }
        }
    }
}

/// Puts the outline of a glyph into `path`: from font units with y up to
/// pixels with y down.
struct Pen<'a> {
    path: &'a mut Vec<Command>,
    x: f32,
    baseline: f32,
    scale: f32,
}

impl Pen<'_> {
    fn at(&self, x: f32, y: f32) -> (f32, f32) {
        (self.x + x * self.scale, self.baseline - y * self.scale)
    }
}

impl OutlineBuilder for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let to = self.at(x, y);
        self.path.move_to(to);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let to = self.at(x, y);
        self.path.line_to(to);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (control, to) = (self.at(x1, y1), self.at(x, y));
        self.path.quad_to(control, to);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (c1, c2, to) = (self.at(x1, y1), self.at(x2, y2), self.at(x, y));
        self.path.curve_to(c1, c2, to);
    }

    fn close(&mut self) {
        self.path.close();
    }
}

fn font() -> Result<Face<'static>, ttf_parser::FaceParsingError> {
    let mut face = Face::parse(GEIST, 0)?;
    // Medium: light text on a dark ground looks thinner.
    face.set_variation(Tag::from_bytes(b"wght"), 500.0);
    Ok(face)
}

/// The glyphs of `text`. `None` when the font lacks one.
fn glyphs(face: &Face, text: &str) -> Option<Vec<GlyphId>> {
    text.chars().map(|c| face.glyph_index(c)).collect()
}

/// The width of `glyphs` in font units.
fn text_width(face: &Face, glyphs: &[GlyphId]) -> f32 {
    glyphs
        .iter()
        .map(|&g| f32::from(face.glyph_hor_advance(g).unwrap_or(0)))
        .sum()
}

/// Draw `note` with `scale` pixels per logical pixel. With a whole `scale`
/// both sides of the image are a multiple of it.
fn draw(note: Note, scale: f32) -> Result<Image, Box<dyn Error>> {
    let face = font()?;
    let text = note.text();
    let glyphs = glyphs(&face, text)
        .or_else(|| glyphs(&face, i18n::english(text)))
        .ok_or("the font lacks a character")?;
    let unit = TEXT / f32::from(face.units_per_em());
    let text_x = PADDING + DOT + DOT_GAP;
    let width = (text_x + text_width(&face, &glyphs) * unit + PADDING).ceil();

    let (w, h) = ((width * scale).ceil(), (HEIGHT * scale).ceil());
    let mut image = Image {
        width: w as i32,
        height: h as i32,
        pixels: vec![0; w as usize * h as usize * 4],
    };
    let mut path = Vec::new();
    path.add_round_rect((0.0, 0.0), w, h, RADIUS * scale, RADIUS * scale);
    image.fill(&path, 0x18181B, 0.92);

    path.clear();
    let center = ((PADDING + DOT / 2.0) * scale, h / 2.0);
    path.add_circle(center, DOT / 2.0 * scale);
    image.fill(&path, note.color(), 1.0);

    path.clear();
    let unit = unit * scale;
    let capital = f32::from(face.capital_height().unwrap_or(0)) * unit;
    let mut pen = Pen {
        path: &mut path,
        x: text_x * scale,
        baseline: ((h + capital) / 2.0).round(),
        scale: unit,
    };
    for &glyph in &glyphs {
        // A space has no outline.
        let _ = face.outline_glyph(glyph, &mut pen);
        pen.x += f32::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * unit;
    }
    image.fill(&path, 0xF5F5F5, 1.0);
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_shows_only_when_its_event_is_on() {
        let mut config = OverlayConfig::default();
        assert!(!wanted(&config, Note::Clip));
        config.enabled = true;
        assert!(wanted(&config, Note::Warning("x")));
        config.events = vec![OverlayEvent::Recording];
        assert!(wanted(&config, Note::Key(KeyCue::RecordStop)));
        for note in [
            Note::Clip,
            Note::Warning("x"),
            Note::Key(KeyCue::Pause),
            Note::Key(KeyCue::Marker),
        ] {
            assert!(!wanted(&config, note), "{note:?}");
        }
    }

    #[test]
    fn each_corner_of_a_second_monitor() {
        let at = |corner| place(corner, [1920, -100, 1000, 500], (200, 40), 24);
        assert_eq!(at(Corner::TopLeft), (1944, -76));
        assert_eq!(at(Corner::TopRight), (2696, -76));
        assert_eq!(at(Corner::BottomLeft), (1944, 336));
        assert_eq!(at(Corner::BottomRight), (2696, 336));
    }

    #[test]
    fn the_text_width_is_the_sum_of_its_glyphs() {
        let face = font().unwrap();
        let width = |s: &str| text_width(&face, &glyphs(&face, s).unwrap());
        assert_eq!(width(""), 0.0);
        assert!(width("Clip") > 0.0);
        assert_eq!(width("Clip saved"), width("Clip ") + width("saved"));
        assert!(glyphs(&face, "Żółć Клип Ğı").is_some());
        assert!(glyphs(&face, "録画").is_none());
    }

    #[test]
    fn a_drawn_note_grows_with_the_scale_and_has_clear_corners() {
        let one = draw(Note::Clip, 1.0).unwrap();
        let two = draw(Note::Clip, 2.0).unwrap();
        assert_eq!((two.width, two.height), (one.width * 2, one.height * 2));
        assert_eq!(one.pixels.len(), (one.width * one.height * 4) as usize);
        assert_eq!(one.pixels[..4], [0; 4]);
        // The dot is opaque and green (B, G, R, A).
        let x = (PADDING + DOT / 2.0) as i32;
        let dot = ((one.height / 2 * one.width + x) * 4) as usize;
        assert_eq!(one.pixels[dot..dot + 4], [0x50, 0xAF, 0x4C, 255]);
        // Premultiplied: no colour is above the alpha.
        assert!(
            one.pixels
                .chunks(4)
                .all(|p| p[..3].iter().all(|c| *c <= p[3]))
        );
    }
}
