//! Which clips the library shows: search, filter menus and the sort.

use std::collections::BTreeSet;
use std::rc::Rc;

use super::*;

/// One group of the filter panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Facet {
    Game,
    Date,
    Length,
    Size,
    Format,
}

impl Facet {
    const ALL: [Self; 5] = [
        Self::Game,
        Self::Date,
        Self::Length,
        Self::Size,
        Self::Format,
    ];

    fn look(self) -> (&'static str, Lucide, &'static str) {
        match self {
            Self::Game => ("facet-game", Lucide::Gamepad2, t("Game")),
            Self::Date => ("facet-date", Lucide::CalendarDays, t("Date")),
            Self::Length => ("facet-length", Lucide::Clock, t("Length")),
            Self::Size => ("facet-size", Lucide::HardDrive, t("Size")),
            Self::Format => ("facet-format", Lucide::FilePlay, t("Format")),
        }
    }

    fn clear(self, f: &mut LibraryFilters) {
        match self {
            Self::Game => f.games.clear(),
            Self::Date => f.date = None,
            Self::Length => f.length = None,
            Self::Size => f.size = None,
            Self::Format => f.formats.clear(),
        }
    }
}

/// One value of a group. A press picks it, another press takes it back.
struct FacetValue {
    label: SharedString,
    count: Option<usize>,
    on: bool,
    pick: Rc<dyn Fn(&mut LibraryFilters)>,
}

impl FacetValue {
    /// The values of a group that takes one value.
    fn one_of<T: Copy + PartialEq + 'static>(
        all: &[T],
        picked: Option<T>,
        label: impl Fn(T) -> SharedString,
        set: fn(&mut LibraryFilters, Option<T>),
    ) -> Vec<Self> {
        all.iter()
            .map(|&value| Self {
                label: label(value),
                count: None,
                on: picked == Some(value),
                pick: Rc::new(move |f| set(f, (picked != Some(value)).then_some(value))),
            })
            .collect()
    }
}

fn flip<T: Ord>(set: &mut BTreeSet<T>, value: T) {
    if !set.remove(&value) {
        set.insert(value);
    }
}

/// The tabs of the library, left to right.
pub(super) const TABS: [Filter; 4] = [
    Filter::All,
    Filter::Starred,
    Filter::Originals,
    Filter::Edits,
];

impl Filter {
    fn keeps(self, path: &Path, starred: bool) -> bool {
        match self {
            Self::All => true,
            Self::Starred => starred,
            Self::Edits => library::is_edit(path),
            Self::Originals => !library::is_edit(path),
        }
    }
}

impl NyxovApp {
    pub(super) fn shown_ix(&self) -> &[usize] {
        &self.shown_cache
    }

    /// The game of a clip: its tag, else its game folder.
    pub(super) fn game_of(&self, clip: &Clip) -> Option<String> {
        let tag = self.meta.get(&clip.path).and_then(|m| m.game.as_deref());
        library::game_label(clip, tag, &self.opts.save_dir)
    }

    /// Rebuild cached game label counts from current clips and metadata.
    pub(super) fn refresh_game_counts(&mut self) {
        let save_dir = &self.opts.save_dir;
        let label = |clip: &Clip| {
            let tag = self.meta.get(&clip.path).and_then(|m| m.game.as_deref());
            library::game_label(clip, tag, save_dir)
        };
        self.game_counts = library::game_counts(&self.clips, label);
        self.search_keys = library::search_keys(&self.clips, label);
    }

    pub(super) fn refresh_shown(&mut self, cx: &mut Context<Self>) {
        let search = library::Search {
            query: &self.query,
            keys: &self.search_keys,
        };
        let live = self.recording_file().map(Path::to_path_buf);
        self.tab_counts = [0; TABS.len()];
        for clip in self.clips.iter().filter(|c| Some(&c.path) != live.as_ref()) {
            let starred = self.prefs.is_starred(&clip.path);
            for (count, tab) in self.tab_counts.iter_mut().zip(TABS) {
                *count += usize::from(tab.keeps(&clip.path, starred));
            }
        }
        let mut shown = library::arrange_with(
            &self.clips,
            self.prefs.sort,
            search,
            &self.filters,
            SystemTime::now(),
            |c| self.meta.get(&c.path).and_then(|m| m.duration),
            |c| self.game_of(c),
        );
        shown.retain(|&ix| {
            let path = &self.clips[ix].path;
            self.filter.keeps(path, self.prefs.is_starred(path))
        });
        if let Some(file) = live {
            shown.retain(|&ix| self.clips[ix].path != file);
        }
        self.shown_bytes = shown.iter().map(|&ix| self.clips[ix].bytes).sum();
        self.shown_gen += 1;
        self.shown_cache = shown;
        // A card the filter hides is no target for Delete or F2.
        if self.page == Page::Library && !self.is_shown(self.selected.as_deref()) {
            self.selected = None;
        }
        if !self.picked.is_empty() {
            let shown_set: HashSet<&Path> = self
                .shown_cache
                .iter()
                .map(|&ix| self.clips[ix].path.as_path())
                .collect();
            let keep: HashSet<PathBuf> = std::mem::take(&mut self.picked)
                .into_iter()
                .filter(|p| shown_set.contains(p.as_path()))
                .collect();
            self.set_picked(keep);
            if self.picked.is_empty() {
                self.confirm_delete = false;
            }
        }
        self.sync_stage_nav(cx);
    }

    /// The search, a filter or the sort changed: the list starts at the
    /// top again.
    pub(super) fn refilter(&mut self, cx: &mut Context<Self>) {
        self.grid_top = true;
        self.refresh_shown(cx);
        cx.notify();
    }

    /// Enter in the search field: select the first match and go back to
    /// the grid, so the arrow keys work.
    pub(super) fn open_first_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(&ix) = self.shown_cache.first() {
            let path = self.clips[ix].path.clone();
            self.select_path(&path, cx);
        }
        window.focus(&self.focus, cx);
    }

    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::Main {
            return;
        }
        self.back_to_library(window, cx);
        let handle = gpui_kit::Focusable::focus_handle(self.search.read(cx), cx);
        window.focus(&handle, cx);
    }

    /// Escape in the search field: clear it and go back to the list.
    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.query.clear();
        self.refilter(cx);
        window.focus(&self.focus, cx);
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        let place = |f| TABS.iter().position(|t| *t == f);
        if filter != self.filter {
            let side = if place(filter) < place(self.filter) {
                -1.0
            } else {
                1.0
            };
            self.enter_list(point(size::STEP_SHIFT * side, px(0.)));
        }
        self.filter = filter;
        self.refilter(cx);
    }

    /// The next list of clips comes in from `from`.
    fn enter_list(&mut self, from: gpui_kit::Point<Pixels>) {
        self.list_seq += 1;
        self.list_from = from;
    }

    /// A filter of the panel or the sort changed: the new list rises.
    fn refilter_in(&mut self, cx: &mut Context<Self>) {
        self.enter_list(point(px(0.), size::ENTER_SHIFT));
        self.refilter(cx);
    }

    pub(super) fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = Filter::All;
        self.filters = LibraryFilters::default();
        self.clear_search(window, cx);
    }

    pub fn set_sort(&mut self, sort: SortKey, cx: &mut Context<Self>) {
        self.prefs.sort = sort;
        self.refilter_in(cx);
        self.save_prefs();
    }

    /// The toolbar of the library. One line: the tabs, then the number of
    /// clips, the search, the filters and the sort. A second line shows only
    /// while a filter is on: a chip for each, which takes it away.
    pub(super) fn render_library_toolbar(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let args: [&dyn std::fmt::Display; 2] = [
            &self.shown_cache.len(),
            &library::format_size(self.shown_bytes),
        ];
        let count = if self.shown_cache.len() == 1 {
            tf("{0} clip \u{b7} {1}", &args)
        } else {
            tf("{0} clips \u{b7} {1}", &args)
        };
        let chips = self.render_chips(look, cx);
        let bar = h_flex()
            // A narrow window or a large interface size takes a second line.
            .flex_wrap()
            .gap(space::SM)
            .child(self.render_tabs(look, cx))
            .child(
                h_flex()
                    .flex_1()
                    .flex_wrap()
                    .justify_end()
                    .gap(space::SM)
                    .child(
                        div()
                            .id("clip-count")
                            .flex_shrink_0()
                            .mr(space::XS)
                            .font_features(crate::fonts::tnum())
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child(count)
                            .test_support(),
                    )
                    .children(self.review_button(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w(size::SEARCH_MIN_W)
                            .max_w(size::SEARCH_W)
                            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                                this.clear_search(window, cx)
                            }))
                            .child(
                                Input::new(&self.search)
                                    .id("search-input")
                                    .prefix(Icon::new(IconName::Search).small()),
                            ),
                    )
                    .child(self.render_filter_button(look, cx))
                    .child(self.render_sort(look, cx)),
            );
        v_flex()
            .id("library-header")
            .flex_shrink_0()
            .justify_center()
            .min_h(size::BAR)
            .py(space::SM)
            .px(space::XL)
            .gap(space::SM)
            .child(bar)
            .children(chips)
            .test_support()
    }

    /// Quiet tabs: the name and how many clips it has.
    fn render_tabs(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = TABS.into_iter().enumerate().map(|(ix, tab)| {
            let (name, tip, icon) = match tab {
                Filter::All => (t("All"), t("Show all clips"), Lucide::LayoutGrid),
                Filter::Starred => (t("Starred"), t("Show starred clips only"), Lucide::Star),
                Filter::Originals => (
                    t("Originals"),
                    t("Show clips that are no saved edits"),
                    Lucide::Film,
                ),
                Filter::Edits => (t("Edits"), t("Show saved edits only"), Lucide::Scissors),
            };
            let (on, count, look) = (tab == self.filter, self.tab_counts[ix], *look);
            let pick =
                cx.listener(move |this, _: &gpui_kit::ClickEvent, _, cx| this.set_filter(tab, cx));
            Eased::new(("filter-pick", ix), on, move |s| {
                let color = Look::mix(look.c(|p| p.text_muted), look.c(|p| p.text), s);
                let mark = Look::mix(look.c(|p| p.text_muted), look.accent(), s);
                Button::new(("filter", ix))
                    .ghost()
                    .role(Role::RadioButton)
                    .toggled(on)
                    .accessibility_label(name)
                    .h(size::SEGMENT_H)
                    .px(space::SM)
                    .text_color(color)
                    .child(
                        h_flex()
                            .gap(space::XS)
                            .text_size(text::BODY)
                            .child(Icon::new(icon).small().text_color(mark))
                            .child(name)
                            .child(
                                div()
                                    .font_features(crate::fonts::tnum())
                                    .text_size(text::DETAIL)
                                    .text_color(look.c(|p| p.text_muted))
                                    .child(count.to_string()),
                            ),
                    )
                    .tooltip(tip)
                    .on_click(pick)
                    .into_any_element()
            })
            .into_any_element()
        });
        marked(
            // The text of the first tab lines up with the cards.
            h_flex().flex_shrink_0().gap(space::XXS),
            "library-tabs",
            TABS.iter().position(|t| *t == self.filter),
            div().rounded(size::RADIUS).bg(look.c(|p| p.pressed)),
            tabs.collect::<Vec<_>>(),
        )
        .id("library-tabs")
    }

    /// The values of one group.
    fn facet_values(&self, facet: Facet) -> Vec<FacetValue> {
        let f = &self.filters;
        match facet {
            Facet::Game => (self.game_counts.iter())
                .map(|(name, count)| {
                    let game = name.clone();
                    FacetValue {
                        label: name.clone().into(),
                        count: Some(*count),
                        on: f.games.contains(name),
                        pick: Rc::new(move |f| flip(&mut f.games, game.clone())),
                    }
                })
                .collect(),
            Facet::Date => FacetValue::one_of(
                &DatePreset::ALL,
                f.date,
                |d| d.label().into(),
                |f, v| f.date = v,
            ),
            Facet::Length => FacetValue::one_of(
                &Limit::LENGTHS,
                f.length,
                |l| l.length_label().into(),
                |f, v| f.length = v,
            ),
            Facet::Size => FacetValue::one_of(
                &Limit::SIZES,
                f.size,
                |l| l.size_label().into(),
                |f, v| f.size = v,
            ),
            Facet::Format => (Format::ALL.iter())
                .map(|&format| FacetValue {
                    label: format.label().into(),
                    count: None,
                    on: f.formats.contains(&format),
                    pick: Rc::new(move |f| flip(&mut f.formats, format)),
                })
                .collect(),
        }
    }

    /// The picked values of each group that has any.
    fn active_facets(&self) -> Vec<(Facet, Vec<String>)> {
        (Facet::ALL.into_iter())
            .map(|facet| {
                let on = (self.facet_values(facet).into_iter())
                    .filter(|v| v.on)
                    .map(|v| v.label.to_string());
                (facet, on.collect::<Vec<_>>())
            })
            .filter(|(_, on)| !on.is_empty())
            .collect()
    }

    /// The Filter button and its panel: every choice in sight, as pills.
    fn render_filter_button(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let groups: Rc<Vec<(Facet, Vec<FacetValue>)>> = Rc::new(
            (Facet::ALL.into_iter())
                .map(|facet| (facet, self.facet_values(facet)))
                // Without a known game there is nothing to pick.
                .filter(|(_, values)| !values.is_empty())
                .collect(),
        );
        let active = self.active_facets().len();
        let shown = self.shown_cache.len();
        let (this, app, look) = (cx.entity(), cx.entity(), *look);
        Popover::new("filters-popover")
            .rounded(size::RADIUS_LG)
            .anchor(Anchor::TopRight)
            .trigger(
                Button::new("filters")
                    .outline()
                    .icon(Icon::new(Lucide::ListFilter))
                    .label(if active > 0 {
                        format!("{} \u{b7} {active}", t("Filter"))
                    } else {
                        t("Filter").to_string()
                    })
                    .when(active > 0, |b| b.border_color(look.accent()))
                    .selected(self.filters_open)
                    .tooltip(t("Filter by game, date, length, size or format")),
            )
            .open(self.filters_open)
            .on_open_change(move |open, _, cx| {
                this.update(cx, |this, cx| {
                    this.filters_open = *open;
                    cx.notify();
                });
            })
            .content(move |_, _, cx| {
                let groups = groups.iter().map(|(facet, values)| {
                    let (id, icon, name) = facet.look();
                    v_flex()
                        .gap(space::XS)
                        .child(
                            h_flex()
                                .gap(space::XS)
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text_muted))
                                .child(Icon::new(icon).small())
                                .child(name),
                        )
                        .child(
                            h_flex().flex_wrap().gap(space::XS).children(
                                (values.iter().enumerate())
                                    .map(|(ix, value)| facet_pill((id, ix), value, &app, &look)),
                            ),
                        )
                });
                let clear = app.clone();
                let panel = v_flex()
                    .id("filter-panel")
                    .w(size::FILTER_W)
                    .child(
                        v_flex()
                            .id("filter-groups")
                            .max_h(size::FILTER_H)
                            .overflow_y_scroll()
                            .p(space::SM)
                            .gap(space::MD)
                            .children(groups),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .px(space::SM)
                            .pt(space::SM)
                            .border_t_1()
                            .border_color(look.c(|p| p.border))
                            .child(note(
                                if shown == 1 {
                                    t("1 clip found").to_string()
                                } else {
                                    tf("{0} clips found", &[&shown])
                                },
                                &look,
                            ))
                            .child(
                                Button::new("filters-clear")
                                    .ghost()
                                    .small()
                                    .label(t("Clear all"))
                                    .disabled(active == 0)
                                    .on_click(move |_, _, cx| {
                                        clear.update(cx, |this, cx| this.clear_facets(cx))
                                    }),
                            ),
                    )
                    .test_support();
                enter(panel, "filter-panel-in", cx.reduce_motion())
            })
    }

    fn clear_facets(&mut self, cx: &mut Context<Self>) {
        self.filters = LibraryFilters::default();
        self.refilter_in(cx);
    }

    /// The active filters under the bar. A press on a chip opens the panel,
    /// its × takes the filter away.
    fn render_chips(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let active = self.active_facets();
        if active.is_empty() {
            return None;
        }
        let chips = active.into_iter().map(|(facet, picked)| {
            let (id, icon, name) = facet.look();
            let value = match picked.as_slice() {
                [first, rest @ ..] if !rest.is_empty() => format!("{first} +{}", rest.len()),
                _ => picked.concat(),
            };
            let ix = facet as usize;
            h_flex()
                .h(size::CHIP_H)
                .rounded(size::RADIUS)
                .border_1()
                .border_color(look.c(|p| p.border))
                .bg(look.c(|p| p.panel))
                .text_size(text::DETAIL)
                .child(
                    Button::new(("chip", ix))
                        .ghost()
                        .xsmall()
                        .rounded(size::RADIUS)
                        .icon(Icon::new(icon))
                        .tooltip(format!("{name}: {}", picked.join(", ")))
                        .accessibility_label(format!("{name}: {value}"))
                        .child(
                            h_flex()
                                .gap(space::XS)
                                .child(div().text_color(look.c(|p| p.text_muted)).child(name))
                                .child(
                                    div()
                                        .max_w(size::CHIP_VALUE_W)
                                        .truncate()
                                        .text_color(look.c(|p| p.text))
                                        .child(value),
                                ),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.filters_open = true;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new((id, 1000usize))
                        .ghost()
                        .xsmall()
                        .rounded(size::RADIUS)
                        .icon(IconName::Close)
                        .tooltip(tf("Remove the filter: {0}", &[&name]))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            facet.clear(&mut this.filters);
                            this.refilter_in(cx);
                        })),
                )
        });
        let row = h_flex()
            .id("filter-chips")
            .flex_wrap()
            .gap(space::XS)
            .children(chips.collect::<Vec<_>>())
            .child(
                Button::new("filters-clear-bar")
                    .ghost()
                    .xsmall()
                    .label(t("Clear all"))
                    .text_color(look.c(|p| p.text_muted))
                    .on_click(cx.listener(|this, _, _, cx| this.clear_facets(cx))),
            );
        Some(enter(row, "filter-chips-in", cx.reduce_motion()))
    }

    /// The sort: a menu with what to sort by, and a button that turns the
    /// order around.
    fn render_sort(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.prefs.sort;
        let (entity, app) = (cx.entity(), cx.entity());
        let look = *look;
        let down = SortKey::rows().iter().any(|(_, [a, _])| *a == current);
        let menu = Popover::new("sort-popover")
            .rounded(size::RADIUS_LG)
            .anchor(Anchor::TopRight)
            .trigger(
                Button::new("sort")
                    .outline()
                    .rounded_r_none()
                    .label(current.label())
                    .dropdown_caret(true)
                    .selected(self.sort_open)
                    .tooltip(tf("Sort by {0}", &[&current.label()])),
            )
            .open(self.sort_open)
            .on_open_change(move |open, _, cx| {
                entity.update(cx, |this, cx| {
                    this.sort_open = *open;
                    cx.notify();
                });
            })
            .content(move |_, _, cx| {
                const ICONS: [Lucide; 5] = [
                    Lucide::CalendarDays,
                    Lucide::HardDrive,
                    Lucide::Clock,
                    Lucide::ALargeSmall,
                    Lucide::Gamepad2,
                ];
                let rows = SortKey::rows().into_iter().zip(ICONS).enumerate();
                let list = v_flex()
                    .id("sort-list")
                    .w(size::SORT_W)
                    .children(rows.map(|(ix, ((name, orders), icon))| {
                        let app = app.clone();
                        let on = orders.contains(&current);
                        let hover = look.c(|p| p.hover);
                        control(
                            div().id(("sort-by", ix)),
                            Role::RadioButton,
                            name,
                            on,
                            &look,
                        )
                        .flex()
                        .items_center()
                        .gap(space::SM)
                        .px(space::SM)
                        .py(space::XS)
                        .rounded(size::RADIUS)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .text_size(text::BODY)
                        .text_color(look.c(|p| p.text))
                        .child(Icon::new(icon).small().text_color(look.c(|p| p.text_muted)))
                        .child(div().flex_1().child(name))
                        .when(on, |el| {
                            el.child(Icon::new(IconName::Check).small().text_color(look.accent()))
                        })
                        .on_click(move |_, _, cx| {
                            app.update(cx, |this, cx| {
                                this.sort_open = false;
                                // The same field again keeps its order.
                                this.set_sort(if on { current } else { orders[0] }, cx);
                            })
                        })
                        .test_support()
                    }))
                    .test_support();
                enter(list, "sort-list-in", cx.reduce_motion())
            });
        h_flex().flex_shrink_0().child(menu).child(
            Button::new("sort-flip")
                .outline()
                .rounded_l_none()
                .icon(Icon::new(if down {
                    Lucide::ArrowDownWideNarrow
                } else {
                    Lucide::ArrowUpNarrowWide
                }))
                .tooltip(tf("Turn around: {0}", &[&current.flipped().label()]))
                .on_click(cx.listener(move |this, _, _, cx| this.set_sort(current.flipped(), cx))),
        )
    }
}

/// One value in the filter panel: a pill, filled while it is picked.
fn facet_pill(
    id: (&'static str, usize),
    value: &FacetValue,
    app: &Entity<NyxovApp>,
    look: &Look,
) -> impl IntoElement {
    let (app, pick, look, on) = (app.clone(), value.pick.clone(), *look, value.on);
    let (label, count) = (value.label.clone(), value.count);
    Eased::new((id.0, id.1 + 500), on, move |s| {
        let hover = look.accent();
        control(div().id(id), Role::CheckBox, label.clone(), on, &look)
            .flex()
            .items_center()
            .gap(space::XS)
            .h(size::CHIP_H)
            .max_w_full()
            .px(space::SM)
            .rounded(size::RADIUS)
            .border_1()
            .border_color(Look::mix(look.c(|p| p.border), look.accent(), s))
            .bg(look.accent().opacity(s))
            .hover(move |el| el.border_color(hover))
            .cursor_pointer()
            .text_size(text::DETAIL)
            .text_color(Look::mix(look.c(|p| p.text), look.on_accent(), s))
            .child(div().min_w_0().truncate().child(label))
            .children(count.map(|n| {
                div()
                    .font_features(crate::fonts::tnum())
                    .opacity(0.7)
                    .child(n.to_string())
            }))
            .on_click(move |_, _, cx| {
                app.update(cx, |this, cx| {
                    pick(&mut this.filters);
                    this.refilter_in(cx);
                })
            })
            .test_support()
            .into_any_element()
    })
}
