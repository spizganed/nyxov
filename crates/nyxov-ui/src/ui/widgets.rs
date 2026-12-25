//! Small shared pieces. Each reads the active `Look`.

use std::collections::HashMap;
use std::rc::Rc;

use crate::ui::button::Button;
use gpui_kit::TestSupportExt;
use gpui_kit::base::{FocusTrapElement, Spring, spring};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::live_region::LiveRegion;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{Animation, AnimationExt, AnyElement};
use gpui_kit::{
    App, BoxShadow, ClickEvent, ClipboardItem, Div, ElementId, FocusHandle, FontWeight, Global,
    Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Point, Rems,
    RenderOnce, Role, SharedString, Stateful, Styled, Window, WindowId, div, point, px, rems,
    transparent_black,
};

use crate::assets::Lucide;
use crate::assets::{PENCIL, TRASH};
use crate::i18n::{t, tf};
use crate::tokens::{Look, Motion, UiScale, size, space, text};

/// How dark the page behind a dialog is.
const SHADE: f32 = 0.6;

/// Fade `el` in and let it rise from `Motion::Enter.shift` to its place
/// (Enter role). A new `id` replays it. With reduced motion only the fade
/// stays. Use it for a toast, a menu, a new card or a field that appears.
pub fn enter<E>(el: E, id: impl Into<ElementId>, reduce: bool) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    enter_at(el, id, point(px(0.), size::ENTER_SHIFT), 0.0, reduce)
}

/// A page or a list takes the place of another one: it comes from the side of
/// the tab that was picked. `from` is where `el` starts, seen from its place.
/// It is half visible from the start, else the change looks like a flash.
pub fn enter_from<E>(
    el: E,
    id: impl Into<ElementId>,
    from: Point<Pixels>,
    reduce: bool,
) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    enter_at(el, id, from, 0.5, reduce)
}

fn enter_at<E>(
    el: E,
    id: impl Into<ElementId>,
    from: Point<Pixels>,
    seen: f32,
    reduce: bool,
) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    let from = if reduce { Point::default() } else { from };
    el.with_animation(
        id,
        Animation::new(Motion::Enter.duration(reduce)).with_easing(Motion::ease),
        move |el, t| {
            el.opacity(seen + (1.0 - seen) * t)
                .relative()
                .left(from.x * (1.0 - t))
                .top(from.y * (1.0 - t))
        },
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
}

impl RenderOnce for Eased {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let target = if self.on { 1.0f32 } else { 0.0 };
        let t = spring(self.id, target, self.spring, window, cx);
        (self.build)(t.clamp(0.0, 1.0))
    }
}

/// The values of `to` on their way to them, with the Slide spring and without
/// overshoot. While the pointer drags (`held`) they follow at once. The first
/// values of an `id` stand at once.
pub fn glide(
    id: impl Into<ElementId>,
    to: &[f32],
    held: bool,
    window: &mut Window,
    cx: &mut App,
) -> Vec<f32> {
    let id = id.into();
    let how = if held {
        Spring::new(std::time::Duration::from_millis(1))
    } else {
        Motion::slide_spring().with_damping(1.0)
    };
    let mut at = Vec::with_capacity(to.len());
    for (ix, to) in to.iter().enumerate() {
        let now = spring((id.clone(), ix.to_string()), *to, how, window, cx);
        at.push(if held { *to } else { now });
    }
    at
}

/// An element that gets the values of [`glide`].
#[derive(IntoElement)]
pub struct Glide {
    id: ElementId,
    to: Vec<f32>,
    held: bool,
    build: GlideBuild,
}

type GlideBuild = Box<dyn FnOnce(&[f32]) -> AnyElement>;

impl Glide {
    pub fn new(
        id: impl Into<ElementId>,
        to: impl Into<Vec<f32>>,
        held: bool,
        build: impl FnOnce(&[f32]) -> AnyElement + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            to: to.into(),
            held,
            build: Box::new(build),
        }
    }
}

impl RenderOnce for Glide {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let at = glide(self.id, &self.to, self.held, window, cx);
        (self.build)(&at)
    }
}

/// A block whose height glides when its content gets taller or lower, so the
/// blocks under it move and do not jump.
#[derive(IntoElement)]
pub struct Grow {
    id: ElementId,
    content: AnyElement,
}

impl Grow {
    pub fn new(id: impl Into<ElementId>, content: impl IntoElement) -> Self {
        Self {
            id: id.into(),
            content: content.into_any_element(),
        }
    }
}

impl RenderOnce for Grow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // The height of the content in the last frame.
        let measured = window.use_keyed_state(self.id.clone(), cx, |_, _| None::<f32>);
        let tall = *measured.read(cx);
        let now = tall.map(|h| glide((self.id, "height"), &[h], false, window, cx)[0]);
        v_flex()
            .w_full()
            .flex_shrink_0()
            // The content is cut only while the height moves: a focus ring
            // reaches over the edge.
            .when_some(now.filter(|h| Some(*h) != tall), |el, h| {
                el.overflow_hidden().h(px(h))
            })
            .when_some(now.filter(|h| Some(*h) == tall), |el, h| el.h(px(h)))
            .on_children_prepainted(move |bounds, window, cx| {
                let Some(b) = bounds.first() else {
                    return;
                };
                let h = f32::from(b.size.height);
                if measured.read(cx).is_none_or(|old| (old - h).abs() >= 0.5) {
                    measured.update(cx, |old, _| *old = Some(h));
                    window.defer(cx, |window, _| window.refresh());
                }
            })
            .child(div().w_full().flex_shrink_0().child(self.content))
    }
}

/// A button of a set whose text takes the accent while it is picked.
pub fn pick_text(
    id: impl Into<ElementId>,
    button: Button,
    on: bool,
    off: Hsla,
    look: &Look,
) -> Eased {
    let accent = look.accent();
    Eased::new(id, on, move |t| {
        button
            .when(t > 0.0, |b| b.text_color(Look::mix(off, accent, t)))
            .into_any_element()
    })
}

/// Show `el` while `on` is true: it fades in and out, `shift` below its
/// place at the ends. On its way out it takes no click.
pub fn shown(id: impl Into<ElementId>, on: bool, shift: Pixels, el: Div) -> Eased {
    Eased::new(id, on, move |t| {
        if !on && t == 0.0 {
            return div().into_any_element();
        }
        el.relative()
            .top(shift * (1.0 - t))
            .opacity(t)
            .when(!on, |el| el.child(div().absolute().inset_0().occlude()))
            .into_any_element()
    })
}

/// The dark behind a dialog fades out after the dialog closed. The dialog
/// itself draws it while it is open (see [`modal`]).
pub fn shade_out(id: &'static str, open: bool) -> Eased {
    Eased::new(id, open, move |t| {
        if open || t == 0.0 {
            return div().absolute().into_any_element();
        }
        div()
            .absolute()
            .inset_0()
            .bg(gpui_kit::black().opacity(SHADE * t))
            .into_any_element()
    })
}

/// Where the items of each [`marked`] row were in the last frame.
#[derive(Default)]
struct Places(HashMap<(WindowId, &'static str), Vec<[f32; 4]>>);

impl Global for Places {}

/// A row, column or grid (`el`) of `items` with one `mark` behind them, which
/// glides to the picked item. `id` is unique in the window.
pub fn marked(
    el: Div,
    id: &'static str,
    pick: Option<usize>,
    mark: Div,
    items: impl IntoIterator<Item = AnyElement>,
) -> Div {
    el.relative()
        .on_children_prepainted(move |bounds, window, cx| {
            // The first child fills the box, the second one is the mark.
            let Some((area, items)) = bounds.split_first() else {
                return;
            };
            let now: Vec<[f32; 4]> = (items.iter().skip(1))
                .map(|b| {
                    let at = b.origin - area.origin;
                    [at.x, at.y, b.size.width, b.size.height].map(f32::from)
                })
                .collect();
            let key = (window.window_handle().window_id(), id);
            let places = &mut cx.default_global::<Places>().0;
            let same = places.get(&key).is_some_and(|old| {
                old.len() == now.len()
                    && (old.iter().flatten().zip(now.iter().flatten()))
                        .all(|(a, b)| (a - b).abs() < 0.5)
            });
            if !same {
                places.insert(key, now);
                window.defer(cx, |window, _| window.refresh());
            }
        })
        .child(div().absolute().inset_0())
        .child(Mark { id, pick, mark })
        .children(items)
}

/// The mark of a [`marked`] row.
#[derive(IntoElement)]
struct Mark {
    id: &'static str,
    pick: Option<usize>,
    mark: Div,
}

impl RenderOnce for Mark {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = (window.window_handle().window_id(), self.id);
        let places = cx.default_global::<Places>().0.get(&key);
        let to = (self.pick).and_then(|ix| places?.get(ix).copied());
        div().absolute().top_0().left_0().children(to.map(|to| {
            let mark = self.mark;
            Glide::new(self.id, to, false, move |at| {
                mark.absolute()
                    .left(px(at[0]))
                    .top(px(at[1]))
                    .w(px(at[2]))
                    .h(px(at[3]))
                    .into_any_element()
            })
        }))
    }
}

/// A button of a set that fills with the accent while it is picked.
pub fn pick_fill(id: impl Into<ElementId>, button: Button, on: bool, look: &Look) -> Eased {
    let look = *look;
    Eased::new(id, on, move |t| {
        button
            .when(t > 0.0, |b| {
                b.bg(look.accent().opacity(t))
                    .border_color(Look::mix(look.c(|p| p.border), look.accent(), t))
                    .text_color(Look::mix(look.c(|p| p.text), look.on_accent(), t))
            })
            .into_any_element()
    })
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

/// Style a button as one choice of a set (a segment): no fill of its own,
/// on-accent text when selected, muted text otherwise. A disabled choice keeps
/// the kit disabled colours. A screen reader gets a radio button and whether
/// it is the picked one.
pub fn choice(button: Button, selected: bool, disabled: bool, look: &Look) -> Button {
    button
        .ghost()
        .role(Role::RadioButton)
        .toggled(selected)
        .selected(selected)
        .bg(transparent_black())
        .when(!disabled, |b| {
            b.text_color(if selected {
                look.on_accent()
            } else {
                look.c(|p| p.text_muted)
            })
        })
}

/// Make a clickable element a control: Tab reaches it, Space and Enter
/// press it, a screen reader gets its role, name and state (`on`), and a ring
/// marks the keyboard focus.
pub fn control(
    el: Stateful<Div>,
    role: Role,
    name: impl Into<SharedString>,
    on: bool,
    look: &Look,
) -> Stateful<Div> {
    // A tab fills the height of its bar, which would cut a ring outside.
    let ring = focus_ring(role == Role::Tab, look);
    el.tab_index(0)
        .role(role)
        .aria_label(name)
        .map(|el| match role {
            Role::Tab => el.aria_selected(on),
            _ => el.aria_toggled(on.into()),
        })
        .focus_visible(move |s| s.shadow(vec![ring]))
}

/// The mark of the keyboard focus around an element.
pub fn focus_ring(inset: bool, look: &Look) -> BoxShadow {
    BoxShadow {
        color: look.c(|p| p.focus),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: size::FOCUS,
        inset,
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

/// The switch of a settings row. It shows On or Off; a screen reader takes
/// the title of the row as its name, and gets the state from the switch.
pub fn switch(id: &'static str, title: impl Into<SharedString>, on: bool) -> Switch {
    Switch {
        id,
        title: title.into(),
        on,
        tip: None,
        on_click: None,
    }
}

/// Our own switch: the knob, the track and the word change together. The one
/// of the kit only moves the knob.
#[derive(IntoElement)]
pub struct Switch {
    id: &'static str,
    title: SharedString,
    on: bool,
    tip: Option<SharedString>,
    on_click: Option<OnSwitch>,
}

type OnSwitch = Box<dyn Fn(&bool, &mut Window, &mut App)>;

impl Switch {
    pub fn tooltip(mut self, tip: impl Into<SharedString>) -> Self {
        self.tip = Some(tip.into());
        self
    }

    /// `f` gets the new state.
    pub fn on_click(mut self, f: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for Switch {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let look = *Look::global(cx);
        let on = self.on;
        let slide = Motion::slide_spring().with_damping(1.0);
        let target = if on { 1.0f32 } else { 0.0 };
        let t = spring((self.id, "knob"), target, slide, window, cx).clamp(0.0, 1.0);
        let knob = Look::mix(look.c(|p| p.text), look.on_accent(), t);
        let track = div()
            .flex_shrink_0()
            .relative()
            .w(size::SWITCH_W)
            .h(size::SWITCH_KNOB + size::SWITCH_GAP * 2.0)
            .rounded_full()
            .bg(Look::mix(look.c(|p| p.tick), look.accent(), t))
            .child(
                div()
                    .absolute()
                    .top(size::SWITCH_GAP)
                    .left(
                        size::SWITCH_GAP
                            + (size::SWITCH_W - size::SWITCH_KNOB - size::SWITCH_GAP * 2.0) * t,
                    )
                    .size(size::SWITCH_KNOB)
                    .rounded_full()
                    .bg(knob),
            );
        // The word fades out and the other one in.
        let focus = window
            .use_keyed_state(self.id, cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let word = if t > 0.5 {
            crate::i18n::t("On")
        } else {
            crate::i18n::t("Off")
        };
        control(h_flex().id(self.id), Role::Switch, self.title, on, &look)
            .gap(space::SM)
            .rounded(size::RADIUS)
            .cursor_pointer()
            .child(track)
            .child(
                div()
                    .text_color(look.c(|p| p.text))
                    .opacity((2.0 * t - 1.0).abs())
                    .child(word),
            )
            .when_some(self.tip, |el, tip| {
                el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            })
            .when_some(self.on_click, |el, f| {
                el.on_click(move |_, window, cx| f(&!on, window, cx))
            })
            .test_support()
            .track_focus(&focus.tab_stop(true))
    }
}

/// A segmented control like the format switch of the deck: a hairline
/// track on the canvas and segments, the selected one filled with the
/// accent. No selection marks none (a custom
/// value). `on_pick` gets the index.
///
/// The segments share `width` × count. A narrow row (a large interface
/// size) shrinks them down to their labels, so no label is cut. At the two
/// largest sizes the segments take the width of their labels and wrap.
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
    let wrap = matches!(look.scale, UiScale::Larger | UiScale::Largest);
    // A disabled choice keeps its muted text, so its thumb is muted too:
    // muted text on the accent fill could not be read.
    let off = selected.is_some_and(|ix| segments.get(ix).is_some_and(|s| s.disabled.is_some()));
    let thumb = if off {
        look.c(|p| p.hover)
    } else {
        look.accent()
    };
    let buttons = segments.into_iter().enumerate().map(|(ix, s)| {
        let on_pick = on_pick.clone();
        let disabled = s.disabled.is_some();
        let tip: SharedString = match &s.disabled {
            Some(reason) => tf("{0}. {1}", &[&s.tooltip, &reason]).into(),
            None => s.tooltip.clone(),
        };
        let on = selected == Some(ix);
        let look = *look;
        // The text fades from the old choice to the new one.
        Eased::new(("segment", ix), on, move |t| {
            choice(Button::new((id, ix)).small(), on, disabled, &look)
                .when(!disabled, |b| {
                    let (off, on) = (look.c(|p| p.text_muted), look.on_accent());
                    b.text_color(Look::mix(off, on, t))
                })
                .rounded(size::RADIUS_SM)
                .map(|b| match wrap {
                    true => b.flex_grow(1.).h(size::SEGMENT_INNER_H),
                    false => b.h_full(),
                })
                .label(s.label)
                .tooltip(tip)
                .disabled(disabled)
                .on_click(move |_, window, cx| on_pick(ix, window, cx))
                .into_any_element()
        })
        .into_any_element()
    });
    let row = div()
        .map(|el| match wrap {
            true => el.flex().flex_wrap().min_h(size::SEGMENT_H),
            false => el
                .grid()
                .grid_cols_min_content(count as u16)
                .h(size::SEGMENT_H),
        })
        .w(rems(width.0 * count as f32))
        .max_w_full()
        .p(space::XXS)
        .bg(look.c(|p| p.canvas))
        .border_1()
        .border_color(look.c(|p| p.border))
        .rounded(size::RADIUS);
    // The thumb glides to the new choice.
    let thumb = div().rounded(size::RADIUS_SM).bg(thumb);
    marked(row, id, selected, thumb, buttons).id(id)
}

/// The title of a settings row, with the icon that helps to find it.
pub struct RowTitle {
    icon: Option<Lucide>,
    text: SharedString,
}

impl From<&'static str> for RowTitle {
    fn from(text: &'static str) -> Self {
        Self {
            icon: None,
            text: text.into(),
        }
    }
}

impl From<(Lucide, &'static str)> for RowTitle {
    fn from((icon, text): (Lucide, &'static str)) -> Self {
        Self {
            icon: Some(icon),
            text: text.into(),
        }
    }
}

/// A settings row: a medium title on the left,
/// the control at the right edge. The description is the tooltip of the
/// title, with an info icon.
pub fn setting_row(
    title: impl Into<RowTitle>,
    desc: Option<SharedString>,
    control: impl IntoElement,
    look: &Look,
) -> Div {
    row(setting_label(title, desc, true, look), control)
}

/// A `setting_row` whose description shows as text: a warning or a state.
pub fn setting_row_open(
    title: impl Into<RowTitle>,
    desc: impl Into<SharedString>,
    control: impl IntoElement,
    look: &Look,
) -> Div {
    row(
        setting_label(title, Some(desc.into()), false, look),
        control,
    )
}

fn row(label: Div, control: impl IntoElement) -> Div {
    // A control too wide for the row (a large interface size, a long
    // translation) wraps under the label instead of covering it.
    h_flex()
        .w_full()
        .flex_wrap()
        .gap(space::LG)
        .child(label.flex_1().min_w(size::LABEL_MIN_W))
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
    title: impl Into<RowTitle>,
    desc: Option<SharedString>,
    body: impl IntoElement,
    look: &Look,
) -> Div {
    gpui_kit::component::v_flex()
        .w_full()
        .gap(space::SM)
        .child(setting_label(title, desc, true, look))
        .child(
            gpui_kit::component::v_flex()
                .w_full()
                .items_start()
                .child(body),
        )
}

fn setting_label(
    title: impl Into<RowTitle>,
    desc: Option<SharedString>,
    fold: bool,
    look: &Look,
) -> Div {
    let RowTitle { icon, text: title } = title.into();
    let (info, desc) = if fold { (desc, None) } else { (None, desc) };
    gpui_kit::component::v_flex()
        .min_w_0()
        .items_start()
        .gap(space::XXS)
        .child(
            h_flex()
                .id(title.clone())
                // A long title takes a second line, not the control's room.
                .max_w_full()
                .gap(space::SM)
                .text_size(text::BODY)
                .font_weight(FontWeight::MEDIUM)
                .text_color(look.c(|p| p.text))
                .when_some(icon, |el, icon| {
                    el.child(Icon::new(icon).small().text_color(look.c(|p| p.text_muted)))
                })
                .child(div().min_w_0().child(title))
                .when_some(info, |el, info| {
                    el.child(
                        Icon::new(IconName::Info)
                            .xsmall()
                            .text_color(look.c(|p| p.text_muted)),
                    )
                    .tooltip(move |window, cx| Tooltip::new(info.clone()).build(window, cx))
                }),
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

/// The notices the user closed. "Dismiss" hides one until the next start
/// or [`Notices::reset_dismissed`]; "Don't show again" hides it for good
/// (`hidden` goes to `ui.toml`, `Prefs::hidden_notices`).
#[derive(Debug, Clone, Default)]
pub struct Notices {
    hidden: Vec<String>,
    dismissed: Vec<String>,
}

impl Notices {
    pub fn new(hidden: Vec<String>) -> Self {
        Self {
            hidden,
            dismissed: Vec::new(),
        }
    }

    pub fn shown(&self, id: &str) -> bool {
        !self.hidden.iter().chain(&self.dismissed).any(|n| n == id)
    }

    pub fn dismiss(&mut self, id: &str) {
        self.dismissed.push(id.to_string());
    }

    pub fn hide(&mut self, id: &str) {
        if !self.hidden.iter().any(|n| n == id) {
            self.hidden.push(id.to_string());
        }
    }

    /// Show the dismissed notices again (the thing they warn about changed).
    pub fn reset_dismissed(&mut self) {
        self.dismissed.clear();
    }

    pub fn hidden(&self) -> &[String] {
        &self.hidden
    }

    pub fn set_hidden(&mut self, hidden: Vec<String>) {
        self.hidden = hidden;
    }
}

/// Star icon for a clip's favorite state: filled with gold when
/// favorited, muted high-contrast outline when not.
pub fn favorite_icon(favorited: bool, look: &Look) -> Icon {
    if favorited {
        Icon::new(IconName::StarFill).text_color(look.c(|p| p.warning))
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
        |label: &'static str, icon: Icon, action: ClipAction, danger: bool, gold_icon: bool| {
            let run = run.clone();
            PopupMenuItem::element(move |_, cx| {
                let look = *Look::global(cx);
                let color = if danger {
                    look.c(|p| p.danger_text)
                } else {
                    look.c(|p| p.text)
                };
                let icon_color = if gold_icon {
                    look.c(|p| p.warning)
                } else {
                    color
                };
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
            t("Remove star")
        } else {
            t("Star")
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
        t("Show in folder"),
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
/// hairline border over a dimmed backdrop, a
/// title row with `×`, the body and an optional footer row. The host closes
/// it on Esc (its `Dismiss`) and on `on_close` (`×`). One button of it tracks
/// `dialog_first`.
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
    cx: &mut App,
) -> AnyElement {
    let (frame, _) = dialog_handles(id, cx);
    let card = v_flex()
        .id(id)
        .w(width)
        .max_w_full()
        .max_h_full()
        .bg(look.c(|p| p.panel))
        .border_1()
        .border_color(look.c(|p| p.border))
        .rounded(size::RADIUS_LG)
        .overflow_hidden()
        .child(
            h_flex()
                .flex_shrink_0()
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
        // A body taller than the window scrolls; the title and the buttons
        // stay.
        .child(
            div()
                .id("modal-body")
                .min_h_0()
                .overflow_y_scroll()
                .px(space::LG)
                .pb(space::LG)
                .child(body),
        )
        .when_some(footer, |el, footer| {
            el.child(
                footer
                    .flex_shrink_0()
                    .flex_wrap()
                    .px(space::LG)
                    .py(space::MD)
                    .gap(space::SM)
                    .border_t_1()
                    .border_color(look.c(|p| p.border)),
            )
        })
        .test_support()
        .focus_trap(id, &frame);
    let shade = Motion::Reveal.duration(cx.reduce_motion());
    let backdrop = div()
        .id(SharedString::from(format!("{id}-backdrop")))
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(space::LG)
        .bg(gpui_kit::black().opacity(SHADE))
        // The page behind takes no click, right click or scroll while the
        // dialog is open.
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(enter(
            card,
            SharedString::from(format!("{id}-in")),
            cx.reduce_motion(),
        ));
    if shade.is_zero() {
        return backdrop.into_any_element();
    }
    backdrop
        .with_animation(
            SharedString::from(format!("{id}-shade")),
            Animation::new(shade),
            |el, t| el.bg(gpui_kit::black().opacity(SHADE * t)),
        )
        .into_any_element()
}

/// The focus handles of each dialog, by its element id: the card, which
/// keeps Tab inside, and the button that gets the focus first.
#[derive(Default)]
struct DialogHandles(HashMap<&'static str, (FocusHandle, FocusHandle)>);

impl Global for DialogHandles {}

fn dialog_handles(id: &'static str, cx: &mut App) -> (FocusHandle, FocusHandle) {
    let new = (cx.focus_handle(), cx.focus_handle());
    let all = cx.default_global::<DialogHandles>();
    all.0.entry(id).or_insert(new).clone()
}

/// The focus handle of the button that gets the focus when the dialog `id`
/// opens: the safe one of a destructive question.
pub fn dialog_first(id: &'static str, cx: &mut App) -> FocusHandle {
    dialog_handles(id, cx).1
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
    /// `relative`): a hairline border, the text (danger for an error), an optional inline `action` (Undo, Open) and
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
        let color = if self.error {
            look.c(|p| p.danger_text)
        } else {
            look.c(|p| p.text)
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
        // Outside the card: its fade wrappers would give the region a new
        // id when the toast leaves, and it would be read again.
        let said = LiveRegion::new(
            SharedString::from(format!("{name}-live-{}", self.id)),
            self.text.clone(),
        )
        .absolute()
        .size_0()
        .overflow_hidden();
        let said = if self.error { said.assertive() } else { said };
        div()
            .absolute()
            .bottom_0()
            .right_0()
            .p(space::LG)
            .child(card)
            .child(said)
            .into_any_element()
    }
}
