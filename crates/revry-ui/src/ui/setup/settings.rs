//! The settings page: a category list and three tiers in each category
//! (spec section 3.4): the Recommended reset, the simple controls and the
//! Advanced drawer. A save bar at the bottom writes `config.toml`.

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::input::Input;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div,
};
use revry_core::profile::Vendor;

use super::{Diagnostics, HotkeyField, Mode, Num, Setup, SetupEvent, Sources, running_row};
use crate::assets::{LIFE_BUOY, MONITOR, SAVE, VIDEO, VOLUME_ON, WRENCH};
use crate::i18n::{Language, t, tf};
use crate::prefs::CloseAction;
use crate::setup::{self, BUFFER_CHOICES, Category, FPS_CHOICES, Quality};
use crate::tokens::{Look, ThemeName, TypePreset, UiScale, size, space, text};
use crate::ui::stage::reveal;
use crate::ui::widgets::{
    Eased, Segment, command_box, enter, error_line, note, recommended_button, section_header,
    segmented, setting_block, setting_row, settings_card,
};
use crate::update::{self, UpdateState};

/// The links of the Help and About pages: label and address.
pub const LINKS: [(&str, &str); 4] = [
    ("GitHub", "https://github.com/spizganed/revry"),
    ("Releases", "https://github.com/spizganed/revry/releases"),
    (
        "Report a bug",
        "https://github.com/spizganed/revry/issues/new/choose",
    ),
    ("Support on Ko-fi", "https://ko-fi.com/spizganed"),
];

/// How many characters of the release notes the pages show.
pub(super) const NOTES_MAX: usize = 600;

/// Generations with an AV1 encoder.
const AV1_GENERATIONS: [&str; 3] = ["ada", "rdna3", "rdna4"];

fn seconds_label(s: u32) -> String {
    if s >= 60 && s.is_multiple_of(60) {
        format!("{} min", s / 60)
    } else {
        format!("{s} s")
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

impl Setup {
    fn category_lead(category: Category) -> &'static str {
        match category {
            Category::Recording => {
                t("How the replay buffer encodes. The GPU profile sets the defaults.")
            }
            Category::Capture => t("What Revry keeps in the replay buffer, and when."),
            Category::Audio => t("How app sound splits into the tracks of a clip."),
            Category::Saving => t("Where clips go, their format, and how you save one."),
            Category::Appearance => {
                t("Theme, type and size. They change at once and stay on this PC.")
            }
            Category::Updates => t("The version, and when Revry looks for a new one."),
            Category::Help => t("Check that Revry works, find its logs, report a bug."),
            Category::Setup => t("Go through the first-time setup again."),
            Category::About => t("What Revry is, and where to find it."),
        }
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
            size::SEGMENT_MID_W,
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
            size::SEGMENT_MID_W,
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
        let quality = Quality::of(self.draft.encode.quality, base_quality);
        let quality_control = segmented(
            "quality",
            vec![
                Segment::new(t("High"), t("Better picture, bigger files")),
                Segment::new(t("Balanced"), t("The GPU profile value")),
                Segment::new(t("Small"), t("Smaller files, softer picture")),
            ],
            quality.map(|q| q as usize),
            size::SEGMENT_WIDE_W,
            look,
            move |ix, _, cx| {
                let v = Quality::ALL[ix].value(base_quality);
                entity.update(cx, |this, cx| this.edit(cx, |c| c.encode.quality = v));
            },
        );
        let buffer_hint: SharedString =
            match setup::video_bitrate_kbps(self.recommended(), &self.draft.encode) {
                Some(kbps) => tf(
                    "The buffer lives in RAM. {0}",
                    &[&setup::buffer_ram_text(kbps, buffer)],
                ),
                None => t("The buffer lives in RAM. Longer needs more memory.").to_string(),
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
        vec![
            setting_row(
                t("Replay length"),
                Some(buffer_hint),
                v_flex()
                    .max_w_full()
                    .items_end()
                    .gap(space::SM)
                    .child(buffer_control)
                    .when(buffer_custom, |el| {
                        el.child(self.num_input(Num::Buffer, t("s, or m:ss"), None, look))
                    }),
                look,
            )
            .into_any_element(),
            setting_row(
                t("Frame rate"),
                Some(t("Match your game or monitor.").into()),
                v_flex()
                    .max_w_full()
                    .items_end()
                    .gap(space::SM)
                    .child(fps_control)
                    .when(fps_custom, |el| {
                        el.child(self.num_input(Num::Fps, "fps", None, look))
                    }),
                look,
            )
            .into_any_element(),
            setting_row(t("Quality"), Some(quality_hint), quality_control, look).into_any_element(),
        ]
    }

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
                Segment::new(t("Tray"), t("Minimize to tray and keep recording")),
                Segment::new(t("Quit"), t("Stop the daemon and quit Revry completely")),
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
                entity.update(cx, |this, cx| {
                    this.close_action = action;
                    cx.emit(SetupEvent::CloseAction(action));
                    cx.notify();
                });
            },
        );
        setting_row(
            t("When closing window"),
            Some(t("Choose whether clicking X keeps recording in the tray or quits Revry.").into()),
            close_control,
            look,
        )
        .into_any_element()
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

    fn num_row(
        &self,
        num: Num,
        title: &'static str,
        unit: &'static str,
        hint: String,
        disabled: Option<&'static str>,
        look: &Look,
    ) -> AnyElement {
        let hint = match disabled {
            Some(reason) => format!("{hint} {reason}"),
            None => hint,
        };
        let control = self.num_input(num, unit, disabled, look);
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
                            "This GPU has no AV1 encoder; Revry would fall back to HEVC",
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
        let profile_value = |v: Option<u32>| v.map_or(t("no value").to_string(), |v| v.to_string());
        let r = profile.as_ref();
        vec![
            setting_row(
                t("Codec"),
                Some(t("HEVC is the safe default.").into()),
                codec_control,
                look,
            )
            .into_any_element(),
            setting_row(
                t("Rate control"),
                Some(t("CQP keeps the quality; VBR and CBR keep the size.").into()),
                rc_control,
                look,
            )
            .into_any_element(),
            self.num_row(
                Num::Quality,
                t("Quality value"),
                "QP",
                tf(
                    "CQP value or VBR target. Profile: {0}.",
                    &[&profile_value(
                        r.and_then(|r| r.cqp_value.or(r.target_quality)),
                    )],
                ),
                None,
                look,
            ),
            self.num_row(
                Num::Bitrate,
                t("Bitrate"),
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
            ),
            setting_row(
                t("NVENC preset"),
                Some(if nvenc {
                    t("p1 is the fastest, p7 the best.").into()
                } else {
                    t("VA-API has no presets.").into()
                }),
                preset_control,
                look,
            )
            .into_any_element(),
            self.num_row(
                Num::BFrames,
                t("B-frames"),
                t("frames"),
                tf(
                    "Revry keeps it within what the GPU supports. Profile: {0}.",
                    &[&r.map_or("2".to_string(), |r| r.b_frames.to_string())],
                ),
                None,
                look,
            ),
            self.num_row(
                Num::Gop,
                t("Keyframe interval"),
                "s",
                tf(
                    "Shorter makes trims more exact, files bigger. Profile: {0} s.",
                    &[&r.map_or("2".to_string(), |r| r.keyframe_interval_sec.to_string())],
                ),
                None,
                look,
            ),
        ]
    }

    pub(super) fn start_with_system_row(
        &self,
        title: &'static str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.start_with_system;
        setting_row(
            title,
            Some(t("Record from login, with no window open.").into()),
            Switch::new("start-with-system")
                .checked(on)
                .label(if on { t("On") } else { t("Off") })
                .tooltip(t("Start the replay buffer when you log in"))
                .on_click(cx.listener(|this, on: &bool, _, cx| {
                    this.start_with_system = *on;
                    cx.emit(SetupEvent::StartWithSystem(*on));
                    cx.notify();
                })),
            look,
        )
        .into_any_element()
    }

    pub(super) fn record_mic_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let on = self.draft.record_mic;
        setting_row(
            t("Record microphone"),
            Some(t("Off: no Mic track and the microphone is not opened.").into()),
            Switch::new("record-mic")
                .checked(on)
                .label(if on { t("On") } else { t("Off") })
                .tooltip(t("Record the microphone as its own track"))
                .on_click(cx.listener(|this, on: &bool, _, cx| {
                    let on = *on;
                    this.edit(cx, |c| c.record_mic = on);
                })),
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
                t("No input microphones found. Revry records your system default microphone."),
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
                                            gpui_kit::component::Icon::new(IconName::Check)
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

    fn exclude_apps_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let setup = cx.entity();
        let entity = setup.clone();
        let look_copy = *look;
        let picker = gpui_kit::component::popover::Popover::new("exclude-running-popover")
            .anchor(gpui_kit::Anchor::TopLeft)
            .trigger(
                Button::new("pick-exclude-app")
                    .outline()
                    .label(t("Pick a running app"))
                    .dropdown_caret(true)
                    .tooltip(t("Choose a running app to exclude from audio capture"))
                    .selected(self.exclude_picker_open),
            )
            .open(self.exclude_picker_open)
            .on_open_change(move |open, _, cx| {
                entity.update(cx, |this, cx| this.set_exclude_picker_open(*open, cx));
            })
            .content(move |_, _, cx| {
                let this = setup.read(cx);
                let excluded: Vec<String> = this
                    .draft
                    .audio_exclude
                    .iter()
                    .map(|a| a.to_lowercase())
                    .collect();
                let body: AnyElement = match &this.running {
                    super::Running::Loading => h_flex()
                        .id("exclude-running-loading")
                        .gap(space::SM)
                        .child(reveal(
                            div().child(
                                Spinner::new().xsmall().color(look_copy.c(|p| p.text_muted)),
                            ),
                            "exclude-running-spin",
                            cx,
                        ))
                        .child(note(t("Looking for running apps"), &look_copy))
                        .into_any_element(),
                    super::Running::Ready(list) if list.is_empty() => v_flex()
                        .items_start()
                        .gap(space::SM)
                        .child(note(t("No running apps found."), &look_copy))
                        .into_any_element(),
                    super::Running::Ready(list) => v_flex()
                        .id("exclude-running-list")
                        .max_h(size::PICKER_H)
                        .overflow_y_scroll()
                        .border_1()
                        .border_color(look_copy.c(|p| p.border))
                        .rounded(size::RADIUS)
                        .children(list.iter().enumerate().map(|(ix, app)| {
                            let is_added = excluded.contains(&app.name.to_lowercase());
                            let setup = setup.clone();
                            let name = app.name.clone();
                            running_row(app, ix, is_added, &look_copy).child(
                                Button::new(("pick-exclude-running", ix))
                                    .small()
                                    .outline()
                                    .label(if is_added {
                                        t("Excluded")
                                    } else {
                                        t("Exclude")
                                    })
                                    .disabled(is_added)
                                    .tooltip(tf("Never record audio from {0}", &[&name]))
                                    .on_click(move |_, _, cx| {
                                        setup
                                            .update(cx, |this, cx| this.pick_exclude_app(&name, cx))
                                    }),
                            )
                        }))
                        .into_any_element(),
                };
                v_flex()
                    .w(size::POPOVER_W)
                    .gap(space::SM)
                    .child(
                        div()
                            .text_size(text::BODY)
                            .text_color(look_copy.c(|p| p.text))
                            .child(t("Exclude a running app")),
                    )
                    .child(body)
            });
        let chips = self
            .draft
            .audio_exclude
            .iter()
            .enumerate()
            .map(|(ix, app)| {
                h_flex()
                    .id(("exclude-chip", ix))
                    .gap(space::XS)
                    .pl(space::SM)
                    .h(size::SEGMENT_H)
                    .border_1()
                    .border_color(look.c(|p| p.border))
                    .rounded(size::RADIUS)
                    .bg(look.c(|p| p.canvas))
                    .child(
                        div()
                            .font_family(look.mono_font())
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text))
                            .child(app.clone()),
                    )
                    .child(
                        Button::new(("remove-exclude-app", ix))
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .tooltip(tf("Remove {0}", &[app]))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.remove_exclude_app(ix, cx)),
                            ),
                    )
                    .test_support()
            });
        let editor = v_flex()
            .items_start()
            .gap(space::SM)
            .child(picker)
            .child(
                h_flex()
                    .gap(space::SM)
                    .when_some(self.inputs.exclude_app.clone(), |el, input| {
                        el.child(
                            div()
                                .w(size::FIELD_W)
                                .child(Input::new(&input).id("exclude-app-input")),
                        )
                    })
                    .child(
                        Button::new("add-exclude-app")
                            .outline()
                            .icon(IconName::Plus)
                            .label(t("Add"))
                            .tooltip(t("Exclude this app from audio capture (Enter)"))
                            .on_click(cx.listener(|this, _, _, cx| this.add_exclude_app(cx))),
                    ),
            )
            .when_some(self.exclude_error, |el, e| {
                el.child(error_line("exclude-app-error", e, look))
            })
            .map(|el| {
                if self.draft.audio_exclude.is_empty() {
                    el.child(note(
                        t("No excluded apps. Add an app (e.g. spotify) to never record its audio."),
                        look,
                    ))
                } else {
                    el.child(
                        h_flex()
                            .id("exclude-chips")
                            .flex_wrap()
                            .gap(space::SM)
                            .children(chips),
                    )
                }
            });
        setting_block(
            t("Excluded apps"),
            Some(t("Apps whose audio is never recorded.").into()),
            editor,
            look,
        )
        .into_any_element()
    }

    fn notify_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let notify = self.draft.notify;
        setting_row(
            t("Notification"),
            Some(t("A desktop notification with the file name.").into()),
            Switch::new("notify")
                .checked(notify)
                .label(if notify { t("On") } else { t("Off") })
                .tooltip(t("Show a notification when a clip is saved"))
                .on_click(cx.listener(|this, on: &bool, _, cx| {
                    let on = *on;
                    this.edit(cx, |c| c.notify = on);
                })),
            look,
        )
        .into_any_element()
    }

    fn organize_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let on = self.draft.organize_by_game;
        setting_row(
            t("Sort clips into game folders"),
            Some(t("Each clip goes into a subfolder named after the game.").into()),
            Switch::new("organize-by-game")
                .checked(on)
                .label(if on { t("On") } else { t("Off") })
                .tooltip(t("Save clips in a folder per game"))
                .on_click(cx.listener(|this, on: &bool, _, cx| {
                    let on = *on;
                    this.edit(cx, |c| c.organize_by_game = on);
                })),
            look,
        )
        .into_any_element()
    }

    pub(super) fn language_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let setup = cx.entity();
        let entity = setup.clone();
        let look_copy = *look;
        let current_label: SharedString = match self.language {
            Language::Auto => format!(
                "{} ({})",
                t("System default"),
                Language::Auto.resolve().native_name()
            )
            .into(),
            lang => lang.native_name().into(),
        };
        let picker = gpui_kit::component::popover::Popover::new("language-popover")
            .anchor(gpui_kit::Anchor::TopLeft)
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
                            t("System default").into()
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
                                                gpui_kit::component::Icon::new(IconName::Check)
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
                                setup.update(cx, |this, cx| {
                                    this.language = lang;
                                    this.language_picker_open = false;
                                    cx.emit(SetupEvent::Language(lang));
                                    cx.notify();
                                });
                            })
                    }))
                    .test_support()
            });
        setting_row(
            t("Language"),
            Some(t("Display language. Changes take effect immediately.").into()),
            picker,
            look,
        )
        .into_any_element()
    }

    pub(super) fn theme_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.look.0;
        let entity = cx.entity();
        let themes = segmented(
            "theme",
            ThemeName::ALL
                .iter()
                .map(|th| Segment::new(th.label(), tf("Use the {0} theme", &[&th.label()])))
                .collect(),
            ThemeName::ALL.iter().position(|t| *t == theme),
            size::THEME_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |_, cx| {
                    cx.emit(SetupEvent::Look(Some(ThemeName::ALL[ix]), None))
                });
            },
        );
        setting_row(
            t("Theme"),
            Some(t("OLED Pitch is pure black for OLED screens.").into()),
            themes,
            look,
        )
        .into_any_element()
    }

    fn appearance_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let preset = self.look.1;
        let entity = cx.entity();
        let presets = segmented(
            "type-preset",
            TypePreset::ALL
                .iter()
                .map(|p| Segment::new(p.label(), tf("Use {0}", &[&p.label()])))
                .collect(),
            TypePreset::ALL.iter().position(|p| *p == preset),
            size::PRESET_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |_, cx| {
                    cx.emit(SetupEvent::Look(None, Some(TypePreset::ALL[ix])))
                });
            },
        );
        let entity = cx.entity();
        let scales = segmented(
            "ui-scale",
            UiScale::ALL
                .iter()
                .map(|s| {
                    let label = format!("{} %", s.percent());
                    let tip = tf("Show the interface at {0}", &[&label]);
                    Segment::new(label, tip)
                })
                .collect(),
            UiScale::ALL.iter().position(|s| *s == look.scale),
            size::SEGMENT_MID_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |_, cx| cx.emit(SetupEvent::Scale(UiScale::ALL[ix])));
            },
        );
        vec![
            self.language_row(look, cx),
            self.theme_row(look, cx),
            setting_row(
                t("Type"),
                Some(t("The mono face shows every number.").into()),
                presets,
                look,
            )
            .into_any_element(),
            setting_row(
                t("Interface size"),
                Some(t("All text and controls grow or shrink together.").into()),
                scales,
                look,
            )
            .into_any_element(),
        ]
    }

    fn link_button(ix: usize, label: &'static str, cx: &mut Context<Self>) -> Button {
        let url = LINKS[ix].1;
        Button::new(("about-link", ix))
            .outline()
            .label(label)
            .tooltip(url)
            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(url)))
    }

    fn updates_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = vec![
            setting_block(t("Version"), None, self.update_status(look, cx), look)
                .into_any_element(),
        ];
        rows.extend(self.update_mode_rows(look, cx));
        vec![settings_card("updates-card", None, rows, look)]
    }

    fn help_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let report = setting_row(
            t("Found a bug?"),
            Some(t("Open an issue on GitHub. Paste the diagnostics report into it.").into()),
            Self::link_button(2, t("Report a bug"), cx),
            look,
        )
        .into_any_element();
        vec![settings_card(
            "help-card",
            None,
            vec![
                self.diagnostics_row(look, cx),
                self.logs_folder_row(look, cx),
                report,
            ],
            look,
        )]
    }

    fn setup_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let run = setting_row(
            t("Run first-time setup again"),
            Some(t("Open the first-launch setup with your current settings").into()),
            Button::new("run-wizard")
                .outline()
                .icon(IconName::RotateCw)
                .label(t("Run setup again"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.run_setup_confirm = true;
                    cx.notify();
                })),
            look,
        )
        .into_any_element();
        #[allow(unused_mut)]
        let mut cards = vec![settings_card("setup-card", None, vec![run], look)];
        #[cfg(not(target_os = "windows"))]
        if let update::InstallKind::AppImage(image) = &self.opts.install {
            cards.push(settings_card(
                "uninstall-card",
                None,
                vec![self.uninstall_row(image, look, cx)],
                look,
            ));
        }
        cards
    }

    /// The confirmation over the Setup page.
    fn run_setup_dialog(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.run_setup_confirm {
            return None;
        }
        let card = v_flex()
            .id("run-setup-dialog")
            .w(size::DIALOG_W)
            .max_w_full()
            .p(space::XL)
            .gap(space::MD)
            .bg(look.c(|p| p.panel))
            .border_1()
            .border_color(look.c(|p| p.border))
            .rounded(size::RADIUS_LG)
            .child(
                div()
                    .text_size(text::TITLE)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(look.c(|p| p.text))
                    .child(t("Run first-time setup again?")),
            )
            .child(
                div()
                    .text_size(text::BODY)
                    .text_color(look.c(|p| p.text_muted))
                    .child(t(
                        "Opens the first-time setup. Your clips and current settings stay until \
                         you change them.",
                    )),
            )
            .child(
                h_flex()
                    .gap(space::SM)
                    .pt(space::XS)
                    .child(
                        Button::new("run-setup-yes")
                            .primary()
                            .label(t("Yes"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_setup_confirm = false;
                                cx.emit(SetupEvent::RunWizard);
                            })),
                    )
                    .child(
                        Button::new("run-setup-no")
                            .outline()
                            .label(t("No"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_setup_confirm = false;
                                cx.notify();
                            })),
                    ),
            )
            .test_support();
        let scrim = div()
            .id("run-setup-overlay")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui_kit::black().opacity(0.6))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(enter(card, "run-setup-card", cx.reduce_motion()));
        Some(reveal(scrim, "run-setup-in", cx))
    }

    fn about_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let icon = gpui_kit::img(std::sync::Arc::new(gpui_kit::Image::from_bytes(
            gpui_kit::ImageFormat::Png,
            include_bytes!("../../../../../assets/icons/hicolor/128x128.png").to_vec(),
        )))
        .flex_shrink_0()
        .size(size::ABOUT_ICON);
        let identity = h_flex()
            .id("about-identity")
            .w_full()
            .gap(space::LG)
            .py(space::SM)
            .child(icon)
            .child(
                v_flex()
                    .gap(space::XXS)
                    .child(
                        div()
                            .text_size(text::TITLE)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(look.c(|p| p.text))
                            .child("Revry"),
                    )
                    .child(
                        div()
                            .id("about-version")
                            .font_family(look.mono_font())
                            .text_size(text::BODY)
                            .text_color(look.c(|p| p.text))
                            .child(tf("Version {0}", &[&update::VERSION]))
                            .test_support(),
                    )
                    .child(note(
                        t("Instant replay clips with hardware encoding."),
                        look,
                    ))
                    .child(note(t("MIT license"), look)),
            );
        let links = h_flex()
            .id("about-links")
            .flex_wrap()
            .gap(space::SM)
            .child(Self::link_button(1, t("Releases"), cx))
            .child(Self::link_button(3, t("Support on Ko-fi"), cx));
        vec![
            settings_card("about-card", None, vec![identity.into_any_element()], look),
            settings_card(
                "links-card",
                None,
                vec![
                    setting_block(
                        t("Links"),
                        Some(t("Built with FFmpeg, PipeWire, GPUI and gpui-kit.").into()),
                        links,
                        look,
                    )
                    .into_any_element(),
                ],
                look,
            ),
        ]
    }

    /// Remove the AppImage from this PC: a button, then a confirmation.
    #[cfg(not(target_os = "windows"))]
    fn uninstall_row(
        &self,
        image: &std::path::Path,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = if self.uninstall_confirm {
            let image = image.to_path_buf();
            let config = revry_core::config::config_path();
            let config_dir = config.parent().unwrap_or(&config).display().to_string();
            v_flex()
                .w_full()
                .items_start()
                .gap(space::SM)
                .child(
                    div()
                        .id("uninstall-confirm-text")
                        .text_size(text::BODY)
                        .text_color(look.c(|p| p.text))
                        .child(tf(
                            "Revry quits and deletes {0}. Your clips stay in {1}. \
                             Your settings stay in {2}.",
                            &[
                                &image.display(),
                                &self.draft.resolved_save_dir().display(),
                                &config_dir,
                            ],
                        )),
                )
                .child(
                    h_flex()
                        .gap(space::SM)
                        .child(
                            Button::new("uninstall-confirm")
                                .danger()
                                .label(t("Remove Revry"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.uninstall(image.clone(), cx)
                                })),
                        )
                        .child(
                            Button::new("uninstall-cancel")
                                .outline()
                                .label(t("Cancel"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.uninstall_confirm = false;
                                    cx.notify();
                                })),
                        ),
                )
        } else {
            v_flex().w_full().items_start().gap(space::SM).child(
                Button::new("uninstall")
                    .danger()
                    .label(t("Remove Revry from this PC"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.uninstall_confirm = true;
                        cx.notify();
                    })),
            )
        };
        setting_block(
            t("Remove Revry from this PC"),
            Some(
                t(
                    "Deletes the Revry app file, its app menu entry and its start at login. \
                   Your clips and settings stay.",
                )
                .into(),
            ),
            body.when_some(self.uninstall_error.clone(), |el, e| {
                el.child(error_line("uninstall-error", e, look))
            }),
            look,
        )
        .into_any_element()
    }

    fn diagnostics_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let running = self.diagnostics == Diagnostics::Running;
        let has_output = matches!(
            self.diagnostics,
            Diagnostics::Ready(_) | Diagnostics::Failed(_)
        );
        let run_label = match self.diagnostics {
            Diagnostics::Idle => t("Run diagnostics"),
            Diagnostics::Running => t("Running..."),
            Diagnostics::Ready(_) | Diagnostics::Failed(_) => t("Re-run"),
        };
        let copy_label = if self.diagnostics_copied {
            t("Copied")
        } else {
            t("Copy for bug report")
        };
        let buttons = h_flex()
            .flex_wrap()
            .gap(space::SM)
            .child(
                Button::new("run-diagnostics")
                    .outline()
                    .label(run_label)
                    .tooltip(t(
                        "Run revry doctor to inspect GPU, capture, audio and daemon health",
                    ))
                    .disabled(running)
                    .on_click(cx.listener(|this, _, _, cx| this.run_diagnostics(cx))),
            )
            .child(
                Button::new("copy-diagnostics")
                    .outline()
                    .icon(IconName::Copy)
                    .label(copy_label)
                    .tooltip(t("Copy the diagnostics output to the clipboard"))
                    .disabled(!has_output)
                    .on_click(cx.listener(|this, _, _, cx| this.copy_diagnostics(cx))),
            );
        let body: AnyElement = match &self.diagnostics {
            Diagnostics::Idle => note(
                t("Click Run diagnostics to check GPU, capture, audio and daemon status."),
                look,
            )
            .into_any_element(),
            Diagnostics::Running => h_flex()
                .id("diagnostics-running")
                .gap(space::SM)
                .child(reveal(
                    div().child(Spinner::new().xsmall().color(look.c(|p| p.text_muted))),
                    "diagnostics-spin",
                    cx,
                ))
                .child(note(t("Running revry doctor..."), look))
                .into_any_element(),
            Diagnostics::Failed(e) => {
                error_line("diagnostics-error", e.clone(), look).into_any_element()
            }
            Diagnostics::Ready(output) => {
                let display = strip_markdown_fences(output);
                div()
                    .id("diagnostics-output")
                    .w_full()
                    .min_h(gpui_kit::rems(11.25))
                    .max_h(gpui_kit::rems(16.25))
                    .overflow_y_scroll()
                    .p(space::MD)
                    .bg(look.c(|p| p.panel))
                    .border_1()
                    .border_color(look.c(|p| p.border))
                    .rounded(size::RADIUS)
                    .font_family(look.mono_font())
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text))
                    .child(
                        v_flex()
                            .w_full()
                            .pb(space::XS)
                            .children(display.lines().map(|line| {
                                div().child(if line.is_empty() {
                                    " ".to_string()
                                } else {
                                    line.to_string()
                                })
                            })),
                    )
                    .test_support()
                    .into_any_element()
            }
        };
        setting_block(
            t("Diagnostics"),
            Some(t("Run revry doctor and copy the output for bug reports.").into()),
            v_flex()
                .w_full()
                .items_start()
                .gap(space::SM)
                .child(buttons)
                .child(body),
            look,
        )
        .into_any_element()
    }

    fn logs_folder_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let dir = revry_core::config::state_dir().display().to_string();
        setting_block(
            t("Logs & state"),
            Some(t("Local Revry state, socket and log files.").into()),
            v_flex()
                .w_full()
                .items_start()
                .gap(space::SM)
                .child(
                    div()
                        .id("logs-folder-path")
                        .font_family(look.mono_font())
                        .text_size(text::DETAIL)
                        .text_color(look.c(|p| p.text_muted))
                        .child(dir),
                )
                .child(
                    Button::new("open-logs-folder")
                        .outline()
                        .icon(IconName::FolderOpen)
                        .label(t("Open logs folder"))
                        .tooltip(t(
                            "Open the Revry logs and state folder in the file manager",
                        ))
                        .on_click(cx.listener(|this, _, _, cx| this.open_logs_folder(cx))),
                )
                .when_some(self.diagnostics_error.clone(), |el, e| {
                    el.child(error_line("logs-folder-error", e, look))
                }),
            look,
        )
        .into_any_element()
    }

    /// The check result, the release notes and the update buttons.
    fn update_status(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let check = |label: &'static str, busy: bool, cx: &mut Context<Self>| {
            Button::new("check-update")
                .outline()
                .label(label)
                .tooltip(t("Ask GitHub for the latest release"))
                .disabled(busy)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::CheckUpdate)))
        };
        let line = |text: String| {
            div()
                .id("update-status")
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text))
                .child(text)
                .test_support()
        };
        let busy = |text: String| {
            h_flex()
                .id("update-status")
                .gap(space::SM)
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text))
                .child(reveal(
                    div().child(Spinner::new().xsmall().color(look.c(|p| p.text_muted))),
                    "update-spin",
                    cx,
                ))
                .child(text)
                .test_support()
        };
        let column = v_flex().w_full().gap(space::SM).items_start();
        match &self.update {
            UpdateState::Idle => column
                .child(line(t("Not checked yet.").into()))
                .child(check(t("Check for updates"), false, cx)),
            UpdateState::Checking => column
                .child(busy(t("Checking for updates...").into()))
                .child(check(t("Check for updates"), true, cx)),
            UpdateState::UpToDate => column
                .child(line(tf(
                    "Up to date — Revry {0} is the latest version.",
                    &[&update::VERSION],
                )))
                .child(check(t("Check for updates"), false, cx)),
            UpdateState::Available(release) => {
                let can = self.opts.install.can_self_update();
                let page = release.page.clone();
                column
                    .child(line(tf(
                        "Update available — Revry {0}.",
                        &[&release.version],
                    )))
                    .child(
                        div()
                            .id("update-notes")
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child(update::plain_notes(&release.notes, NOTES_MAX)),
                    )
                    .children(self.opts.install.how_to_update().map(|how| note(how, look)))
                    .children(
                        self.opts
                            .install
                            .update_command(release)
                            .map(|cmd| command_box("about-copy-command", cmd, look)),
                    )
                    .child(
                        h_flex()
                            .gap(space::SM)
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
                            .child(check(t("Check for updates"), false, cx)),
                    )
            }
            UpdateState::Installing(release) => column
                .child(busy(tf("Installing Revry {0}...", &[&release.version])))
                .child(check(t("Check for updates"), true, cx)),
            UpdateState::Ready(version) => column
                .child(line(tf(
                    "Revry {0} is ready. Restart to use it.",
                    &[version],
                )))
                .child(
                    Button::new("restart-update")
                        .primary()
                        .label(t("Restart"))
                        .tooltip(t("Close Revry and open the new version"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::Restart))),
                ),
            UpdateState::Failed(e) => column
                .child(error_line("update-status", e.clone(), look))
                .child(check(t("Check for updates"), false, cx)),
        }
        .into_any_element()
    }

    /// The cards of `category`, top to bottom.
    fn sections(&self, category: Category, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let card = |id: &'static str, header: &'static str, rows: Vec<AnyElement>| {
            settings_card(id, Some(header), rows, look)
        };
        match category {
            Category::Recording => vec![
                card("gpu-card", t("GPU"), self.gpu_rows(look, cx)),
                card("replay-card", t("Replay"), self.recording_rows(look, cx)),
                self.advanced_card(look, cx),
                card(
                    "startup-card",
                    t("Startup"),
                    vec![
                        self.start_with_system_row(t("Start with system"), look, cx),
                        self.close_action_row(look, cx),
                    ],
                ),
            ],
            Category::Capture => vec![card(
                "source-card",
                t("Source"),
                self.capture_rows(false, look, cx),
            )],
            Category::Audio => {
                let mut tracks = self.audio_rows(look, cx);
                tracks.push(self.exclude_apps_row(look, cx));
                vec![
                    card("tracks-card", t("Tracks"), tracks),
                    card(
                        "input-card",
                        t("Input"),
                        vec![self.record_mic_row(look, cx), self.mic_row(look, cx)],
                    ),
                ]
            }
            Category::Saving => {
                let mut keys = vec![
                    self.key_row(HotkeyField::Save, look, cx),
                    self.key_row(HotkeyField::ToggleBuffer, look, cx),
                    self.key_row(HotkeyField::ToggleRecording, look, cx),
                ];
                if !cfg!(windows) {
                    keys.push(self.evdev_row(look, cx));
                }
                vec![
                    card(
                        "clips-card",
                        t("Clips"),
                        vec![
                            self.folder_row(look, cx),
                            self.container_row(look, cx),
                            self.notify_row(look, cx),
                            self.organize_row(look, cx),
                        ],
                    ),
                    card("hotkeys-card", t("Hotkeys"), keys),
                    card("sounds-card", t("Sounds"), vec![self.sound_row(look, cx)]),
                ]
            }
            Category::Appearance => {
                vec![card("look-card", t("Look"), self.appearance_rows(look, cx))]
            }
            Category::Updates => self.updates_rows(look, cx),
            Category::Help => self.help_rows(look, cx),
            Category::Setup => self.setup_rows(look, cx),
            Category::About => self.about_rows(look, cx),
        }
    }

    /// The encoder values behind a toggle: most users never need them.
    fn advanced_card(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let category = Category::Recording;
        let open = self.advanced[category as usize];
        v_flex()
            .id("advanced")
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .pb(space::SM)
                    .child(div().flex_1().child(section_header(t("Encoder"), look)))
                    .child(
                        Button::new("advanced-toggle")
                            .small()
                            .ghost()
                            .icon(if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .label(if open { t("Hide") } else { t("Show") })
                            .tooltip(if open {
                                t("Hide the advanced controls")
                            } else {
                                t("Show the advanced controls")
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.advanced[category as usize] = !open;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                Collapsible::new()
                    .motion_id(("advanced-drawer", category as usize))
                    .open(open)
                    .content(
                        div().id("advanced-body").w_full().child(settings_card(
                            "encoder-card",
                            None,
                            self.recording_advanced(look, cx),
                            look,
                        ))
                        .test_support(),
                    ),
            )
            .when(!open, |el| {
                el.child(
                    note(
                        t("Codec, rate control and keyframes. An empty field uses the profile value."),
                        look,
                    )
                    .px(space::XS),
                )
            })
            .into_any_element()
    }

    fn nav_icon(category: Category) -> Icon {
        match category {
            Category::Recording => Icon::empty().path(VIDEO),
            Category::Capture => Icon::empty().path(MONITOR),
            Category::Audio => Icon::empty().path(VOLUME_ON),
            Category::Saving => Icon::empty().path(SAVE),
            Category::Appearance => Icon::new(IconName::Palette),
            Category::Updates => Icon::new(IconName::RefreshCw),
            Category::Help => Icon::empty().path(LIFE_BUOY),
            Category::Setup => Icon::empty().path(WRENCH),
            Category::About => Icon::new(IconName::Info),
        }
    }

    pub(super) fn render_settings(
        &mut self,
        category: Category,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let header = h_flex()
            .id("settings-header")
            .flex_shrink_0()
            .h(size::BAR)
            .px(space::MD)
            .gap(space::MD)
            .bg(look.c(|p| p.panel))
            .border_b_1()
            .border_color(look.c(|p| p.border))
            .child(
                Button::new("settings-back")
                    .ghost()
                    .icon(IconName::ArrowLeft)
                    .label(t("Clips"))
                    .tooltip(if self.is_dirty() {
                        t("Back to the clips (Esc). Your unsaved changes stay here.")
                    } else {
                        t("Back to the clips (Esc)")
                    })
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::Close))),
            )
            .child(
                div()
                    .text_size(text::TITLE)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(look.c(|p| p.text))
                    .child(t("Settings")),
            );
        let nav = v_flex()
            .id("settings-nav")
            .flex_shrink_0()
            .w(size::SETTINGS_NAV)
            .h_full()
            .p(space::SM)
            .gap(space::XS)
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
                    .h(size::SEGMENT_H)
                    .tooltip(Self::category_lead(c))
                    .selected(selected)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_mode(Mode::Settings(c), cx)),
                    );
                // The highlight, the text colour and the Vermilion bar ease
                // between categories.
                Eased::new(("settings-category-ease", ix), selected, move |t| {
                    let fg = Look::mix(look.c(|p| p.text_muted), look.c(|p| p.text), t);
                    div()
                        .relative()
                        .w_full()
                        .child(
                            button
                                .bg(Look::mix(look.c(|p| p.panel), look.c(|p| p.selected), t))
                                .text_color(fg)
                                // The Button centres its label. A child that
                                // fills the button keeps the text at the
                                // leading edge.
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .gap(space::SM)
                                        .child(Self::nav_icon(c).small().text_color(fg))
                                        .child(c.label()),
                                ),
                        )
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top(space::XS)
                                .bottom(space::XS)
                                .w(size::NAV_ACCENT)
                                .rounded_full()
                                .bg(look.c(|p| p.signal))
                                .opacity(t),
                        )
                        .into_any_element()
                })
            }));
        let recommended: Option<AnyElement> = match category {
            // The GPU card of Recording holds its reset.
            Category::Recording
            | Category::Updates
            | Category::Help
            | Category::Setup
            | Category::About => None,
            Category::Appearance => {
                let already = self.look == (ThemeName::default(), TypePreset::default())
                    && look.scale == UiScale::default();
                Some(
                    recommended_button(
                        "recommended",
                        t("Recommended"),
                        t("Studio Charcoal with Ubuntu and Cascadia Mono at 100 %"),
                        already,
                        look,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.reset_recommended(Category::Appearance, cx)
                    }))
                    .into_any_element(),
                )
            }
            c => {
                let already = setup::is_recommended(c, &self.draft);
                Some(
                    recommended_button(
                        "recommended",
                        t("Recommended"),
                        t("Load the recommended values of this category"),
                        already,
                        look,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.reset_recommended(c, cx)))
                    .into_any_element(),
                )
            }
        };
        let page = v_flex()
            .id(("settings-page", category as usize))
            .w_full()
            .max_w(size::SETTINGS_W)
            .gap(space::XL)
            .child(
                h_flex()
                    .items_end()
                    .gap(space::LG)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(space::XXS)
                            .child(
                                div()
                                    .text_size(text::READOUT)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(look.c(|p| p.text))
                                    .child(category.label()),
                            )
                            .child(note(Self::category_lead(category), look)),
                    )
                    .children(recommended),
            )
            .children(self.sections(category, look, cx))
            .test_support();
        let content = div()
            .id("settings-content")
            .size_full()
            .overflow_y_scroll()
            .px(space::XXL)
            .pt(space::XL)
            // Room for the unsaved-changes bar over the last card.
            .pb(size::DIRTY_BAR_ROOM)
            .child(reveal(page, ("settings-reveal", self.page_seq), cx))
            .test_support();
        v_flex()
            .id("settings")
            .relative()
            .size_full()
            .bg(look.c(|p| p.canvas))
            .child(header)
            .child(
                h_flex().flex_1().min_h_0().items_start().child(nav).child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(content)
                        .child(self.dirty_bar(look, cx)),
                ),
            )
            .children(self.run_setup_dialog(look, cx))
            .test_support()
    }

    /// The bar of unsaved changes. It floats over the bottom of the page
    /// and rises in while the draft differs from the file, a save failed,
    /// or the Saved note shows. Reduced motion keeps a fade.
    fn dirty_bar(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let dirty = self.is_dirty();
        let show = dirty || self.save_error.is_some() || self.saved_note.is_some();
        let (status, status_color): (SharedString, _) = match (&self.save_error, &self.saved_note) {
            (Some(e), _) => (e.clone().into(), look.c(|p| p.danger_text)),
            (None, _) if dirty && self.daemon_running => (
                t("Unsaved changes. Saving restarts the replay buffer.").into(),
                look.c(|p| p.text),
            ),
            (None, _) if dirty => (t("Unsaved changes.").into(), look.c(|p| p.text)),
            (None, Some((_, note))) => (note.clone(), look.c(|p| p.text)),
            (None, None) => (t("Unsaved changes.").into(), look.c(|p| p.text)),
        };
        let bar = h_flex()
            .id("settings-footer")
            .w(size::DIRTY_BAR_W)
            .max_w_full()
            .py(space::SM)
            .pl(space::LG)
            .pr(space::SM)
            .gap(space::MD)
            .bg(look.c(|p| p.panel))
            .border_1()
            .border_color(look.c(|p| p.tick))
            .rounded(size::RADIUS_LG)
            .shadow(look.card_shadow(1.0))
            .child(
                div()
                    .id("settings-status")
                    .flex_1()
                    .min_w_0()
                    .text_size(text::DETAIL)
                    .text_color(status_color)
                    .child(status)
                    .test_support(),
            )
            .when(dirty, |el| {
                el.child(
                    Button::new("settings-discard")
                        .ghost()
                        .label(t("Discard"))
                        .tooltip(t("Drop the unsaved changes"))
                        .on_click(cx.listener(|this, _, _, cx| this.discard(cx))),
                )
                .child(
                    Button::new("settings-save")
                        .primary()
                        .label(t("Save"))
                        .tooltip(t("Write config.toml (Ctrl+S)"))
                        .on_click(cx.listener(|this, _, _, cx| this.save(false, cx))),
                )
            })
            .test_support();
        let shift = size::ENTER_SHIFT * 2.;
        let reduce = cx.reduce_motion();
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(space::LG)
            .px(space::XL)
            .flex()
            .justify_center()
            .child(
                Eased::new("dirty-bar", show, move |t| {
                    if t <= 0.001 {
                        return div().into_any_element();
                    }
                    let rise = if reduce {
                        gpui_kit::px(0.)
                    } else {
                        shift * (1.0 - t)
                    };
                    bar.relative().top(rise).opacity(t).into_any_element()
                })
                .spring(crate::tokens::Motion::slide_spring()),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::strip_markdown_fences;

    #[test]
    fn strips_surrounding_markdown_code_fences() {
        assert_eq!(
            strip_markdown_fences("```text\nRevry: 0.1.0\nDaemon: running\n```\n"),
            "Revry: 0.1.0\nDaemon: running"
        );
        assert_eq!(strip_markdown_fences("```\nplain line\n```"), "plain line");
        assert_eq!(
            strip_markdown_fences("Revry: 0.1.0\nDaemon: stopped"),
            "Revry: 0.1.0\nDaemon: stopped"
        );
    }
}
