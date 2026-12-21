//! The settings page (spec section 5): a sidebar of five tabs, a header
//! with Reset category, the cards of the tab and, on the three daemon
//! tabs, the bar of unsaved `config.toml` changes. App & Appearance writes
//! `ui.toml` at once; System & About holds actions.

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::input::Input;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div,
};
use nyxov_core::profile::Vendor;
use nyxov_core::{AudioPreset, BufferStorage, CaptureMode, Config};

use super::{Confirm, Diagnostics, HotkeyField, KeyTarget, Num, Setup, SetupEvent, Sources};
use crate::assets::{BRAND_GITHUB, BRAND_KOFI, Lucide, VOLUME_ON};
use crate::i18n::{Language, t, tf};
use crate::prefs::{CloseAction, Prefs};
use crate::setup::{self, BUFFER_CHOICES, Category, FPS_CHOICES, Quality};
use crate::tokens::{self, Look, ThemeName, UiScale, size, space, text};
use crate::ui::stage::reveal;
use crate::ui::widgets::{
    Eased, Segment, command_box, error_line, keycap, modal, note, segmented, setting_block,
    setting_row,
};
use crate::ui::{FAQ, FAQ_ENCODER, SHORTCUTS, SITE};
use crate::update::{self, UpdateMode, UpdateState};

const RELEASES: &str = "https://github.com/spizganed/nyxov/releases";
const KOFI: &str = "https://ko-fi.com/spizganed";

/// How many characters of the release notes the page shows.
const NOTES_MAX: usize = 600;

/// Generations with an AV1 encoder.
const AV1_GENERATIONS: [&str; 3] = ["ada", "rdna3", "rdna4"];

/// The accent presets: Crimson, Amber, Emerald, Cyan, Violet, Pure White.
static ACCENTS: [&str; 6] = [
    "#E53935", "#F59E0B", "#10B981", "#06B6D4", "#8B5CF6", "#FFFFFF",
];

fn seconds_label(s: u32) -> String {
    if s >= 60 && s.is_multiple_of(60) {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

/// Strip a surrounding markdown code fence (e.g. ```` ```text\n...\n``` ````)
/// for display inside the UI box while preserving the fenced text for clipboard
/// copy.
fn strip_markdown_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let Some((_, body)) = rest.split_once('\n') else {
        return trimmed;
    };
    let Some(inner) = body.strip_suffix("```") else {
        return trimmed;
    };
    inner.trim_end_matches(['\r', '\n'])
}

/// A settings card: a panel with its title inside, then the rows.
fn card(id: &'static str, title: &'static str, rows: Vec<AnyElement>, look: &Look) -> AnyElement {
    v_flex()
        .id(id)
        .w_full()
        .gap(space::MD)
        .p(space::LG)
        .bg(look.c(|p| p.panel))
        .border_1()
        .border_color(look.c(|p| p.border))
        .rounded(size::RADIUS_LG)
        .child(
            div()
                .text_size(text::TITLE)
                .font_weight(FontWeight::MEDIUM)
                .text_color(look.c(|p| p.text))
                .child(title),
        )
        .children(rows)
        .test_support()
        .into_any_element()
}

fn on_off(on: bool) -> &'static str {
    if on { t("On") } else { t("Off") }
}

impl Setup {
    // Capture & Video.

    fn capture_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mode_ix = match &self.draft.capture {
            CaptureMode::Desktop { .. } => 0,
            CaptureMode::Allowlist { .. } => 1,
            CaptureMode::Manual => 2,
        };
        let entity = cx.entity();
        let mode = segmented(
            "capture-mode",
            vec![
                Segment::new(t("Desktop"), t("Record the desktop all the time")),
                Segment::new(t("Specific apps"), t("Record only while a listed app runs")),
                Segment::new(
                    t("Manual"),
                    t("Record only after you press Start recording"),
                ),
            ],
            Some(mode_ix),
            size::PROVIDER_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| {
                        c.capture = match (ix, &c.capture) {
                            (0, CaptureMode::Desktop { .. })
                            | (1, CaptureMode::Allowlist { .. }) => c.capture.clone(),
                            (0, _) => CaptureMode::default(),
                            (1, _) => CaptureMode::Allowlist { apps: Vec::new() },
                            _ => CaptureMode::Manual,
                        };
                    });
                });
            },
        );
        let hint = match mode_ix {
            0 => t("Clip Discord jokes and browser moments too, no game needed."),
            1 => t("Records only while one of these apps runs."),
            _ => t(
                "Nothing records until you resume from the tray, the status bar or `nyxov resume`.",
            ),
        };
        let mode = self.with_revert(
            mode,
            "capture-mode",
            mode_ix != 0,
            |this, cx| this.edit(cx, |c| c.capture = CaptureMode::default()),
            cx,
        );
        let mut rows =
            vec![setting_row(t("Mode"), Some(hint.into()), mode, look).into_any_element()];
        match &self.draft.capture {
            CaptureMode::Desktop { monitor } => {
                rows.push(self.monitor_row(monitor, look, cx).into_any_element())
            }
            CaptureMode::Allowlist { apps } => {
                rows.push(self.allowlist_row(apps, look, cx).into_any_element())
            }
            CaptureMode::Manual => {}
        }
        rows
    }

    fn recording_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let profile = self.recommended().map(|p| p.recommended.clone());
        let base_buffer = profile.as_ref().map_or(60, |r| r.buffer_seconds);
        let base_fps = profile.as_ref().map_or(60, |r| r.fps);
        let base_quality = setup::base_quality(self.recommended());
        let buffer = self.draft.buffer_seconds.unwrap_or(base_buffer);
        let fps = self.draft.encode.fps.unwrap_or(base_fps);
        let buffer_custom = self.custom_buffer || !BUFFER_CHOICES.contains(&buffer);
        let fps_custom = self.custom_fps || !FPS_CHOICES.contains(&fps);
        let entity = cx.entity();
        let mut buffer_segments: Vec<Segment> = BUFFER_CHOICES
            .iter()
            .map(|s| {
                Segment::new(
                    seconds_label(*s),
                    tf("Keep the last {0}", &[&seconds_label(*s)]),
                )
            })
            .collect();
        buffer_segments.push(Segment::new(
            t("Custom"),
            t("Type a length from 5 s to 30 min"),
        ));
        let buffer_control = segmented(
            "buffer",
            buffer_segments,
            if buffer_custom {
                Some(BUFFER_CHOICES.len())
            } else {
                BUFFER_CHOICES.iter().position(|s| *s == buffer)
            },
            size::SEGMENT_W,
            look,
            move |ix, window, cx| {
                entity.update(cx, |this, cx| match BUFFER_CHOICES.get(ix) {
                    Some(&s) => {
                        this.leave_custom(Num::Buffer);
                        this.edit(cx, |c| c.buffer_seconds = (s != base_buffer).then_some(s))
                    }
                    None => this.pick_custom(Num::Buffer, buffer, window, cx),
                });
            },
        );
        let entity = cx.entity();
        let mut fps_segments: Vec<Segment> = FPS_CHOICES
            .iter()
            .map(|f| Segment::new(format!("{f}"), tf("Record at {0} frames per second", &[f])))
            .collect();
        fps_segments.push(Segment::new(
            t("Custom"),
            t("Type a rate from 1 to 240 fps"),
        ));
        let fps_control = segmented(
            "fps",
            fps_segments,
            if fps_custom {
                Some(FPS_CHOICES.len())
            } else {
                FPS_CHOICES.iter().position(|f| *f == fps)
            },
            size::SEGMENT_W,
            look,
            move |ix, window, cx| {
                entity.update(cx, |this, cx| match FPS_CHOICES.get(ix) {
                    Some(&f) => {
                        this.leave_custom(Num::Fps);
                        this.edit(cx, |c| c.encode.fps = (f != base_fps).then_some(f))
                    }
                    None => this.pick_custom(Num::Fps, fps, window, cx),
                });
            },
        );
        let entity = cx.entity();
        let buffer_storage = self.draft.buffer_storage.unwrap_or(BufferStorage::Ram);
        let storage_control = segmented(
            "buffer-storage",
            vec![
                Segment::new(
                    t("RAM (recommended)"),
                    t("Keep the replay buffer in memory"),
                ),
                Segment::new(t("Disk"), t("Spill completed GOPs to cache dir")),
            ],
            Some(match buffer_storage {
                BufferStorage::Ram => 0,
                BufferStorage::Disk => 1,
            }),
            size::SEGMENT_XWIDE_W,
            look,
            move |ix, _, cx| {
                let value = match ix {
                    1 => Some(BufferStorage::Disk),
                    _ => None,
                };
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.buffer_storage = value);
                });
            },
        );
        let entity = cx.entity();
        let quality = Quality::of(self.draft.encode.quality, base_quality);
        let quality_control = segmented(
            "quality",
            vec![
                Segment::new(t("High"), t("Better picture, bigger files")),
                Segment::new(t("Balanced"), t("Best fit for your GPU")),
                Segment::new(t("Small"), t("Smaller files, softer picture")),
            ],
            quality.map(|q| q as usize),
            size::SEGMENT_MID_W,
            look,
            move |ix, _, cx| {
                let v = Quality::ALL[ix].value(base_quality);
                entity.update(cx, |this, cx| this.edit(cx, |c| c.encode.quality = v));
            },
        );
        let buffer_hint: SharedString =
            match setup::video_bitrate_kbps(self.recommended(), &self.draft.encode) {
                Some(kbps) => tf(
                    "Kept in memory (RAM). {0}",
                    &[&setup::buffer_ram_text(kbps, buffer)],
                ),
                None => t("Kept in memory (RAM). Longer uses more.").to_string(),
            }
            .into();
        let quality_hint: SharedString = match (quality, self.draft.encode.quality) {
            (None, Some(v)) => tf("Now a custom value, {0}. See Advanced.", &[&v]).into(),
            _ => tf(
                "Balanced is {0} for this GPU. Lower is better.",
                &[&base_quality],
            )
            .into(),
        };
        let buffer_control = v_flex()
            .max_w_full()
            .items_end()
            .gap(space::SM)
            .child(buffer_control)
            .when(buffer_custom, |el| {
                el.child(self.num_input(Num::Buffer, t("s, or m:ss"), None, look))
            });
        let fps_control = v_flex()
            .max_w_full()
            .items_end()
            .gap(space::SM)
            .child(fps_control)
            .when(fps_custom, |el| {
                el.child(self.num_input(Num::Fps, "fps", None, look))
            });
        vec![
            setting_row(
                t("Replay length"),
                Some(buffer_hint),
                self.with_revert(
                    buffer_control,
                    "buffer",
                    self.draft.buffer_seconds.is_some(),
                    |this, cx| {
                        this.leave_custom(Num::Buffer);
                        this.edit(cx, |c| c.buffer_seconds = None);
                    },
                    cx,
                ),
                look,
            )
            .into_any_element(),
            setting_row(
                t("Replay buffer storage"),
                Some(
                    t("RAM avoids drive wear. Use Disk only for long replays with low memory.")
                        .into(),
                ),
                self.with_revert(
                    storage_control,
                    "buffer-storage",
                    self.draft.buffer_storage.is_some(),
                    |this, cx| {
                        this.edit(cx, |c| c.buffer_storage = None);
                    },
                    cx,
                ),
                look,
            )
            .into_any_element(),
            setting_row(
                t("Frame rate (FPS)"),
                Some(t("Match your game or monitor.").into()),
                self.with_revert(
                    fps_control,
                    "fps",
                    self.draft.encode.fps.is_some(),
                    |this, cx| {
                        this.leave_custom(Num::Fps);
                        this.edit(cx, |c| c.encode.fps = None);
                    },
                    cx,
                ),
                look,
            )
            .into_any_element(),
            setting_row(
                t("Quality"),
                Some(quality_hint),
                self.with_revert(
                    quality_control,
                    "quality",
                    self.draft.encode.quality.is_some(),
                    |this, cx| {
                        this.edit(cx, |c| c.encode.quality = None);
                        this.sync_inputs = true;
                    },
                    cx,
                ),
                look,
            )
            .into_any_element(),
        ]
    }

    /// A small "More" link to a section of the FAQ.
    pub(super) fn more_link(
        &self,
        id: &'static str,
        url: &'static str,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .ghost()
            .small()
            .label(t("More"))
            .tooltip(url)
            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(url)))
    }

    /// The Encoder dropdown: Auto, each GPU, or the CPU.
    fn encoder_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let gpu = self.draft.gpu.clone();
        let software = self.draft.encode.software;
        let choices = setup::encoder_choices(&self.gpus, gpu.as_deref());
        let selected = setup::encoder_index(&choices, gpu.as_deref(), software);
        let label: SharedString = selected
            .map(|ix| choices[ix].1.clone())
            .unwrap_or_default()
            .into();
        let hint = t("Auto picks the GPU that shows your game. CPU can lower game FPS.");
        let setup = cx.entity();
        let entity = setup.clone();
        let look_copy = *look;
        let picker = gpui_kit::component::popover::Popover::new("encoder-popover")
            .anchor(gpui_kit::Anchor::TopRight)
            .trigger(
                Button::new("encoder-picker")
                    .outline()
                    .label(label)
                    .dropdown_caret(true)
                    .tooltip(hint)
                    .selected(self.encoder_picker_open),
            )
            .open(self.encoder_picker_open)
            .on_open_change(move |open, _, cx| {
                entity.update(cx, |this, cx| this.set_encoder_picker_open(*open, cx));
            })
            .content(move |_, _, _| {
                v_flex()
                    .id("encoder-list")
                    .w(size::POPOVER_W)
                    .max_h(size::PICKER_H)
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(look_copy.c(|p| p.border))
                    .rounded(size::RADIUS)
                    .children(choices.iter().cloned().enumerate().map(
                        |(ix, ((value, cpu), label))| {
                            let on = Some(ix) == selected;
                            let setup = setup.clone();
                            Button::new(("encoder-option", ix))
                                .ghost()
                                .w_full()
                                .selected(on)
                                .when(on, |b| b.bg(look_copy.c(|p| p.selected)))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap(space::SM)
                                        .child(div().size(size::ICON).flex_shrink_0().when(
                                            on,
                                            |el| {
                                                el.child(
                                                    Icon::new(IconName::Check)
                                                        .small()
                                                        .text_color(look_copy.c(|p| p.text)),
                                                )
                                            },
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(text::BODY)
                                                .text_color(look_copy.c(|p| p.text))
                                                .child(label),
                                        ),
                                )
                                .on_click(move |_, _, cx| {
                                    let value = value.clone();
                                    setup.update(cx, |this, cx| {
                                        this.encoder_picker_open = false;
                                        this.edit(cx, |c| setup::set_encoder(c, value, cpu));
                                    });
                                })
                        },
                    ))
                    .test_support()
            });
        let control = self.with_revert(
            picker,
            "encoder",
            gpu.is_some() || software,
            |this, cx| this.edit(cx, |c| setup::set_encoder(c, None, false)),
            cx,
        );
        let row = setting_row(
            t("Encoder"),
            Some(hint.into()),
            h_flex()
                .gap(space::SM)
                .child(self.more_link("encoder-more", FAQ_ENCODER, cx))
                .child(control),
            look,
        );
        if software
            && let Some(n) = self.notice_el(
                "cpu-encoder",
                t("CPU encoding (libx264) can lower game FPS. Switch to Auto or a GPU encoder if games slow down."),
                look,
                cx,
            )
        {
            return v_flex()
                .w_full()
                .gap(space::XS)
                .child(row)
                .child(n)
                .into_any_element();
        }
        row.into_any_element()
    }

    /// The GPU summary, the Encoder dropdown and the Advanced Encoder
    /// drawer.
    fn gpu_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let open = self.advanced;
        let drawer = v_flex()
            .id("advanced")
            .w_full()
            .gap(space::MD)
            .child(
                Button::new("advanced-toggle")
                    .ghost()
                    .small()
                    .icon(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .label(t("Advanced video settings"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.advanced = !open;
                        cx.notify();
                    })),
            )
            .child(
                Collapsible::new()
                    .motion_id("advanced-drawer")
                    .open(open)
                    .content(
                        v_flex()
                            .id("advanced-body")
                            .w_full()
                            .gap(space::MD)
                            .children(self.recording_advanced(look, cx))
                            .test_support(),
                    ),
            );
        let mut rows = vec![self.gpu_summary(look), self.encoder_row(look, cx)];
        if cfg!(target_os = "linux") && self.gpus.iter().any(|g| g.vendor_id == 0x10de) {
            rows.push(self.nvidia_p0_row(look, cx));
        }
        rows.push(drawer.into_any_element());
        rows
    }

    /// Linux + NVIDIA: the driver app profile that keeps the card in P0
    /// while recording (`[encode] nvidia_keep_p0`).
    fn nvidia_p0_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let on = self.draft.encode.nvidia_keep_p0;
        let default = Config::default().encode.nvidia_keep_p0;
        setting_row(
            t("Full GPU speed (NVIDIA)"),
            Some(
                t("Keeps your NVIDIA card at full memory speed while recording, for a few more FPS in games.")
                    .into(),
            ),
            self.with_revert(
                Switch::new("nvidia-keep-p0")
                    .checked(on)
                    .label(on_off(on))
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.edit(cx, |c| c.encode.nvidia_keep_p0 = on);
                    })),
                "nvidia-keep-p0",
                on != default,
                move |this, cx| this.edit(cx, |c| c.encode.nvidia_keep_p0 = default),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    /// A `[debug]` switch. The default position clears the key.
    #[allow(clippy::too_many_arguments)]
    fn debug_switch(
        &self,
        id: &'static str,
        title: &'static str,
        desc: &'static str,
        on: bool,
        set: fn(&mut nyxov_core::config::DebugConfig, bool),
        default: bool,
        is_set: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let switch = Switch::new(id)
            .checked(on)
            .label(on_off(on))
            .on_click(cx.listener(move |this, on: &bool, _, cx| {
                let on = *on;
                this.edit(cx, |c| set(&mut c.debug, on));
            }));
        setting_row(
            title,
            Some(desc.into()),
            self.with_revert(
                switch,
                id,
                is_set,
                move |this, cx| this.edit(cx, |c| set(&mut c.debug, default)),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    /// The error of a free-text `[debug]` key, if it is not `key=value,...`.
    pub(super) fn debug_text_error(&self, key: &str) -> Option<&'static str> {
        let text = match key {
            "nvenc" => &self.draft.debug.nvenc,
            "opus" => &self.draft.debug.opus,
            _ => &self.draft.debug.prio,
        };
        let bad = text.as_deref().is_some_and(|t| {
            t.split(',')
                .map(str::trim)
                .filter(|e| !e.is_empty())
                .any(|e| e.split_once('=').is_none_or(|(k, _)| k.trim().is_empty()))
        });
        bad.then_some(t("Use key=value, separated by commas."))
    }

    /// The collapsed Troubleshooting group: the `[debug]` table and the
    /// debug report.
    fn troubleshooting_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let open = self.troubleshooting;
        let d = &self.draft.debug;
        let entity = cx.entity();
        let levels = ["error", "warn", "info", "debug", "trace"];
        let level = segmented(
            "log-level",
            levels
                .iter()
                .map(|l| Segment::new(*l, t("Log detail")))
                .collect(),
            levels
                .iter()
                .position(|l| d.log_level.as_deref() == Some(*l)),
            size::SEGMENT_WIDE_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.debug.log_level = Some(levels[ix].into()))
                });
            },
        );
        let level = self.with_revert(
            level,
            "log-level",
            d.log_level.is_some(),
            |this, cx| this.edit(cx, |c| c.debug.log_level = None),
            cx,
        );
        let mut rows = Vec::new();
        if let Some(n) = self.notice_el(
            "debug-troubleshooting",
            t("For bug reports. Can make recording slower or fail."),
            look,
            cx,
        ) {
            rows.push(n);
        }
        rows.push(
            setting_row(
                t("Log detail"),
                Some(t("More detail fills the log faster.").into()),
                level,
                look,
            )
            .into_any_element(),
        );
        if cfg!(windows) {
            let entity = cx.entity();
            let backends = ["wgc", "dxgi"];
            let capture = segmented(
                "debug-capture",
                vec![
                    Segment::new("WGC", t("Windows Graphics Capture")),
                    Segment::new("DXGI", t("Desktop Duplication")),
                ],
                backends
                    .iter()
                    .position(|b| d.capture.as_deref() == Some(*b)),
                size::SEGMENT_W,
                look,
                move |ix, _, cx| {
                    entity.update(cx, |this, cx| {
                        this.edit(cx, |c| c.debug.capture = Some(backends[ix].into()))
                    });
                },
            );
            let capture = self.with_revert(
                capture,
                "debug-capture",
                d.capture.is_some(),
                |this, cx| this.edit(cx, |c| c.debug.capture = None),
                cx,
            );
            rows.push(
                setting_row(
                    t("Capture method"),
                    Some(t("Windows only.").into()),
                    capture,
                    look,
                )
                .into_any_element(),
            );
        }
        rows.push(self.debug_switch(
            "debug-gpu-frames",
            t("Keep frames on the GPU"),
            t("Off copies every frame through the CPU."),
            d.gpu_frames.unwrap_or(true),
            |d, on| d.gpu_frames = (!on).then_some(false),
            true,
            d.gpu_frames.is_some(),
            look,
            cx,
        ));
        rows.push(self.debug_switch(
            "debug-nv12",
            t("Convert to NV12 on the GPU"),
            t("Experimental colour path."),
            d.nv12 == Some(true),
            |d, on| d.nv12 = on.then_some(true),
            false,
            d.nv12.is_some(),
            look,
            cx,
        ));
        for (key, title, desc) in [
            (
                "nvenc",
                t("Encoder options"),
                t("key=value list for the encoder."),
            ),
            (
                "opus",
                t("Audio codec options"),
                t("key=value list for Opus."),
            ),
            (
                "prio",
                t("Thread priority"),
                t("For example capture=-5,encode=-5."),
            ),
        ] {
            let Some((_, input)) = self.inputs.debug_text.iter().find(|(k, _)| *k == key) else {
                continue;
            };
            let set = match key {
                "nvenc" => d.nvenc.is_some(),
                "opus" => d.opus.is_some(),
                _ => d.prio.is_some(),
            };
            let error = self.debug_text_error(key);
            let control = v_flex()
                .items_end()
                .gap(space::XS)
                .child(
                    div()
                        .w(size::SEGMENT_WIDE_W)
                        .child(Input::new(input).id(SharedString::from(format!("debug-{key}")))),
                )
                .when_some(error, |el, e| {
                    el.child(error_line(
                        SharedString::from(format!("debug-{key}-error")),
                        e,
                        look,
                    ))
                });
            let control = self.with_revert(
                control,
                match key {
                    "nvenc" => "debug-nvenc",
                    "opus" => "debug-opus",
                    _ => "debug-prio",
                },
                set,
                move |this, cx| {
                    this.edit(cx, |c| *super::debug_text(&mut c.debug, key) = None);
                    this.sync_inputs = true;
                },
                cx,
            );
            rows.push(setting_row(title, Some(desc.into()), control, look).into_any_element());
        }
        rows.push(
            h_flex()
                .flex_wrap()
                .gap(space::SM)
                .child(
                    Button::new("copy-debug-report")
                        .outline()
                        .icon(IconName::Copy)
                        .label(if self.diagnostics_copied {
                            t("Copied")
                        } else {
                            t("Copy debug report")
                        })
                        .tooltip(t(
                            "Copy the full report (logs, config, GPU, newest clip) to the clipboard",
                        ))
                        .disabled(self.diagnostics_busy)
                        .on_click(cx.listener(|this, _, _, cx| this.export_report(false, cx))),
                )
                .when_some(self.diagnostics_error.clone(), |el, e| {
                    el.child(error_line("debug-report-error", e, look))
                })
                .into_any_element(),
        );
        vec![
            Button::new("troubleshooting-toggle")
                .ghost()
                .small()
                .icon(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .label(t("Troubleshooting"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.troubleshooting = !open;
                    cx.notify();
                }))
                .into_any_element(),
            Collapsible::new()
                .motion_id("troubleshooting-drawer")
                .open(open)
                .content(
                    v_flex()
                        .id("troubleshooting-body")
                        .w_full()
                        .gap(space::MD)
                        .children(rows)
                        .test_support(),
                )
                .into_any_element(),
        ]
    }

    /// A number field with its unit and, after the user left it, its error.
    fn num_input(
        &self,
        num: Num,
        unit: &'static str,
        disabled: Option<&'static str>,
        look: &Look,
    ) -> AnyElement {
        let Some((_, field)) = self.inputs.nums.iter().find(|(n, _)| *n == num) else {
            return div().into_any_element();
        };
        v_flex()
            .items_end()
            .gap(space::XS)
            .child(
                h_flex()
                    .gap(space::SM)
                    .child(
                        div().w(size::NUMBER_W).child(
                            Input::new(&field.input)
                                .id(("num-input", num as usize))
                                .disabled(disabled.is_some()),
                        ),
                    )
                    .child(note(unit, look)),
            )
            .when(field.shown, |el| {
                el.children(
                    field
                        .error
                        .clone()
                        .map(|e| error_line(("num-error", num as usize), e, look).test_support()),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn num_row(
        &self,
        num: Num,
        title: &'static str,
        unit: &'static str,
        hint: String,
        disabled: Option<&'static str>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hint = match disabled {
            Some(reason) => format!("{hint} {reason}"),
            None => hint,
        };
        let control = self.with_revert(
            self.num_input(num, unit, disabled, look),
            match num {
                Num::Quality => "num-quality",
                Num::Bitrate => "num-bitrate",
                Num::BFrames => "num-bframes",
                _ => "num-gop",
            },
            num.get(&self.draft).is_some(),
            move |this, cx| {
                this.edit(cx, |c| num.set(c, None));
                this.sync_inputs = true;
            },
            cx,
        );
        setting_row(title, Some(hint.into()), control, look).into_any_element()
    }

    fn recording_advanced(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let profile = self.recommended().map(|p| p.recommended.clone());
        let generation = self
            .recommended()
            .map(|p| p.architecture.generation.clone())
            .unwrap_or_default();
        let vendor = match &self.gpu {
            super::Gpu::Ready(r) => r.vendor,
            _ => None,
        };
        let codec = self
            .draft
            .encode
            .codec
            .clone()
            .or_else(|| profile.as_ref().map(|r| r.codec.clone()))
            .unwrap_or_else(|| "hevc".into());
        let rc = self
            .draft
            .encode
            .rate_control
            .clone()
            .or_else(|| profile.as_ref().map(|r| r.rate_control.clone()))
            .unwrap_or_else(|| "cqp".into());
        let no_av1 = !generation.is_empty() && !AV1_GENERATIONS.contains(&generation.as_str());
        let entity = cx.entity();
        let profile_codec = profile.as_ref().map(|r| r.codec.clone());
        let codec_control = segmented(
            "codec",
            setup::CODECS
                .iter()
                .map(|(v, l)| {
                    Segment::new(*l, tf("Encode with {0}", &[l])).disabled_because(
                        (*v == "av1" && no_av1).then_some(t(
                            "This GPU has no AV1 encoder; Nyxov would fall back to HEVC",
                        )),
                    )
                })
                .collect(),
            setup::CODECS
                .iter()
                .position(|(v, _)| v.eq_ignore_ascii_case(&codec)),
            size::SEGMENT_WIDE_W,
            look,
            move |ix, _, cx| {
                let v = setup::CODECS[ix].0.to_string();
                let keep = profile_codec.as_deref() == Some(v.as_str());
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.encode.codec = (!keep).then_some(v))
                });
            },
        );
        let entity = cx.entity();
        let profile_rc = profile.as_ref().map(|r| r.rate_control.clone());
        let rc_control = segmented(
            "rate-control",
            vec![
                Segment::new("CQP", t("Constant quality: the size follows the picture")),
                Segment::new("VBR", t("Variable bitrate around a target")),
                Segment::new("CBR", t("Constant bitrate: steady size")),
            ],
            setup::RATE_CONTROLS
                .iter()
                .position(|(v, _)| v.eq_ignore_ascii_case(&rc)),
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                let v = setup::RATE_CONTROLS[ix].0.to_string();
                let keep = profile_rc.as_deref() == Some(v.as_str());
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.encode.rate_control = (!keep).then_some(v))
                });
            },
        );
        let nvenc = matches!(vendor, Some(Vendor::Nvidia) | None);
        let preset = self
            .draft
            .encode
            .preset
            .clone()
            .or_else(|| profile.as_ref().and_then(|r| r.nvenc_preset.clone()));
        let entity = cx.entity();
        let profile_preset = profile.as_ref().and_then(|r| r.nvenc_preset.clone());
        let preset_control = segmented(
            "nvenc-preset",
            setup::NVENC_PRESETS
                .iter()
                .map(|p| {
                    Segment::new(
                        *p,
                        tf("NVENC preset {0}: higher is slower and better", &[p]),
                    )
                    .disabled_because((!nvenc).then_some(t("VA-API has no presets")))
                })
                .collect(),
            setup::NVENC_PRESETS
                .iter()
                .position(|p| preset.as_deref() == Some(*p)),
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                let v = setup::NVENC_PRESETS[ix].to_string();
                let keep = profile_preset.as_deref() == Some(v.as_str());
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.encode.preset = (!keep).then_some(v))
                });
            },
        );
        let e = &self.draft.encode;
        let codec_control = self.with_revert(
            codec_control,
            "codec",
            e.codec.is_some(),
            |this, cx| this.edit(cx, |c| c.encode.codec = None),
            cx,
        );
        let rc_control = self.with_revert(
            rc_control,
            "rate-control",
            e.rate_control.is_some(),
            |this, cx| this.edit(cx, |c| c.encode.rate_control = None),
            cx,
        );
        let preset_control = self.with_revert(
            preset_control,
            "nvenc-preset",
            e.preset.is_some(),
            |this, cx| this.edit(cx, |c| c.encode.preset = None),
            cx,
        );
        let profile_value = |v: Option<u32>| v.map_or(t("no value").to_string(), |v| v.to_string());
        let r = profile.as_ref();
        vec![
            setting_row(
                t("Video format (codec)"),
                Some(t("H.264 plays everywhere. HEVC makes smaller files.").into()),
                codec_control,
                look,
            )
            .into_any_element(),
            setting_row(
                t("Quality mode (rate control)"),
                Some(t("CQP keeps quality steady. VBR and CBR keep size steady.").into()),
                rc_control,
                look,
            )
            .into_any_element(),
            self.num_row(
                Num::Quality,
                t("Quality number (QP)"),
                "QP",
                tf(
                    "Lower is better quality. Profile: {0}.",
                    &[&profile_value(
                        r.and_then(|r| r.cqp_value.or(r.target_quality)),
                    )],
                ),
                None,
                look,
                cx,
            ),
            self.num_row(
                Num::Bitrate,
                t("Data rate (bitrate)"),
                "kbit/s",
                tf(
                    "VBR and CBR only. Profile: {0}.",
                    &[&profile_value(
                        r.and_then(|r| r.average_bitrate).filter(|b| *b > 0),
                    )],
                ),
                rc.eq_ignore_ascii_case("cqp")
                    .then_some(t("CQP does not use it.")),
                look,
                cx,
            ),
            setting_row(
                t("Speed preset (NVENC)"),
                Some(if nvenc {
                    t("p1 is fastest. p7 looks best.").into()
                } else {
                    t("VA-API has no presets.").into()
                }),
                preset_control,
                look,
            )
            .into_any_element(),
            self.num_row(
                Num::BFrames,
                t("B-frames (smaller files)"),
                t("frames"),
                tf(
                    "Smaller files, a little more load. Profile: {0}.",
                    &[&r.map_or("2".to_string(), |r| r.b_frames.to_string())],
                ),
                None,
                look,
                cx,
            ),
            self.num_row(
                Num::Gop,
                t("Keyframes (jump points)"),
                "s",
                tf(
                    "Shorter: exact trims, bigger files. Profile: {0} s.",
                    &[&r.map_or("2".to_string(), |r| r.keyframe_interval_sec.to_string())],
                ),
                None,
                look,
                cx,
            ),
        ]
    }

    // Audio.

    pub(super) fn audio_preset_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let current = self.draft.audio_preset;
        let presets = [
            (
                AudioPreset::Separate,
                t("Separate tracks"),
                t("Every app and your mic on its own track."),
            ),
            (
                AudioPreset::GameDiscordMic,
                t("Game + Discord + Mic"),
                t("Game, voice chat and mic. Skips browsers and music."),
            ),
            (
                AudioPreset::GameMic,
                t("Game + Mic"),
                t("Game and mic only. Skips Discord, browsers and music."),
            ),
            (
                AudioPreset::GameOnly,
                t("Game only"),
                t("Only game sound. No mic, chat, browser or music."),
            ),
            (
                AudioPreset::SingleTrack,
                t("One track"),
                t("Everything mixed into a single audio track."),
            ),
        ];
        let options = presets
            .into_iter()
            .enumerate()
            .map(|(ix, (preset, title, desc))| {
                let on = current == preset;
                v_flex()
                    .id(("audio-preset", ix))
                    .w_full()
                    .gap(space::XXS)
                    .px(space::MD)
                    .py(space::SM)
                    .cursor_pointer()
                    .bg(look.c(|p| p.canvas))
                    .border_1()
                    .border_color(if on {
                        look.accent()
                    } else {
                        look.c(|p| p.border)
                    })
                    .rounded(size::RADIUS_LG)
                    .child(
                        div()
                            .text_size(text::BODY)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(look.c(|p| p.text))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child(desc),
                    )
                    .hover(|s| {
                        s.bg(if on {
                            look.c(|p| p.canvas)
                        } else {
                            look.c(|p| p.hover)
                        })
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit(cx, |c| {
                            c.audio_preset = preset;
                            let (split, mic) = match preset {
                                AudioPreset::Separate
                                | AudioPreset::GameDiscordMic
                                | AudioPreset::GameMic => (true, true),
                                AudioPreset::GameOnly => (true, false),
                                AudioPreset::SingleTrack => (false, true),
                            };
                            c.audio_split = split;
                            c.record_mic = mic;
                        });
                    }))
                    .test_support()
            });
        v_flex()
            .w_full()
            .gap(space::SM)
            .child(
                div()
                    .text_size(text::DETAIL)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(look.c(|p| p.text))
                    .child(t("Audio tracks")),
            )
            .child(v_flex().w_full().gap(space::XS).children(options))
            .into_any_element()
    }

    pub(super) fn record_mic_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let on = self.draft.record_mic;
        let default = Config::default().record_mic;
        setting_row(
            t("Record microphone"),
            Some(t("Off: no Mic track and the microphone is not opened.").into()),
            self.with_revert(
                Switch::new("record-mic")
                    .checked(on)
                    .label(on_off(on))
                    .tooltip(t("Record the microphone as its own track"))
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.edit(cx, |c| c.record_mic = on);
                    })),
                "record-mic",
                on != default,
                move |this, cx| this.edit(cx, |c| c.record_mic = default),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    pub(super) fn mic_noise_suppression_row(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.draft.mic_noise_suppression;
        let default = Config::default().mic_noise_suppression;
        setting_row(
            t("Mic noise suppression"),
            Some(t("Reduce background noise on the microphone (RNNoise).").into()),
            self.with_revert(
                Switch::new("mic-noise-suppression")
                    .checked(on)
                    .label(on_off(on))
                    .tooltip(t("Reduce background noise on the microphone (RNNoise)."))
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.edit(cx, |c| c.mic_noise_suppression = on);
                    })),
                "mic-noise-suppression",
                on != default,
                move |this, cx| this.edit(cx, |c| c.mic_noise_suppression = default),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    pub(super) fn mic_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let control: AnyElement = match &self.sources {
            Sources::Loading => h_flex()
                .id("mics-loading")
                .gap(space::SM)
                .child(reveal(
                    div().child(Spinner::new().xsmall().color(look.c(|p| p.text_muted))),
                    "mics-loading-spin",
                    cx,
                ))
                .child(note(t("Looking for microphones"), look))
                .into_any_element(),
            Sources::Failed(e) => {
                error_line("mics-error", format!("{e}."), look).into_any_element()
            }
            Sources::Ready(sources) if sources.is_empty() => note(
                t("No input microphones found. Nyxov records your system default microphone."),
                look,
            )
            .id("mics-empty")
            .into_any_element(),
            Sources::Ready(sources) => v_flex()
                .id("mic-list")
                .w_full()
                .gap(space::XS)
                .children(sources.iter().enumerate().map(|(ix, source)| {
                    let selected = source.is_default
                        || (self.mic_device.as_deref() == Some(source.name.as_str())
                            && !sources.iter().any(|s| s.is_default));
                    let source_clone = source.clone();
                    Button::new(("mic-source", ix))
                        .ghost()
                        .w_full()
                        .selected(selected)
                        .when(selected, |b| b.bg(look.c(|p| p.selected)))
                        .child(
                            h_flex()
                                .w_full()
                                .gap(space::SM)
                                .child(div().size(size::ICON).flex_shrink_0().when(
                                    selected,
                                    |el| {
                                        el.child(
                                            Icon::new(IconName::Check)
                                                .small()
                                                .text_color(look.c(|p| p.text)),
                                        )
                                    },
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(text::BODY)
                                        .text_color(look.c(|p| p.text))
                                        .child(source.description.clone()),
                                ),
                        )
                        .tooltip(tf("Use {0} as the Mic track input", &[&source.description]))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_mic(source_clone.clone(), cx);
                        }))
                }))
                .when_some(self.mic_error.clone(), |el, e| {
                    el.child(error_line("mic-error", e, look))
                })
                .test_support()
                .into_any_element(),
        };
        setting_block(
            t("Microphone"),
            // Windows has no public way to switch the default microphone.
            Some(if cfg!(windows) {
                t("The Mic track records the Windows default microphone. Change it in the Windows sound settings.").into()
            } else {
                t("Choose the input device recorded to the Mic track.").into()
            }),
            control,
            look,
        )
        .into_any_element()
    }

    // Clips & Hotkeys.

    /// A daemon switch of Clips & Storage with its ↺.
    #[allow(clippy::too_many_arguments)]
    fn clip_switch(
        &self,
        id: &'static str,
        title: &'static str,
        desc: Option<&'static str>,
        get: fn(&mut Config) -> &mut bool,
        on: bool,
        default: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let switch = Switch::new(id)
            .checked(on)
            .label(on_off(on))
            .on_click(cx.listener(move |this, on: &bool, _, cx| {
                let on = *on;
                this.edit(cx, |c| *get(c) = on);
            }));
        setting_row(
            title,
            desc.map(Into::into),
            self.with_revert(
                switch,
                id,
                on != default,
                move |this, cx| this.edit(cx, |c| *get(c) = default),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    fn clips_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let d = Config::default();
        let mut rows = vec![self.folder_row(look, cx), self.container_row(look, cx)];
        // Hidden until the Library can filter by game; shown while it is on
        // so a user who turned it on earlier can turn it off.
        if self.saved.organize_by_game {
            rows.push(self.clip_switch(
                "organize-by-game",
                t("Sort clips into game folders"),
                Some(t("Each clip goes into a subfolder named after the game.")),
                |c| &mut c.organize_by_game,
                self.draft.organize_by_game,
                d.organize_by_game,
                look,
                cx,
            ));
        }
        rows.extend([self.clip_switch(
            "notify",
            t("Desktop notification on save"),
            None,
            |c| &mut c.notify,
            self.draft.notify,
            d.notify,
            look,
            cx,
        )]);
        rows
    }

    /// The two columns: global daemon keys and the in-app shortcuts.
    fn hotkey_columns(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let heading = |label: &'static str| note(label, look).pb(space::XS);
        let mut global = vec![
            self.key_row(HotkeyField::Save, look, cx),
            self.key_row(HotkeyField::ToggleBuffer, look, cx),
            self.key_row(HotkeyField::ToggleRecording, look, cx),
        ];
        if !cfg!(windows) {
            global.push(self.evdev_row(look, cx));
        }
        // A fixed key, never changed: the empty reset slot keeps its keycap
        // on the same right edge as the rebindable ones.
        let mute = self.with_revert(keycap("Alt+1..9", look), "mute-track", false, |_, _| {}, cx);
        let shortcuts: Vec<AnyElement> = (0..SHORTCUTS.len())
            .map(|ix| self.shortcut_row(ix, look, cx))
            .chain([setting_row(t("Mute track"), None, mute, look).into_any_element()])
            .collect();
        // Stacked, not side by side: the global rows get the full width (one
        // line each), and the short in-app rows sit in a two-column grid.
        v_flex()
            .id("hotkey-columns")
            .w_full()
            .gap(space::MD)
            .child(heading(t("Global (Daemon)")))
            .children(global)
            .child(div().w_full().h(size::HAIRLINE).bg(look.c(|p| p.border)))
            .child(heading(t("In-App Shortcuts")))
            .child(
                div()
                    .id("app-shortcuts")
                    .w_full()
                    .grid()
                    .grid_cols(2)
                    .gap_x(space::XL)
                    .gap_y(space::MD)
                    .children(shortcuts)
                    .test_support(),
            )
            .into_any_element()
    }

    /// One in-app shortcut: its key cap records a new key on click.
    fn shortcut_row(&self, ix: usize, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let shortcut = &SHORTCUTS[ix];
        let key = shortcut.key_in(&self.shortcuts).to_string();
        let control: AnyElement = if self.recording_key == Some(KeyTarget::App(ix)) {
            v_flex()
                .items_end()
                .gap(space::XS)
                .child(
                    h_flex()
                        .id("shortcut-recorder")
                        .track_focus(&self.key_focus)
                        .key_context("KeyRecorder")
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            this.on_key(ev, window, cx)
                        }))
                        .h(size::SEGMENT_H)
                        .px(space::SM)
                        .border_2()
                        .border_color(look.c(|p| p.focus))
                        .rounded(size::RADIUS)
                        .child(note(t("Press the new key"), look))
                        .test_support(),
                )
                .when_some(self.key_error, |el, e| {
                    el.child(error_line("shortcut-error", e, look).test_support())
                })
                .into_any_element()
        } else {
            Button::new(("shortcut", ix))
                .outline()
                .small()
                .label(setup::shortcut_label(&key))
                .tooltip(t("Click, then press the new key"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.start_key_recording(KeyTarget::App(ix), window, cx)
                }))
                .into_any_element()
        };
        let control = self.with_revert(
            control,
            shortcut.id,
            key != shortcut.key,
            move |this, cx| {
                let _ = this.set_shortcut(ix, None, cx);
            },
            cx,
        );
        setting_row((shortcut.label)(), None, control, look).into_any_element()
    }

    // App & Appearance. These write `ui.toml` at once.

    pub(super) fn close_action_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let close_selected = match self.close_action {
            None => Some(0),
            Some(CloseAction::Tray) => Some(1),
            Some(CloseAction::Quit) => Some(2),
        };
        let entity = cx.entity();
        let close_control = segmented(
            "close-action",
            vec![
                Segment::new(t("Ask"), t("Ask what to do when closing the window")),
                // Short label: the long one spilled out in some languages.
                Segment::new(t("Tray"), t("Minimize to tray and keep recording")),
                Segment::new(t("Quit"), t("Stop the daemon and quit Nyxov completely")),
            ],
            close_selected,
            size::SEGMENT_WIDE_W,
            look,
            move |ix, _, cx| {
                let action = match ix {
                    1 => Some(CloseAction::Tray),
                    2 => Some(CloseAction::Quit),
                    _ => None,
                };
                entity.update(cx, |this, cx| this.set_close_action(action, cx));
            },
        );
        setting_row(
            t("When closing window"),
            Some(t("Choose whether clicking X keeps recording in the tray or quits Nyxov.").into()),
            self.with_revert(
                close_control,
                "close-action",
                self.close_action.is_some(),
                |this, cx| this.set_close_action(None, cx),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    fn set_close_action(&mut self, action: Option<CloseAction>, cx: &mut Context<Self>) {
        self.close_action = action;
        cx.emit(SetupEvent::CloseAction(action));
        cx.notify();
    }

    fn set_start_with_system(&mut self, on: bool, cx: &mut Context<Self>) {
        self.start_with_system = on;
        cx.emit(SetupEvent::StartWithSystem(on));
        cx.notify();
    }

    pub(super) fn start_with_system_row(
        &self,
        title: &'static str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.start_with_system;
        let default = Prefs::default().start_with_system;
        setting_row(
            title,
            Some(t("Record from login, with no window open.").into()),
            self.with_revert(
                Switch::new("start-with-system")
                    .checked(on)
                    .label(on_off(on))
                    .tooltip(t("Start the replay buffer when you log in"))
                    .on_click(
                        cx.listener(|this, on: &bool, _, cx| this.set_start_with_system(*on, cx)),
                    ),
                "start-with-system",
                on != default,
                move |this, cx| this.set_start_with_system(default, cx),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    /// Set the accent and apply it. `sync` writes it into the hex field
    /// (a preset or ↺; not while the user types there).
    pub(super) fn set_accent(&mut self, hex: String, sync: bool, cx: &mut Context<Self>) {
        if self.accent.eq_ignore_ascii_case(&hex) {
            return;
        }
        self.accent = hex.clone();
        self.sync_inputs |= sync;
        cx.emit(SetupEvent::Accent(hex));
        cx.notify();
    }

    fn accent_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let current = tokens::parse_hex(&self.accent).unwrap_or(tokens::DEFAULT_ACCENT);
        let dots = ACCENTS.iter().enumerate().map(|(ix, hex)| {
            let rgb = tokens::parse_hex(hex).unwrap_or(tokens::DEFAULT_ACCENT);
            div()
                .id(("accent", ix))
                .size(size::PILL_H)
                .rounded_full()
                .cursor_pointer()
                .bg(tokens::color(rgb))
                .border_2()
                .border_color(if rgb == current {
                    look.c(|p| p.text)
                } else {
                    look.c(|p| p.border)
                })
                .on_click(
                    cx.listener(move |this, _, _, cx| this.set_accent(hex.to_string(), true, cx)),
                )
                .test_support()
        });
        let control = h_flex().gap(space::SM).children(dots).child(
            h_flex()
                .gap(space::XS)
                .child(
                    div()
                        .id("accent-preview")
                        .flex_shrink_0()
                        .size(size::ICON)
                        .rounded_full()
                        .bg(tokens::color(current)),
                )
                .when_some(self.inputs.accent.clone(), |el, input| {
                    el.child(
                        div()
                            .w(size::NUMBER_W)
                            .child(Input::new(&input).id("accent-input")),
                    )
                }),
        );
        let default = Prefs::default().accent;
        let changed = current != tokens::DEFAULT_ACCENT;
        setting_row(
            t("Accent Color"),
            None,
            self.with_revert(
                control,
                "accent",
                changed,
                move |this, cx| this.set_accent(default.clone(), true, cx),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    fn app_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let entity = cx.entity();
        let themes = segmented(
            "theme",
            ThemeName::ALL
                .iter()
                .map(|th| Segment::new(th.label(), tf("Use the {0} theme", &[&th.label()])))
                .collect(),
            ThemeName::ALL.iter().position(|t| *t == self.look),
            size::THEME_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |_, cx| cx.emit(SetupEvent::Look(ThemeName::ALL[ix])));
            },
        );
        let entity = cx.entity();
        let scales = segmented(
            "ui-scale",
            UiScale::ALL
                .iter()
                .map(|s| {
                    let label = format!("{}%", s.percent());
                    let tip = tf("Show the interface at {0}", &[&label]);
                    Segment::new(label, tip)
                })
                .collect(),
            UiScale::ALL.iter().position(|s| *s == look.scale),
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |_, cx| cx.emit(SetupEvent::Scale(UiScale::ALL[ix])));
            },
        );
        let tint = self.tint_icons;
        vec![
            setting_row(
                t("Theme"),
                None,
                self.with_revert(
                    themes,
                    "theme",
                    self.look != ThemeName::default(),
                    |_, cx| cx.emit(SetupEvent::Look(ThemeName::default())),
                    cx,
                ),
                look,
            )
            .into_any_element(),
            self.accent_row(look, cx),
            setting_row(
                t("Tint app & tray icons with accent"),
                None,
                self.with_revert(
                    Switch::new("tint-icons")
                        .checked(tint)
                        .label(on_off(tint))
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            this.tint_icons = *on;
                            cx.emit(SetupEvent::TintIcons(*on));
                            cx.notify();
                        })),
                    "tint-icons",
                    !tint,
                    |this, cx| {
                        this.tint_icons = true;
                        cx.emit(SetupEvent::TintIcons(true));
                        cx.notify();
                    },
                    cx,
                ),
                look,
            )
            .into_any_element(),
            setting_row(
                t("Interface size"),
                None,
                self.with_revert(
                    scales,
                    "ui-scale",
                    look.scale != UiScale::default(),
                    |_, cx| cx.emit(SetupEvent::Scale(UiScale::default())),
                    cx,
                ),
                look,
            )
            .into_any_element(),
            self.language_row(look, cx),
        ]
    }

    fn set_language_pref(&mut self, lang: Language, cx: &mut Context<Self>) {
        self.language = lang;
        self.language_picker_open = false;
        cx.emit(SetupEvent::Language(lang));
        cx.notify();
    }

    fn language_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let setup = cx.entity();
        let entity = setup.clone();
        let look_copy = *look;
        let current_label: SharedString = match self.language {
            Language::Auto => {
                format!("{} ({})", t("Auto"), Language::Auto.resolve().native_name()).into()
            }
            lang => lang.native_name().into(),
        };
        let picker = gpui_kit::component::popover::Popover::new("language-popover")
            .anchor(gpui_kit::Anchor::TopRight)
            .trigger(
                Button::new("language-picker")
                    .outline()
                    .label(current_label)
                    .dropdown_caret(true)
                    .tooltip(t("Display language. Changes take effect immediately."))
                    .selected(self.language_picker_open),
            )
            .open(self.language_picker_open)
            .on_open_change(move |open, _, cx| {
                entity.update(cx, |this, cx| this.set_language_picker_open(*open, cx));
            })
            .content(move |_, _, cx| {
                let selected_lang = setup.read(cx).language;
                v_flex()
                    .id("language-list")
                    .w(size::POPOVER_W)
                    .max_h(size::PICKER_H)
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(look_copy.c(|p| p.border))
                    .rounded(size::RADIUS)
                    .children(Language::ALL.iter().enumerate().map(|(ix, &lang)| {
                        let selected = lang == selected_lang;
                        let setup = setup.clone();
                        let label: SharedString = if lang == Language::Auto {
                            t("Auto").into()
                        } else {
                            lang.native_name().into()
                        };
                        Button::new(("language-option", ix))
                            .ghost()
                            .w_full()
                            .selected(selected)
                            .when(selected, |b| b.bg(look_copy.c(|p| p.selected)))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap(space::SM)
                                    .child(div().size(size::ICON).flex_shrink_0().when(
                                        selected,
                                        |el| {
                                            el.child(
                                                Icon::new(IconName::Check)
                                                    .small()
                                                    .text_color(look_copy.c(|p| p.text)),
                                            )
                                        },
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(text::BODY)
                                            .text_color(look_copy.c(|p| p.text))
                                            .child(label),
                                    ),
                            )
                            .on_click(move |_, _, cx| {
                                setup.update(cx, |this, cx| this.set_language_pref(lang, cx));
                            })
                    }))
                    .test_support()
            });
        setting_row(
            t("Language"),
            None,
            self.with_revert(
                picker,
                "language",
                self.language != Language::Auto,
                |this, cx| this.set_language_pref(Language::Auto, cx),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    fn startup_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = vec![
            self.start_with_system_row(t("Start with system"), look, cx),
            self.close_action_row(look, cx),
        ];
        if cfg!(target_os = "linux") {
            let on = self.custom_titlebar;
            let set = |this: &mut Self, on: bool, cx: &mut Context<Self>| {
                this.custom_titlebar = on;
                cx.emit(SetupEvent::CustomTitlebar(on));
                cx.notify();
            };
            rows.push(
                setting_row(
                    t("Custom title bar (Linux)"),
                    Some(
                        t("Use client-side window decorations with integrated capture controls")
                            .into(),
                    ),
                    self.with_revert(
                        Switch::new("custom-titlebar")
                            .checked(on)
                            .label(on_off(on))
                            .on_click(
                                cx.listener(move |this, on: &bool, _, cx| set(this, *on, cx)),
                            ),
                        "custom-titlebar",
                        !on,
                        move |this, cx| set(this, true, cx),
                        cx,
                    ),
                    look,
                )
                .into_any_element(),
            );
        }
        rows
    }

    /// True when App & Appearance shows the defaults (Reset category is off).
    fn app_is_default(&self, look: &Look) -> bool {
        let d = Prefs::default();
        self.look == d.theme
            && look.scale == d.ui_scale
            && self.accent.eq_ignore_ascii_case(&d.accent)
            && self.tint_icons == d.tint_icons
            && self.language == d.language
            && self.start_with_system == d.start_with_system
            && self.close_action == d.close_action
            && self.custom_titlebar == d.custom_titlebar
    }

    // System & About.

    /// The check result, the release notes and the update buttons.
    fn update_status(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let check = |busy: bool, cx: &mut Context<Self>| {
            Button::new("check-update")
                .outline()
                .label(t("Check for updates"))
                .tooltip(t("Ask GitHub for the latest release"))
                .disabled(busy)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::CheckUpdate)))
        };
        let line = |text: String| {
            div()
                .id("update-status")
                .flex_1()
                .min_w_0()
                .font_features(crate::fonts::tnum())
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text))
                .child(text)
                .test_support()
        };
        let version = |state: &str| format!("Nyxov v{} · {state}", update::VERSION);
        let row = || h_flex().w_full().gap(space::MD);
        let busy = |text: String, cx: &mut Context<Self>| {
            row()
                .child(reveal(
                    div().child(Spinner::new().xsmall().color(look.c(|p| p.text_muted))),
                    "update-spin",
                    cx,
                ))
                .child(line(text))
                .child(check(true, cx))
                .into_any_element()
        };
        match &self.update {
            UpdateState::Idle => row()
                .child(line(version(t("Not checked yet."))))
                .child(check(false, cx))
                .into_any_element(),
            UpdateState::Checking => busy(version(t("Checking for updates...")), cx),
            UpdateState::UpToDate => row()
                .child(line(version(t("Up to date"))))
                .child(check(false, cx))
                .into_any_element(),
            UpdateState::Available(release) => {
                let can = self.opts.install.can_self_update();
                let page = release.page.clone();
                v_flex()
                    .w_full()
                    .gap(space::SM)
                    .child(
                        row()
                            .child(line(tf(
                                "Update available — Nyxov {0}.",
                                &[&release.version],
                            )))
                            .when(can, |el| {
                                el.child(
                                    Button::new("install-update")
                                        .primary()
                                        .label(t("Install"))
                                        .tooltip(t("Download, verify and install this version"))
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(SetupEvent::InstallUpdate)
                                        })),
                                )
                            })
                            .when(!page.is_empty(), |el| {
                                el.child(
                                    Button::new("release-page")
                                        .outline()
                                        .label(t("Release page"))
                                        .tooltip(page.clone())
                                        .on_click(
                                            cx.listener(move |_, _, _, cx| cx.open_url(&page)),
                                        ),
                                )
                            })
                            .child(check(false, cx)),
                    )
                    .child(
                        note(update::plain_notes(&release.notes, NOTES_MAX), look)
                            .id("update-notes"),
                    )
                    .children(self.opts.install.how_to_update().map(|how| note(how, look)))
                    .children(
                        self.opts
                            .install
                            .update_command(release)
                            .map(|cmd| command_box("about-copy-command", cmd, look)),
                    )
                    .into_any_element()
            }
            UpdateState::Installing(release) => {
                busy(tf("Installing Nyxov {0}...", &[&release.version]), cx)
            }
            UpdateState::Ready(version) => row()
                .child(line(tf(
                    "Nyxov {0} is ready. Restart to use it.",
                    &[version],
                )))
                .child(
                    Button::new("restart-update")
                        .primary()
                        .label(t("Restart"))
                        .tooltip(t("Close Nyxov and open the new version"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::Restart))),
                )
                .into_any_element(),
            UpdateState::Failed(e) => row()
                .child(
                    div()
                        .flex_1()
                        .child(error_line("update-status", e.clone(), look)),
                )
                .child(check(false, cx))
                .into_any_element(),
        }
    }

    /// Auto, Notify, Off (also in the wizard). Auto is off when this install cannot replace
    /// itself.
    pub(super) fn update_mode_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let blocked = (!self.opts.install.can_self_update()).then(|| {
            self.opts
                .install
                .how_to_update()
                .unwrap_or(t("This install cannot update itself."))
        });
        let tips = [
            t("Download and install new releases. A restart uses them."),
            t("Check once a day and show a note when a release is out."),
            t("Make no request to GitHub. You can still use Check for updates."),
        ];
        let entity = cx.entity();
        let control = segmented(
            "update-mode",
            UpdateMode::ALL
                .into_iter()
                .zip(tips)
                .map(|(mode, tip)| {
                    Segment::new(mode.label(), tip)
                        .disabled_because(blocked.filter(|_| mode == UpdateMode::Auto))
                })
                .collect(),
            UpdateMode::ALL.iter().position(|m| *m == self.updates),
            gpui_kit::rems(5.),
            look,
            move |ix, _, cx| {
                let mode = UpdateMode::ALL[ix];
                entity.update(cx, |this, cx| {
                    this.updates = mode;
                    cx.emit(SetupEvent::Updates(mode));
                    cx.notify();
                });
            },
        );
        setting_row(t("Update mode"), None, control.test_support(), look).into_any_element()
    }

    fn diagnostics_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let output: AnyElement = match &self.diagnostics {
            Diagnostics::Idle | Diagnostics::Running => h_flex()
                .id("diagnostics-running")
                .gap(space::SM)
                .child(reveal(
                    div().child(Spinner::new().xsmall().color(look.c(|p| p.text_muted))),
                    "diagnostics-spin",
                    cx,
                ))
                .child(note(t("Running nyxov doctor..."), look))
                .into_any_element(),
            Diagnostics::Failed(e) => {
                error_line("diagnostics-error", e.clone(), look).into_any_element()
            }
            Diagnostics::Ready(output) => v_flex()
                .w_full()
                .child("$ nyxov doctor")
                .children(strip_markdown_fences(output).lines().map(|line| {
                    div().child(if line.is_empty() {
                        " ".to_string()
                    } else {
                        line.to_string()
                    })
                }))
                .into_any_element(),
        };
        let doctor = div()
            .id("diagnostics-output")
            .w_full()
            .max_h(gpui_kit::rems(12.))
            .overflow_y_scroll()
            .p(space::MD)
            .bg(look.c(|p| p.canvas))
            .border_1()
            .border_color(look.c(|p| p.border))
            .rounded(size::RADIUS)
            .font_features(crate::fonts::tnum())
            .text_size(text::DETAIL)
            .text_color(look.c(|p| p.text))
            .child(output)
            .test_support();
        let tools = h_flex()
            .flex_wrap()
            .gap(space::SM)
            .child(
                Button::new("run-diagnostics")
                    .outline()
                    .label(t("Re-run doctor"))
                    .tooltip(t(
                        "Run nyxov doctor to inspect GPU, capture, audio and daemon health",
                    ))
                    .disabled(self.diagnostics == Diagnostics::Running)
                    .on_click(cx.listener(|this, _, _, cx| this.run_diagnostics(cx))),
            )
            .child(
                Button::new("copy-diagnostics")
                    .outline()
                    .icon(IconName::Copy)
                    .label(if self.diagnostics_copied {
                        t("Copied")
                    } else {
                        t("Copy report")
                    })
                    .tooltip(t(
                        "Copy the full report (logs, config, GPU, newest clip) to the clipboard",
                    ))
                    .disabled(self.diagnostics_busy)
                    .on_click(cx.listener(|this, _, _, cx| this.export_report(false, cx))),
            )
            .child(
                Button::new("save-report")
                    .outline()
                    .label(t("Save report"))
                    .tooltip(t("Save the full report as a text file next to your clips"))
                    .disabled(self.diagnostics_busy)
                    .on_click(cx.listener(|this, _, _, cx| this.export_report(true, cx))),
            )
            .child(
                Button::new("open-logs-folder")
                    .outline()
                    .icon(IconName::FolderOpen)
                    .label(t("Open logs folder"))
                    .tooltip(nyxov_core::config::state_dir().display().to_string())
                    .on_click(cx.listener(|this, _, _, cx| this.open_logs_folder(cx))),
            );
        #[allow(unused_mut)]
        let mut maintenance = h_flex()
            .flex_wrap()
            .gap(space::SM)
            .child(
                Button::new("run-wizard")
                    .outline()
                    .label(t("Run setup wizard again"))
                    .tooltip(t("Open the first-launch setup with your current settings"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::RunWizard))),
            )
            .child(
                Button::new("reset-all")
                    .outline()
                    .border_color(look.c(|p| p.danger_text))
                    .text_color(look.c(|p| p.danger_text))
                    .label(t("Reset all settings"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm = Some(Confirm::ResetAll);
                        cx.notify();
                    })),
            );
        #[cfg(not(target_os = "windows"))]
        if let update::InstallKind::AppImage(image) = &self.opts.install {
            let image = image.clone();
            maintenance = maintenance.child(
                Button::new("uninstall")
                    .danger()
                    .label(t("Remove Nyxov from this PC"))
                    .tooltip(t(
                        "Deletes the Nyxov app file, its app menu entry and its start at login. \
                         Your clips and settings stay.",
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm = Some(Confirm::Uninstall(image.clone()));
                        cx.notify();
                    })),
            );
        }
        vec![
            doctor.into_any_element(),
            tools
                .when_some(self.diagnostics_error.clone(), |el, e| {
                    el.child(error_line("logs-folder-error", e, look))
                })
                .when_some(self.diagnostics_saved.clone(), |el, m| {
                    el.child(note(m, look))
                })
                .into_any_element(),
            div()
                .w_full()
                .h(size::HAIRLINE)
                .bg(look.c(|p| p.border))
                .into_any_element(),
            maintenance
                .when_some(self.uninstall_error.clone(), |el, e| {
                    el.child(error_line("uninstall-error", e, look))
                })
                .into_any_element(),
        ]
    }

    fn about_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let link = |id: &'static str, icon: Icon, label: &'static str, url: &'static str| {
            Button::new(id)
                .outline()
                .icon(icon)
                .label(label)
                .tooltip(url)
                .on_click(cx.listener(move |_, _, _, cx| cx.open_url(url)))
        };
        let identity = h_flex()
            .id("about-identity")
            .gap(space::MD)
            .child(super::super::app::brand_mark(look).size(size::TARGET))
            .child(
                v_flex()
                    .child(
                        div()
                            .id("about-version")
                            .font_features(crate::fonts::tnum())
                            .text_size(text::BODY)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(look.c(|p| p.text))
                            .child(tf(
                                "Nyxov v{0} — Lightweight native game clip recorder",
                                &[&update::VERSION],
                            ))
                            .test_support(),
                    )
                    .child(note(t("MIT License"), look)),
            );
        vec![
            identity.into_any_element(),
            h_flex()
                .gap(space::SM)
                .child(link(
                    "about-releases",
                    Icon::empty().path(BRAND_GITHUB),
                    t("GitHub Releases"),
                    RELEASES,
                ))
                .child(link(
                    "about-kofi",
                    Icon::empty().path(BRAND_KOFI),
                    t("Support on Ko-fi"),
                    KOFI,
                ))
                .child(link(
                    "about-site",
                    Icon::new(Lucide::Link),
                    t("Website"),
                    SITE,
                ))
                .child(link(
                    "about-faq",
                    Icon::new(Lucide::CircleQuestionMark),
                    t("FAQ"),
                    FAQ,
                ))
                .into_any_element(),
            note(
                tf("Powered by {0}", &[&"FFmpeg · PipeWire · GPUI · gpui-kit"]),
                look,
            )
            .into_any_element(),
        ]
    }

    /// The destructive confirm (mockup 05 pattern): Reset all settings, or
    /// Remove Nyxov from this PC.
    fn confirm_dialog(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let confirm = self.confirm.clone()?;
        let (title, body, yes): (_, SharedString, _) = match &confirm {
            Confirm::ResetAll => (
                t("Reset all settings?"),
                t("Every setting goes back to its default and the daemon restarts. Your clips and the clip folder stay.").into(),
                t("Reset all"),
            ),
            Confirm::Uninstall(image) => {
                let config = nyxov_core::config::config_path();
                let config_dir = config.parent().unwrap_or(&config).display().to_string();
                (
                    t("Remove Nyxov from this PC?"),
                    tf(
                        "Nyxov quits and deletes {0}. Your clips stay in {1}. \
                         Your settings stay in {2}.",
                        &[
                            &image.display(),
                            &self.draft.resolved_save_dir().display(),
                            &config_dir,
                        ],
                    )
                    .into(),
                    t("Remove Nyxov"),
                )
            }
        };
        let footer = h_flex()
            .child(
                Button::new("confirm-cancel")
                    .outline()
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm = None;
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(
                Button::new("confirm-yes")
                    .danger()
                    .label(yes)
                    .on_click(cx.listener(move |this, _, _, cx| match confirm.clone() {
                        Confirm::ResetAll => this.reset_all(cx),
                        #[cfg(not(target_os = "windows"))]
                        Confirm::Uninstall(image) => this.uninstall(image, cx),
                        #[cfg(target_os = "windows")]
                        Confirm::Uninstall(_) => {}
                    })),
            );
        Some(modal(
            "confirm-dialog",
            Some(Icon::new(IconName::TriangleAlert)),
            title,
            size::DIALOG_W,
            div()
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text_muted))
                .child(body),
            Some(footer),
            cx.listener(|this, _, _, cx| {
                this.confirm = None;
                cx.notify();
            }),
            look,
            cx.reduce_motion(),
        ))
    }

    // The page.

    /// The cards of `category`, top to bottom.
    fn sections(&self, category: Category, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match category {
            Category::Capture => vec![
                card(
                    "source-card",
                    t("Capture Source"),
                    self.capture_rows(look, cx),
                    look,
                ),
                card(
                    "replay-card",
                    t("Replay & Quality"),
                    self.recording_rows(look, cx),
                    look,
                ),
                card(
                    "gpu-card",
                    t("Graphics card (GPU)"),
                    self.gpu_rows(look, cx),
                    look,
                ),
                card(
                    "troubleshooting-card",
                    t("Troubleshooting"),
                    self.troubleshooting_rows(look, cx),
                    look,
                ),
            ],
            Category::Audio => vec![
                card(
                    "tracks-card",
                    t("Audio Tracks"),
                    vec![
                        self.audio_preset_row(look, cx),
                        self.split_row(look, cx),
                        self.playing_now(look, cx),
                        self.exclude_apps_row(look, cx),
                    ],
                    look,
                ),
                card(
                    "input-card",
                    t("Microphone"),
                    vec![
                        self.record_mic_row(look, cx),
                        self.mic_noise_suppression_row(look, cx),
                        self.mic_row(look, cx),
                    ],
                    look,
                ),
            ],
            Category::Clips => vec![
                card(
                    "clips-card",
                    t("Clips & Storage"),
                    self.clips_rows(look, cx),
                    look,
                ),
                card(
                    "hotkeys-card",
                    t("Global Hotkeys & App Shortcuts"),
                    vec![self.hotkey_columns(look, cx)],
                    look,
                ),
                card(
                    "sounds-card",
                    t("Sound Cues"),
                    vec![self.sound_row(look, cx)],
                    look,
                ),
            ],
            Category::App => vec![
                card(
                    "look-card",
                    t("Theme & Accent"),
                    self.app_rows(look, cx),
                    look,
                ),
                card(
                    "startup-card",
                    t("Startup & Window"),
                    self.startup_rows(look, cx),
                    look,
                ),
            ],
            Category::System => vec![
                card(
                    "updates-card",
                    t("Updates"),
                    vec![self.update_status(look, cx), self.update_mode_row(look, cx)],
                    look,
                ),
                card(
                    "diagnostics-card",
                    t("Diagnostics & Maintenance"),
                    self.diagnostics_rows(look, cx),
                    look,
                ),
                card(
                    "about-card",
                    t("About Nyxov"),
                    self.about_rows(look, cx),
                    look,
                ),
            ],
        }
    }

    fn nav_icon(category: Category) -> Icon {
        match category {
            Category::Capture => Icon::new(Lucide::Video),
            Category::Audio => Icon::empty().path(VOLUME_ON),
            Category::Clips => Icon::new(Lucide::Scissors),
            Category::App => Icon::new(IconName::Palette),
            Category::System => Icon::new(IconName::Info),
        }
    }

    /// True when Reset category has nothing to reset.
    fn category_is_default(&self, category: Category, look: &Look) -> bool {
        match category {
            Category::App => self.app_is_default(look),
            Category::Clips => {
                self.shortcuts.is_empty() && setup::is_recommended(category, &self.draft)
            }
            c => setup::is_recommended(c, &self.draft),
        }
    }

    pub(super) fn render_settings(
        &mut self,
        category: Category,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // The doctor box runs on the first open of System & About.
        if category == Category::System
            && self.opts.background
            && self.diagnostics == Diagnostics::Idle
        {
            self.run_diagnostics(cx);
        }
        let nav = v_flex()
            .id("settings-nav")
            .flex_shrink_0()
            .w(size::SETTINGS_NAV)
            .h_full()
            .py(space::SM)
            .bg(look.c(|p| p.panel))
            .border_r_1()
            .border_color(look.c(|p| p.border))
            .children(Category::ALL.iter().enumerate().map(|(ix, c)| {
                let selected = *c == category;
                let look = *look;
                let c = *c;
                let button = Button::new(("settings-category", ix))
                    .ghost()
                    .w_full()
                    .h(size::TARGET)
                    .selected(selected)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_mode(super::Mode::Settings(c), cx)
                    }));
                // The highlight, the text colour and the accent bar ease
                // between tabs.
                Eased::new(("settings-category-ease", ix), selected, move |t| {
                    let fg = Look::mix(look.c(|p| p.text_muted), look.c(|p| p.text), t);
                    div()
                        .relative()
                        .w_full()
                        .child(
                            button
                                .rounded_none()
                                .bg(Look::mix(look.c(|p| p.panel), look.c(|p| p.selected), t))
                                .text_color(fg)
                                // The Button centres its label. A child that
                                // fills the button keeps the text at the
                                // leading edge.
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .gap(space::SM)
                                        .px(space::SM)
                                        .child(Self::nav_icon(c).small().text_color(fg))
                                        .child(c.label()),
                                ),
                        )
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(size::NAV_ACCENT)
                                .bg(look.accent())
                                .opacity(t),
                        )
                        .into_any_element()
                })
            }));
        let reset = (category != Category::System).then(|| {
            Button::new("reset-category")
                .ghost()
                .small()
                .icon(Icon::new(Lucide::RotateCcw))
                .label(t("Reset category"))
                .text_color(look.c(|p| p.text_muted))
                .disabled(self.category_is_default(category, look))
                .on_click(cx.listener(move |this, _, _, cx| this.reset_recommended(category, cx)))
        });
        let header = h_flex()
            .id("settings-header")
            .flex_shrink_0()
            .h(size::BAR)
            .px(space::XL)
            .gap(space::MD)
            .border_b_1()
            .border_color(look.c(|p| p.border))
            .child(
                div()
                    .flex_1()
                    .text_size(text::READOUT)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(look.c(|p| p.text))
                    .child(category.label()),
            )
            .children(reset);
        let page = v_flex()
            .id(("settings-page", category as usize))
            .w_full()
            .max_w(size::SETTINGS_W)
            .mx_auto()
            .gap(space::LG)
            .children(self.sections(category, look, cx))
            .test_support();
        let content = div()
            .id("settings-content")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(space::XXL)
            .py(space::XL)
            .child(reveal(page, ("settings-reveal", self.page_seq), cx))
            .test_support();
        h_flex()
            .id("settings")
            .relative()
            .size_full()
            .items_start()
            .bg(look.c(|p| p.canvas))
            .child(nav)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(header)
                    .child(content)
                    .children(self.save_bar(category, look, cx)),
            )
            .children(self.confirm_dialog(look, cx))
            .test_support()
    }

    /// The bar of unsaved daemon changes: only on the `config.toml` tabs,
    /// only while the draft differs from the file or a save failed.
    fn save_bar(
        &self,
        category: Category,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !category.in_config() || !(self.is_dirty() || self.save_error.is_some()) {
            return None;
        }
        let (status, color): (SharedString, _) = match &self.save_error {
            Some(e) => (e.clone().into(), look.c(|p| p.danger_text)),
            None => (t("Unsaved daemon changes").into(), look.c(|p| p.text_muted)),
        };
        Some(
            h_flex()
                .id("settings-footer")
                .flex_shrink_0()
                .w_full()
                .px(space::XL)
                .py(space::SM)
                .gap(space::MD)
                .bg(look.c(|p| p.panel))
                .border_t_1()
                .border_color(look.c(|p| p.border))
                .child(
                    div()
                        .id("settings-status")
                        .flex_1()
                        .min_w_0()
                        .text_size(text::BODY)
                        .text_color(color)
                        .child(status)
                        .test_support(),
                )
                .child(
                    Button::new("settings-discard")
                        .outline()
                        .label(t("Discard"))
                        .tooltip(t("Drop the unsaved changes"))
                        .on_click(cx.listener(|this, _, _, cx| this.discard(cx))),
                )
                .child(
                    Button::new("settings-save")
                        .primary()
                        .label(if self.restarts_daemon() {
                            t("Save & Restart Daemon (Ctrl+S)")
                        } else {
                            t("Save (Ctrl+S)")
                        })
                        .tooltip(t("Write config.toml"))
                        .on_click(cx.listener(|this, _, _, cx| this.save(false, cx))),
                )
                .test_support()
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{seconds_label, strip_markdown_fences};

    #[test]
    fn strips_surrounding_markdown_code_fences() {
        assert_eq!(
            strip_markdown_fences("```text\nNyxov: 0.1.0\nDaemon: running\n```\n"),
            "Nyxov: 0.1.0\nDaemon: running"
        );
        assert_eq!(strip_markdown_fences("```\nplain line\n```"), "plain line");
        assert_eq!(
            strip_markdown_fences("Nyxov: 0.1.0\nDaemon: stopped"),
            "Nyxov: 0.1.0\nDaemon: stopped"
        );
    }

    #[test]
    fn replay_lengths_read_short() {
        assert_eq!(seconds_label(15), "15s");
        assert_eq!(seconds_label(60), "1m");
        assert_eq!(seconds_label(90), "90s");
    }
}
