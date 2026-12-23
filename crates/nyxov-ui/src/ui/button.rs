//! The button of the app: the one of gpui-kit with colours that fade. The
//! kit changes the colours of hover, selected and disabled at once.

use std::rc::Rc;

use gpui_kit::base::spring;
use gpui_kit::component::button::{
    Button as KitButton, ButtonCustomVariant, ButtonRounded, ButtonVariant, ButtonVariants,
};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Selectable, Sizable, Size};
use gpui_kit::{
    AnyElement, App, ClickEvent, ElementId, FocusHandle, Hsla, InteractiveElement, Interactivity,
    IntoElement, ParentElement, RenderOnce, Rgba, Role, SharedString, StyleRefinement, Styled,
    Window, px,
};

use crate::tokens::Motion;

type OnClick = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    kit: KitButton,
    variant: ButtonVariant,
    outline: bool,
    selected: bool,
    open: bool,
    disabled: bool,
    /// Colours of the caller: they win over those of the variant.
    bg: Option<Hsla>,
    fg: Option<Hsla>,
    border: Option<Hsla>,
}

/// The colours of a button in one state.
#[derive(Clone, Copy)]
struct Paint {
    bg: Hsla,
    fg: Hsla,
    border: Hsla,
}

impl Paint {
    fn toward(self, other: Self, t: f32) -> Self {
        Self {
            bg: fade(self.bg, other.bg, t),
            fg: fade(self.fg, other.fg, t),
            border: fade(self.border, other.border, t),
        }
    }
}

/// From `a` to `b`. A clear colour has no tone of its own, so the way from or
/// to it only changes how much shows.
fn fade(a: Hsla, b: Hsla, t: f32) -> Hsla {
    if t <= 0.0 || a == b {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let (x, y) = (Rgba::from(a), Rgba::from(b));
    let alpha = x.a + (y.a - x.a) * t;
    if alpha <= 0.0 {
        return b.opacity(0.0);
    }
    let mix = |p: f32, q: f32| (p * x.a * (1.0 - t) + q * y.a * t) / alpha;
    Rgba {
        r: mix(x.r, y.r),
        g: mix(x.g, y.g),
        b: mix(x.b, y.b),
        a: alpha,
    }
    .into()
}

impl Button {
    pub fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            kit: KitButton::new(id.clone()),
            id,
            variant: ButtonVariant::default(),
            outline: false,
            selected: false,
            open: false,
            disabled: false,
            bg: None,
            fg: None,
            border: None,
        }
    }

    fn with(mut self, f: impl FnOnce(KitButton) -> KitButton) -> Self {
        self.kit = f(self.kit);
        self
    }

    pub fn outline(mut self) -> Self {
        self.outline = true;
        self
    }

    pub fn bg(mut self, color: Hsla) -> Self {
        self.bg = Some(color);
        self
    }

    pub fn text_color(mut self, color: Hsla) -> Self {
        self.fg = Some(color);
        self
    }

    pub fn border_color(mut self, color: Hsla) -> Self {
        self.border = Some(color);
        self
    }

    pub fn label(self, label: impl Into<SharedString>) -> Self {
        self.with(|b| b.label(label))
    }

    pub fn icon(self, icon: impl Into<Icon>) -> Self {
        self.with(|b| b.icon(icon))
    }

    pub fn tooltip(self, tip: impl Into<SharedString>) -> Self {
        self.with(|b| b.tooltip(tip))
    }

    pub fn accessibility_label(self, name: impl Into<SharedString>) -> Self {
        self.with(|b| b.accessibility_label(name))
    }

    pub fn rounded(self, rounded: impl Into<ButtonRounded>) -> Self {
        self.with(|b| b.rounded(rounded))
    }

    pub fn role(self, role: Role) -> Self {
        self.with(|b| b.role(role))
    }

    pub fn toggled(self, on: bool) -> Self {
        self.with(|b| b.toggled(on))
    }

    pub fn loading(self, on: bool) -> Self {
        self.with(|b| b.loading(on))
    }

    pub fn dropdown_caret(self, on: bool) -> Self {
        self.with(|b| b.dropdown_caret(on))
    }

    pub fn track_focus(self, focus: &FocusHandle) -> Self {
        self.with(|b| b.track_focus(focus))
    }

    pub fn on_click(self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        let f: OnClick = Rc::new(f);
        self.with(|b| b.on_click(move |ev, window, cx| f(ev, window, cx)))
    }

    /// The colours at rest, under the pointer, pressed or picked, and
    /// disabled: those of the kit.
    fn paints(&self, cx: &App) -> [Paint; 4] {
        let t = cx.theme();
        let clear = t.transparent;
        let off = t.muted_foreground.opacity(0.5);
        let all = |fg: Hsla, border: Hsla, bg: [Hsla; 3], none: Hsla| {
            let [rest, hover, active] = bg.map(|bg| Paint { bg, fg, border });
            let none = Paint {
                bg: none,
                fg: off,
                border: border.opacity(if none == clear { 1.0 } else { 0.15 }),
            };
            [rest, hover, active, none]
        };
        match self.variant {
            ButtonVariant::Ghost => {
                let hover = t.accent.opacity(if t.mode.is_dark() { 0.5 } else { 1.0 });
                let active = if self.selected || self.open {
                    t.secondary_active
                } else {
                    t.button_active
                };
                all(t.secondary_foreground, clear, [clear, hover, active], clear)
            }
            ButtonVariant::Primary => all(
                t.button_primary_foreground,
                t.primary,
                [
                    t.button_primary,
                    t.button_primary_hover,
                    t.button_primary_active,
                ],
                t.button_primary.opacity(0.15),
            ),
            ButtonVariant::Danger => all(
                t.button_danger_foreground,
                t.button_danger,
                [
                    t.button_danger,
                    t.button_danger_hover,
                    t.button_danger_active,
                ],
                t.button_danger.opacity(0.15),
            ),
            _ => {
                let rest = t.input_background();
                let bg = if self.outline {
                    [rest, t.input.opacity(0.5), t.input.opacity(0.7)]
                } else {
                    [t.button, t.button_hover, t.button_active]
                };
                let mut paints = all(t.button_foreground, t.input, bg, rest.opacity(0.5));
                paints[3].border = t.input.opacity(0.5);
                paints
            }
        }
    }
}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let [rest, hover, active, off] = self.paints(cx);
        let picked = self.selected || self.open;
        let bordered = self.variant == ButtonVariant::Default;
        let own = |p: Paint| Paint {
            bg: self.bg.unwrap_or(p.bg),
            fg: self.fg.unwrap_or(p.fg),
            border: self.border.unwrap_or(p.border),
        };
        // The tooltip of the kit takes the only hover listener. So the button
        // keeps where it last saw the pointer: it is over the button while
        // the pointer is still there. The hover style of the kit asks for a
        // new frame when the pointer leaves.
        let seen = window.use_keyed_state((self.id.clone(), "pointer"), cx, |_, _| None);
        let over = *seen.read(cx) == Some(window.mouse_position());
        let over = over && !picked && !self.disabled;
        let mut ease = |name: &'static str, on: bool| {
            let to = if on { 1.0f32 } else { 0.0 };
            spring(
                (self.id.clone(), name),
                to,
                Motion::press_spring(),
                window,
                cx,
            )
            .clamp(0.0, 1.0)
        };
        let now = own(rest)
            .toward(hover, ease("over", over))
            .toward(own(active), ease("picked", picked))
            .toward(own(off), ease("off", self.disabled));

        // The kit paints a hover and a press of its own: it gets the colours
        // of this frame.
        let variant = ButtonCustomVariant::new(cx)
            .color(now.border)
            .foreground(now.fg)
            .hover(now.bg)
            .active(active.bg);
        let mut kit = (self.kit.custom(variant))
            .selected(self.selected)
            .open(self.open)
            .disabled(self.disabled)
            .on_mouse_move(move |ev, _, cx| {
                seen.update(cx, |at, cx| {
                    *at = Some(ev.position);
                    if !over {
                        cx.notify();
                    }
                })
            });
        if bordered {
            let edge = &mut kit.style().border_widths;
            for side in [
                &mut edge.top,
                &mut edge.right,
                &mut edge.bottom,
                &mut edge.left,
            ] {
                side.get_or_insert(px(1.).into());
            }
        }
        kit.bg(now.bg).text_color(now.fg).border_color(now.border)
    }
}

impl ButtonVariants for Button {
    fn with_variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }
}

impl Disableable for Button {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Selectable for Button {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }

    fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    fn is_open(&self) -> bool {
        self.open
    }
}

impl Sizable for Button {
    fn with_size(self, size: impl Into<Size>) -> Self {
        self.with(|b| b.with_size(size))
    }
}

impl Styled for Button {
    fn style(&mut self) -> &mut StyleRefinement {
        self.kit.style()
    }
}

impl InteractiveElement for Button {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.kit.interactivity()
    }
}

impl ParentElement for Button {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.kit.extend(elements)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{black, transparent_black, white};

    #[test]
    fn a_fade_from_clear_keeps_the_tone() {
        let half = Rgba::from(fade(transparent_black(), white(), 0.5));
        assert!((half.a - 0.5).abs() < 1e-3 && half.r > 0.99, "{half:?}");
        let grey = Rgba::from(fade(black(), white(), 0.5));
        assert!((grey.r - 0.5).abs() < 0.01 && grey.a == 1.0, "{grey:?}");
        assert_eq!(fade(black(), white(), 0.0), black());
        assert_eq!(fade(black(), white(), 1.0), white());
    }
}
