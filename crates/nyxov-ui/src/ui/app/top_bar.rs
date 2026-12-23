//! The top bar: navigation and window buttons.

use super::*;

impl NyxovApp {
    /// One navigation tab of the top bar. The line under the active one is
    /// the mark of the row.
    #[allow(clippy::too_many_arguments)]
    fn nav_tab(
        &self,
        id: &'static str,
        label: &'static str,
        back: bool,
        active: bool,
        look: &Look,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let color = if active {
            look.c(|p| p.text)
        } else {
            look.c(|p| p.text_muted)
        };
        let hover = look.c(|p| p.text);
        control(h_flex().id(id), Role::Tab, label, active, look)
            .relative()
            .h_full()
            .px(space::SM)
            .gap(space::XS)
            .items_center()
            .cursor_pointer()
            .text_size(text::BODY)
            .text_color(color)
            .hover(move |s| s.text_color(hover))
            .when(back, |el| {
                el.child(Icon::new(Lucide::ArrowLeft).small().text_color(color))
            })
            .child(label)
            // A press on a tab must not move the window.
            .occlude()
            .on_click(
                cx.listener(move |this, _: &gpui_kit::ClickEvent, window, cx| {
                    on_click(this, window, cx)
                }),
            )
            .test_support()
    }

    /// The single-row top bar. On Windows, and on Linux with client-side
    /// decorations, it moves the window and holds the window buttons; the
    /// close button follows `close_action`. Elsewhere it sits under the
    /// system title bar.
    pub(super) fn render_top_bar(
        &self,
        bar: TopBar,
        look: &Look,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let full = bar == TopBar::Full;
        let main = self.screen == Screen::Main;
        let in_clip = main && self.page == Page::Clip;
        let csd = cfg!(windows)
            || matches!(
                window.window_decorations(),
                gpui_kit::Decorations::Client { .. }
            );
        let left = h_flex()
            .id("top-bar-left")
            .h_full()
            .items_center()
            .gap(space::XS)
            .child(brand_mark(look).size(size::ICON))
            .when(full, |el| {
                el.child(
                    div()
                        .id("wordmark")
                        .mr(space::MD)
                        .text_size(text::BODY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(look.c(|p| p.text))
                        .child("Nyxov")
                        .test_support(),
                )
            })
            .when(full, |el| {
                let library = self
                    .nav_tab(
                        "nav-clips",
                        t("Library"),
                        in_clip,
                        main,
                        look,
                        |this, window, cx| this.show_library(window, cx),
                        cx,
                    )
                    .into_any_element();
                let settings = self.nav_tab(
                    "nav-settings",
                    t("Settings"),
                    false,
                    self.screen == Screen::Settings,
                    look,
                    |this, window, cx| this.open_settings(Category::Capture, window, cx),
                    cx,
                );
                let line = div().child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(size::TAB_LINE)
                        .bg(look.accent()),
                );
                el.child(marked(
                    h_flex().h_full().gap(space::XS),
                    "nav-tabs",
                    Some(usize::from(!main)),
                    line,
                    [library, settings.into_any_element()],
                ))
            });
        // Over the bar, not in its row: so the middle is the middle of the
        // window, whatever the tabs and the window buttons take.
        let center = h_flex()
            .absolute()
            .inset_0()
            .justify_center()
            .items_center()
            .map(|el| {
                if full {
                    el.child(self.render_capture_pills(look, cx))
                } else {
                    el.text_size(text::BODY)
                        .text_color(look.c(|p| p.text_muted))
                        .child("Nyxov")
                }
            });
        let right = h_flex()
            .h_full()
            .items_center()
            .gap(space::XS)
            .when(full, |el| {
                el.child(
                    Button::new("help")
                        // A press must not move the window (Windows).
                        .occlude()
                        .small()
                        .map(|b| {
                            if self.help_open {
                                b.primary()
                            } else {
                                b.ghost()
                            }
                        })
                        .icon(Icon::new(Lucide::CircleQuestionMark))
                        .tooltip(t("Shortcuts & Help"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.help_open = !this.help_open;
                            cx.notify();
                        })),
                )
            })
            .when(full && csd, |el| {
                el.child(
                    div()
                        .w(size::HAIRLINE)
                        .h(space::LG)
                        .mx(space::XS)
                        .bg(look.c(|p| p.border)),
                )
            })
            .when(!csd, |el| el.pr(space::SM));
        let bar = gpui_kit::component::TitleBar::new()
            .h(size::TOP_BAR)
            .pl(space::MD)
            .bg(look.c(|p| p.panel))
            .border_color(look.c(|p| p.border))
            .text_color(look.c(|p| p.text))
            .on_close_window(cx.listener(|this, _: &gpui_kit::ClickEvent, window, cx| {
                if this.on_close_requested(cx) {
                    window.remove_window();
                }
            }))
            .child(left)
            .child(right);
        div()
            .relative()
            .flex_shrink_0()
            .child(bar)
            .child(center)
            .into_any_element()
    }
}
