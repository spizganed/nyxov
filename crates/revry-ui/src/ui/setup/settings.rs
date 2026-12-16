//! The settings page: a category list and three tiers in each category
//! (spec section 3.4): the Recommended reset, the simple controls and the
//! Advanced drawer. A save bar at the bottom writes `config.toml`.

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::input::Input;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div,
};
use revry_audio::RoutingRules;
use revry_core::profile::Vendor;

use super::{Diagnostics, Mode, Num, Setup, SetupEvent, Sources, running_row};
use crate::i18n::{Language, t, tf};
use crate::prefs::CloseAction;
use crate::setup::{self, BUFFER_CHOICES, Category, FPS_CHOICES, Quality};
use crate::tokens::{Look, ThemeName, TypePreset, size, space, text};
use crate::ui::stage::reveal;
use crate::ui::widgets::{
    Eased, Segment, command_box, error_line, field_row, note, recommended_button, segmented,
};
use crate::update::{self, UpdateState};

/// The links of the About page: label and address.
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
            Category::Cloud => t("Upload clips to your own cloud drive or home NAS."),
            Category::Appearance => t("Theme and type. They change at once and stay on this PC."),
            Category::About => t("The version, the links and the updates."),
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
            field_row(
                t("Replay length"),
                Some(buffer_hint),
                v_flex()
                    .gap(space::SM)
                    .child(buffer_control)
                    .when(buffer_custom, |el| {
                        el.child(self.num_input(Num::Buffer, t("s, or m:ss"), None, look))
                    }),
                look,
            )
            .into_any_element(),
            field_row(
                t("Frame rate"),
                Some(t("Match your game or monitor.").into()),
                v_flex()
                    .gap(space::SM)
                    .child(fps_control)
                    .when(fps_custom, |el| {
                        el.child(self.num_input(Num::Fps, "fps", None, look))
                    }),
                look,
            )
            .into_any_element(),
            field_row(t("Quality"), Some(quality_hint), quality_control, look).into_any_element(),
            self.start_with_system_row(t("Start with system"), look, cx),
            self.close_action_row(look, cx),
            field_row(t("GPU"), None, self.gpu_panel(look), look).into_any_element(),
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
        field_row(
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
            .gap(space::XS)
            .child(
                h_flex()
                    .gap(space::SM)
                    .child(
                        div().w(size::NUMBER_W).child(
                            Input::new(&field.input)
                                .id(("num-input", num as usize))
                                .small()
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
        field_row(title, Some(hint.into()), control, look).into_any_element()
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
            field_row(
                t("Codec"),
                Some(t("HEVC is the safe default.").into()),
                codec_control,
                look,
            )
            .into_any_element(),
            field_row(t("Rate control"), None, rc_control, look).into_any_element(),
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
            field_row(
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
            note(
                t("An empty field uses the profile value. The replay buffer always lives in RAM."),
                look,
            )
            .into_any_element(),
        ]
    }

    pub(super) fn start_with_system_row(
        &self,
        title: &'static str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.start_with_system;
        field_row(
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
                        .small()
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
        field_row(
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
                    .small()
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
                                    .xsmall()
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
                            .xsmall()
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
                                .child(Input::new(&input).id("exclude-app-input").small()),
                        )
                    })
                    .child(
                        Button::new("add-exclude-app")
                            .small()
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
        field_row(
            t("Excluded apps"),
            Some(t("Apps whose audio is never recorded.").into()),
            editor,
            look,
        )
        .into_any_element()
    }

    fn audio_advanced(&self, look: &Look) -> Vec<AnyElement> {
        let _ = RoutingRules::default();
        vec![
            field_row(
                t("Per-app tracks"),
                Some(t("Automatic").into()),
                note(
                    t("Each app that plays audio gets its own track named after the app, plus All (mixed) and Mic."),
                    look,
                ),
                look,
            )
            .into_any_element(),
            note(
                t("Turn Split tracks off to put every app into one Desktop track (plus Mic)."),
                look,
            )
            .into_any_element(),
        ]
    }

    fn saving_advanced(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let notify = self.draft.notify;
        let evdev = self.draft.hotkey.evdev;
        vec![
            field_row(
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
            .into_any_element(),
            field_row(
                t("Input devices"),
                Some(
                    t("Read the key from /dev/input when your desktop has no shortcut portal (requires input group). Leave off for anti-cheat games.")
                        .into(),
                ),
                Switch::new("evdev")
                    .checked(evdev)
                    .label(if evdev { t("On") } else { t("Off") })
                    .tooltip(t("Read the save key from the input devices"))
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.edit(cx, |c| c.hotkey.evdev = on);
                    })),
                look,
            )
            .into_any_element(),
        ]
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
                    .small()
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
                            .small()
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
        field_row(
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
        field_row(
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
        vec![
            self.language_row(look, cx),
            self.theme_row(look, cx),
            field_row(
                t("Type"),
                Some(t("The mono face shows every number.").into()),
                presets,
                look,
            )
            .into_any_element(),
        ]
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
            .children(LINKS.into_iter().enumerate().map(|(ix, (label, url))| {
                Button::new(("about-link", ix))
                    .small()
                    .outline()
                    .label(match ix {
                        1 => t("Releases"),
                        2 => t("Report a bug"),
                        3 => t("Support on Ko-fi"),
                        _ => label,
                    })
                    .tooltip(url)
                    .on_click(cx.listener(move |_, _, _, cx| cx.open_url(url)))
            }));
        let mut rows = vec![
            identity.into_any_element(),
            field_row(t("Links"), None, links, look).into_any_element(),
            field_row(t("Version"), None, self.update_status(look, cx), look).into_any_element(),
        ];
        rows.extend(self.update_mode_rows(look, cx));
        rows.push(self.diagnostics_row(look, cx));
        rows.push(self.logs_folder_row(look, cx));
        rows.push(
            field_row(
                t("Credits"),
                None,
                note(
                    t("Built with FFmpeg, PipeWire, GPUI and gpui-kit. Cloud upload uses rclone."),
                    look,
                ),
                look,
            )
            .into_any_element(),
        );
        rows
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
                    .small()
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
                    .small()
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
                    .min_h(gpui_kit::px(180.))
                    .max_h(gpui_kit::px(260.))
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
        field_row(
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
        field_row(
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
                        .small()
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
                .small()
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
                                        .small()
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
                                        .small()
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
                        .small()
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
                    .small()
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
            .gap(space::XXS)
            .bg(look.c(|p| p.panel))
            .border_r_1()
            .border_color(look.c(|p| p.border))
            .children(Category::ALL.iter().enumerate().map(|(ix, c)| {
                let selected = *c == category;
                let look = *look;
                let c = *c;
                let button = Button::new(("settings-category", ix))
                    .small()
                    .ghost()
                    .w_full()
                    // The Button centres its label. A child that fills the
                    // button keeps the nav text at the leading edge.
                    .child(div().flex_1().child(c.label()))
                    .tooltip(Self::category_lead(c))
                    .selected(selected)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_mode(Mode::Settings(c), cx)),
                    );
                // The highlight and text colour ease between categories.
                Eased::new(("settings-category-ease", ix), selected, move |t| {
                    button
                        .bg(Look::mix(look.c(|p| p.panel), look.c(|p| p.selected), t))
                        .text_color(Look::mix(look.c(|p| p.text_muted), look.c(|p| p.text), t))
                        .into_any_element()
                })
            }))
            .child(div().flex_1())
            .child(
                Button::new("run-wizard")
                    .small()
                    .ghost()
                    .w_full()
                    .child(div().flex_1().child(t("Run setup again")))
                    .tooltip(t("Open the first-launch setup with your current settings"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::RunWizard))),
            );
        let recommended: Option<AnyElement> = match category {
            Category::Cloud | Category::About => None,
            Category::Appearance => {
                let already = self.look == (ThemeName::default(), TypePreset::default());
                Some(
                    recommended_button(
                        "recommended",
                        t("Recommended"),
                        t("Studio Charcoal with Ubuntu and Cascadia Mono"),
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
                let tip = if c == Category::Recording {
                    t("Load the defaults of this GPU profile")
                } else {
                    t("Load the recommended values of this category")
                };
                Some(
                    recommended_button("recommended", t("Recommended"), tip, already, look, cx)
                        .on_click(cx.listener(move |this, _, _, cx| this.reset_recommended(c, cx)))
                        .into_any_element(),
                )
            }
        };
        let (rows, advanced): (Vec<AnyElement>, Vec<AnyElement>) = match category {
            Category::Recording => (
                self.recording_rows(look, cx),
                self.recording_advanced(look, cx),
            ),
            Category::Capture => (self.capture_rows(false, look, cx), Vec::new()),
            Category::Audio => {
                let mut rows = self.audio_rows(look, cx);
                rows.push(self.mic_row(look, cx));
                rows.push(self.exclude_apps_row(look, cx));
                (rows, self.audio_advanced(look))
            }
            Category::Saving => {
                let mut rows = vec![self.folder_row(look, cx), self.container_row(look, cx)];
                rows.extend(self.key_rows(look, cx));
                (rows, self.saving_advanced(look, cx))
            }
            Category::Cloud => (vec![self.cloud.clone().into_any_element()], Vec::new()),
            Category::Appearance => (self.appearance_rows(look, cx), Vec::new()),
            Category::About => (self.about_rows(look, cx), Vec::new()),
        };
        let open = self.advanced[category as usize];
        let drawer = (!advanced.is_empty()).then(|| {
            v_flex()
                .id("advanced")
                .pt(space::MD)
                .mt(space::SM)
                .border_t_1()
                .border_color(look.c(|p| p.border))
                .child(
                    Button::new("advanced-toggle")
                        .small()
                        .ghost()
                        .icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label(t("Advanced"))
                        .tooltip(if open {
                            t("Hide the advanced controls")
                        } else {
                            t("Show the advanced controls")
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.advanced[category as usize] = !open;
                            cx.notify();
                        })),
                )
                .child(
                    Collapsible::new()
                        .motion_id(("advanced-drawer", category as usize))
                        .open(open)
                        .content(
                            v_flex()
                                .id("advanced-body")
                                .pl(space::LG)
                                .children(advanced)
                                .test_support(),
                        ),
                )
        });
        let page = v_flex()
            .id(("settings-page", category as usize))
            .w_full()
            .max_w(size::SETTINGS_W)
            .child(
                h_flex()
                    .items_start()
                    .gap(space::LG)
                    .pb(space::MD)
                    .mb(space::SM)
                    .border_b_1()
                    .border_color(look.c(|p| p.border))
                    .child(
                        v_flex()
                            .flex_1()
                            .gap(space::XXS)
                            .child(
                                div()
                                    .text_size(text::TITLE)
                                    .text_color(look.c(|p| p.text))
                                    .child(category.label()),
                            )
                            .child(note(Self::category_lead(category), look)),
                    )
                    .children(recommended),
            )
            .children(rows)
            .children(drawer)
            .test_support();
        let content = div()
            .id("settings-content")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .px(space::XXL)
            .py(space::XL)
            .child(reveal(page, ("settings-reveal", self.page_seq), cx));
        let dirty = self.is_dirty();
        let (status, status_color): (SharedString, _) = match (&self.save_error, &self.saved_note) {
            (Some(e), _) => (e.clone().into(), look.c(|p| p.danger_text)),
            (None, _) if dirty && self.daemon_running => (
                t("Unsaved changes. Saving restarts the replay buffer.").into(),
                look.c(|p| p.text),
            ),
            (None, _) if dirty => (t("Unsaved changes.").into(), look.c(|p| p.text)),
            (None, Some((_, note))) => (note.clone(), look.c(|p| p.text)),
            (None, None) => (t("No unsaved changes.").into(), look.c(|p| p.text_muted)),
        };
        let footer = h_flex()
            .id("settings-footer")
            .flex_shrink_0()
            // Grows when a long status (a save error) wraps.
            .min_h(size::BAR)
            .py(space::XS)
            .px(space::LG)
            .gap(space::MD)
            .bg(look.c(|p| p.panel))
            .border_t_1()
            .border_color(look.c(|p| p.border))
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
            .child(
                Button::new("settings-discard")
                    .small()
                    .outline()
                    .label(t("Discard"))
                    .tooltip(if dirty {
                        t("Drop the unsaved changes")
                    } else {
                        t("Discard. Nothing changed.")
                    })
                    .disabled(!dirty)
                    .on_click(cx.listener(|this, _, _, cx| this.discard(cx))),
            )
            .child(
                Button::new("settings-save")
                    .small()
                    .primary()
                    .label(t("Save"))
                    .tooltip(if dirty {
                        t("Write config.toml (Ctrl+S)")
                    } else {
                        t("Save (Ctrl+S). Nothing changed.")
                    })
                    .disabled(!dirty)
                    .on_click(cx.listener(|this, _, _, cx| this.save(false, cx))),
            );
        v_flex()
            .id("settings")
            .size_full()
            .bg(look.c(|p| p.canvas))
            .child(header)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(nav)
                    .child(content),
            )
            .child(footer)
            .test_support()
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
