//! Small shared pieces. Each reads the active `Look`.

use std::rc::Rc;

use gpui_kit::TestSupportExt;
use gpui_kit::base::{Spring, spring};
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{Animation, AnimationExt, AnyElement};
use gpui_kit::{
    App, ClickEvent, ClipboardItem, Div, ElementId, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Rems, RenderOnce, SharedString, Stateful, Styled,
    Window, div, relative, rems, transparent_black,
};

use crate::assets::{PENCIL, TRASH};
use crate::i18n::{t, tf};
use crate::library::SortKey;
use crate::tokens::{Look, Motion, size, space, text};

/// Fade `el` in and let it rise from `Motion::Enter.shift` to its place
/// (Enter role). A new `id` replays it. With reduced motion only the fade
/// stays. Use it for a page, a toast or a new card.
pub fn enter<E>(el: E, id: impl Into<ElementId>, reduce: bool) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    let motion = Motion::Enter.duration(reduce);
    if motion.is_zero() {
        return el.into_any_element();
    }
    let shift = Motion::Enter.shift(reduce);
    el.with_animation(
        id,
        Animation::new(motion).with_easing(Motion::ease),
        move |el, t| el.opacity(t).relative().top(shift * (1.0 - t)),
    )
    .into_any_element()
}

/// An element that eases between two looks with the Press spring: `build`
/// gets 0 at rest and 1 while `on` is true (hover). The value follows the
/// spring, so a hover that ends half way turns back from where it is.
#[derive(IntoElement)]
pub struct Eased {
    id: ElementId,
    on: bool,
    spring: Spring,
    build: Box<dyn FnOnce(f32) -> AnyElement>,
}

impl Eased {
    pub fn new(
        id: impl Into<ElementId>,
        on: bool,
        build: impl FnOnce(f32) -> AnyElement + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            on,
            spring: Motion::press_spring(),
            build: Box::new(build),
        }
    }

    /// Ease with `spring` instead of the Press spring.
    pub fn spring(mut self, spring: Spring) -> Self {
        self.spring = spring;
        self
    }
}

impl RenderOnce for Eased {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let target = if self.on { 1.0f32 } else { 0.0 };
        let t = spring(self.id, target, self.spring, window, cx);
        (self.build)(t.clamp(0.0, 1.0))
    }
}

/// A key cap: a hotkey in mono type inside a hairline box.
pub fn keycap(label: impl Into<SharedString>, look: &Look) -> Div {
    div()
        .px(space::XS)
        .border_1()
        .border_color(look.c(|p| p.border))
        .rounded(size::RADIUS)
        .bg(look.c(|p| p.panel))
        .font_features(crate::fonts::tnum())
        .text_size(text::DETAIL)
        .text_color(look.c(|p| p.text))
        .child(label.into())
}

/// A round status mark.
pub fn dot(color: Hsla) -> Div {
    div()
        .flex_shrink_0()
        .size(size::DOT)
        .rounded_full()
        .bg(color)
}

/// A centered message block: heading, body and optional extra row.
pub fn message(
    heading: impl Into<SharedString>,
    body: impl Into<SharedString>,
    look: &Look,
) -> Div {
    gpui_kit::component::v_flex()
        .max_w(size::MESSAGE_W)
        .gap(space::XS)
        .items_center()
        .child(
            div()
                .text_size(text::TITLE)
                .text_color(look.c(|p| p.text))
                .child(heading.into()),
        )
        .child(
            div()
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text_muted))
                .text_center()
                .child(body.into()),
        )
}

/// A row of a hint: text, key cap, text.
/// `sentence` is translated text with `{0}` where the keycap goes, so each
/// language keeps its own word order.
pub fn key_hint(sentence: &str, key: &str, look: &Look) -> Div {
    let (before, after) = sentence.split_once("{0}").unwrap_or((sentence, ""));
    h_flex()
        .gap(space::XS)
        .text_size(text::BODY)
        .text_color(look.c(|p| p.text_muted))
        .when(!before.trim().is_empty(), |d| {
            d.child(before.trim().to_string())
        })
        .child(keycap(key.to_string(), look))
        .when(!after.trim().is_empty(), |d| {
            d.child(after.trim().to_string())
        })
}

/// An outline button that is on or off (a filter): on, it takes the
/// Vermilion tint and edge of a selected segment and the main text; off,
/// muted text.
pub fn toggle(button: Button, on: bool, look: &Look) -> Button {
    button.outline().selected(on).map(|b| {
        if on {
            b.bg(look.c(|p| p.selected))
                .border_color(look.c(|p| p.signal_text))
                .text_color(look.c(|p| p.text))
        } else {
            b.text_color(look.c(|p| p.text_muted))
        }
    })
}

/// Style a button as one choice of a set (a deck tab, a segment): no fill
/// of its own, main text when selected, muted text otherwise. The set
/// draws its selection mark (`SlideMark`) behind or under it. A disabled
/// choice keeps the kit disabled colours.
pub fn choice(button: Button, selected: bool, disabled: bool, look: &Look) -> Button {
    button
        .ghost()
        .selected(selected)
        .bg(transparent_black())
        .when(!disabled, |b| {
            b.text_color(if selected {
                look.c(|p| p.text)
            } else {
                look.c(|p| p.text_muted)
            })
        })
}

/// The selection mark of a set of equal-width choices: the deck tab
/// underline or the thumb of a segmented control. It slides to choice
/// `at` with the Slide spring; with reduced motion it moves at once. Place
/// it in a `relative` parent as wide as the choices.
#[derive(IntoElement)]
pub struct SlideMark {
    pub id: ElementId,
    pub at: usize,
    pub count: usize,
    /// The mark without its horizontal place and width.
    pub mark: Div,
}

impl RenderOnce for SlideMark {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let share = 1.0 / self.count.max(1) as f32;
        let at = spring(self.id, self.at as f32, Motion::slide_spring(), window, cx);
        self.mark
            .absolute()
            .bottom_0()
            .left(relative(at * share))
            .w(relative(share))
    }
}

/// One choice of a segmented control.
pub struct Segment {
    pub label: SharedString,
    pub tooltip: SharedString,
    /// The reason when the choice cannot work.
    pub disabled: Option<SharedString>,
}

impl Segment {
    pub fn new(label: impl Into<SharedString>, tooltip: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            tooltip: tooltip.into(),
            disabled: None,
        }
    }

    pub fn disabled_because(mut self, reason: Option<impl Into<SharedString>>) -> Self {
        self.disabled = reason.map(Into::into);
        self
    }
}

/// A segmented control like the format switch of the deck: a hairline
/// track on the canvas and segments, the selected one in the `selected`
/// colour with a Vermilion edge. No selection marks none (a custom
/// value). `on_pick` gets the index.
///
/// The segments share `width` × count. A narrow row (a large interface
/// size) shrinks them down to their labels, so no label is cut.
pub fn segmented(
    id: &'static str,
    segments: Vec<Segment>,
    selected: Option<usize>,
    width: Rems,
    look: &Look,
    on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let on_pick = Rc::new(on_pick);
    let count = segments.len();
    let buttons = segments.into_iter().enumerate().map(|(ix, s)| {
        let on_pick = on_pick.clone();
        let disabled = s.disabled.is_some();
        let tip: SharedString = match &s.disabled {
            Some(reason) => tf("{0}. {1}", &[&s.tooltip, &reason]).into(),
            None => s.tooltip.clone(),
        };
        let on = selected == Some(ix);
        choice(Button::new((id, ix)).small(), on, disabled, look)
            // The thumb is the selected segment's own fill and edge, so it
            // always matches the segment, whatever width the grid gave it.
            .border_1()
            .border_color(if on {
                look.c(|p| p.signal_text)
            } else {
                transparent_black()
            })
            .when(on, |b| b.bg(look.c(|p| p.selected)))
            .h_full()
            .label(s.label)
            .tooltip(tip)
            .disabled(disabled)
            .on_click(move |_, window, cx| on_pick(ix, window, cx))
    });
    div()
        .id(id)
        .relative()
        .grid()
        .grid_cols_min_content(count as u16)
        .w(rems(width.0 * count as f32))
        .max_w_full()
        .h(size::SEGMENT_H)
        .p(space::XXS)
        .bg(look.c(|p| p.canvas))
        .border_1()
        .border_color(look.c(|p| p.border))
        .rounded(size::RADIUS)
        .children(buttons)
}

/// The Recommended button: the only Emerald fill. Disabled with a reason
/// when the values are already the recommended ones.
pub fn recommended_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tooltip: impl Into<SharedString>,
    already: bool,
    look: &Look,
    cx: &App,
) -> Button {
    let tooltip: SharedString = tooltip.into();
    let button = Button::new(id).label(label);
    if already {
        return button.outline().disabled(true).tooltip(tf(
            "{0}. These are the recommended values now.",
            &[&tooltip],
        ));
    }
    button
        .custom(
            ButtonCustomVariant::new(cx)
                .color(look.c(|p| p.recommended))
                .foreground(look.c(|p| p.recommended_text))
                .hover(look.c(|p| p.recommended_hover))
                .hover_foreground(look.c(|p| p.recommended_text))
                .active(look.c(|p| p.recommended_hover))
                .shadow(false),
        )
        // The custom variant fills at rest with a 20 % tint of `color`.
        // The text colour is for the full fill, so set the fill here.
        .bg(look.c(|p| p.recommended))
        .tooltip(tooltip)
}

/// A settings row: a medium title and a muted description on the left,
/// the control at the right edge.
pub fn setting_row(
    title: impl Into<SharedString>,
    desc: Option<SharedString>,
    control: impl IntoElement,
    look: &Look,
) -> Div {
    // A control too wide for the row (a large interface size, a long
    // translation) wraps under the label instead of covering it.
    h_flex()
        .w_full()
        .flex_wrap()
        .gap(space::LG)
        .child(
            setting_label(title, desc, look)
                .flex_1()
                .min_w(size::LABEL_MIN_W),
        )
        .child(
            // Shrinks on a line of its own, so a segmented control
            // inside fits the row.
            gpui_kit::component::v_flex()
                .min_w_0()
                .ml_auto()
                .max_w_full()
                .items_end()
                .child(control),
        )
}

/// A settings row with a wide body (a list, an editor): the title and the
/// description, then the body below them.
pub fn setting_block(
    title: impl Into<SharedString>,
    desc: Option<SharedString>,
    body: impl IntoElement,
    look: &Look,
) -> Div {
    gpui_kit::component::v_flex()
        .w_full()
        .gap(space::SM)
        .child(setting_label(title, desc, look))
        .child(
            gpui_kit::component::v_flex()
                .w_full()
                .items_start()
                .child(body),
        )
}

fn setting_label(title: impl Into<SharedString>, desc: Option<SharedString>, look: &Look) -> Div {
    gpui_kit::component::v_flex()
        .min_w_0()
        .gap(space::XXS)
        .child(
            div()
                .text_size(text::BODY)
                .font_weight(FontWeight::MEDIUM)
                .text_color(look.c(|p| p.text))
                .child(title.into()),
        )
        .when_some(desc, |el, desc| {
            el.child(
                div()
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(desc),
            )
        })
}

/// A group of settings: a muted upper-case header over a panel card with
/// a hairline border. Hairlines split the rows.
pub fn settings_card(
    id: impl Into<ElementId>,
    header: Option<&str>,
    rows: Vec<AnyElement>,
    look: &Look,
) -> AnyElement {
    gpui_kit::component::v_flex()
        .id(id)
        .w_full()
        .gap(space::SM)
        .when_some(header, |el, header| el.child(section_header(header, look)))
        .child(
            gpui_kit::component::v_flex()
                .w_full()
                .bg(look.c(|p| p.panel))
                .border_1()
                .border_color(look.c(|p| p.border))
                .rounded(size::RADIUS_LG)
                .children(rows.into_iter().enumerate().map(|(ix, row)| {
                    div()
                        .w_full()
                        .px(space::LG)
                        .py(space::MD)
                        .when(ix > 0, |el| {
                            el.border_t_1().border_color(look.c(|p| p.border))
                        })
                        .child(row)
                })),
        )
        .test_support()
        .into_any_element()
}

/// The muted upper-case title of a settings group.
pub fn section_header(title: &str, look: &Look) -> Div {
    div()
        .px(space::XS)
        .text_size(text::DETAIL)
        .font_weight(FontWeight::MEDIUM)
        .text_color(look.c(|p| p.text_muted))
        .child(title.to_uppercase())
}

/// A muted note line.
pub fn note(text_: impl Into<SharedString>, look: &Look) -> Div {
    div()
        .text_size(text::DETAIL)
        .text_color(look.c(|p| p.text_muted))
        .child(text_.into())
}

/// A terminal command to copy: what to run, the command in the mono font,
/// and a Copy button.
pub fn command_box(id: &'static str, command: String, look: &Look) -> Div {
    gpui_kit::component::v_flex()
        .gap(space::XS)
        .child(note(t("Run this in a terminal to update:"), look))
        .child(
            div()
                .p(space::SM)
                .rounded(size::RADIUS)
                .bg(look.c(|p| p.canvas))
                .border_1()
                .border_color(look.c(|p| p.border))
                .font_features(crate::fonts::tnum())
                .text_size(text::DETAIL)
                .text_color(look.c(|p| p.text))
                .child(command.clone()),
        )
        .child(
            h_flex().child(
                Button::new(id)
                    .outline()
                    .label(t("Copy command"))
                    .tooltip(t("Copy the command to the clipboard"))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(command.clone()))
                    }),
            ),
        )
}

/// An error line: a warning icon and the text in `danger_text`.
pub fn error_line(
    id: impl Into<ElementId>,
    text_: impl Into<SharedString>,
    look: &Look,
) -> Stateful<Div> {
    let color = look.c(|p| p.danger_text);
    h_flex()
        .id(id)
        .items_start()
        .gap(space::XS)
        .text_size(text::DETAIL)
        .text_color(color)
        .child(
            gpui_kit::component::Icon::new(gpui_kit::component::IconName::TriangleAlert)
                .xsmall()
                .text_color(color)
                .mt(space::XXS),
        )
        .child(div().flex_1().min_w_0().child(text_.into()))
}

/// Star icon for a clip's favorite state: filled with the accent when
/// favorited, muted high-contrast outline when not.
pub fn favorite_icon(favorited: bool, look: &Look) -> Icon {
    if favorited {
        Icon::new(IconName::StarFill).text_color(look.accent())
    } else {
        Icon::new(IconName::Star).text_color(Look::mix(
            look.c(|p| p.text_muted),
            look.c(|p| p.text),
            0.55,
        ))
    }
}

/// Play the Pop role on a star icon the user just toggled: it grows and
/// settles when `starred`, dips when not. A new `id` replays it.
pub fn star_pop(icon: Icon, id: impl Into<ElementId>, starred: bool, reduce: bool) -> AnyElement {
    let motion = Motion::Pop.duration(reduce);
    if motion.is_zero() {
        return icon.into_any_element();
    }
    let amp = if starred { 0.45 } else { -0.2 };
    icon.with_animation(id, Animation::new(motion), move |icon, t| {
        let s = 1.0 + amp * (t * std::f32::consts::PI).sin();
        icon.transform(gpui_kit::Transformation::scale(gpui_kit::size(s, s)))
    })
    .into_any_element()
}

/// The menu of the library sort: one row per key with its order, a check
/// on the current one. `run` gets the chosen key.
pub fn sort_menu(
    menu: PopupMenu,
    current: SortKey,
    run: impl Fn(SortKey, &mut Window, &mut App) + Clone + 'static,
) -> PopupMenu {
    SortKey::ALL.iter().fold(menu, |menu, &key| {
        let run = run.clone();
        menu.item(
            PopupMenuItem::element(move |_, cx| {
                let look = *Look::global(cx);
                h_flex()
                    .gap(space::SM)
                    .py(space::XS)
                    .text_size(text::BODY)
                    .text_color(look.c(|p| p.text))
                    .child(
                        div()
                            .w(size::ICON)
                            .flex_shrink_0()
                            .when(key == current, |el| {
                                el.child(Icon::new(IconName::Check).small())
                            }),
                    )
                    .child(key.label())
                    .child(
                        div()
                            .text_color(look.c(|p| p.text_muted))
                            .child(key.tooltip()),
                    )
            })
            .accessibility_label(tf("Sort by {0}: {1}", &[&key.label(), &key.tooltip()]))
            .on_click(move |_, window, cx| run(key, window, cx)),
        )
    })
}

/// What the user can do with a clip from a menu or a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipAction {
    ToggleStar,
    CopyFile,
    Rename,
    ShowInFileManager,
    Delete,
}

/// The right-click / three-dots menu of a clip. `run` gets the chosen action.
pub fn clip_menu(
    menu: PopupMenu,
    favorited: bool,
    run: impl Fn(ClipAction, &mut Window, &mut App) + Clone + 'static,
) -> PopupMenu {
    // `PopupMenuItem::new` fixes the text at a small size, so each row is an
    // element: the label takes the body size and the row grows with it.
    let item =
        |label: &'static str, icon: Icon, action: ClipAction, danger: bool, red_icon: bool| {
            let run = run.clone();
            PopupMenuItem::element(move |_, cx| {
                let look = *Look::global(cx);
                let color = if danger {
                    look.c(|p| p.danger_text)
                } else {
                    look.c(|p| p.text)
                };
                let icon_color = if red_icon { look.accent() } else { color };
                h_flex()
                    .gap(space::SM)
                    .py(space::XS)
                    .text_size(text::BODY)
                    .text_color(color)
                    .child(icon.clone().small().text_color(icon_color))
                    .child(label)
            })
            .accessibility_label(label)
            .on_click(move |_, window, cx| run(action, window, cx))
        };
    menu.item(item(
        if favorited {
            t("Remove favorite")
        } else {
            t("Favorite")
        },
        if favorited {
            IconName::StarFill.into()
        } else {
            IconName::Star.into()
        },
        ClipAction::ToggleStar,
        false,
        favorited,
    ))
    .item(item(
        t("Copy clip"),
        IconName::Copy.into(),
        ClipAction::CopyFile,
        false,
        false,
    ))
    .item(item(
        t("Rename"),
        Icon::empty().path(PENCIL),
        ClipAction::Rename,
        false,
        false,
    ))
    .item(item(
        t("Show in file manager"),
        IconName::FolderOpen.into(),
        ClipAction::ShowInFileManager,
        false,
        false,
    ))
    .separator()
    .item(item(
        t("Delete"),
        Icon::empty().path(TRASH),
        ClipAction::Delete,
        true,
        false,
    ))
}

/// A flat dialog (the modal standard): a centered panel card with a
/// hairline border and a solid accent top edge over a dimmed backdrop, a
/// title row with `×`, the body and an optional footer row. The host closes
/// it on Esc (its `Dismiss`) and on `on_close` (`×`).
#[allow(clippy::too_many_arguments)]
pub fn modal(
    id: &'static str,
    icon: Option<Icon>,
    title: impl Into<SharedString>,
    width: Rems,
    body: impl IntoElement,
    footer: Option<Div>,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    look: &Look,
    reduce: bool,
) -> AnyElement {
    let card = v_flex()
        .id(id)
        .w(width)
        .max_w_full()
        .bg(look.c(|p| p.panel))
        .border_1()
        .border_color(look.c(|p| p.border))
        .rounded(size::RADIUS_LG)
        .overflow_hidden()
        .child(div().w_full().h(size::ACCENT_EDGE).bg(look.accent()))
        .child(
            h_flex()
                .gap(space::SM)
                .pl(space::LG)
                .pr(space::SM)
                .py(space::SM)
                .children(icon.map(|i| i.text_color(look.c(|p| p.text))))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(text::TITLE)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(look.c(|p| p.text))
                        .child(title.into()),
                )
                .child(
                    Button::new(SharedString::from(format!("{id}-close")))
                        .ghost()
                        .small()
                        .icon(IconName::Close)
                        .tooltip(t("Close (Esc)"))
                        .on_click(on_close),
                ),
        )
        .child(div().px(space::LG).pb(space::LG).child(body))
        .when_some(footer, |el, footer| {
            el.child(
                footer
                    .px(space::LG)
                    .py(space::MD)
                    .gap(space::SM)
                    .border_t_1()
                    .border_color(look.c(|p| p.border)),
            )
        })
        .test_support();
    div()
        .id(SharedString::from(format!("{id}-backdrop")))
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(space::LG)
        .bg(gpui_kit::black().opacity(0.6))
        // The page behind takes no click while the dialog is open.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(enter(card, SharedString::from(format!("{id}-in")), reduce))
        .into_any_element()
}

/// A short message (the toast standard). The host keeps it and hides it
/// after `SNACK_HIDE` (an error stays until closed).
pub struct Toast {
    pub id: u64,
    pub error: bool,
    pub text: SharedString,
    /// The toast fades out before it goes.
    pub leaving: bool,
}

impl Toast {
    pub fn new(id: u64, error: bool, text: impl Into<SharedString>) -> Self {
        Self {
            id,
            error,
            text: text.into(),
            leaving: false,
        }
    }

    /// The flat card at the bottom right of the parent (which must be
    /// `relative`): a hairline border, a solid accent left edge (danger for
    /// an error), the text, an optional inline `action` (Undo, Open) and
    /// `×`. `name` prefixes the element ids (`{name}`, `{name}-text`,
    /// `{name}-close`).
    pub fn render(
        &self,
        name: &'static str,
        action: Option<Button>,
        on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        look: &Look,
        reduce: bool,
    ) -> AnyElement {
        let (edge, color) = if self.error {
            (look.c(|p| p.danger_text), look.c(|p| p.danger_text))
        } else {
            (look.accent(), look.c(|p| p.text))
        };
        let card = h_flex()
            .id(name)
            .max_w(size::TOAST_W)
            .gap(space::SM)
            .pl(space::MD)
            .pr(space::XS)
            .py(space::XS)
            .bg(look.c(|p| p.panel))
            .border_1()
            .border_color(look.c(|p| p.border))
            .rounded(size::RADIUS)
            .when(self.error, |el| {
                el.child(Icon::new(IconName::TriangleAlert).small().text_color(color))
            })
            .child(
                div()
                    .id(SharedString::from(format!("{name}-text")))
                    .flex_1()
                    .min_w_0()
                    .text_size(text::BODY)
                    .text_color(color)
                    .child(self.text.clone())
                    .test_support(),
            )
            .children(action)
            .child(
                Button::new(SharedString::from(format!("{name}-close")))
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .tooltip(t("Close"))
                    .on_click(on_close),
            )
            .test_support();
        // The accent edge: GPUI draws one border colour, so the left edge
        // is a bar of its own over the border.
        let card = div().relative().child(card).child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .w(size::ACCENT_EDGE)
                .rounded_l(size::RADIUS)
                .bg(edge),
        );
        let card = if self.leaving {
            card.with_animation(
                SharedString::from(format!("{name}-out-{}", self.id)),
                Animation::new(Motion::Panel.duration(reduce)).with_easing(Motion::ease),
                |el, t| el.opacity(1.0 - t),
            )
            .into_any_element()
        } else {
            enter(
                card,
                SharedString::from(format!("{name}-in-{}", self.id)),
                reduce,
            )
        };
        div()
            .absolute()
            .bottom_0()
            .right_0()
            .p(space::LG)
            .child(card)
            .into_any_element()
    }
}
